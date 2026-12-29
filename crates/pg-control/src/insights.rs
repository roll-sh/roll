//! What a branch's Postgres counted: the facts its Advice is made of (`GET …/advice`), its slowest
//! statements (`…/slow-queries`), and its sessions and health checks (`…/activity`).
//!
//! As its schema ([`crate::schema`]), a running compute is asked, and roll keeps the answers as a
//! compute goes to sleep, so with `wake=false` one that sleeps is read without waking it (`as_of`).
//!
//! A statement's text can hold a value, so it's kept only where none can be in it ([`valueless`]):
//! `pg_stat_statements` writes `$1` for the values of a query it planned, but keeps a view's, a
//! default's or a comment's as written, and any query's whose entry it dropped while it ran. What a
//! session runs is never kept, nor where it connects from or what it calls itself. The facts are
//! names, sizes and counts: an index's condition is only a number, to tell two of them apart.

use crate::control::{Control, ControlError, QueryResult, Result};
use crate::ids::now;
use crate::schema::{KEPT_BYTES, TIMEOUT, asleep};
use crate::store::{Endpoint, KeptAnswer};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

/// What an answer is kept as (`branch_insights.what`).
const ADVICE: &str = "advice";
const SLOW: &str = "slow";
const SESSIONS: &str = "sessions";

/// Somebody waits for the facts, which take longer than a schema where there are many tables.
const PATIENCE: Duration = Duration::from_secs(12);

const HIDDEN: &str = "[not shown: a statement that holds a password]";

/// The slowest statements, and when they were kept (null: read now).
pub type Slowest = (QueryResult, Option<i64>);
/// The sessions, the health checks, and when they were kept (null: read now).
pub type Activity = (QueryResult, QueryResult, Option<i64>);

impl Control {
    /// What Advice is judged from (`postgres/advice.ts` in the dashboard): each table's size,
    /// rows, indexes and links, and how far its id counters are. Names and numbers, never a value.
    pub async fn advice(self: &Arc<Self>, endpoint_id: &str, wake: bool) -> Result<Value> {
        let (mut facts, as_of) = match self.ask(endpoint_id, FACTS_SQL, PATIENCE, wake).await? {
            Some(out) => (facts_of(out)?, None),
            None => self.kept_answer(endpoint_id, ADVICE)?,
        };
        facts["as_of"] = json!(as_of);
        Ok(facts)
    }

    /// The 20 slowest statements by mean time that the database's own roles ran ([`ours`]: its
    /// owners, roles that are members of one or of `roll_reader`, roll's query roles) and roles
    /// dropped since ("a dropped role's query": roll drops its query roles after each query, but
    /// a dropped role's name isn't known any more). Read from
    /// `pg_stat_statements` as roll's own SQL, since its text is shown only to the role that ran a
    /// statement or to `pg_read_all_stats`, which no query role holds; never the superuser's or
    /// any other role's, and never one that holds a password ([`shown`], whose `id` is null). The
    /// extension's own view, found through `pg_extension` (its schema may be the app's, which can't
    /// replace an extension's member). A conflict when the database hasn't made it (`POST
    /// …/extensions`). Without `text`, `query` is null in each.
    pub async fn slow_queries(self: &Arc<Self>, endpoint_id: &str, text: bool, wake: bool) -> Result<Slowest> {
        let live = match self.ask(endpoint_id, COUNTS_SQL, TIMEOUT, wake).await? {
            None => None,
            Some(found) => match schema_in(found) {
                None => Some(None),
                Some(schema) => self.ask(endpoint_id, &slow_sql(&schema), TIMEOUT, wake).await?.map(|out| Some(last(out))),
            },
        };
        let (slow, as_of) = match live {
            Some(slow) => (slow, None),
            None => self.kept_answer::<Option<QueryResult>>(endpoint_id, SLOW)?,
        };
        let mut slow = slow.ok_or_else(|| {
            ControlError::Conflict(
                "pg_stat_statements isn't made in this database: make it once (POST /v1/endpoints/{id}/extensions {\"name\": \"pg_stat_statements\"}, the postgres_create_extension tool)".into(),
            )
        })?;
        if !text {
            blank(&mut slow, &["query"]);
        }
        Ok((slow, as_of))
    }

