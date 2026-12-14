//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"): every value a
//! product keeps sealed that opens only with a key other than the current one (the rotation's
//! previous key, or a node's former key file) is opened and sealed again with the current one, so
//! `ROLL_SECRET_KEY_PREVIOUS` can go. roll apps, roll accounts and roll code each name their
//! sealed [`Column`]s and run a [`Sweep`] over them.
//!
//! A pass goes over the columns in pages of [`PAGE`] rows by their keys (fewer where a column
//! bounds its pages' bytes: [`Column::bytes`]). Each page is one write
//! (the caller's: [`Sweep::page`] runs inside it): the cursor (a row of the product's `key`/`value`
//! table per current key, `<prefix>:<key id>`) moves and each value is replaced only while it's
//! still the one read (a value written meanwhile is the current key's already), so nodes take
//! pages in turn. (Two nodes can do one page under Postgres's read committed: each value stays
//! right through its compare-and-swap, and only the counts can be off.) Sealing needs no I/O, so a
//! write that runs again only seals again. A column whose table isn't there (made only once it's
//! used) is passed over. Only a node that seals with the rotation's new key
//! reseals ([`Resealer::rotating`]). Once a pass under the current key finishes, every value older
//! than the rotation opens with it ([`Sweep::status`]); one that found values no key opened runs
//! again when a node opens with a key no pass under the current key had (a key put back, or
//! another node's former key file), with every key the passes had between them: nodes that open
//! with different former keys each add theirs once, never restarting each other's pass for good.
//!
//! **Nodes still on the old key.** During a rotation some nodes may still seal with the old key: a
//! fleet restarted one node at a time, or a blue/green replacement whose old nodes keep running
//! (with or without the next key) until they drain. What they seal after a pass started is never
//! resealed by it. So every node, rotating or not, writes a heartbeat each minute
//! ([`Heartbeat`]): `<prefix>:node:<node id>` → `{key: <its sealing key's id>, at}` in the cursor
//! table, the node id random per heartbeat (one per process). A product starts its [`Heartbeat`]
//! unconditionally where it builds its sealer and keeps it as long as it can seal (a node that
//! isn't rotating, or doesn't run the sweep, is exactly the one to be seen). [`Sweep::page`]
//! refuses to run on a rotating node where none runs for its table and prefix; a node that isn't
//! rotating never gets that far, so each product's tests check that one beats (a non-rotating
//! node on the same database holds the rotated one's "all" back until its heartbeat ages). A node counts
//! as live for [`LIVE_MS`] (five of its minute beats) after its last heartbeat, and may have
//! sealed until then: it beats once a minute, so it can write for up to a minute after its last
//! word. "All" ([`Sweep::status`])
//! needs a finished pass that resealed nothing ("A clean confirming pass" below), with every
//! value opened, that started after every node on another key stopped being live (its newest heartbeat plus the window). A finished pass that started
//! earlier waits ([`Sweep::page`] does nothing) while such a node is live, and once none is,
//! begins again: after everything they sealed. Heartbeats a day old go in the same writes. This
//! sees only nodes that write heartbeats: deploy a build that has them before rotating (and a node
//! whose heartbeat fails for longer than the window while it still seals isn't seen either).
//! Times are the database's clock.
//!
//! **A clean confirming pass.** A pass replaces each value only while it's still the one read, but
//! a request that read a sealed value before the pass reached it, and writes those same bytes back
//! after the pass passed it, puts the old key's ciphertext back where no pass looks again. So a
//! pass that resealed anything (or that finished from a cursor that didn't count its own: one from
//! before passes did) is followed by another, and "all" needs a finished pass that resealed nothing
//! and opened everything ([`Sweep::status`]). The first pass after a rotation reseals what the old
//! key sealed, so "all" then takes at least two passes, and a late writer gets past only by
//! outliving the sweep's visits to its row in both. A pass that resealed nothing but left values
//! no key opens stays finished, as before: going over them again changes nothing until a key that
//! opens them is back.
//!
//! **Writing back what was read.** Anything that writes back sealed bytes it read earlier does it
//! inside the same write as the read (a write closure: the pass's compare-and-swap then sees one or
//! the other), writes a sealed column only when the caller set it, or passes the bytes through
//! [`Resealer::fresh`] first: on a rotating node it gives them sealed with the current key, and it
//! refuses bytes no key here opens rather than store them. A holder that keeps sealed bytes past a
//! request (a cache, a cluster's state written back whole) does the last.

