//! What a branch's database is made of (`GET /v1/endpoints/{id}/schema` and `…/schema/{table}`):
//! its tables, their columns, indexes and links, never a row.
//!
//! A running compute is asked. As a compute goes to sleep ([`Control::suspend`]) roll keeps what
//! it answered in the catalog ([`crate::store::KeptSchema`]), so the schema of a branch that
//! sleeps is read without waking it; `as_of` says when it was kept. A new branch starts with its
//! parent's. What replaces a branch's data (a restore, a reset) forgets it.
//!
//! What an author wrote into a schema (defaults, an enum's words, comments, an index's
//! expression) can hold a value: it's only read live, for whoever may `reveal`, and never kept.

use crate::control::{Control, ControlError, QueryResult, Result, Run, SqlAs, results_of, run_sql};
use crate::ids::now;
use crate::roles::NO_TRIGGERS;
use crate::store::{Endpoint, EndpointState, KeptSchema};
use serde_json::{Value, json};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tracing::{info, warn};

/// Tables listed, the largest first. `total` says how many there are.
const MOST: usize = 1000;
/// Kept bytes of one branch's schema. Past it only the list is kept, or nothing. The same for each
/// of what its Postgres counted ([`crate::insights`]).
pub(crate) const KEPT_BYTES: usize = 16 << 20;
/// A schema is read in this long or not at all: a compute that goes to sleep waits for it.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(5);

/// Relations whose size would wait for a lock: something holds them, or is queued to (a
/// migration). Later readers wait behind one that's queued too.
const HELD: &str = "held AS MATERIALIZED (SELECT l.relation FROM pg_locks l WHERE l.locktype = 'relation' AND l.mode = 'AccessExclusiveLock' \
     AND l.database = (SELECT d.oid FROM pg_database d WHERE d.datname = current_database())), \
     fk AS MATERIALIZED (SELECT k.* FROM pg_constraint k WHERE k.contype = 'f' AND k.conparentid = 0)";

/// `text` as an SQL expression, whatever the database's owner set `standard_conforming_strings` to.
fn literal(text: &str) -> String {
    format!("convert_from(decode('{}', 'hex'), 'UTF8')", hex::encode(text))
}

/// The tables somebody made (no partition, nothing an extension brought), `named` first when a
/// name is asked for, as the CTEs `held`, `fk`, `every` and `most`.
fn tables_cte(name: Option<&str>) -> String {
    let (only, named) = match name {
        Some(n) => {
            let n = literal(n);
            (
                format!("AND strpos(lower(n.nspname || '.' || c.relname), lower({n})) > 0"),
                format!("(e.relname = {n} OR e.nspname || '.' || e.relname = {n})"),
            )
        }
        None => (String::new(), "false".into()),
    };
    format!(
        "WITH {HELD}, every AS MATERIALIZED (\
           SELECT c.oid, n.nspname::text AS nspname, c.relname::text AS relname, c.relkind, c.reltuples, c.relpages \
           FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
           WHERE c.relkind IN ('r', 'p', 'v', 'm', 'f') AND NOT c.relispartition AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_' {only} \
             AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e')), \
         most AS MATERIALIZED (\
           SELECT t.*, CASE WHEN NOT EXISTS (SELECT 1 FROM held h WHERE h.relation = t.oid OR h.relation IN (SELECT i.indexrelid FROM pg_index i WHERE i.indrelid = t.oid)) \
             THEN pg_total_relation_size(t.oid) END AS bytes \
           FROM (SELECT e.*, {named} AS named FROM every e ORDER BY named DESC, e.relpages DESC, e.oid LIMIT {MOST}) t) "
    )
}

/// The list as one JSON value, from [`tables_cte`].
const LIST: &str = "json_build_object('total', (SELECT count(*) FROM every), 'tables', coalesce((SELECT json_agg(json_build_object(\
     'id', t.oid::text, 'schema', t.nspname, 'name', t.relname, \
     'kind', CASE t.relkind WHEN 'v' THEN 'view' WHEN 'm' THEN 'materialized view' WHEN 'f' THEN 'foreign table' ELSE 'table' END, \
     'rows', CASE WHEN t.reltuples >= 0 AND t.relkind <> 'v' THEN t.reltuples::bigint END, 'bytes', t.bytes, \
     'columns', coalesce((SELECT json_agg(json_build_object('name', a.attname, 'type', format_type(a.atttypid, a.atttypmod), 'nullable', NOT a.attnotnull) ORDER BY a.attnum) \
        FROM (SELECT * FROM pg_attribute x WHERE x.attrelid = t.oid AND x.attnum > 0 AND NOT x.attisdropped ORDER BY x.attnum LIMIT 100) a), '[]'::json), \
     'column_count', (SELECT count(*) FROM pg_attribute a WHERE a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped), \
     'key', coalesce((SELECT json_agg(a.attname ORDER BY k.n) FROM pg_index i CROSS JOIN LATERAL unnest(i.indkey::int2[]) WITH ORDINALITY k(num, n) \
        JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.num WHERE i.indrelid = t.oid AND i.indisprimary AND k.n <= i.indnkeyatts), '[]'::json)\
     ) ORDER BY t.named DESC, t.bytes DESC NULLS LAST, t.nspname, t.relname) FROM most t), '[]'::json))";