    /// The database's client sessions now, blocked ones first (`sessions`), and its health
    /// checks (`checks`), read as roll's own SQL: `pg_stat_activity` shows another role's
    /// session to no query role (none holds `pg_read_all_stats`), so read-only SQL would see
    /// every transaction but its own as none. Every session is there, with who, its state,
    /// waits, blockers and times; where it connects from, its application name and its
    /// statement's text only for the database's own roles ([`ours`]), never a statement that
    /// could hold a password ([`shown`]): another role's (the superuser's) says so. Without `text`,
    /// or kept from before the compute fell asleep, `query` is null in each.
    pub async fn activity(self: &Arc<Self>, endpoint_id: &str, text: bool, wake: bool) -> Result<Activity> {
        let ((mut sessions, checks), as_of) = match self.ask(endpoint_id, &activity_sql(), TIMEOUT, wake).await? {
            Some(out) => (sessions_in(out), None),
            None => self.kept_answer(endpoint_id, SESSIONS)?,
        };
        if !text {
            blank(&mut sessions, &["query"]);
        }
        Ok((sessions, checks, as_of))
    }

    /// What was kept when the endpoint's compute fell asleep. A replica counts for itself, and
    /// nothing of that is kept.
    fn kept_answer<T: serde::de::DeserializeOwned>(&self, endpoint_id: &str, what: &str) -> Result<(T, Option<i64>)> {
        let ep = self.endpoint_or_404(endpoint_id)?;
        let kept = if ep.is_primary() { self.store.kept_answer(&ep.branch_id, what)? } else { None };
        let kept = kept.ok_or_else(|| asleep(endpoint_id))?;
        Ok((serde_json::from_str(&kept.answer).map_err(anyhow::Error::from)?, Some(kept.as_of)))
    }

    /// Keep each of the three of the branch whose primary `ep` is, while its compute still runs.
    /// One that can't be read leaves what was kept of it before.
    pub(crate) async fn keep_insights(&self, ep: &Endpoint) {
        let advice = async {
            facts_of(self.read_catalog(ep, FACTS_SQL, TIMEOUT).await?)
        };
        let slow = async {
            let found = self.read_catalog(ep, COUNTS_SQL, TIMEOUT).await?;
            let Some(schema) = schema_in(found) else { return Ok(Value::Null) };
            let mut slow = last(self.read_catalog(ep, &slow_sql(&schema), TIMEOUT).await?);
            if let Some(at) = slow.columns.iter().position(|c| c == "query") {
                for row in &mut slow.rows {
                    row[at] = row[at].take().filter(|sql| valueless(sql));
                }
            }
            Ok(json!(slow))
        };
        let sessions = async {
            let (mut sessions, checks) = sessions_in(self.read_catalog(ep, &activity_sql(), TIMEOUT).await?);
            blank(&mut sessions, &["query", "client", "app"]);
            Ok(json!((sessions, checks)))
        };
        let keep = |what: &'static str, answer: Result<Value>| {
            let kept = answer.and_then(|answer| {
                let answer = answer.to_string();
                if answer.len() > KEPT_BYTES {
                    return Ok(self.store.forget_answer(&ep.branch_id, what)?);
                }
                Ok(self.store.keep_answer(&ep.branch_id, what, &KeptAnswer { as_of: now(), answer })?)
            });
            if let Err(e) = kept {
                info!(endpoint = %ep.id, what, error = %e, "what Postgres counted wasn't kept");
            }
        };
        // Each by itself: one that waits for a lock doesn't cost the others, nor the sleep more time.
        tokio::join!(
            async { keep(ADVICE, bounded(advice).await) },
            async { keep(SLOW, bounded(slow).await) },
            async { keep(SESSIONS, bounded(sessions).await) },
        );
    }
}

async fn bounded(read: impl Future<Output = Result<Value>>) -> Result<Value> {
    tokio::time::timeout(TIMEOUT, read).await.unwrap_or_else(|_| Err(ControlError::Busy("it took too long".into())))
}

fn last(mut out: Vec<QueryResult>) -> QueryResult {
    out.pop().unwrap_or_default()
}

fn blank(of: &mut QueryResult, columns: &[&str]) {
    for (at, _) in of.columns.iter().enumerate().filter(|(_, c)| columns.contains(&c.as_str())) {
        for row in &mut of.rows {
            row[at] = None;
        }
    }
}

