//! Where a Data tab read runs (docs/apps/README.md, "Data tab"): the service's own template
//! database ([`crate::template_data`]), or a roll Postgres it links (`pg:<ref>`, Heroku's
//! Dataclips). Saved queries, their versions, links and kept results, and people's history carry
//! it, and it's bound into each sealed text's associated data, so a text moved to another source
//! never opens.
//!
//! A Postgres read runs through roll Postgres' own query route with `read_only` (a role made for
//! the query that reads the app's tables, as `roll_reader`: Postgres refuses a write, whatever the SQL does), in
//! process and as whoever asked ([`crate::integrations::Resources::pg_read`]): its gate decides
//! it as their own request, at `read` on the endpoint. A link's read runs as its maker, re-checked
//! on every read ([`crate::integrations::Resources::pg_may_read`]). Nothing here parses the SQL.

use crate::integrations::Acting;
use crate::model::LinkKind;
use crate::template_data::{Answer, Columns, Cut, MAX_BYTES, MAX_COLUMNS, MAX_NAME, MAX_QUERY, MAX_TABLES, Table, Tables, name_ok};
use crate::template_stream::{Download, STREAM_BYTES, STREAM_ROWS};
use crate::{Apps, Error, Result};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Instant;

/// What a Postgres answer names as its engine (where a template's says `mysql` or `mongodb`).
pub const POSTGRES: &str = "postgres";

/// Where a read runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The service's own template database.
    Template,
    /// The roll Postgres the service links as `ref`: the environment's own branch of it when it
    /// has data of its own, else its main branch.
    Pg(String),
}

impl Source {
    /// `template` (or none) or `pg:<ref>`.
    pub fn parse(s: Option<&str>) -> Result<Source> {
        let bad = || Error::BadRequest("source is template (the service's own database) or pg:<ref>, a roll Postgres the service links".into());
        match s {
            None | Some("template") => Ok(Source::Template),
            Some(s) => {
                let r = s.strip_prefix("pg:").ok_or_else(bad)?;
                let ok = (1..=128).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
                if ok { Ok(Source::Pg(r.to_string())) } else { Err(bad()) }
            }
        }
    }

    /// As it's kept and answered: `template` or `pg:<ref>`.
    pub fn key(&self) -> String {
        match self {
            Source::Template => "template".into(),
            Source::Pg(r) => format!("pg:{r}"),
        }
    }
}

/// What a kept `source` adds to a sealed text's associated data: nothing for a template's (so
/// rows from before sources open as they did), `@pg:<ref>` for a Postgres'.
pub fn aad_suffix(source: &str) -> String {
    if source == "template" { String::new() } else { format!("@{source}") }
}

/// The engine a kept result names, as an answer names it.
pub(crate) fn engine(name: &str) -> Option<&'static str> {
    match name {
        POSTGRES => Some(POSTGRES),
        t => crate::template::Template::parse(t).ok().map(|t| t.name()),
    }
}

impl Apps {
    /// The branch `env` reaches of the roll Postgres the service links as `r`: its own
    /// (`data: "branch"`), else none (the main one). 404 when the service links none by that ref.
    pub(crate) async fn pg_branch(self: &Arc<Self>, service: &str, env: &str, r: &str) -> Result<Option<String>> {
        let (sid, e, r) = (service.to_string(), env.to_string(), r.to_string());
        self.db(move |s| {
            s.environment(&sid, &e)?;
            if !s.links(&sid)?.iter().any(|(k, rr, _)| *k == LinkKind::Postgres && *rr == r) {
                return Err(Error::NotFound(format!("the service links no roll Postgres {r}")));
            }
            if !s.env_data(&sid, &e)? {
                return Ok(None);
            }
            Ok(s.env_branches(&sid, &e)?.into_iter().find(|(k, rr, _)| *k == LinkKind::Postgres && *rr == r).and_then(|(_, _, m)| {
                let kept: Value = serde_json::from_str(&m.kept).ok()?;
                kept["id"].as_str().map(str::to_string)
            }))
        })
        .await
    }

    /// `query` checked as a save checks it for `source`: a template's as a run checks it; a
    /// Postgres' only for its length and that the service links it (Postgres itself keeps the
    /// read read-only).
    pub(crate) async fn checked_for(self: &Arc<Self>, service: &str, env: &str, source: &Source, query: &str) -> Result<()> {
        match source {
            Source::Template => self.checked_query(service, query).await.map(drop),
            Source::Pg(r) => {
                pg_checked(query)?;
                self.pg_branch(service, env, r).await.map(drop)
            }
        }
    }