/// What the table `t.oid` is made of, as one JSON value. `words`: with what its author wrote.
fn parts(words: bool) -> String {
    let (column_words, index_words) = match words {
        true => (
            ", 'default', CASE WHEN a.attgenerated = '' THEN (SELECT pg_get_expr(d.adbin, d.adrelid) FROM pg_attrdef d WHERE d.adrelid = a.attrelid AND d.adnum = a.attnum) END, \
              'labels', (SELECT json_agg(e.enumlabel ORDER BY e.enumsortorder) FROM (SELECT * FROM pg_enum x WHERE x.enumtypid = a.atttypid ORDER BY x.enumsortorder LIMIT 100) e), \
              'label_count', (SELECT nullif(count(*), 0) FROM pg_enum e WHERE e.enumtypid = a.atttypid), \
              'comment', col_description(a.attrelid, a.attnum)",
            ", 'definition', pg_get_indexdef(i.indexrelid)",
        ),
        false => ("", ""),
    };
    let names = |table: &str, columns: &str| {
        format!("(SELECT json_agg(a.attname ORDER BY k.n) FROM unnest({columns}) WITH ORDINALITY k(num, n) JOIN pg_attribute a ON a.attrelid = {table} AND a.attnum = k.num)")
    };
    // The table's own columns first, whichever way the key points.
    let links = |own: &str, own_columns: &str, other: &str, their_columns: &str| {
        format!(
            "coalesce((SELECT json_agg(json_build_object('name', f.conname, 'schema', n.nspname, 'table', o.relname, 'columns', {}, 'their_columns', {}) ORDER BY f.conname, f.oid) \
             FROM (SELECT * FROM fk WHERE fk.{own} = t.oid ORDER BY fk.conname, fk.oid LIMIT 200) f JOIN pg_class o ON o.oid = f.{other} JOIN pg_namespace n ON n.oid = o.relnamespace), '[]'::json)",
            names(&format!("f.{own}"), &format!("f.{own_columns}")),
            names(&format!("f.{other}"), &format!("f.{their_columns}")),
        )
    };
    format!(
        "json_build_object('definitions_hidden', {hidden}, \
         'columns', coalesce((SELECT json_agg(json_build_object('name', a.attname, 'type', format_type(a.atttypid, a.atttypmod), 'nullable', NOT a.attnotnull, \
            'made', a.attidentity <> '' OR a.attgenerated <> '', 'has_default', a.atthasdef AND a.attgenerated = ''{column_words}) ORDER BY a.attnum) \
            FROM pg_attribute a WHERE a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped), '[]'::json), \
         'indexes', coalesce((SELECT json_agg(json_build_object('name', i.relname, \
            'columns', (SELECT json_agg(a.attname ORDER BY k.n) FROM unnest(i.indkey::int2[]) WITH ORDINALITY k(num, n) LEFT JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = k.num WHERE k.n <= i.indnkeyatts), \
            'unique', i.indisunique, 'primary', i.indisprimary, 'partial', i.indpred IS NOT NULL, \
            'bytes', CASE WHEN NOT EXISTS (SELECT 1 FROM held h WHERE h.relation IN (i.indexrelid, i.indrelid)) THEN pg_relation_size(i.indexrelid) END, \
            'used', pg_stat_get_numscans(i.indexrelid){index_words}) ORDER BY i.indisprimary DESC, i.relname) \
            FROM (SELECT x.*, c.relname FROM pg_index x JOIN pg_class c ON c.oid = x.indexrelid WHERE x.indrelid = t.oid ORDER BY x.indisprimary DESC, c.relname LIMIT 200) i), '[]'::json), \
         'index_count', (SELECT count(*) FROM pg_index i WHERE i.indrelid = t.oid), \
         'references', {references}, 'references_count', (SELECT count(*) FROM fk WHERE fk.conrelid = t.oid), \
         'referenced_by', {referenced_by}, 'referenced_by_count', (SELECT count(*) FROM fk WHERE fk.confrelid = t.oid))",
        hidden = !words,
        references = links("conrelid", "conkey", "confrelid", "confkey"),
        referenced_by = links("confrelid", "confkey", "conrelid", "conkey"),
    )
}