/// `{now, since, total, tables, counters}` from the rows of [`FACTS_SQL`].
fn facts_of(out: Vec<QueryResult>) -> Result<Value> {
    let (mut about, mut tables, mut counters) = (Value::Null, Vec::new(), Vec::new());
    for row in last(out).rows {
        let [Some(kind), Some(fact)] = row.as_slice() else { continue };
        let fact: Value = serde_json::from_str(fact).map_err(anyhow::Error::from)?;
        match kind.as_str() {
            "about" => about = fact,
            "table" => tables.push(fact),
            _ => counters.push(fact),
        }
    }
    if !about.is_object() {
        return Err(anyhow::anyhow!("the database didn't say what's in it").into());
    }
    about["tables"] = Value::Array(tables);
    about["counters"] = Value::Array(counters);
    Ok(about)
}

/// Which schema the extension that counts statements is in, quoted; `None`: it isn't made.
const COUNTS_SQL: &str =
    "SELECT x.nspname FROM pg_catalog.pg_extension e JOIN pg_catalog.pg_namespace x ON x.oid = e.extnamespace WHERE e.extname = 'pg_stat_statements'";
fn schema_in(out: Vec<QueryResult>) -> Option<String> {
    let schema = last(out).rows.into_iter().next()?.into_iter().next()??;
    Some(format!("\"{}\"", schema.replace('"', "\"\"")))
}

/// `id` is the same for everybody who looks: which statement of which role's.
fn slow_sql(schema: &str) -> String {
    format!(
        "SELECT {} AS query, coalesce(u.rolname::text, 'a dropped role''s query') AS role, \
         s.calls, pg_catalog.round(s.mean_exec_time::numeric, 2) AS mean_ms, pg_catalog.round(s.total_exec_time::numeric, 2) AS total_ms, s.rows, \
         pg_catalog.round((100.0 * s.shared_blks_hit / nullif(s.shared_blks_hit + s.shared_blks_read, 0))::numeric, 1) AS cache_hit_pct, \
         CASE WHEN NOT ({}) THEN pg_catalog.left(pg_catalog.md5(pg_catalog.concat_ws(':', s.userid, s.queryid, s.toplevel)), 16) END AS id \
         FROM {schema}.pg_stat_statements s LEFT JOIN pg_catalog.pg_roles u ON u.oid = s.userid \
         WHERE s.dbid = (SELECT oid FROM pg_catalog.pg_database WHERE datname = pg_catalog.current_database()) AND s.query NOT LIKE '%pg_stat_statements%' \
           AND (u.oid IS NULL OR {}) \
         ORDER BY s.mean_exec_time DESC LIMIT 20",
        shown("s.query", 500),
        secret("s.query"),
        ours("u"),
    )
}

/// The sessions, then the health checks. `query_start` (unix ms) and `pid` tell one statement from
/// the next; `ours`: the database's own, not roll's.
fn activity_sql() -> String {
    format!(
        r#"SELECT a.pid, a.usename AS "user", CASE WHEN o.ours THEN a.application_name END AS app, CASE WHEN o.ours THEN a.client_addr::text END AS client, a.state,
  a.wait_event_type || coalesce(':' || a.wait_event, '') AS waiting_on, pg_catalog.pg_blocking_pids(a.pid) AS blocked_by,
  pg_catalog.round(EXTRACT(epoch FROM pg_catalog.now() - a.xact_start)::numeric, 1) AS transaction_s,
  pg_catalog.round(EXTRACT(epoch FROM pg_catalog.now() - a.query_start)::numeric, 1) AS query_s,
  CASE WHEN o.ours THEN {} ELSE '[not shown: another role''s statement]' END AS query,
  pg_catalog.round(EXTRACT(epoch FROM a.query_start)::numeric * 1000) AS query_start, o.ours
FROM pg_catalog.pg_stat_activity a LEFT JOIN pg_catalog.pg_roles u ON u.oid = a.usesysid CROSS JOIN LATERAL (SELECT {} AS ours) o
WHERE a.datname = pg_catalog.current_database() AND a.pid <> pg_catalog.pg_backend_pid() AND a.backend_type = 'client backend'
ORDER BY pg_catalog.cardinality(pg_catalog.pg_blocking_pids(a.pid)) DESC, a.xact_start NULLS LAST; {HEALTH_SQL}"#,
        shown("a.query", 300),
        ours("u"),
    )
}
fn sessions_in(mut out: Vec<QueryResult>) -> (QueryResult, QueryResult) {
    let checks = out.pop().unwrap_or_default();
    (out.pop().unwrap_or_default(), checks)
}