use crate::{Reseal, Resealer};
use code_sql::OptionalExtension as _;

/// Rows a page reads, of one column.
pub const PAGE: i64 = 250;

/// How long a node's heartbeat counts it as live: five of its beats ([`BEAT_EVERY`]).
pub const LIVE_MS: i64 = 5 * 60_000;

/// How often a [`Heartbeat`] is written.
pub const BEAT_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// Heartbeats older than this are deleted.
const PRUNE_MS: i64 = 86_400_000;

/// A node's heartbeat: which key it seals with, and when it last said so.
#[derive(serde::Serialize, serde::Deserialize)]
struct Beat {
    key: String,
    at: i64,
}

/// A sealed column: its table, the keys a page walks in order, the other columns its associated
/// data names, and that data from the keys' values then the others'.
#[derive(Clone, Copy)]
pub struct Column<W> {
    pub table: &'static str,
    pub keys: &'static [&'static str],
    pub more: &'static [&'static str],
    pub col: &'static str,
    /// Only these rows (a column that holds sealed values in some rows only), or `""`.
    pub only: &'static str,
    pub aad: fn(&[String]) -> String,
    /// What's sealed inside the value, when it isn't the whole value: that field of the value's
    /// JSON, its associated data from the first key and the JSON's `id`.
    pub inner: Option<&'static str>,
    /// Which of the product's keys seals it.
    pub which: W,
    /// At most this many bytes of sealed values a page reads, past its first row (a column of big
    /// values: 250 of them could be hundreds of MB), or none: [`PAGE`] rows whatever their size.
    pub bytes: Option<i64>,
}

impl<W: Copy> Column<W> {
    /// The whole value of `col`, every row where it isn't null.
    pub const fn new(table: &'static str, keys: &'static [&'static str], col: &'static str, which: W, aad: fn(&[String]) -> String) -> Column<W> {
        Column { table, keys, more: &[], col, only: "", aad, inner: None, which, bytes: None }
    }

    /// A page stops before the row that would take its sealed values past `bytes` (its first row
    /// always fits).
    pub const fn bytes(self, bytes: i64) -> Column<W> {
        Column { bytes: Some(bytes), ..self }
    }

    /// Only the rows where `only` (SQL) holds.
    pub const fn only(self, only: &'static str) -> Column<W> {
        Column { only, ..self }
    }

    /// With other columns the associated data names, after the keys.
    pub const fn more(self, more: &'static [&'static str]) -> Column<W> {
        Column { more, ..self }
    }
}

/// Where a pass is, under which key, and what it did.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Cursor {
    key: String,
    /// Index into the columns; past the end: finished.
    column: usize,
    /// The last row's keys done in it.
    after: Option<Vec<String>>,
    /// Moved onto the key by every pass under it.
    resealed: u64,
    /// Moved onto the key by this pass alone. None: a cursor from before passes counted their own
    /// (or one that continued one), never clean.
    #[serde(default)]
    pass: Option<u64>,
    /// Values no key here opens: they stay as they are (and fail as they do now).
    unopened: u64,
    started_at: i64,
    finished_at: Option<i64>,
    /// The keys the passes under this key opened with between them ([`Resealer::opening_ids`] of
    /// each node that started one).
    #[serde(default)]
    opening: Vec<String>,
}

/// The reseal under the current key, as health answers say it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Status {
    /// The current deployment key's id ([`Resealer::key_id`]).
    pub key: String,
    /// A finished pass under it that resealed nothing and opened every value, begun after every
    /// node on another key stopped being live: nothing needs another key.
    pub all: bool,
    /// Moved onto it so far, by every pass under it.
    pub resealed: u64,
    /// Opened by no key this node has (a key dropped too soon).
    pub unopened: u64,
    pub finished_at: Option<i64>,
}

