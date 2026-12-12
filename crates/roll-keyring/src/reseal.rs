//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"): every value a
//! product keeps sealed that opens only with a key other than the current one (the rotation's
//! previous key, or a node's former key file) is opened and sealed again with the current one, so
//! `ROLL_SECRET_KEY_PREVIOUS` can go. roll apps, roll accounts and roll code each name their
//! sealed [`Column`]s and run a [`Sweep`] over them.
//!
//! A pass goes over the columns in pages of [`PAGE`] rows by their keys. Each page is one write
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
//! A fleet restarts one node at a time, and nodes still on the old key seal with it until they
//! restart: every node calls [`Sweep::restart_if_before`] when it starts, so "all" counts from a
//! pass that began after the last node restarted. Cursors' times are the database's clock.

use crate::{Reseal, Resealer};
use code_sql::OptionalExtension as _;

/// Rows a page reads, of one column.
pub const PAGE: i64 = 250;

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
}

impl<W: Copy> Column<W> {
    /// The whole value of `col`, every row where it isn't null.
    pub const fn new(table: &'static str, keys: &'static [&'static str], col: &'static str, which: W, aad: fn(&[String]) -> String) -> Column<W> {
        Column { table, keys, more: &[], col, only: "", aad, inner: None, which }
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
    resealed: u64,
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
    /// A finished pass under it with every value opened: nothing needs another key.
    pub all: bool,
    /// Moved onto it so far.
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

    /// The reseal's state under the current key. With nothing but it to open with and no pass
    /// recorded, there's nothing another key could open: all.
    pub fn status(&self, c: &code_sql::Conn<'_>) -> code_sql::Result<Status> {
        let key = self.sealer.key_id();
        let kept: Option<String> = c.query_row(&format!("SELECT value FROM {} WHERE key = ?", self.table), [self.cursor_key(&key).as_str()], |r| r.get(0)).optional()?;
        Ok(match kept.and_then(|v| serde_json::from_str::<Cursor>(&v).ok()) {
            Some(c) => Status { all: c.finished_at.is_some() && c.unopened == 0, key, resealed: c.resealed, unopened: c.unopened, finished_at: c.finished_at },
            None => Status { all: !self.sealer.rotating(), key, resealed: 0, unopened: 0, finished_at: None },
        })
    }

    /// At a node's start, inside the caller's write: a pass under the current key that started
    /// before `since` (the database's clock when this process started) begins again, keeping the
    /// keys its passes had. Every node calls it once when it starts rotating, so the last node of
    /// a fleet to restart with the new key starts a pass after the last node that sealed with the
    /// old one stopped: until then, nodes not yet restarted still seal new values with the old key,
    /// which an earlier pass never saw ("all" would let the operator drop the key they need). A
    /// pass still running restarts too: it may have walked past rows written behind it.
    pub fn restart_if_before(&self, c: &code_sql::Conn<'_>, since: i64) -> code_sql::Result<()> {
        if !self.sealer.rotating() {
            return Ok(());
        }
        let at = self.cursor_key(&self.sealer.key_id());
        let kept: Option<String> = c.query_row(&format!("SELECT value FROM {} WHERE key = ?", self.table), [at.as_str()], |r| r.get(0)).optional()?;
        let Some(cur) = kept.as_deref().and_then(|v| serde_json::from_str::<Cursor>(v).ok()) else { return Ok(()) };
        if cur.started_at >= since {
            return Ok(());
        }
        self.put(c, &at, &Cursor { key: cur.key, started_at: since, opening: cur.opening, ..Default::default() })
    }

    /// One page, inside the caller's write: `false` once a pass under the current key is finished
    /// (or none is needed). Every node may call it. Touches only the database.
    pub fn page(&self, c: &code_sql::Conn<'_>, now: i64) -> code_sql::Result<bool> {
        if !self.sealer.rotating() {
            return Ok(false);
        }
        let (key, opening) = (self.sealer.key_id(), self.sealer.opening_ids());
        let at = self.cursor_key(&key);
        let kept: Option<String> = c.query_row(&format!("SELECT value FROM {} WHERE key = ?", self.table), [at.as_str()], |r| r.get(0)).optional()?;
        let fresh = || Cursor { key: key.clone(), started_at: now, opening: opening.clone(), ..Default::default() };
        let mut cur = kept.as_deref().and_then(|v| serde_json::from_str::<Cursor>(v).ok()).unwrap_or_else(fresh);
        if cur.finished_at.is_some() {
            // Values no key opened, and a key here no pass had (put back, or this node's own
            // former key file): once more, counting every key the passes had.
            let new: Vec<&String> = opening.iter().filter(|k| !cur.opening.contains(k)).collect();
            if cur.unopened == 0 || new.is_empty() {
                return Ok(false);
            }
            let mut had = cur.opening.clone();
            had.extend(new.into_iter().cloned());
            had.sort();
            cur = Cursor { opening: had, ..fresh() };
        }
        let Some(column) = self.columns.get(cur.column) else {
            cur.finished_at = Some(now);
            self.put(c, &at, &cur)?;
            return Ok(false);
        };
        // A table a product makes only once it's used (roll code's GitHub App's): nothing in it
        // is older than the current key.
        let rows = if c.has_column(column.table, column.col)? { page(c, column, cur.after.as_deref())? } else { Vec::new() };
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
                    cur.resealed += c.execute(&sql, &args[..])? as u64;
                }
            }
        }
        match rows.last() {
            Some(last) if rows.len() as i64 == PAGE => cur.after = Some(last[..column.keys.len()].to_vec()),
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

/// A page of `column` after `after`: each row's keys, its other columns, then the sealed value.
fn page<W>(c: &code_sql::Conn<'_>, column: &Column<W>, after: Option<&[String]>) -> code_sql::Result<Vec<Vec<String>>> {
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
    let sql = format!("SELECT {} FROM {} WHERE {} ORDER BY {keys} LIMIT {PAGE}", cols.join(", "), column.table, wh.join(" AND "));
    let n = cols.len();
    let args: Vec<&dyn code_sql::ToValue> = after.map(|a| a.iter().map(|v| v as &dyn code_sql::ToValue).collect()).unwrap_or_default();
    c.query(&sql, &args[..], |r| (0..n).map(|i| r.get::<_, String>(i)).collect::<code_sql::Result<Vec<_>>>())
}