/// Whether `sql`, as `pg_stat_statements` has it (maybe cut short), can't have a value in it:
/// a query of rows, all of whose constants are `$1`. Fails closed: a string, a number, `true` or a
/// comment anywhere, or any other kind of statement, and it isn't.
fn valueless(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let run = |from: usize, of: fn(&u8) -> bool| from + bytes[from..].iter().take_while(|b| of(b)).count();
    let (mut at, mut first) = (0, true);
    while let Some(&b) = bytes.get(at) {
        match b {
            b'$' => {
                let end = run(at + 1, u8::is_ascii_digit);
                if end == at + 1 {
                    return false;
                }
                at = end;
            }
            // A name, whatever is in it.
            b'"' => at = run(at + 1, |b| *b != b'"') + 1,
            b'a'..=b'z' | b'A'..=b'Z' | b'_' | 0x80.. => {
                let end = run(at, |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | 0x80..));
                let word = sql[at..end].to_ascii_lowercase();
                let rows = ["select", "with", "insert", "update", "delete", "merge"].contains(&word.as_str());
                if (std::mem::take(&mut first) && !rows) || word == "true" || word == "false" {
                    return false;
                }
                at = end;
            }
            b'\'' | b'0'..=b'9' | b';' => return false,
            b'-' if bytes.get(at + 1) == Some(&b'-') => return false,
            // What 18 writes for the rest of a list.
            b'/' if sql[at..].starts_with("/*, ... */") => at += "/*, ... */".len(),
            b'/' if bytes.get(at + 1) == Some(&b'*') => return false,
            _ => at += 1,
        }
    }
    !first
}

/// Whether a statement (`col`) could hold a password, fail-closed: `password` anywhere in it, any
/// case (`ALTER ROLE … PASSWORD`, `sslpassword=`, `PGPASSWORD=`, `DB_PASSWORD`, a `password_hash`
/// column), or a URI's `user:pw@host`.
fn secret(col: &str) -> String {
    format!("{col} ~* 'password' OR {col} ~ '[[:alpha:]][[:alnum:]+.-]*://[^[:space:]/@]*:[^[:space:]/@]*@'")
}

/// A statement's text (`col`, its first `n` characters) as roll shows another session's: never
/// one that could hold a password ([`secret`]).
fn shown(col: &str, n: usize) -> String {
    format!("CASE WHEN {} THEN '{HIDDEN}' ELSE pg_catalog.left({col}, {n}) END", secret(col))
}

/// Whether `u` (a `pg_roles` row, maybe null) is one of the database's own roles, whose
/// statements roll shows: never a superuser; one of the owners ([`crate::roles::OWNERS_SQL`]),
/// a role that is a member of one or of `roll_reader` (roll's query roles, roll secrets' link
/// roles), or a query role.
fn ours(u: &str) -> String {
    format!(
        "({u}.rolname LIKE 'roll\\_ro\\_%' OR {u}.rolname LIKE 'roll\\_wr\\_%' OR ({u}.oid IS NOT NULL AND NOT {u}.rolsuper AND EXISTS ( \
           SELECT 1 FROM pg_catalog.pg_roles o WHERE (o.rolname = 'roll_reader' OR o.rolname IN ({})) AND pg_catalog.pg_has_role({u}.oid, o.oid, 'MEMBER'))))",
        crate::roles::OWNERS_SQL
    )
}