impl Status {
    /// `{key, resealed: "all" | count, unopened, finished_at}`.
    pub fn json(&self) -> serde_json::Value {
        let resealed = if self.all { serde_json::json!("all") } else { serde_json::json!(self.resealed) };
        serde_json::json!({ "key": self.key, "resealed": resealed, "unopened": self.unopened, "finished_at": self.finished_at })
    }
}

/// A product's reseal: its sealer, its columns, and where its cursors are kept.
pub struct Sweep<'a, R: Resealer> {
    pub sealer: &'a R,
    pub columns: &'a [Column<R::Which>],
    /// A table of `key TEXT PRIMARY KEY, value TEXT NOT NULL`.
    pub table: &'static str,
    /// The cursor's key before the key id (`apps:reseal`).
    pub prefix: &'static str,
}

impl<R: Resealer> Sweep<'_, R> {
    fn cursor_key(&self, key: &str) -> String {
        format!("{}:{key}", self.prefix)
    }

    /// [`status_at`](Self::status_at) now, by this node's clock (products pass the database's).
    pub fn status(&self, c: &code_sql::Conn<'_>) -> code_sql::Result<Status> {
        self.status_at(c, code_sql::now_ms())
    }

    /// The reseal's state under the current key at `now`. With nothing but it to open with and no
    /// pass recorded, there's nothing another key could open: all. Either way, never while a node
    /// that seals with another key is live, nor from a pass older than such a node's last word.
    pub fn status_at(&self, c: &code_sql::Conn<'_>, now: i64) -> code_sql::Result<Status> {
        let key = self.sealer.key_id();
        let kept: Option<String> = c.query_row(&format!("SELECT value FROM {} WHERE key = ?", self.table), [self.cursor_key(&key).as_str()], |r| r.get(0)).optional()?;
        let live_until = self.others_live_until(c, &key)?;
        Ok(match kept.and_then(|v| serde_json::from_str::<Cursor>(&v).ok()) {
            // Begun once every node on another key had stopped (so none is live now either).
            Some(c) => {
                let after = live_until.is_none_or(|l| c.started_at > l);
                Status { all: c.finished_at.is_some() && c.unopened == 0 && c.pass == Some(0) && after, key, resealed: c.resealed, unopened: c.unopened, finished_at: c.finished_at }
            }
            None => Status { all: !self.sealer.rotating() && live_until.is_none_or(|l| now > l), key, resealed: 0, unopened: 0, finished_at: None },
        })
    }

    /// Until when a node that seals with a key other than the current one may still be live (and
    /// sealing): the newest such heartbeat plus the window; none when there's none. For a pass a
    /// product keeps beside the sweep (roll code's sandbox backend's): it counts as done only if it
    /// started after this, and begins again once it's past.
    pub fn old_keys_live_until(&self, c: &code_sql::Conn<'_>) -> code_sql::Result<Option<i64>> {
        self.others_live_until(c, &self.sealer.key_id())
    }

    fn others_live_until(&self, c: &code_sql::Conn<'_>, key: &str) -> code_sql::Result<Option<i64>> {
        Ok(beats(c, self.table, self.prefix)?.into_iter().filter_map(|(_, b)| b).filter(|b| b.key != key).map(|b| b.at + LIVE_MS).max())
    }

    /// One page, inside the caller's write: `false` once a pass under the current key is finished
    /// (or none is needed). Every node may call it. Touches only the database.
    pub fn page(&self, c: &code_sql::Conn<'_>, now: i64) -> code_sql::Result<bool> {
        if !self.sealer.rotating() {
            return Ok(false);
        }
        if !Heartbeat::running(self.table, self.prefix) {
            return Err(code_sql::Error::Other(format!(
                "{}: no reseal heartbeat runs in this process: start roll_keyring::reseal::Heartbeat where the sealer is built",
                self.prefix
            )));
        }
        let (key, opening) = (self.sealer.key_id(), self.sealer.opening_ids());
        let at = self.cursor_key(&key);
        let kept: Option<String> = c.query_row(&format!("SELECT value FROM {} WHERE key = ?", self.table), [at.as_str()], |r| r.get(0)).optional()?;
        let fresh = || Cursor { key: key.clone(), started_at: now, opening: opening.clone(), pass: Some(0), ..Default::default() };
        let mut cur = kept.as_deref().and_then(|v| serde_json::from_str::<Cursor>(v).ok()).unwrap_or_else(fresh);
        if cur.finished_at.is_some() {
            let live_until = self.others_live_until(c, &key)?;
            match again(cur.started_at, &cur.opening, cur.pass, cur.unopened, &opening, live_until, now) {
                Some(had) => cur = Cursor { opening: had, resealed: cur.resealed, ..fresh() },
                None => return Ok(false),
            }
        }
        let Some(column) = self.columns.get(cur.column) else {
            cur.finished_at = Some(now);
            self.put(c, &at, &cur)?;
            return Ok(false);
        };
        // A table a product makes only once it's used (roll code's GitHub App's): nothing in it
        // is older than the current key.
        let (rows, full) = if c.has_column(column.table, column.col)? { page(c, column, cur.after.as_deref())? } else { (Vec::new(), false) };
        for row in &rows {
            let (k, sealed) = (&row[..row.len() - 1], &row[row.len() - 1]);
            match self.resealed_value(column, k, sealed) {
                Reseal::Current => {}
                Reseal::Unopened => cur.unopened += 1,
                Reseal::New(new) => {
                    let wh: Vec<String> = column.keys.iter().map(|k| format!("{k} = ?")).collect();
                    let sql = format!("UPDATE {} SET {} = ? WHERE {} AND {} = ?", column.table, column.col, wh.join(" AND "), column.col);
                    let mut args: Vec<&dyn code_sql::ToValue> = vec![&new];
                    for v in &k[..column.keys.len()] {
                        args.push(v);
                    }
                    args.push(sealed);
                    let n = c.execute(&sql, &args[..])? as u64;
                    cur.resealed += n;
                    cur.pass = cur.pass.map(|p| p + n);
                }
            }
        }
        match rows.last() {
            Some(last) if full => cur.after = Some(last[..column.keys.len()].to_vec()),
            _ => (cur.column, cur.after) = (cur.column + 1, None),
        }
        self.put(c, &at, &cur)?;
        Ok(true)
    }

    /// What `sealed` (a row of `column`, `k` its keys and other columns) becomes.
    fn resealed_value(&self, column: &Column<R::Which>, k: &[String], sealed: &str) -> Reseal {
        let Some(field) = column.inner else {
            return self.sealer.reseal(column.which, &(column.aad)(k), sealed);
        };
        let Ok(mut record) = serde_json::from_str::<serde_json::Value>(sealed) else { return Reseal::Current };
        let Some(inner) = record.get(field).and_then(|v| v.as_str()).map(str::to_string) else { return Reseal::Current };
        let id = record.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let aad = (column.aad)(&[k[0].clone(), id]);
        match self.sealer.reseal(column.which, &aad, &inner) {
            Reseal::New(new) => {
                record[field] = serde_json::Value::String(new);
                Reseal::New(record.to_string())
            }
            other => other,
        }
    }

    fn put(&self, c: &code_sql::Conn<'_>, at: &str, cur: &Cursor) -> code_sql::Result<()> {
        let v = serde_json::to_string(cur).expect("serializes");
        c.execute(&format!("INSERT INTO {} (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", self.table), [at, v.as_str()])?;
        Ok(())
    }
}

