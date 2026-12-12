//! Resealing under a rotated deployment key (docs/secrets.md, "Key rotation"): every value roll
//! apps keeps sealed that opens only with a key other than the current one (the rotation's
//! previous or next key, or a node's former key file) is opened and sealed again with the
//! current one, so `ROLL_SECRET_KEY_PREVIOUS` can go. That's what is never written again:
//! deployments' variable snapshots (what a rollback restores), registry and Git logins,
//! notification and drain targets, link credentials, a template preview's passwords and a
//! converge record's source, beside the variables and tokens themselves.
//!
//! A pass goes over [`COLUMNS`] in pages of [`PAGE`] rows by their keys. Each page is one write:
//! the cursor (a `state` row per current key, `apps:reseal:<key id>`) moves and each value is
//! replaced only while it's still the one read (a value written meanwhile is the current key's
//! already), so nodes take pages in turn. (Two nodes can do one page under Postgres's read
//! committed: each value stays right through its compare-and-swap, and only the counts can be
//! off.) Sealing needs no I/O, so a write that runs again only seals again. Only a node that seals
//! with the rotation's new key reseals ([`Sealer::rotating`]: an older key opens, no next key is
//! set). Once a pass under the current key finishes, every value older than the rotation opens
//! with it ([`Store::resealed`]); one that found values no key opened runs again when a node opens
//! with a key no pass under the current key had (a key put back, or another node's former key
//! file), with every key the passes had between them: nodes that open with different former keys
//! each add theirs once, never restarting each other's pass for good.

use super::*;

/// Rows a page reads, of one column.
pub(crate) const PAGE: i64 = 250;

/// The cursor's `state` key, per current key id.
fn cursor_key(key: &str) -> String {
    format!("apps:reseal:{key}")
}

/// A sealed column: its table, the keys a page walks in order, the other columns its associated
/// data names, and that data from the keys' values then the others'.
struct Column {
    table: &'static str,
    keys: &'static [&'static str],
    more: &'static [&'static str],
    col: &'static str,
    /// Only these rows (a `state` column holds sealed values under some keys only).
    only: &'static str,
    aad: fn(&[String]) -> String,
    /// What's sealed inside the value, when it isn't the whole value (a converge record's
    /// `source`, in its JSON).
    inner: Option<&'static str>,
}

const fn col(table: &'static str, keys: &'static [&'static str], col: &'static str, aad: fn(&[String]) -> String) -> Column {
    Column { table, keys, more: &[], col, only: "", aad, inner: None }
}

const COLUMNS: &[Column] = &[
    col("variables", &["service", "env", "name"], "sealed", |v| format!("{}/{}/{}", v[0], v[1], v[2])),
    col("deploy_vars", &["deployment"], "sealed", |v| format!("snapshot:{}", v[0])),
    col("deploy_overrides", &["deployment"], "vars", |v| format!("deploy-overrides:{}", v[0])),
    col("registry_auth", &["service"], "sealed", |v| format!("registry:{}", v[0])),
    col("git_auth", &["service"], "sealed", |v| format!("git:{}", v[0])),
    col("notify_targets", &["id"], "url_sealed", |v| format!("notify:{}:url", v[0])),
    col("notify_targets", &["id"], "secret_sealed", |v| format!("notify:{}:secret", v[0])),
    col("log_drains", &["id"], "url_sealed", |v| format!("drain:{}:url", v[0])),
    col("log_drains", &["id"], "secret_sealed", |v| format!("drain:{}:secret", v[0])),
    col("log_drains", &["id"], "headers_sealed", |v| format!("drain:{}:headers", v[0])),
    col("links", &["service", "kind", "ref"], "minted", |v| format!("link:{}:{}:{}", v[0], v[1], v[2])),
    col("link_revocations", &["service", "kind", "ref", "hash"], "sealed", |v| format!("link-revoke:{}:{}:{}", v[0], v[1], v[2])),
    col("env_branches", &["service", "env", "kind", "ref"], "vars", |v| format!("branch:{}:{}:{}:{}", v[0], v[1], v[2], v[3])),
    col("copy_follows", &["id"], "source", |v| format!("copy-follow:{}", v[0])),
    col("trace_ingest", &["service", "env"], "sealed", |v| format!("trace:{}:{}", v[0], v[1])),
    col("runtime_config", &["service", "env"], "sealed", |v| format!("config:{}:{}", v[0], v[1])),
    col("runtime_config", &["service", "env"], "previous", |v| format!("config:{}:{}", v[0], v[1])),
    col("oidc_access", &["service", "env"], "sealed", |v| format!("oidc:{}:{}", v[0], v[1])),
    col("next_cache_tokens", &["service", "env"], "sealed", |v| format!("next-cache:{}:{}", v[0], v[1])),
    col("build_cache_tokens", &["project", "ns"], "sealed", |v| format!("build-cache:{}:{}", v[0], v[1])),
    col("provenance_keys", &["project"], "sealed", |v| format!("provenance:{}", v[0])),
    Column { table: "form_submissions", keys: &["id"], more: &["service", "env", "form"], col: "fields_sealed", only: "", aad: |v| format!("form:{}/{}/{}/{}", v[1], v[2], v[3], v[0]), inner: None },
    Column { table: "state", keys: &["key"], more: &[], col: "value", only: "key = 'ssh_host_key'", aad: |_| "ssh:host_key".to_string(), inner: None },
    // A converge record (`template_rotate.rs`): its source, sealed for its service, environment and id.
    Column {
        table: "state",
        keys: &["key"],
        more: &[],
        col: "value",
        only: "key LIKE 'template-converge:%'",
        aad: |v| {
            let (svc_env, id) = (v[0].strip_prefix("template-converge:").unwrap_or(""), v.get(1).map_or("", String::as_str));
            format!("template-converge:{svc_env}:{id}")
        },
        inner: Some("source"),
    },
];

/// Where a pass is, under which key, and what it did.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Cursor {
    key: String,
    /// Index into [`COLUMNS`]; past the end: finished.
    column: usize,
    /// The last row's keys done in it.
    after: Option<Vec<String>>,
    resealed: u64,
    /// Values no key here opens: they stay as they are (and fail as they do now).
    unopened: u64,
    started_at: i64,
    finished_at: Option<i64>,
    /// The keys the passes under this key opened with between them ([`Sealer::opening_ids`] of
    /// each node that started one).
    #[serde(default)]
    opening: Vec<String>,
}