/// A database's health in one read (Neon's `inspect_database`), as roll's own SQL
/// ([`Control::activity`]): every check's value, `ok` or `warn`, and what it means. Counts and
/// ages only, never a statement.
const HEALTH_SQL: &str = r#"SELECT name AS "check", value, status, detail FROM (
  SELECT 1 AS n, 'cache hit rate' AS name, coalesce(round(100.0 * sum(blks_hit) / nullif(sum(blks_hit) + sum(blks_read), 0), 1)::text || '%', 'no reads yet') AS value,
    CASE WHEN sum(blks_hit) + sum(blks_read) < 10000 OR 100.0 * sum(blks_hit) / (sum(blks_hit) + sum(blks_read)) >= 99 THEN 'ok' ELSE 'warn' END AS status,
    'reads served from memory (judged from 10,000 reads on); under 99% the working set doesn''t fit (a bigger compute, or fewer scans: postgres_slow_queries)' AS detail
  FROM pg_stat_database WHERE datname = current_database()
  UNION ALL
  SELECT 2, 'index hit rate', coalesce(round(100.0 * sum(idx_blks_hit) / nullif(sum(idx_blks_hit) + sum(idx_blks_read), 0), 1)::text || '%', 'no index reads yet'),
    CASE WHEN coalesce(sum(idx_blks_hit) + sum(idx_blks_read), 0) < 10000 OR 100.0 * sum(idx_blks_hit) / (sum(idx_blks_hit) + sum(idx_blks_read)) >= 99 THEN 'ok' ELSE 'warn' END,
    'index reads served from memory'
  FROM pg_statio_user_indexes
  UNION ALL
  SELECT 3, 'dead rows', coalesce(string_agg(relname || ' ' || n_dead_tup || ' (' || round(100.0 * n_dead_tup / nullif(n_live_tup + n_dead_tup, 0)) || '%)', ', ' ORDER BY n_dead_tup DESC), 'none'),
    CASE WHEN count(*) = 0 THEN 'ok' ELSE 'warn' END,
    'tables with 10,000 or more dead rows and over 20% of them: bloat until vacuum reclaims it'
  FROM (SELECT relname, n_dead_tup, n_live_tup FROM pg_stat_user_tables WHERE n_dead_tup >= 10000 AND n_dead_tup > 0.2 * (n_live_tup + n_dead_tup) ORDER BY n_dead_tup DESC LIMIT 5) d
  UNION ALL
  SELECT 4, 'oldest open transaction', coalesce(round(max(extract(epoch FROM now() - xact_start)))::text || ' s', 'none'),
    CASE WHEN coalesce(max(extract(epoch FROM now() - xact_start)), 0) < 300 THEN 'ok' ELSE 'warn' END,
    'a transaction open for minutes holds locks and keeps vacuum from cleaning up (postgres_activity shows whose)'
  FROM pg_stat_activity WHERE datname = current_database() AND xact_start IS NOT NULL AND pid <> pg_backend_pid()
  UNION ALL
  SELECT 5, 'idle in transaction', count(*)::text, CASE WHEN count(*) = 0 THEN 'ok' ELSE 'warn' END,
    'sessions that began a transaction and went quiet: they hold their locks'
  FROM pg_stat_activity WHERE datname = current_database() AND state LIKE 'idle in transaction%'
  UNION ALL
  SELECT 6, 'connections', count(*)::text || ' of ' || current_setting('max_connections'),
    CASE WHEN count(*) < 0.8 * current_setting('max_connections')::int THEN 'ok' ELSE 'warn' END,
    'client connections against the limit (a pooler, or fewer idle connections)'
  FROM pg_stat_activity WHERE backend_type = 'client backend'
  UNION ALL
  SELECT 7, 'transaction id age', age(datfrozenxid)::text, CASE WHEN age(datfrozenxid) < 500000000 THEN 'ok' ELSE 'warn' END,
    'past about 2 billion Postgres stops taking writes; vacuum freezes old rows'
  FROM pg_database WHERE datname = current_database()
  UNION ALL
  SELECT 8, 'database size', pg_size_pretty(pg_database_size(current_database())), 'ok', ''
) checks ORDER BY n"#;