/// What a finished pass under the current key does next (the sweep's, or one a product keeps
/// beside it): the keys a new pass starts with, or `None` to stay finished. `started_at`, `had`,
/// `resealed` (what the pass alone moved; none: not counted, never clean) and `unopened` are the
/// finished pass's; `opening` this node's keys ([`Resealer::opening_ids`]); `live_until`
/// [`Sweep::old_keys_live_until`]'s. Clean (nothing resealed, nothing unopened, begun after every
/// node on another key stopped being live) is the only finished pass that counts as "all".
pub fn again(started_at: i64, had: &[String], resealed: Option<u64>, unopened: u64, opening: &[String], live_until: Option<i64>, now: i64) -> Option<Vec<String>> {
    if let Some(until) = live_until.filter(|l| *l >= started_at) {
        // A node on another key may have sealed after the pass began, under the old key. Wait
        // while it may be live; then once more, after it stopped.
        return (now > until).then(|| had.to_vec());
    }
    // Values no key opened, and a key here no pass had (put back, or this node's own former key
    // file): once more, counting every key the passes had.
    let new: Vec<&String> = if unopened == 0 { Vec::new() } else { opening.iter().filter(|k| !had.contains(k)).collect() };
    // It moved values: a request that read one before the pass and wrote it back after may have
    // put the old key's bytes back. Once more, to confirm with a pass that moves nothing.
    if new.is_empty() && resealed == Some(0) {
        return None;
    }
    let mut all = had.to_vec();
    if !new.is_empty() {
        all.extend(new.into_iter().cloned());
        all.sort();
    }
    Some(all)
}