    /// One read on the linked roll Postgres `r` as `who`, at most `limit` rows and `bytes` of their
    /// cells, through roll Postgres' own `read_only` query route. Audited as a template's run is
    /// (never the query or the server's words), with `more` beside it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn pg_query(self: &Arc<Self>, service: &str, env: &str, r: &str, query: &str, limit: usize, bytes: usize, who: &Acting, actor: Option<String>, more: &[(&str, Value)]) -> Result<Answer> {
        pg_checked(query)?;
        let branch = self.pg_branch(service, env, r).await?;
        let audited = |mut data: Value| {
            data["source"] = json!(format!("pg:{r}"));
            for (k, v) in more {
                data[*k] = v.clone();
            }
            data
        };
        let began = Instant::now();
        let read = match self.deps.resources.pg_read(who, r, branch.as_deref(), query, limit + 1, bytes).await {
            Ok(read) => read,
            Err(e) => {
                self.audit("template.queried", service, env, actor, audited(json!({ "template": POSTGRES, "failed": true }))).await;
                return Err(e);
            }
        };
        // Roll Postgres counts a cell's bytes as they are; as JSON a control character is six
        // (`\u0001`): the rows that fit `bytes` as they're answered (review 30, finding 4).
        let (fit, total) = (escaped_fit(&read.rows, bytes), read.rows.len());
        let mut rows: Vec<Vec<Value>> = read.rows.into_iter().take(fit).map(|r| r.into_iter().map(|v| v.map_or(Value::Null, Value::String)).collect()).collect();
        let cut = match () {
            _ if rows.len() > limit => Some(Cut::Rows),
            _ if read.cut || fit < total => Some(Cut::Bytes),
            _ => None,
        };
        rows.truncate(limit);
        self.audit("template.queried", service, env, actor, audited(json!({ "template": POSTGRES, "rows": rows.len(), "cut": cut, "failed": false }))).await;
        Ok(Answer { template: POSTGRES, columns: read.columns, rows, cut, limit, took_ms: began.elapsed().as_millis() as u64 })
    }
}

/// A linked Postgres' tables, views, materialized views and foreign tables in every schema but
/// its own (`pg_catalog`, `information_schema`, `pg_toast*`, other sessions' `pg_temp_*`), with
/// `reltuples` as the estimate (none for a view, or a table never analyzed), sorted, at most
/// [`MAX_TABLES`] + 1. One statement, roll's own text, so the route takes it.
const PG_TABLES: &str = "SELECT n.nspname, c.relname, CASE WHEN c.relkind IN ('r', 'p') THEN 'table' WHEN c.relkind = 'v' THEN 'view' WHEN c.relkind = 'm' THEN 'materialized_view' ELSE 'foreign_table' END, CASE WHEN c.relkind = 'v' OR c.reltuples < 0 THEN NULL ELSE c.reltuples::bigint END FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND pg_catalog.left(n.nspname, 8) NOT IN ('pg_toast', 'pg_temp_') ORDER BY 1, 2 LIMIT 1001";
const _: () = assert!(MAX_TABLES == 1000 && MAX_COLUMNS == 1000, "PG_TABLES' and pg_columns' LIMIT 1001");

/// A name as a Postgres text constant that holds nothing but hex digits, whatever the session's
/// `standard_conforming_strings` (an owner can turn it off for their database): the template's
/// MySQL names go as hex literals the same way.
fn pg_text(name: &str) -> String {
    let hex: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    format!("pg_catalog.convert_from(pg_catalog.decode('{hex}', 'hex'), 'UTF8')")
}

impl Apps {
    /// `GET …/template/tables?source=pg:<ref>`: the linked Postgres' tables, read as `who`
    /// through [`crate::integrations::Resources::pg_read`] (roll Postgres' gate decides it, `read`
    /// on the endpoint), as a query on it runs. Not audited, as a template's tables aren't: names
    /// and estimates, never rows.
    pub(crate) async fn pg_tables(self: &Arc<Self>, service: &str, env: &str, r: &str, who: &Acting) -> Result<Tables> {
        let branch = self.pg_branch(service, env, r).await?;
        let read = self.deps.resources.pg_read(who, r, branch.as_deref(), PG_TABLES, MAX_TABLES + 1, MAX_BYTES).await?;
        let cell = |row: &[Option<String>], i: usize| row.get(i).cloned().flatten();
        let mut tables: Vec<Table> = read
            .rows
            .iter()
            .map(|row| Table { database: cell(row, 0).unwrap_or_default(), name: cell(row, 1).unwrap_or_default(), kind: cell(row, 2).unwrap_or_default(), rows: cell(row, 3).and_then(|v| v.parse().ok()) })
            .collect();
        let cut = read.cut || tables.len() > MAX_TABLES;
        tables.truncate(MAX_TABLES);
        Ok(Tables { template: POSTGRES, tables, cut })
    }