/// What Advice is judged from: one statement that only reads, on Postgres 14 to 18. The 1000
/// largest tables. Sizes and conditions wait for whoever changes a table, so one that's held right
/// now isn't asked for them. Nothing a table's author wrote comes along: an index's condition can
/// hold a value, so two of them are only told apart by a number.
const FACTS_SQL: &str = r#"with held as materialized (
  select l.relation from pg_catalog.pg_locks l
  where l.locktype = 'relation' and l.mode = 'AccessExclusiveLock'
    and l.database = (select d.oid from pg_catalog.pg_database d where d.datname = pg_catalog.current_database())
), every as materialized (
  select c.oid, n.nspname, c.relname, c.relkind, c.relispartition, c.relpages, c.reltuples, c.reloptions
  from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace
  where c.relkind in ('r', 'm') and c.relpersistence <> 't' and n.nspname <> 'information_schema' and n.nspname !~ '^pg_'
    and not exists (select from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.objid = c.oid and d.deptype = 'e')
), mine as materialized (
  select e.*, exists (select from held h where h.relation = e.oid) as held from every e order by e.relpages desc, e.oid limit 1000
), idx as materialized (
  select i.*, c.relname, c.relam, c.relispartition,
    m.held or exists (select from held h where h.relation = c.oid) as held,
    case when i.indpred is null then 0 else pg_catalog.dense_rank() over (partition by i.indrelid order by case when m.held then i.indpred::pg_catalog.text else pg_catalog.pg_get_expr(i.indpred, i.indrelid) end) end as part,
    case when i.indexprs is null then 0 else pg_catalog.dense_rank() over (partition by i.indrelid order by case when m.held then i.indexprs::pg_catalog.text else pg_catalog.pg_get_expr(i.indexprs, i.indrelid) end) end as worked,
    m.held or pg_catalog.pg_get_expr(i.indpred, i.indrelid) = (select '(' || pg_catalog.quote_ident(a.attname) || ' IS NOT NULL)' from pg_catalog.pg_attribute a where a.attrelid = i.indrelid and a.attnum = i.indkey[0]) as filled
  from mine m join pg_catalog.pg_index i on i.indrelid = m.oid join pg_catalog.pg_class c on c.oid = i.indexrelid
), counters as materialized (
  select d.objid as counter, d.refobjid as tab, d.refobjsubid as num from pg_catalog.pg_depend d
  where d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass and d.deptype in ('a', 'i') and d.refobjsubid > 0
  union
  select d.refobjid, a.adrelid, a.adnum from pg_catalog.pg_depend d join pg_catalog.pg_attrdef a on a.oid = d.objid
  where d.classid = 'pg_catalog.pg_attrdef'::pg_catalog.regclass and d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass
)
select 'about' as kind, pg_catalog.json_build_object(
  'now', extract(epoch from pg_catalog.now()),
  'since', (select extract(epoch from greatest(d.stats_reset, (select b.stats_reset from pg_catalog.pg_stat_bgwriter b))) from pg_catalog.pg_stat_database d where d.datname = pg_catalog.current_database()),
  'total', (select pg_catalog.count(*) from every)
)::pg_catalog.text as fact
union all
select 'table', pg_catalog.json_build_object(
  'schema', m.nspname, 'name', m.relname, 'view', m.relkind = 'm', 'partition', m.relispartition,
  'rows', case when m.reltuples >= 0 then m.reltuples::pg_catalog.int8 else pg_catalog.pg_stat_get_live_tuples(m.oid) end,
  'bytes', case when not m.held then pg_catalog.pg_table_size(m.oid) end,
  'live', pg_catalog.pg_stat_get_live_tuples(m.oid), 'dead', pg_catalog.pg_stat_get_dead_tuples(m.oid),
  'uses', pg_catalog.pg_stat_get_numscans(m.oid) + pg_catalog.pg_stat_get_tuples_inserted(m.oid) + pg_catalog.pg_stat_get_tuples_updated(m.oid) + pg_catalog.pg_stat_get_tuples_deleted(m.oid),
  'cleaned', extract(epoch from greatest(pg_catalog.pg_stat_get_last_vacuum_time(m.oid), pg_catalog.pg_stat_get_last_autovacuum_time(m.oid))),
  'off', exists (select from pg_catalog.pg_options_to_table(m.reloptions) o where o.option_name = 'autovacuum_enabled' and not o.option_value::pg_catalog.bool),
  'key', exists (select from pg_catalog.pg_index i where i.indrelid = m.oid and i.indisprimary),
  'id', exists (select from pg_catalog.pg_attribute a where a.attrelid = m.oid and a.attname = 'id' and a.attnum > 0 and not a.attisdropped),
  'indexes', coalesce((select pg_catalog.json_agg(pg_catalog.json_build_object(
      'name', i.relname, 'method', (select a.amname from pg_catalog.pg_am a where a.oid = i.relam),
      'bytes', case when not i.held then pg_catalog.pg_relation_size(i.indexrelid) end, 'reads', pg_catalog.pg_stat_get_numscans(i.indexrelid),
      'unique', i.indisunique, 'ready', i.indisvalid and i.indisready and i.indislive, 'partition', i.relispartition,
      'pinned', i.indisprimary or i.indisexclusion or i.indisreplident or i.indisclustered or exists (select from pg_catalog.pg_constraint k where k.conindid = i.indexrelid),
      'part', i.part, 'filled', coalesce(i.filled, false), 'worked', i.worked,
      'keys', (select pg_catalog.json_agg(pg_catalog.json_build_array(a.attname, i.indclass[n - 1]::pg_catalog.text, i.indcollation[n - 1]::pg_catalog.text, i.indoption[n - 1], coalesce(a.attnotnull, false)) order by n)
        from pg_catalog.generate_series(1, i.indnkeyatts::pg_catalog.int4) n left join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = i.indkey[n - 1] and a.attnum <> 0),
      'also', coalesce((select pg_catalog.json_agg(a.attname) from pg_catalog.generate_series(i.indnkeyatts::pg_catalog.int4 + 1, i.indnatts::pg_catalog.int4) n join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = i.indkey[n - 1]), '[]'::pg_catalog.json)
    ) order by i.indexrelid) from idx i where i.indrelid = m.oid), '[]'::pg_catalog.json),
  'links', coalesce((select pg_catalog.json_agg(pg_catalog.json_build_object(
      'schema', n.nspname, 'name', t.relname,
      'columns', (select pg_catalog.json_agg(a.attname order by k.n) from pg_catalog.unnest(f.conkey) with ordinality k(num, n) join pg_catalog.pg_attribute a on a.attrelid = m.oid and a.attnum = k.num)
    ) order by f.oid) from pg_catalog.pg_constraint f join pg_catalog.pg_class t on t.oid = f.confrelid join pg_catalog.pg_namespace n on n.oid = t.relnamespace
      where f.conrelid = m.oid and f.contype = 'f' and f.conparentid = 0), '[]'::pg_catalog.json)
)::pg_catalog.text from mine m
union all
(select 'counter', pg_catalog.json_build_object(
  'schema', m.nspname, 'name', m.relname, 'column', a.attname, 'type', y.typname,
  'counter', pg_catalog.json_build_object('schema', n.nspname, 'name', s.relname, 'type', w.typname),
  'most', q.seqmax::pg_catalog.text,
  'last', case when pg_catalog.has_sequence_privilege(q.seqrelid, 'SELECT, USAGE') then pg_catalog.pg_sequence_last_value(q.seqrelid)::pg_catalog.text end,
  'unread', not pg_catalog.has_sequence_privilege(q.seqrelid, 'SELECT, USAGE')
)::pg_catalog.text
from counters c join mine m on m.oid = c.tab join pg_catalog.pg_sequence q on q.seqrelid = c.counter
  join pg_catalog.pg_class s on s.oid = q.seqrelid join pg_catalog.pg_namespace n on n.oid = s.relnamespace
  join pg_catalog.pg_attribute a on a.attrelid = c.tab and a.attnum = c.num join pg_catalog.pg_type y on y.oid = a.atttypid join pg_catalog.pg_type w on w.oid = q.seqtypid
where q.seqincrement > 0 and not q.seqcycle
order by m.relpages desc, m.oid limit 900)"#;