fn node_prefix(prefix: &str) -> String {
    format!("{prefix}:node:")
}

/// Every heartbeat row of `prefix` in `table`: its key, and the beat (none: one that doesn't read).
fn beats(c: &code_sql::Conn<'_>, table: &str, prefix: &str) -> code_sql::Result<Vec<(String, Option<Beat>)>> {
    let p = node_prefix(prefix);
    // The prefix's length is ours, never a caller's: in the SQL, as Postgres's substr wants an
    // integer.
    let sql = format!("SELECT key, value FROM {table} WHERE substr(key, 1, {}) = ?", p.len());
    let rows = c.query(&sql, [p.as_str()], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    Ok(rows.into_iter().map(|(k, v)| (k, serde_json::from_str(&v).ok())).collect())
}

/// One heartbeat, inside a write; heartbeats a day old go.
fn beat(c: &code_sql::Conn<'_>, table: &str, prefix: &str, node: &str, key: &str, now: i64) -> code_sql::Result<()> {
    let value = serde_json::to_string(&Beat { key: key.to_string(), at: now }).expect("serializes");
    let at = format!("{}{node}", node_prefix(prefix));
    c.execute(&format!("INSERT INTO {table} (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value"), [at.as_str(), value.as_str()])?;
    for (k, b) in beats(c, table, prefix)? {
        if b.is_none_or(|b| b.at < now - PRUNE_MS) {
            c.execute(&format!("DELETE FROM {table} WHERE key = ?"), [k.as_str()])?;
        }
    }
    Ok(())
}

/// A heartbeat's node id: random, never a secret (a hash of fresh random state, the process's id
/// and the time). One per [`Heartbeat`]: a product starts one per process.
fn node_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u32(std::process::id());
    h.write_i64(code_sql::now_ms());
    format!("{:016x}", h.finish())
}

/// Live heartbeats in this process, by table and prefix.
fn running() -> &'static std::sync::Mutex<std::collections::HashMap<(&'static str, &'static str), usize>> {
    static RUNNING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<(&'static str, &'static str), usize>>> = std::sync::OnceLock::new();
    RUNNING.get_or_init(Default::default)
}

/// A node's heartbeat for one product's sweep ("Nodes still on the old key" above): written once
/// when it starts, then every [`BEAT_EVERY`] from a thread of its own, until it's dropped. A
/// product starts it unconditionally where it builds its sealer, rotating or not, and keeps it as
/// long as it can seal.
pub struct Heartbeat {
    stop: Option<std::sync::mpsc::Sender<()>>,
    slot: (&'static str, &'static str),
}