    /// `GET …/template/tables/{table}/columns?source=pg:<ref>&schema=`: `table`'s columns in
    /// `schema` in their order (`pg_attribute`: not dropped, no system column), read as
    /// [`Apps::pg_tables`] reads the tables. The names reach Postgres as hex ([`pg_text`]), checked
    /// as a template's are. Empty for a table that isn't there.
    pub(crate) async fn pg_columns(self: &Arc<Self>, service: &str, env: &str, r: &str, schema: &str, table: &str, who: &Acting) -> Result<Columns> {
        if !name_ok(table) || !name_ok(schema) {
            return Err(Error::BadRequest(format!("a table's and a schema's names are 1–{MAX_NAME} bytes with no control character")));
        }
        let branch = self.pg_branch(service, env, r).await?;
        let sql = format!(
            "SELECT a.attname, CASE WHEN EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid = c.oid AND i.indisprimary AND a.attnum OPERATOR(pg_catalog.=) ANY (i.indkey)) THEN 't' ELSE 'f' END FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class c ON c.oid = a.attrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = {} AND c.relname = {} AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum LIMIT {}",
            pg_text(schema),
            pg_text(table),
            MAX_COLUMNS + 1
        );
        let read = self.deps.resources.pg_read(who, r, branch.as_deref(), &sql, MAX_COLUMNS + 1, MAX_BYTES).await?;
        // (name, in the primary key)
        let cols: Vec<(String, bool)> = read.rows.into_iter().filter_map(|row| Some((row.first()?.clone()?, row.get(1).cloned().flatten().as_deref() == Some("t")))).collect();
        let cut = read.cut || cols.len() > MAX_COLUMNS;
        Ok(crate::template_data::columns_and_key(POSTGRES, cols, cut, None, Vec::new()))
    }
}

/// How many of `rows` fit in `bytes` as JSON writes them: a cell escaped (a quote or a backslash
/// two bytes, a control character up to six), quoted and with its comma; a null and its comma
/// five; a row's brackets two.
fn escaped_fit(rows: &[Vec<Option<String>>], bytes: usize) -> usize {
    let cell = |c: &Option<String>| match c {
        None => 5,
        Some(s) => 3 + s.chars().map(|ch| match ch {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if (c as u32) < 0x20 => 6,
            c => c.len_utf8(),
        }).sum::<usize>(),
    };
    let mut used = 0usize;
    rows.iter().take_while(|r| {
        used += 2 + r.iter().map(cell).sum::<usize>();
        used <= bytes
    })
    .count()
}

/// A Postgres query's own checks: not empty, at most [`MAX_QUERY`]. The SQL is never parsed.
fn pg_checked(query: &str) -> Result<()> {
    if query.trim().is_empty() {
        return Err(Error::BadRequest("query is the SQL to run".into()));
    }
    if query.len() > MAX_QUERY {
        return Err(Error::BadRequest(format!("query is at most {} KiB", MAX_QUERY >> 10)));
    }
    Ok(())
}


/// Postgres downloads and link reads at once on this node (review 30, finding 4): each holds up
/// to [`STREAM_BYTES`] of rows whole, so past these a 429 says to come back.
pub const PG_DOWNLOADS: usize = 2;
static PG_DOWNLOADING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(PG_DOWNLOADS);

impl Apps {
    /// [`Apps::pg_query`] as a download: at most `limit` rows ([`STREAM_ROWS`]) and
    /// [`STREAM_BYTES`] of their cells, [`PG_DOWNLOADS`] at once on a node. roll Postgres' route
    /// answers a read whole, so it's answered whole too ([`Download::Whole`]: its cut in
    /// `X-Roll-Cut` and the CSV's last line).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn pg_download(self: &Arc<Self>, service: &str, env: &str, r: &str, query: &str, limit: usize, who: &Acting, actor: Option<String>, more: Vec<(&'static str, Value)>) -> Result<Download> {
        if !(1..=STREAM_ROWS).contains(&limit) {
            return Err(Error::BadRequest(format!("limit is 1–{STREAM_ROWS} for a download")));
        }
        let Ok(_slot) = PG_DOWNLOADING.try_acquire() else {
            return Err(Error::TooSoon(5, format!("{PG_DOWNLOADS} Postgres downloads already run on this node: try again in a few seconds")));
        };
        Ok(Download::Whole(self.pg_query(service, env, r, query, limit, STREAM_BYTES, who, actor, &more).await?))
    }
}