#[cfg(test)]
mod tests {
    use super::valueless;

    #[test]
    fn only_a_statement_without_a_value_is_kept() {
        for kept in [
            "SELECT * FROM orders WHERE customer_id = $1 AND total > $2 ORDER BY placed_at DESC LIMIT $3",
            "insert into a1 (b, \"C 7\") values ($1, $2)",
            "WITH x AS (SELECT id FROM t WHERE id IN ($1 /*, ... */)) DELETE FROM u USING x WHERE u.id = x.id",
            "(select a from b) union (select a - c from d)",
            // Cut short.
            "select \"User\".\"na",
        ] {
            assert!(valueless(kept), "{kept}");
        }
        for not in [
            "",
            "select * from people where email = 'ada@example.com'",
            "select * from people where id = 48190",
            "select * from people where score > .5",
            "select * from people where id = -7",
            "select $$secret$$",
            "select $a$secret$a$",
            "select E'\\x', U&'d'",
            "select * from people where admin = true",
            "select 1",
            "select a -- ada@example.com",
            "select a /* ada@example.com */ from b",
            "select $1; set x = secret",
            "comment on table people is 'secret'",
            "set app.customer = ada",
            "create view v as select a from b",
            "[not shown: a statement that holds a password]",
        ] {
            assert!(!valueless(not), "{not}");
        }
    }
}