impl Heartbeat {
    /// Start this node's heartbeat for the sweep over `table` with `prefix`, saying `sealer`'s
    /// current key. A failed beat is logged and tried again at the next.
    pub fn start<R: Resealer>(db: code_sql::Db, table: &'static str, prefix: &'static str, sealer: &R) -> Heartbeat {
        let (key, node) = (sealer.key_id(), node_id());
        let write = move |db: &code_sql::Db| {
            let now = db.now_ms()?;
            db.write(|c| beat(c, table, prefix, &node, &key, now))
        };
        if let Err(e) = write(&db) {
            tracing::warn!(prefix, error = %e, "the reseal's heartbeat");
        }
        *running().lock().unwrap_or_else(|e| e.into_inner()).entry((table, prefix)).or_default() += 1;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("roll-reseal-beat".into()).spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(BEAT_EVERY) {
                if let Err(e) = write(&db) {
                    tracing::warn!(prefix, error = %e, "the reseal's heartbeat");
                }
            }
        });
        if let Err(e) = spawned {
            tracing::warn!(prefix, error = %e, "the reseal's heartbeat: no thread for it");
        }
        Heartbeat { stop: Some(stop), slot: (table, prefix) }
    }

    /// Whether a heartbeat runs in this process for `table` and `prefix`.
    pub fn running(table: &str, prefix: &str) -> bool {
        running().lock().unwrap_or_else(|e| e.into_inner()).iter().any(|((t, p), n)| *t == table && *p == prefix && *n > 0)
    }
}

impl Drop for Heartbeat {
    fn drop(&mut self) {
        // The thread ends at its next wait: its channel is gone.
        self.stop.take();
        let mut r = running().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = r.get_mut(&self.slot) {
            *n = n.saturating_sub(1);
        }
    }
}

/// Tests: every heartbeat of `prefix` in `table` as if its node stopped at `now` (the database's
/// clock, as beats are) and the window has passed since (its last word a window ago; one older
/// stays), inside the caller's write.
#[doc(hidden)]
pub fn backdate_heartbeats(c: &code_sql::Conn<'_>, table: &str, prefix: &str, now: i64) -> code_sql::Result<()> {
    let stopped = now - LIVE_MS - 1;
    for (k, b) in beats(c, table, prefix)? {
        let Some(b) = b else { continue };
        let value = serde_json::to_string(&Beat { at: b.at.min(stopped), ..b }).expect("serializes");
        c.execute(&format!("UPDATE {table} SET value = ? WHERE key = ?"), [value.as_str(), k.as_str()])?;
    }
    Ok(())
}