/// What [`Store::resealed`] says of the current key.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Resealed {
    /// The current deployment key's id ([`Sealer::key_id`]).
    pub key: String,
    /// A finished pass under it: every value older than the rotation opens with it.
    pub all: bool,
    /// Moved onto it so far.
    pub resealed: u64,
    /// Opened by no key this node has (a key dropped too soon).
    pub unopened: u64,
    pub finished_at: Option<i64>,
}

impl Store {
    /// The reseal's state under the current key. With nothing but it to open with and no pass
    /// recorded, there's nothing another key could open: all.
    pub fn resealed(&self) -> Result<Resealed> {
        let key = self.sealer.key_id();
        let c = self.get_state(&cursor_key(&key))?.and_then(|v| serde_json::from_str::<Cursor>(&v).ok());
        Ok(match c {
            Some(c) => Resealed { all: c.finished_at.is_some() && c.unopened == 0, key, resealed: c.resealed, unopened: c.unopened, finished_at: c.finished_at },
            None => Resealed { all: !self.sealer.rotating(), key, resealed: 0, unopened: 0, finished_at: None },
        })
    }

    /// One page of the reseal: `false` once a pass under the current key is finished (or none
    /// is needed). Every node may call it; each page is one write.
    pub fn reseal_page(&self) -> Result<bool> {
        if !self.sealer.rotating() {
            return Ok(false);
        }
        let (key, opening) = (self.sealer.key_id(), self.sealer.opening_ids());
        let at = cursor_key(&key);
        let now = code_sql::now_ms();
        self.write(|c| {
            let kept: Option<String> = c.query_row("SELECT value FROM state WHERE key = ?", [at.as_str()], |r| r.get(0)).optional()?;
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
            let Some(column) = COLUMNS.get(cur.column) else {
                cur.finished_at = Some(now);
                put(c, &at, &cur)?;
                return Ok(false);
            };
            let rows = page(c, column, cur.after.as_deref())?;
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
            put(c, &at, &cur)?;
            Ok(true)
        })
    }

    /// What `sealed` (a row of `column`, `k` its keys and other columns) becomes.
    fn resealed_value(&self, column: &Column, k: &[String], sealed: &str) -> Reseal {
        let Some(field) = column.inner else {
            let aad = (column.aad)(k);
            return self.reseal_one(&aad, sealed);
        };
        let Ok(mut record) = serde_json::from_str::<serde_json::Value>(sealed) else { return Reseal::Current };
        let Some(inner) = record.get(field).and_then(|v| v.as_str()).map(str::to_string) else { return Reseal::Current };
        let id = record.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let aad = (column.aad)(&[k[0].clone(), id]);
        match self.reseal_one(&aad, &inner) {
            Reseal::New(new) => {
                record[field] = serde_json::Value::String(new);
                Reseal::New(record.to_string())
            }
            other => other,
        }
    }

    fn reseal_one(&self, aad: &str, sealed: &str) -> Reseal {
        if self.sealer.opens_current(aad, sealed) {
            return Reseal::Current;
        }
        match self.sealer.open(aad, sealed) {
            Ok(value) => Reseal::New(self.sealer.seal(aad, &zeroize::Zeroizing::new(value))),
            Err(_) => Reseal::Unopened,
        }
    }
}

enum Reseal {
    Current,
    Unopened,
    New(String),
}

/// A page of `column` after `after`: each row's keys, its other columns, then the sealed value.
fn page(c: &code_sql::Conn<'_>, column: &Column, after: Option<&[String]>) -> Result<Vec<Vec<String>>> {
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
    Ok(c.query(&sql, &args[..], |r| (0..n).map(|i| r.get::<_, String>(i)).collect::<std::result::Result<Vec<_>, _>>())?)
}

fn put(c: &code_sql::Conn<'_>, at: &str, cur: &Cursor) -> code_sql::Result<()> {
    let v = serde_json::to_string(cur).expect("serializes");
    c.execute("INSERT INTO state (key, value) VALUES (?, ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value", [at, v.as_str()])?;
    Ok(())
}