pub(crate) fn asleep(endpoint_id: &str) -> ControlError {
    ControlError::Asleep(format!("endpoint {endpoint_id} is asleep; ask without wake=false to wake it"))
}

fn json_of(cell: Option<&str>) -> Result<Value> {
    Ok(serde_json::from_str(cell.unwrap_or("null")).map_err(anyhow::Error::from)?)
}

impl Control {
    /// The tables of the endpoint's database, or those with `name` in theirs (one that's called so
    /// first): live, or as they were kept when it fell asleep. With `wake` a compute that sleeps
    /// is woken instead.
    pub async fn schema(self: &Arc<Self>, endpoint_id: &str, name: Option<&str>, wake: bool) -> Result<Value> {
        if name.is_some_and(|n| n.len() > 256 || n.contains('\0')) {
            return Err(ControlError::Invalid("name is at most 256 bytes".into()));
        }
        let sql = format!("{}SELECT {LIST}::text", tables_cte(name));
        if let Some(out) = self.ask(endpoint_id, &sql, TIMEOUT, wake).await? {
            return listed(json_of(first_row(out).first().and_then(|c| c.as_deref()))?, None);
        }
        let kept = self.kept(endpoint_id)?;
        let mut list = json_of(Some(&kept.tables))?;
        if let Some(name) = name {
            let total = list["total"].as_u64().unwrap_or(0) as usize;
            let all = list["tables"].as_array_mut().map(std::mem::take).unwrap_or_default();
            // Only the whole of it can say what isn't there.
            if total > all.len() {
                return Err(asleep(endpoint_id));
            }
            let found = matching(all, name);
            list = json!({ "total": found.len(), "tables": found });
        }
        listed(list, Some(kept.as_of))
    }

    /// What one table is made of, by its oid. `words`: with what its author wrote (defaults, an
    /// enum's words, comments, definitions), which only a compute that's awake says.
    pub async fn schema_table(self: &Arc<Self>, endpoint_id: &str, table: &str, words: bool, wake: bool) -> Result<Value> {
        let oid: u32 = table.parse().map_err(|_| ControlError::Invalid("a table is named by its id in the schema".into()))?;
        let gone = || ControlError::NotFound(format!("table {oid}"));
        let sql = format!("WITH {HELD} SELECT {}::text FROM pg_class t WHERE t.oid = {oid} AND t.relkind IN ('r', 'p', 'v', 'm', 'f')", parts(words));
        let (mut out, as_of) = match self.ask(endpoint_id, &sql, TIMEOUT, wake).await? {
            Some(out) => (json_of(Some(first_row(out).first().and_then(|c| c.as_deref()).ok_or_else(gone)?))?, None),
            None if words => return Err(asleep(endpoint_id)),
            None => {
                let kept = self.kept(endpoint_id)?;
                let mut all = json_of(Some(&kept.parts.ok_or_else(|| asleep(endpoint_id))?))?;
                (all.get_mut(oid.to_string()).map(Value::take).ok_or_else(gone)?, Some(kept.as_of))
            }
        };
        out["as_of"] = json!(as_of);
        Ok(out)
    }