/// A page of `column` after `after`: each row's keys, its other columns, then the sealed value;
/// and whether rows may follow it.
fn page<W>(c: &code_sql::Conn<'_>, column: &Column<W>, after: Option<&[String]>) -> code_sql::Result<(Vec<Vec<String>>, bool)> {
    let keys = column.keys.join(", ");
    let cols: Vec<&str> = column.keys.iter().chain(column.more).copied().chain([column.col]).collect();
    let mut wh = vec![format!("{} IS NOT NULL", column.col)];
    if !column.only.is_empty() {
        wh.push(column.only.to_string());
    }
    let marks = vec!["?"; column.keys.len()].join(", ");
    if after.is_some() {
        wh.push(format!("({keys}) > ({marks})"));
    }
    let (wh, n) = (wh.join(" AND "), cols.len());
    let args: Vec<&dyn code_sql::ToValue> = after.map(|a| a.iter().map(|v| v as &dyn code_sql::ToValue).collect()).unwrap_or_default();
    // A page's sizes first (small), then only the rows that fit: the same first rows, in one write.
    let (limit, more) = match column.bytes {
        None => (PAGE, None),
        Some(budget) => {
            let sql = format!("SELECT length({}) FROM {} WHERE {wh} ORDER BY {keys} LIMIT {PAGE}", column.col, column.table);
            let sizes: Vec<i64> = c.query(&sql, &args[..], |r| r.get(0))?;
            let mut held = 0;
            let fit = sizes.iter().take_while(|s| { held += **s; held <= budget || held == **s }).count();
            (fit as i64, Some(fit < sizes.len() || sizes.len() as i64 == PAGE))
        }
    };
    let sql = format!("SELECT {} FROM {} WHERE {wh} ORDER BY {keys} LIMIT {limit}", cols.join(", "), column.table);
    let rows = c.query(&sql, &args[..], |r| (0..n).map(|i| r.get::<_, String>(i)).collect::<code_sql::Result<Vec<_>>>())?;
    let full = more.unwrap_or(rows.len() as i64 == PAGE);
    Ok((rows, full))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeploymentKeys, Ring};

    /// A sealer whose values are `<key>:<plain>`.
    struct Fake(Ring<String>);

    impl Resealer for Fake {
        type Which = ();
        fn key_id(&self) -> String {
            self.0.sealing().clone()
        }
        fn opening_ids(&self) -> Vec<String> {
            self.0.iter().cloned().collect()
        }
        fn rotating(&self) -> bool {
            self.0.rotating()
        }
        fn reseal(&self, _: (), _: &str, sealed: &str) -> Reseal {
            self.0.reseal(|k| sealed.strip_prefix(k.as_str()).and_then(|r| r.strip_prefix(':')).map(str::to_string), |k, p| format!("{k}:{p}"))
        }
    }

    const COLUMNS: &[Column<()>] = &[Column::new("kept", &["id"], "v", (), |v| v[0].clone())];
    const PREV: &str = "fake-previous-key-0123456789abcde";
    const CUR: &str = "fake-current-key-0123456789abcdef";

    fn passes(db: &code_sql::Db, s: &Sweep<'_, Fake>) -> Status {
        while db.write(|c| s.page(c, code_sql::now_ms())).unwrap() {}
        db.read(|c| s.status(c)).unwrap()
    }

    #[test]
    fn a_value_written_back_under_the_old_key_after_the_pass_is_caught_by_a_clean_pass() {
        let dir = tempfile::tempdir().unwrap();
        let db = code_sql::Db::open_sqlite(&dir.path().join("t.db"), code_sql::SqliteOptions { readers: 1, cache_kib: 2048 }).unwrap();
        db.write(|c| {
            c.execute("CREATE TABLE kept (id TEXT PRIMARY KEY, v TEXT)", [])?;
            c.execute("CREATE TABLE cursors (key TEXT PRIMARY KEY, value TEXT NOT NULL)", [])?;
            for id in ["a", "b"] {
                c.execute("INSERT INTO kept (id, v) VALUES (?, ?)", [id, format!("{PREV}:{id}").as_str()])?;
            }
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();
        let sealer = Fake(DeploymentKeys::new(zeroize::Zeroizing::new(CUR.into()), Some(zeroize::Zeroizing::new(PREV.into())), None).unwrap().ring(|k| Ok::<_, ()>(k.to_string())).unwrap());
        let _beat = Heartbeat::start(db.clone(), "cursors", "test:reseal", &sealer);
        let s = Sweep { sealer: &sealer, columns: COLUMNS, table: "cursors", prefix: "test:reseal" };
        let v = |id: &str| db.read(|c| c.query_row("SELECT v FROM kept WHERE id = ?", [id], |r| r.get::<_, String>(0))).unwrap();

        // A request reads `a` before the first pass reaches it, and writes it back after: the
        // pass finished, but it moved values, so it isn't "all".
        let read = v("a");
        let first = passes(&db, &s);
        assert_eq!((first.all, first.resealed, first.unopened), (false, 2, 0));
        assert!(first.finished_at.is_some());
        db.write(|c| c.execute("UPDATE kept SET v = ? WHERE id = 'a'", [read.as_str()])).unwrap();

        // The confirming pass moves it again (still not clean); the one after moves nothing.
        let second = passes(&db, &s);
        assert_eq!((second.all, second.resealed), (false, 3));
        assert_eq!(v("a"), format!("{CUR}:a"));
        let third = passes(&db, &s);
        assert_eq!((third.all, third.resealed), (true, 3));
        assert_eq!(third.json()["resealed"], "all");

        // A cursor from before passes counted their own reads as not yet clean, and makes another.
        let at = format!("test:reseal:{CUR}");
        let old = serde_json::json!({"key": CUR, "column": 1, "after": null, "resealed": 3, "unopened": 0, "started_at": 0, "finished_at": 1, "opening": [CUR, PREV]});
        db.write(|c| c.execute("UPDATE cursors SET value = ? WHERE key = ?", [old.to_string().as_str(), at.as_str()])).unwrap();
        assert!(!db.read(|c| s.status(c)).unwrap().all);
        assert!(passes(&db, &s).all);
    }
}