    fn kept(&self, endpoint_id: &str) -> Result<KeptSchema> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        self.store.kept_schema(&ep.branch_id)?.ok_or_else(|| asleep(endpoint_id))
    }

    /// What `sql` answers on the endpoint's compute. `None`: it sleeps, and isn't woken for this
    /// without `wake`. Asking doesn't keep it awake either.
    pub(crate) async fn ask(self: &Arc<Self>, endpoint_id: &str, sql: &str, within: Duration, wake: bool) -> Result<Option<Vec<QueryResult>>> {
        if wake {
            self.ensure_running(endpoint_id).await?;
        }
        let ep = self.endpoint_or_404(endpoint_id)?;
        if ep.state != EndpointState::Running {
            return Ok(None);
        }
        match self.read_catalog(&ep, sql, within).await {
            Ok(out) => Ok(Some(out)),
            // It fell asleep while it was asked.
            Err(_) if self.endpoint_or_404(endpoint_id)?.state != EndpointState::Running => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `sql` as roll's own on a compute that runs, straight to it: never through what would start it.
    /// Read `within` that long or not at all.
    pub(crate) async fn read_catalog(&self, ep: &Endpoint, sql: &str, within: Duration) -> Result<Vec<QueryResult>> {
        let project = self.project_or_404(&ep.project_id)?;
        let port = ep.host_port.ok_or_else(|| asleep(&ep.id))?;
        let sql = format!("{NO_TRIGGERS}SET lock_timeout = '1s'; SET statement_timeout = '{}s'; {sql}", within.as_secs() - 1);
        let run = Run { first: None, sql: &sql, as_: SqlAs::Internal, app: "roll-schema", db: "main", bound: None };
        let mut notices = Vec::new();
        let busy = || ControlError::Busy("the database is busy; try again in a moment".into());
        let out = tokio::time::timeout(within, run_sql(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), &project.password, project.pg_version, run, &mut notices)).await;
        for notice in &notices {
            warn!(endpoint = %ep.id, project = %project.id, "{notice}");
        }
        let (messages, _) = match out {
            Err(_) => return Err(busy()),
            // A lock it waited for, or its time ran out.
            Ok(Err(ControlError::Invalid(e))) if e.starts_with("55P03") || e.starts_with("57014") => return Err(busy()),
            Ok(out) => out?,
        };
        Ok(results_of(messages))
    }

    /// Keep what's read of a branch while its compute sleeps, whose primary `ep` is, while that
    /// still runs: its schema and what its Postgres counted ([`crate::insights`]).
    pub(crate) async fn keep_known(&self, ep: &Endpoint) {
        if !ep.is_primary() || ep.state != EndpointState::Running || ep.host_port.is_none() {
            return;
        }
        tokio::join!(self.keep_schema(ep), self.keep_insights(ep));
    }

    /// A compute that can't say goes to sleep all the same, and what was kept before stays.
    async fn keep_schema(&self, ep: &Endpoint) {
        let sql = format!("{}SELECT {LIST}::text, (SELECT json_object_agg(t.oid::text, {}) FROM most t)::text", tables_cte(None), parts(false));
        let kept = async {
            let mut row = first_row(self.read_catalog(ep, &sql, TIMEOUT).await?).into_iter();
            let tables = row.next().flatten().ok_or_else(|| anyhow::anyhow!("no answer"))?;
            let parts = row.next().flatten().unwrap_or_else(|| "{}".into());
            if tables.len() > KEPT_BYTES {
                return Ok(self.store.forget_schema(&ep.branch_id)?);
            }
            let parts = (tables.len() + parts.len() <= KEPT_BYTES).then_some(parts);
            Ok::<_, ControlError>(self.store.keep_schema(&ep.branch_id, &KeptSchema { as_of: now(), tables, parts })?)
        };
        if let Err(e) = kept.await {
            info!(endpoint = %ep.id, error = %e, "the schema wasn't kept");
        }
    }

    /// `branch`, just made as a copy of `parent` as it is now, starts with what's known of it.
    pub(crate) async fn hand_down_known(&self, parent: &str, branch: &str) {
        let copied = async {
            // What was kept of one that runs is from before it woke: only what it says now is.
            let mut since = 0;
            if let Some(ep) = self.store.endpoint_for_branch(parent)?.filter(|e| e.state != EndpointState::Suspended) {
                since = now();
                self.keep_known(&ep).await;
            }
            self.store.copy_known(parent, branch, since)
        };
        if let Err(e) = copied.await {
            info!(branch, error = %e, "what's known of the parent wasn't handed down");
        }
    }
}

fn first_row(mut out: Vec<QueryResult>) -> Vec<Option<String>> {
    out.pop().and_then(|r| r.rows.into_iter().next()).unwrap_or_default()
}

/// The list as it's answered. `as_of`: when it was kept, null for a live one.
fn listed(mut list: Value, as_of: Option<i64>) -> Result<Value> {
    let count = list["tables"].as_array().map_or(0, Vec::len) as u64;
    list["more"] = json!(list["total"].as_u64().unwrap_or(0) > count);
    list["as_of"] = json!(as_of);
    Ok(list)
}

/// Those of `tables` with `name` in theirs, as [`tables_cte`] finds them.
fn matching(tables: Vec<Value>, name: &str) -> Vec<Value> {
    let asked = name.to_lowercase();
    let called = |t: &Value| (t["name"].as_str().unwrap_or("").to_string(), format!("{}.{}", t["schema"].as_str().unwrap_or(""), t["name"].as_str().unwrap_or("")));
    let mut found: Vec<Value> = tables.into_iter().filter(|t| called(t).1.to_lowercase().contains(&asked)).collect();
    found.sort_by_key(|t| {
        let (short, whole) = called(t);
        short != name && whole != name
    });
    found
}
