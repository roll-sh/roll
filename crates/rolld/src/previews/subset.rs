//! A Postgres preview branch's `subset` mode (Tonic's and Neosync's subsetting): a structure-only
//! branch (pg-control's `schema_only`), then the rows the project's rules choose, copied in from
//! the parent with every foreign key holding.
//!
//! The rows are chosen on the parent, in one `REPEATABLE READ READ ONLY` transaction (one
//! snapshot, so a row and the rows it references are read as of one moment), by a login role
//! made for this one subset that is only a member of `roll_reader` (pg-control's
//! `roles::READER_SQL`: `SELECT` on what the app's own roles own, never `pg_read_all_data`, which
//! reads the catalogs' credentials) and holds `BYPASSRLS` (row security would hide rows a kept
//! row references); no owner's rights, so a rule can't end the app's sessions either. What a
//! superuser still owns in the app's schemas it reads too, rows only (a table, a materialized
//! view, a sequence; never a view, whose query would run as the superuser). A `WHERE` from the rules, and any function or operator
//! it or a foreign key's comparison reaches, runs with that role's rights only: a function that
//! does `RESET ROLE` stays that role, and it can write nothing. A foreign key is followed with
//! its own equality operators (`conpfeqop`, named with their schema), so a key of an extension's
//! type (`citext`) matches as the key does. Nothing is made on the parent but that role.
//!
//! The reading role's statements run for at most [`LIMITS`]`.statement` each, and choosing and
//! copying the rows for at most [`LIMITS`]`.deadline` in all: its snapshot holds back the parent's
//! vacuum while it's open, and the parent is the project's main branch. Past the deadline the
//! subset fails, saying so, and its role's sessions are ended through [`Su`] before the role is
//! dropped (whatever ended the subset), so nothing of it runs on. A session whose rolld is gone
//! notices within [`CONNECTION_CHECK`] (`client_connection_check_interval`) and ends itself.
//!
//! Each table's own rows are its rule's (`all`, a share sampled with `TABLESAMPLE BERNOULLI`, a
//! `WHERE`), and a table without one gets the default share (none, for one in `children`).
//! Then, until nothing new comes in: every row a kept row references is kept (up its foreign
//! keys to the roots), and for a table in `children` its rows that reference a row of the
//! tables named there kept for its own sake (a table's share, or a child of one) are kept for
//! their own sake too. Rows are known by `(tableoid, ctid)`, which
//! is stable within the snapshot, so a table needs no primary key. Only the rows found new since
//! a foreign key was last followed are followed again. Rows are read as they stream in, and a
//! subset that would keep more than [`LIMITS`]`.rows` fails, naming the table that took it past.
//!
//! [`stats`] reads what a subset's estimate needs (`roll_previews::subset`) from the parent's
//! catalog alone: no row is read, and a rule's `where` is only planned (`EXPLAIN`), as a reading
//! role made as a subset's is, each for [`ESTIMATE_STATEMENT`] at most.
//!
//! The rows go to the branch with binary `COPY`, table by table straight from the parent's
//! session to the branch's, through rolld: nothing else of the parent is read or copied. The
//! branch is written by a second login role made for the subset, on the branch: it holds
//! `pg_write_all_data` (and `pg_read_all_data`, for the sequences' ends) and `BYPASSRLS`, and may
//! set `session_replication_role`, so its one transaction runs as a replica's (no ordinary
//! trigger, no foreign key check: the rows are whole already, in any order). It isn't a
//! superuser, so it signs in through the proxy where tenants never hold the superuser (roll's
//! hosted fleet), and it owns nothing. Every `ENABLE ALWAYS` or `ENABLE REPLICA` trigger of a
//! written table is switched off before the copy and put back as it was after, whatever
//! happened, and a table whose rows would make Postgres evaluate a function no superuser owns (a
//! CHECK, an index's expression, a generated column, a domain, a partition key) is refused,
//! naming it, before anything is written. A subset that fails leaves the branch as structure
//! only. Sequences are set past both the parent's values and the copied rows'.
//!
//! Both roles, and the triggers, are made and changed through roll's own SQL as the superuser
//! ([`Su`], pg-control's `SqlAs::Internal`): never the query route, whose SQL on the fleet runs
//! as the branch's own role. Both sessions are pinned at connect ([`catalog_only`]: no `role` or
//! `search_path` of the database's, and from Postgres 17 no event trigger, so a login trigger
//! runs nothing of the owner's; each role may set `event_triggers` for that alone). Each role
//! signs in for an hour at most and is dropped after; ones left behind past their hour go with
//! the next subset on that compute, each with what anyone granted it, one at a time.
//!
//! An error over the rows says its SQLSTATE and where, never Postgres's message: one can carry a
//! row's values (`invalid input syntax for type integer: "…"`), and the error reaches whoever
//! sees the preview.
//!
//! Partitioned tables are a table: their rule is their partitions' (each partition's rows are
//! read and written as its own). Extensions' tables are copied whole unless a rule says
//! otherwise (reference data an extension loads). Materialized views come with the structure,
//! empty: the ones populated on the parent are refreshed once the rows are masked
//! (`Brancher::settle`), never before, which would run each view's query over the rows as they
//! were. Refused, saying so: a database that holds large objects (nothing says which rows point
//! at one), and a partitioned table with a foreign table among its partitions.

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use pg_control::roles::{NO_TRIGGERS, catalog_only};
use roll_previews::settings::{Relation, SubsetRule, TableRule};
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::Client;
use tokio_postgres::config::SslMode;
use tokio_postgres::types::ToSql;

use super::{Api, Su};
use super::data::last_rows;

/// What a subset copied.
#[derive(Debug, Default)]
pub struct Copied {
    pub rows: u64,
    pub tables: usize,
    /// Choosing the rows on the parent, and copying them (sequences included).
    pub chose_ms: u128,
    pub copied_ms: u128,
}

/// Where a row is in its table (a leaf: a plain table or a partition): `ctid`'s block and offset.
type Tid = (u32, u16);

/// A relation the subset reads or writes: a plain table, or a partitioned one and its partitions.
#[derive(Debug, Clone)]
struct Rel {
    /// `schema.table` as rules name it.
    name: String,
    /// Quoted for SQL.
    sql: String,
    partitioned: bool,
    /// The table it's a partition of, at the top (itself when it isn't one).
    unit: u32,
    extension: bool,
}

impl Rel {
    /// The rows a foreign key on this relation sees: a partitioned table's partitions, a plain
    /// table's own (not its inheritance children's, which a foreign key doesn't see either).
    fn from(&self) -> String {
        if self.partitioned { self.sql.clone() } else { format!("ONLY {}", self.sql) }
    }
}

/// A table that holds rows: a plain table, or a partition.
#[derive(Debug, Default)]
struct Leaf {
    sql: String,
    /// Its columns but generated ones, quoted.
    columns: Vec<String>,
    kept: Vec<Tid>,
    seen: HashSet<Tid>,
    /// Kept for their own sake (followed down to `children`).
    subjects: Vec<Tid>,
    own: HashSet<Tid>,
    /// Every row is kept (`all`): copied without a list.
    whole: bool,
}

/// The rows chosen so far, by leaf, and how many (at most `max`).
#[derive(Default)]
struct Chosen {
    leaves: BTreeMap<u32, Leaf>,
    rows: usize,
    max: usize,
}

impl Chosen {
    /// Keep row `t` of `leaf` (`subject`: for its own sake): whether it's new, or new as a
    /// subject. Past [`Limits::rows`] it's an error naming the table.
    fn keep(&mut self, leaf: u32, t: Tid, subject: bool) -> anyhow::Result<bool> {
        let Some(l) = self.leaves.get_mut(&leaf) else { return Ok(false) };
        let new = l.seen.insert(t);
        if new {
            l.kept.push(t);
            self.rows += 1;
            anyhow::ensure!(
                self.rows <= self.max,
                "a subset keeps at most {} rows, and {} took it past that: give it (or the tables that reference it) a smaller share, or branch this database instead",
                self.max,
                l.sql
            );
        }
        let subject = subject && l.own.insert(t);
        if subject {
            l.subjects.push(t);
        }
        Ok(new || subject)
    }
}

#[derive(Debug)]
struct ForeignKey {
    child: u32,
    parent: u32,
    child_cols: Vec<String>,
    parent_cols: Vec<String>,
    /// Its equality operators, `OPERATOR(schema.op)`, each taking the parent's column first.
    ops: Vec<String>,
}

impl ForeignKey {
    /// `p`'s columns equal to `c`'s, by the key's own operators.
    fn matches(&self) -> String {
        let each = self.parent_cols.iter().zip(&self.child_cols).zip(&self.ops);
        each.map(|((p, c), op)| format!("p.{p} {op} c.{c}")).collect::<Vec<_>>().join(" AND ")
    }
}

/// How many row ids one query carries.
const BATCH: usize = 20_000;

/// How long a subset may keep the parent busy.
#[derive(Clone, Copy, Debug)]
pub(super) struct Limits {
    /// Each statement of the reading role (`statement_timeout`): a rule's `WHERE`, and each batch
    /// a foreign key is followed with (a key without an index scans its whole table per batch).
    pub statement: std::time::Duration,
    /// Choosing and copying the rows, in all: the reading role's snapshot is open all along.
    pub deadline: std::time::Duration,
    /// The most rows a subset keeps: each is known in rolld's memory until it's copied (a few
    /// tens of bytes), so a rule that keeps a huge parent's tables whole fails instead.
    pub rows: usize,
}

/// A subset's limits on the parent.
const LIMITS: Limits = Limits { statement: std::time::Duration::from_secs(60), deadline: std::time::Duration::from_secs(15 * 60), rows: 10_000_000 };

/// How long an estimate's `EXPLAIN` of one `where` may take on the parent.
const ESTIMATE_STATEMENT: std::time::Duration = std::time::Duration::from_secs(5);

/// How often a subset's session on Postgres checks that rolld is still there while a statement
/// runs (`client_connection_check_interval`, Postgres 14 and later: pg-control runs 16 to 18).
const CONNECTION_CHECK: &str = "10s";

#[cfg(test)]
tokio::task_local! {
    /// Other limits for the subsets a test runs in this scope.
    pub(super) static TEST_LIMITS: Limits;
}

fn limits() -> Limits {
    #[cfg(test)]
    if let Ok(l) = TEST_LIMITS.try_with(|l| *l) {
        return l;
    }
    LIMITS
}

/// `d` as a person reads it: `15 min`, `60 s`, `200 ms`.
fn human(d: std::time::Duration) -> String {
    match (d.subsec_millis(), d.as_secs()) {
        (0, s) if s >= 60 && s % 60 == 0 => format!("{} min", s / 60),
        (0, s) => format!("{s} s"),
        _ => format!("{} ms", d.as_millis()),
    }
}

/// The user's tables: every plain or partitioned table outside the system's schemas (temporary
/// ones aside), with its top table, and the partitions that hold rows.
const RELS_SQL: &str = r"
SELECT c.oid::int8, n.nspname || '.' || c.relname, format('%I.%I', n.nspname, c.relname), c.relkind = 'p',
       (CASE WHEN c.relispartition THEN pg_partition_root(c.oid) ELSE c.oid END)::int8,
       EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass AND d.objid = c.oid AND d.deptype = 'e')
  FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't'
   AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'";

/// The tables that hold rows (plain tables and partitions), with their columns but generated ones.
const LEAVES_SQL: &str = r"
SELECT c.oid::int8, format('%I.%I', n.nspname, c.relname),
       ARRAY(SELECT format('%I', a.attname) FROM pg_attribute a WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped AND a.attgenerated = '' ORDER BY a.attnum)
  FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind = 'r' AND c.relpersistence <> 't'
   AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'";

/// The partitions of a partitioned table that are foreign tables, by the table they're under.
const FOREIGN_PARTS_SQL: &str = r"
SELECT format('%I.%I', n.nspname, c.relname) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
 WHERE c.relkind = 'f' AND c.relispartition LIMIT 1";

/// Foreign keys as declared (a partition's copies of its table's left out), with their columns
/// and their equality operators (`PK = FK`), schema and all.
const FKS_SQL: &str = r"
SELECT k.conrelid::int8, k.confrelid::int8,
       ARRAY(SELECT format('%I', a.attname) FROM unnest(k.conkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n ORDER BY u.i),
       ARRAY(SELECT format('%I', a.attname) FROM unnest(k.confkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n ORDER BY u.i),
       ARRAY(SELECT format('OPERATOR(%I.%s)', n.nspname, o.oprname) FROM unnest(k.conpfeqop) WITH ORDINALITY AS u (op, i)
               JOIN pg_operator o ON o.oid = u.op JOIN pg_namespace n ON n.oid = o.oprnamespace ORDER BY u.i)
  FROM pg_constraint k WHERE k.contype = 'f' AND k.conparentid = 0";

/// The parent's sequences with a value, `(name, last value)`.
const SEQUENCES_SQL: &str = r"
SELECT format('%I.%I', schemaname, sequencename), last_value FROM pg_sequences
 WHERE last_value IS NOT NULL AND schemaname NOT IN ('pg_catalog', 'information_schema') AND schemaname NOT LIKE 'pg\_%'";

/// On the branch: what Postgres would evaluate for a row written into one of the tables `$1`
/// (quoted names) that calls a function no superuser owns, `(what, function, owner)`: a CHECK or
/// an exclusion constraint's operator (of the table or a table it's a partition of), an index's
/// expression or predicate, a generated column, a constraint of a domain any of its columns is
/// (or is made of), or a partition key's expression. A foreign key isn't checked
/// (`session_replication_role = replica`), a default isn't used (every column is written), and a
/// rule doesn't apply to `COPY`. Read from the catalog's dependencies, as masking's
/// `roll_refuse_owner_code` reads them, so a function reached through an operator is found.
const OWNER_CODE_SQL: &str = r"
WITH RECURSIVE rels(rel) AS (SELECT pg_catalog.to_regclass(x)::oid FROM pg_catalog.unnest($1::text[]) AS x),
tops(rel) AS (SELECT rel FROM rels UNION SELECT a.relid FROM rels, pg_catalog.pg_partition_ancestors(rels.rel) AS a),
types(typ) AS (
  SELECT a.atttypid FROM pg_catalog.pg_attribute a WHERE a.attrelid IN (SELECT rel FROM rels) AND a.attnum > 0 AND NOT a.attisdropped
  UNION
  SELECT v.x FROM types JOIN pg_catalog.pg_type t ON t.oid = types.typ CROSS JOIN LATERAL (
    SELECT t.typbasetype UNION ALL SELECT t.typelem
    UNION ALL SELECT a.atttypid FROM pg_catalog.pg_attribute a WHERE t.typrelid <> 0 AND a.attrelid = t.typrelid AND a.attnum > 0 AND NOT a.attisdropped
    UNION ALL SELECT r.rngsubtype FROM pg_catalog.pg_range r WHERE r.rngtypid = t.oid
    UNION ALL SELECT r.rngtypid FROM pg_catalog.pg_range r WHERE r.rngmultitypid = t.oid) AS v(x)
   WHERE v.x <> 0),
objs(classid, objid) AS (
  SELECT 'pg_catalog.pg_constraint'::pg_catalog.regclass, k.oid FROM pg_catalog.pg_constraint k
   WHERE (k.conrelid IN (SELECT rel FROM tops) AND k.contype IN ('c', 'x')) OR k.contypid IN (SELECT typ FROM types)
  UNION ALL SELECT 'pg_catalog.pg_class'::pg_catalog.regclass, i.indexrelid FROM pg_catalog.pg_index i WHERE i.indrelid IN (SELECT rel FROM rels)
  UNION ALL SELECT 'pg_catalog.pg_attrdef'::pg_catalog.regclass, d.oid FROM pg_catalog.pg_attrdef d
     JOIN pg_catalog.pg_attribute a ON a.attrelid = d.adrelid AND a.attnum = d.adnum WHERE d.adrelid IN (SELECT rel FROM rels) AND a.attgenerated <> ''
  UNION ALL SELECT 'pg_catalog.pg_class'::pg_catalog.regclass, p.partrelid FROM pg_catalog.pg_partitioned_table p WHERE p.partrelid IN (SELECT rel FROM tops)),
calls(classid, objid, fn) AS (
  SELECT o.classid, o.objid, d.refobjid FROM objs o JOIN pg_catalog.pg_depend d ON d.classid = o.classid AND d.objid = o.objid WHERE d.refclassid = 'pg_catalog.pg_proc'::pg_catalog.regclass
  UNION ALL
  SELECT o.classid, o.objid, p.oprcode::oid FROM objs o JOIN pg_catalog.pg_depend d ON d.classid = o.classid AND d.objid = o.objid
    JOIN pg_catalog.pg_operator p ON p.oid = d.refobjid WHERE d.refclassid = 'pg_catalog.pg_operator'::pg_catalog.regclass)
SELECT pg_catalog.pg_describe_object(c.classid, c.objid, 0), c.fn::pg_catalog.regprocedure::text, r.rolname::text
  FROM calls c JOIN pg_catalog.pg_proc p ON p.oid = c.fn JOIN pg_catalog.pg_roles r ON r.oid = p.proowner
 WHERE NOT r.rolsuper ORDER BY 1, 2 LIMIT 1";

/// On the branch: the user triggers of the tables `$1` that fire even as a replica (`ENABLE
/// ALWAYS`, `ENABLE REPLICA`), `(table, trigger, how)`.
const LIVE_TRIGGERS_SQL: &str = r"
SELECT g.tgrelid::pg_catalog.regclass::text, pg_catalog.quote_ident(g.tgname), g.tgenabled::text FROM pg_catalog.pg_trigger g
 WHERE NOT g.tgisinternal AND g.tgenabled IN ('A', 'R') AND g.tgrelid IN (SELECT pg_catalog.to_regclass(x)::oid FROM pg_catalog.unnest($1::text[]) AS x)";

/// On the branch: the integer columns sequences belong to (`OWNED BY`, an identity), `(sequence,
/// table, column, ascending)`.
const OWNED_SQL: &str = r"
SELECT format('%I.%I', sn.nspname, s.relname), format('%I.%I', tn.nspname, t.relname), format('%I', a.attname), q.seqincrement > 0
  FROM pg_catalog.pg_depend d JOIN pg_catalog.pg_class s ON s.oid = d.objid AND s.relkind = 'S' JOIN pg_catalog.pg_namespace sn ON sn.oid = s.relnamespace
  JOIN pg_catalog.pg_sequence q ON q.seqrelid = s.oid
  JOIN pg_catalog.pg_class t ON t.oid = d.refobjid JOIN pg_catalog.pg_namespace tn ON tn.oid = t.relnamespace
  JOIN pg_catalog.pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid
 WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.refclassid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.deptype IN ('a', 'i')
   AND a.atttypid IN ('pg_catalog.int2'::pg_catalog.regtype, 'pg_catalog.int4'::pg_catalog.regtype, 'pg_catalog.int8'::pg_catalog.regtype)";

/// What a subset's reading role is a member of: `roll_reader` alone, made (and its grants kept)
/// first.
const READS: &str = "roll_reader";

/// A role made for one subset: its name and password.
struct Login {
    role: String,
    password: String,
}

impl Login {
    fn new() -> Login {
        Login { role: pg_control::ids::new_id("roll_subset"), password: pg_control::ids::new_password() }
    }

    /// Makes it on a compute, as the superuser, after dropping the stale ones there
    /// ([`drop_roles`]): a login for an hour at most, past row security, a member of `rights`,
    /// that may set `params` and, from Postgres 17, `event_triggers`, which [`catalog_only`] sets
    /// at connect. Its sessions end themselves once rolld is gone ([`CONNECTION_CHECK`]), and
    /// each statement stops after `statement` (none for `None`).
    fn make(&self, rights: &str, params: &[&str], pg_version: u32, statement: Option<std::time::Duration>) -> String {
        let Login { role, password } = self;
        let until = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
        let verifier = pg_control::roles::scram_verifier(password);
        let params = params.iter().copied().chain((pg_version >= 17).then_some("event_triggers"));
        let grants: String = params.map(|p| format!("GRANT SET ON PARAMETER {p} TO {role}; ")).collect();
        let statement = statement.map(|d| format!("ALTER ROLE {role} SET statement_timeout = '{}ms'; ", d.as_millis().max(1))).unwrap_or_default();
        // `roll_reader` is made, and given what the app's roles own, before a role joins it; a
        // role holding a predefined one (or a superuser) by any path is refused after.
        let reader = if rights.split(',').any(|r| r.trim() == READS) { pg_control::roles::READER_SQL } else { "" };
        let checked = if rights == READS { format!("{}{}", superusers_rows(role), pg_control::roles::no_predefined_sql(role)) } else { String::new() };
        format!(
            "{}{reader}CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION BYPASSRLS CONNECTION LIMIT 1 PASSWORD '{verifier}' VALID UNTIL '{until}' IN ROLE {rights}; \
             ALTER ROLE {role} SET idle_in_transaction_session_timeout = '5min'; ALTER ROLE {role} SET client_connection_check_interval = '{CONNECTION_CHECK}'; {statement}{grants}{checked}",
            drop_roles(role)
        )
    }
}

/// `SELECT`, for a subset's reading role `role`, on what a superuser still owns in the app's
/// schemas that holds rows (a table, a materialized view, a sequence): a subset copies every
/// table, and `roll_reader` reads only what the app's own roles own. Rows only: never a view or
/// a foreign table, whose reading would run a superuser's query or login, and never an
/// extension's member (the extension's to grant). Dropped with the role
/// (`DROP OWNED BY`, [`drop_roles`]).
fn superusers_rows(role: &str) -> String {
    format!(
        r"DO $roll_su$ DECLARE r record; BEGIN
  FOR r IN SELECT c.oid::pg_catalog.regclass AS name FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_catalog.pg_roles o ON o.oid = c.relowner
            WHERE o.rolsuper AND c.relkind IN ('r', 'p', 'm', 'S') AND n.nspname NOT LIKE 'pg\_%' AND n.nspname NOT IN ('information_schema', 'roll_guard')
              AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid AND d.deptype = 'e') LOOP
    EXECUTE pg_catalog.format('GRANT SELECT ON %s TO %I', r.name, '{role}');
  END LOOP;
END $roll_su$; "
    )
}

/// On a compute, as the superuser: drops `this` and every subset's role whose hour is over, each
/// on its own, after ending its sessions (waiting up to 5 s for each: a statement rolld gave up
/// on runs no further) and with what anyone granted it first (`DROP OWNED BY`; the database's
/// owner can grant one a table). One that still can't go is left for the next subset, and said
/// in a warning.
fn drop_roles(this: &str) -> String {
    format!(
        r"{NO_TRIGGERS}DO $roll$ DECLARE r record; BEGIN
  FOR r IN SELECT rolname FROM pg_catalog.pg_roles WHERE rolname = '{this}' OR (rolname LIKE 'roll\_subset\_%' AND rolvaliduntil < pg_catalog.now()) LOOP
    BEGIN
      PERFORM pg_catalog.pg_terminate_backend(a.pid, 5000) FROM pg_catalog.pg_stat_activity a WHERE a.usename = r.rolname;
      EXECUTE pg_catalog.format('DROP OWNED BY %I', r.rolname);
      EXECUTE pg_catalog.format('DROP ROLE %I', r.rolname);
    EXCEPTION WHEN OTHERS THEN
      RAISE WARNING 'roll left the role % for the next subset (SQLSTATE %)', r.rolname, SQLSTATE;
    END;
  END LOOP;
END $roll$; "
    )
}

/// The branch a subset writes: its endpoint, where roll's own SQL runs as the superuser.
struct Branch<'a> {
    api: &'a Api,
    su: &'a Su,
    ep: &'a str,
}

impl Branch<'_> {
    async fn run(&self, sql: &str) -> anyhow::Result<()> {
        self.su.run(self.api, self.ep, &format!("{NO_TRIGGERS}{sql}")).await.map(|_| ())
    }
}

/// Copy the rows `rules` choose from the parent branch (`from`: its endpoint id and connection
/// string) into its structure-only branch (`to`: the same), on Postgres `pg_version`. The
/// connection strings' own login, if any, isn't used: each side gets a role of its own.
pub async fn copy(api: &Api, su: &Su, pg_version: u32, from: (&str, &str), to: (&str, &str), rules: &SubsetRule, relations: &[Relation]) -> anyhow::Result<Copied> {
    let ((from_ep, from_uri), (to_ep, to_uri)) = (from, to);
    let (reader, writer) = (Login::new(), Login::new());
    su.run(api, from_ep, &reader.make(READS, &[], pg_version, Some(limits().statement))).await.context("making the subset's reading role on the parent")?;
    let branch = Branch { api, su, ep: to_ep };
    let out = async {
        su.run(api, to_ep, &writer.make("pg_read_all_data, pg_write_all_data", &["session_replication_role"], pg_version, None)).await.context("making the subset's writing role on the branch")?;
        let r = connect(&as_role(from_uri, &reader)?, pg_version).await.context("reading the parent")?;
        let w = connect(&as_role(to_uri, &writer)?, pg_version).await.context("writing the branch")?;
        copy_between(&r, &w, &branch, rules, relations).await
    }
    .await;
    // The clients are dropped; the roles' sessions are ended (one past the deadline may still be
    // running a statement) and the roles go, best effort (one left behind can't log in after its
    // hour, and the next subset drops it).
    let _ = su.run(api, to_ep, &drop_roles(&writer.role)).await;
    let _ = su.run(api, from_ep, &drop_roles(&reader.role)).await;
    out
}

/// The parent's tables (plain and partitioned, a table's partitions' rows summed into it) and
/// foreign keys between them, with their statistics, as one JSON document: a table's rows are
/// `reltuples`, or the activity statistics' live rows where it was never analyzed; a key says
/// whether an index leads with its columns, and its first column's `n_distinct` and `null_frac`.
/// Catalog only: no row is read.
const STATS_SQL: &str = r"
WITH rels AS (
  SELECT c.oid, n.nspname || '.' || c.relname AS name, pg_catalog.format('%I.%I', n.nspname, c.relname) AS sql, c.relkind = 'p' AS partitioned,
         CASE WHEN c.relispartition THEN pg_catalog.pg_partition_root(c.oid) ELSE c.oid END AS unit, c.relkind = 'r' AS leaf,
         EXISTS (SELECT 1 FROM pg_catalog.pg_depend d WHERE d.classid = 'pg_catalog.pg_class'::pg_catalog.regclass AND d.objid = c.oid AND d.deptype = 'e') AS extension,
         c.reltuples::pg_catalog.float8 AS reltuples, pg_catalog.pg_stat_get_live_tuples(c.oid)::pg_catalog.float8 AS live
    FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
   WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't' AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'),
units AS (
  SELECT u.oid, u.name, u.sql, u.partitioned, u.extension,
         COALESCE((SELECT pg_catalog.sum(CASE WHEN l.reltuples >= 0 THEN l.reltuples ELSE l.live END) FROM rels l WHERE l.unit = u.oid AND l.leaf), 0) AS rows,
         NOT EXISTS (SELECT 1 FROM rels l WHERE l.unit = u.oid AND l.leaf AND l.reltuples < 0) AS analyzed
    FROM rels u WHERE u.unit = u.oid)
SELECT pg_catalog.json_build_object(
  'tables', COALESCE((SELECT pg_catalog.json_agg(pg_catalog.json_build_object('oid', oid::pg_catalog.int8, 'name', name, 'sql', sql, 'partitioned', partitioned, 'extension', extension, 'rows', rows, 'analyzed', analyzed)) FROM units), '[]'),
  'keys', COALESCE((SELECT pg_catalog.json_agg(pg_catalog.json_build_object(
      'child', (SELECT u.name FROM rels r JOIN units u ON u.oid = r.unit WHERE r.oid = k.conrelid),
      'parent', (SELECT u.name FROM rels r JOIN units u ON u.oid = r.unit WHERE r.oid = k.confrelid),
      'columns', ARRAY(SELECT a.attname::text FROM pg_catalog.unnest(k.conkey) WITH ORDINALITY AS u (n, i) JOIN pg_catalog.pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n ORDER BY u.i),
      'indexed', EXISTS (SELECT 1 FROM pg_catalog.pg_index i WHERE i.indrelid = k.conrelid AND i.indpred IS NULL AND i.indnkeyatts >= pg_catalog.cardinality(k.conkey)
                          AND (SELECT pg_catalog.array_agg(x ORDER BY x) FROM pg_catalog.unnest((i.indkey::pg_catalog.int2[])[0:pg_catalog.cardinality(k.conkey) - 1]) AS x)
                            = (SELECT pg_catalog.array_agg(x ORDER BY x) FROM pg_catalog.unnest(k.conkey) AS x)),
      'stats', (SELECT pg_catalog.json_build_object('n_distinct', s.n_distinct, 'null_frac', s.null_frac) FROM pg_catalog.pg_stats s
                  JOIN pg_catalog.pg_class c ON c.oid = k.conrelid JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
                  JOIN pg_catalog.pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = k.conkey[1]
                 WHERE s.schemaname = n.nspname AND s.tablename = c.relname AND s.attname = a.attname ORDER BY s.inherited DESC LIMIT 1)))
    FROM pg_catalog.pg_constraint k WHERE k.contype = 'f' AND k.conparentid = 0 AND k.conrelid IN (SELECT oid FROM rels) AND k.confrelid IN (SELECT oid FROM rels)), '[]'))::text";

#[derive(serde::Deserialize)]
struct Catalog {
    tables: Vec<CatalogTable>,
    keys: Vec<CatalogKey>,
}

#[derive(serde::Deserialize)]
struct CatalogTable {
    oid: i64,
    name: String,
    sql: String,
    partitioned: bool,
    extension: bool,
    rows: f64,
    analyzed: bool,
}

#[derive(serde::Deserialize)]
struct CatalogKey {
    child: Option<String>,
    parent: Option<String>,
    columns: Vec<String>,
    indexed: bool,
    stats: Option<CatalogStats>,
}

#[derive(serde::Deserialize)]
struct CatalogStats {
    n_distinct: Option<f64>,
    null_frac: Option<f64>,
}

/// What [`stats`] reads of each relation the database doesn't declare, as [`STATS_SQL`] reads a
/// foreign key: given `[{from, to, columns}]` (`$1`: the referencing table's and the referenced
/// one's oids, and the referencing columns), one JSON object each, in its order: each side's
/// table's top table (`from_unit`, `to_unit`: the table it's a partition of, or its own),
/// whether an index leads with the referencing columns, and their first one's `n_distinct` and
/// `null_frac`. Catalog only: no row is read.
const RELATION_KEYS_SQL: &str = r"
WITH i AS (
  SELECT e.ord, (e.x ->> 'from')::pg_catalog.oid AS f, (e.x ->> 'to')::pg_catalog.oid AS t,
         ARRAY(SELECT a.attnum FROM pg_catalog.json_array_elements_text(e.x -> 'columns') WITH ORDINALITY AS c (name, n)
                 JOIN pg_catalog.pg_attribute a ON a.attrelid = (e.x ->> 'from')::pg_catalog.oid AND a.attname = c.name ORDER BY c.n) AS key
    FROM pg_catalog.json_array_elements($1::text::pg_catalog.json) WITH ORDINALITY AS e (x, ord))
SELECT pg_catalog.json_build_object(
  'from_unit', (SELECT CASE WHEN c.relispartition THEN pg_catalog.pg_partition_root(c.oid) ELSE c.oid END FROM pg_catalog.pg_class c WHERE c.oid = i.f)::pg_catalog.int8,
  'to_unit', (SELECT CASE WHEN c.relispartition THEN pg_catalog.pg_partition_root(c.oid) ELSE c.oid END FROM pg_catalog.pg_class c WHERE c.oid = i.t)::pg_catalog.int8,
  'indexed', EXISTS (SELECT 1 FROM pg_catalog.pg_index x WHERE x.indrelid = i.f AND x.indpred IS NULL AND x.indnkeyatts >= pg_catalog.cardinality(i.key)
                      AND (SELECT pg_catalog.array_agg(y ORDER BY y) FROM pg_catalog.unnest((x.indkey::pg_catalog.int2[])[0:pg_catalog.cardinality(i.key) - 1]) AS y)
                        = (SELECT pg_catalog.array_agg(y ORDER BY y) FROM pg_catalog.unnest(i.key) AS y)),
  'stats', (SELECT pg_catalog.json_build_object('n_distinct', s.n_distinct, 'null_frac', s.null_frac) FROM pg_catalog.pg_stats s
              JOIN pg_catalog.pg_class c ON c.oid = i.f JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
              JOIN pg_catalog.pg_attribute a ON a.attrelid = i.f AND a.attnum = i.key[1]
             WHERE s.schemaname = n.nspname AND s.tablename = c.relname AND s.attname = a.attname ORDER BY s.inherited DESC LIMIT 1))::text
  FROM i ORDER BY i.ord";

/// One row of [`RELATION_KEYS_SQL`].
#[derive(serde::Deserialize)]
struct RelationKey {
    from_unit: Option<i64>,
    to_unit: Option<i64>,
    indexed: bool,
    stats: Option<CatalogStats>,
}

/// Relation `c`'s tables as the parent has them, `unit_of` saying each table's top table (the
/// table it's a partition of, or its own; none where it isn't a table of the parent's): both
/// sides must be the parent's tables, and neither a partition. The subset and its estimate fail
/// alike.
fn relation_tables(c: &super::relations::Checked, unit_of: impl Fn(u32) -> Option<u32>) -> anyhow::Result<()> {
    for (oid, side) in [(c.from_oid, &c.from), (c.to_oid, &c.to)] {
        match unit_of(oid) {
            None => anyhow::bail!("relation {}: {} isn't one of the parent's tables", c.relation, side.name()),
            Some(unit) if unit != oid => anyhow::bail!("relation {}: {} is a partition: name the table it's a partition of", c.relation, side.name()),
            Some(_) => {}
        }
    }
    Ok(())
}

/// The relations the database doesn't declare, as [`stats`] adds them to the parent's foreign
/// keys: checked as a subset checks them ([`super::relations`], its errors
/// [`roll_previews::ports::Refused`]), then read as [`STATS_SQL`] reads a key
/// ([`RELATION_KEYS_SQL`]), both as roll's own SQL as the superuser with only the catalog's names.
async fn relation_keys(api: &Api, su: &Su, ep: &str, tables: &[CatalogTable], relations: &[Relation]) -> anyhow::Result<Vec<CatalogKey>> {
    let refused = |e: anyhow::Error| anyhow::Error::new(roll_previews::ports::Refused(format!("{e:#}")));
    let v = su.run(api, ep, &super::relations::sql_inline(&super::relations::input(relations).map_err(refused)?)).await.context("reading the relations on the parent")?;
    let rows: Vec<String> = last_rows(&v).iter().map(|r| r[0].as_str().unwrap_or_default().to_string()).collect();
    let checked = super::relations::checked(relations, &rows).map_err(refused)?;
    let input = serde_json::Value::Array(checked.iter().map(|c| serde_json::json!({ "from": c.from_oid, "to": c.to_oid, "columns": c.from.columns })).collect()).to_string();
    let v = su.run(api, ep, &format!("{NO_TRIGGERS}{}", super::relations::inline(RELATION_KEYS_SQL, &input))).await.context("reading the relations' statistics")?;
    let found: Vec<RelationKey> = last_rows(&v).iter().map(|r| serde_json::from_str(r[0].as_str().unwrap_or_default())).collect::<Result<_, _>>().context("reading the relations' statistics")?;
    anyhow::ensure!(found.len() == checked.len(), "the relations' statistics don't pair up with the relations");
    let units: HashSet<u32> = tables.iter().map(|t| t.oid as u32).collect();
    let mut keys = Vec::with_capacity(checked.len());
    for (c, k) in checked.iter().zip(found) {
        let unit_of = |oid: u32| {
            let unit = if oid == c.from_oid { k.from_unit } else { k.to_unit };
            unit.map(|u| u as u32).filter(|u| units.contains(u))
        };
        relation_tables(c, unit_of).map_err(refused)?;
        keys.push(CatalogKey { child: Some(c.from.name()), parent: Some(c.to.name()), columns: c.from.columns.clone(), indexed: k.indexed, stats: k.stats });
    }
    Ok(keys)
}

/// What a subset's estimate reads of the parent (`from`: its endpoint id and connection string)
/// under `rules` and `relations`, on Postgres `pg_version` (`roll_previews::subset`): the
/// catalog's statistics ([`STATS_SQL`], roll's own SQL as the superuser, [`NO_TRIGGERS`]), each
/// relation a key among the foreign keys ([`relation_keys`]), and the planner's estimate
/// of each `where` (`EXPLAIN`, never run), as a reading role made for it as a subset's is (only
/// [`READS`], so a function a `where` calls while it's planned has that role's rights,
/// for [`ESTIMATE_STATEMENT`] at most, and dropped after). A `where` that can't be planned says
/// its SQLSTATE, never Postgres's message.
pub async fn stats(api: &Api, su: &Su, pg_version: u32, from: (&str, &str), rules: &SubsetRule, relations: &[Relation]) -> anyhow::Result<roll_previews::subset::Stats> {
    use roll_previews::subset::{Key, Limits as EstimateLimits, Stats, Table};
    let (ep, uri) = from;
    let v = su.run(api, ep, &format!("{NO_TRIGGERS}{STATS_SQL}")).await.context("reading the parent's statistics")?;
    let text = last_rows(&v).first().and_then(|r| r[0].as_str().map(str::to_string)).ok_or_else(|| anyhow::anyhow!("the parent's statistics came back empty"))?;
    let mut catalog: Catalog = serde_json::from_str(&text).context("reading the parent's statistics")?;
    if !relations.is_empty() {
        let keys = relation_keys(api, su, ep, &catalog.tables, relations).await?;
        catalog.keys.extend(keys);
    }
    let wheres: Vec<(String, String)> = rules
        .tables
        .keys()
        .filter_map(|name| {
            let TableRule::Where(cond) = rules.table(name) else { return None };
            let t = catalog.tables.iter().find(|t| t.name == *name)?;
            let from = if t.partitioned { t.sql.clone() } else { format!("ONLY {}", t.sql) };
            Some((name.clone(), format!("EXPLAIN (FORMAT JSON) SELECT FROM {from} WHERE ({cond})")))
        })
        .collect();
    let mut planned: HashMap<String, Result<f64, String>> = HashMap::new();
    if !wheres.is_empty() {
        let reader = Login::new();
        su.run(api, ep, &reader.make(READS, &[], pg_version, Some(ESTIMATE_STATEMENT))).await.context("making the estimate's reading role on the parent")?;
        let out = async {
            let r = connect(&as_role(uri, &reader)?, pg_version).await.context("reading the parent")?;
            // One statement each (a `where` holds no `;`), read-only, with only the catalog's names.
            r.batch_execute("SET search_path = pg_catalog, pg_temp; SET default_transaction_read_only = on").await.map_err(pg)?;
            for (name, sql) in &wheres {
                let rows = match r.simple_query(sql).await {
                    Ok(messages) => messages.iter().find_map(|m| match m {
                        tokio_postgres::SimpleQueryMessage::Row(row) => row.get(0).and_then(plan_rows),
                        _ => None,
                    }).ok_or_else(|| "the planner gave no estimate".to_string()),
                    Err(e) => Err(match e.code() {
                        Some(c) if *c == tokio_postgres::error::SqlState::QUERY_CANCELED => format!("SQLSTATE {}: not planned within {}", c.code(), human(ESTIMATE_STATEMENT)),
                        Some(c) => format!("SQLSTATE {}", c.code()),
                        None => "the parent didn't answer".into(),
                    }),
                };
                planned.insert(name.clone(), rows);
            }
            anyhow::Ok(())
        }
        .await;
        let _ = su.run(api, ep, &drop_roles(&reader.role)).await;
        out?;
    }
    let rows: HashMap<&str, f64> = catalog.tables.iter().map(|t| (t.name.as_str(), t.rows)).collect();
    let keys = catalog
        .keys
        .into_iter()
        .filter_map(|k| {
            let (child, parent) = (k.child?, k.parent?);
            let stats = k.stats.unwrap_or(CatalogStats { n_distinct: None, null_frac: None });
            // `n_distinct` below zero is a share of the rows.
            let distinct = stats.n_distinct.filter(|_| k.columns.len() == 1).and_then(|n| match n {
                n if n > 0.0 => Some(n),
                n if n < 0.0 => Some(-n * rows.get(child.as_str()).copied().unwrap_or(0.0)),
                _ => None,
            });
            Some(Key { child, parent, columns: k.columns, indexed: k.indexed, distinct, null_frac: stats.null_frac.unwrap_or(0.0) })
        })
        .collect();
    let tables = catalog
        .tables
        .into_iter()
        .map(|t| Table { r#where: planned.remove(&t.name), name: t.name, rows: t.rows, analyzed: t.analyzed, extension: t.extension })
        .collect();
    let l = limits();
    Ok(Stats { tables, keys, limits: Some(EstimateLimits { max_rows: l.rows as u64, deadline_s: l.deadline.as_secs(), statement_s: l.statement.as_secs(), batch: BATCH as u64 }) })
}

/// The top plan's row estimate of an `EXPLAIN (FORMAT JSON)`.
fn plan_rows(json: &str) -> Option<f64> {
    serde_json::from_str::<serde_json::Value>(json).ok()?[0]["Plan"]["Plan Rows"].as_f64()
}

/// [`copy`] between a session on the parent that can only read (`reader`) and one on the branch
/// that can only write rows (`writer`), with `branch` for what only the superuser may do there.
/// Choosing and copying the rows take [`Limits::deadline`] at most, and the triggers go back
/// whatever happened.
async fn copy_between(reader: &Client, writer: &Client, branch: &Branch<'_>, rules: &SubsetRule, relations: &[Relation]) -> anyhow::Result<Copied> {
    let started = std::time::Instant::now();
    let limits = limits();
    let deadline = tokio::time::Instant::now() + limits.deadline;
    let past = || {
        anyhow::anyhow!(
            "a subset may hold its snapshot of the parent for at most {} (it holds back the parent's vacuum), and this one ran past that: give its tables smaller shares or cheaper rules, index the foreign keys it follows, or branch this database instead",
            human(limits.deadline)
        )
    };
    let (mut chosen, sequences) = tokio::time::timeout_at(deadline, choose(reader, rules, relations)).await.map_err(|_| past())??;

    let chose = std::time::Instant::now();
    let mut copied = Copied { chose_ms: (chose - started).as_millis(), ..Default::default() };
    let written: Vec<String> = chosen.leaves.values().filter(|l| !l.kept.is_empty() && !l.columns.is_empty()).map(|l| l.sql.clone()).collect();
    if let Some(r) = writer.query_opt(OWNER_CODE_SQL, &[&written]).await.map_err(pg)? {
        let (what, f, owner): (String, String, String) = (r.get(0), r.get(1), r.get(2));
        anyhow::bail!(
            "writing a subset's rows would run the database's own code: {what} calls {f}, which {owner} owns, and no superuser does. Make the function a superuser's, or branch this database instead"
        );
    }
    // Off for the copy and back as they were, whatever happened (the writer's transaction ended
    // first, so its locks don't hold the superuser's statement up).
    let live: Vec<(String, String, String)> = writer.query(LIVE_TRIGGERS_SQL, &[&written]).await.map_err(pg)?.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    let alter = |how: &dyn Fn(&str) -> &'static str| live.iter().map(|(table, trigger, was)| format!("ALTER TABLE ONLY {table} {} TRIGGER {trigger}; ", how(was))).collect::<String>();
    if !live.is_empty() {
        branch.run(&alter(&|_| "DISABLE")).await.context("switching off the branch's triggers that fire even as a replica's")?;
    }
    let out = match tokio::time::timeout_at(deadline, write(reader, writer, &mut chosen, sequences, &mut copied)).await {
        Ok(out) => out,
        Err(_) => Err(past()),
    };
    if out.is_err() {
        let _ = writer.batch_execute("ROLLBACK").await;
    }
    let back = match live.is_empty() {
        true => Ok(()),
        false => branch.run(&alter(&|was| if was == "A" { "ENABLE ALWAYS" } else { "ENABLE REPLICA" })).await.context("putting the branch's triggers back"),
    };
    out?;
    back?;
    copied.copied_ms = chose.elapsed().as_millis();
    Ok(copied)
}

/// The rows `rules` choose on the parent, following its foreign keys and `relations`, in the
/// reader's one snapshot (left open for [`write`]), and the parent's sequences' values as of it.
async fn choose(reader: &Client, rules: &SubsetRule, relations: &[Relation]) -> anyhow::Result<(Chosen, Vec<(String, i64)>)> {
    reader.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SET LOCAL search_path = pg_catalog, pg_temp").await.map_err(pg)?;
    let large: i64 = reader.query_one("SELECT count(*) FROM pg_catalog.pg_largeobject_metadata", &[]).await.map_err(pg)?.get(0);
    anyhow::ensure!(large == 0, "the parent holds {large} large object(s), and nothing says which rows point at one: a subset can't keep them whole, so branch this database instead");
    if let Some(r) = reader.query_opt(FOREIGN_PARTS_SQL, &[]).await.map_err(pg)? {
        anyhow::bail!("{} is a foreign table and a partition: a subset reads only the database's own rows, so branch this database instead", r.get::<_, String>(0));
    }
    let mut rels: HashMap<u32, Rel> = HashMap::new();
    for r in reader.query(RELS_SQL, &[]).await.map_err(pg)? {
        let oid = r.get::<_, i64>(0) as u32;
        rels.insert(oid, Rel { name: r.get(1), sql: r.get(2), partitioned: r.get(3), unit: r.get::<_, i64>(4) as u32, extension: r.get(5) });
    }
    let mut chosen = Chosen { max: limits().rows, ..Default::default() };
    for r in reader.query(LEAVES_SQL, &[]).await.map_err(pg)? {
        chosen.leaves.insert(r.get::<_, i64>(0) as u32, Leaf { sql: r.get(1), columns: r.get(2), ..Default::default() });
    }
    // Each top table's leaves.
    let mut under: HashMap<u32, Vec<u32>> = HashMap::new();
    for oid in chosen.leaves.keys() {
        if let Some(rel) = rels.get(oid) {
            under.entry(rel.unit).or_default().push(*oid);
        }
    }
    let by_name: HashMap<&str, (u32, &Rel)> = rels.iter().map(|(o, r)| (r.name.as_str(), (*o, r))).collect();
    let unit = |name: &str| match by_name.get(name) {
        None => anyhow::bail!("the subset's rules name {name}, which isn't a table of the parent's"),
        Some((oid, rel)) if rel.unit != *oid => anyhow::bail!("the subset's rules name {name}, a partition: name the table it's a partition of"),
        Some((oid, _)) => Ok(*oid),
    };
    for name in rules.tables.keys() {
        unit(name)?;
    }
    // A child's table → the tables its rows come with.
    let mut children: HashMap<u32, HashSet<u32>> = HashMap::new();
    for (child, parents) in &rules.children {
        let c = unit(child)?;
        for p in parents {
            children.entry(c).or_default().insert(unit(p)?);
        }
    }

    // Each table's own rows.
    let mut units: Vec<(u32, &Rel)> = rels.iter().filter(|(o, r)| r.unit == **o).map(|(o, r)| (*o, r)).collect();
    units.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    for (oid, rel) in &units {
        let rule = match rules.tables.get(&rel.name) {
            Some(_) => rules.table(&rel.name),
            None if rel.extension => TableRule::All,
            // A child's rows come with their parents, unless a rule gives it a share too.
            None if children.contains_key(oid) => TableRule::Percent(0.0),
            None => TableRule::Percent(rules.percent),
        };
        let sql = match &rule {
            TableRule::Percent(p) if *p <= 0.0 => continue,
            TableRule::Percent(p) if *p < 100.0 => format!("SELECT tableoid::int8, ctid::text FROM {} TABLESAMPLE BERNOULLI ({p}) REPEATABLE (0)", rel.from()),
            TableRule::Where(cond) => format!("SELECT tableoid::int8, ctid::text FROM {} WHERE ({cond})", rel.from()),
            TableRule::All | TableRule::Percent(_) => {
                for leaf in under.get(oid).into_iter().flatten() {
                    let l = chosen.leaves.get_mut(leaf).expect("a leaf");
                    l.whole = true;
                    let sql = format!("SELECT tableoid::int8, ctid::text FROM ONLY {}", l.sql);
                    keep_found(reader, &sql, None, &mut chosen, true).await.with_context(|| format!("reading {}", rel.name))?;
                }
                continue;
            }
        };
        keep_found(reader, &sql, None, &mut chosen, true).await.with_context(|| format!("{}'s rule, on the parent", rel.name))?;
    }

    // Following the foreign keys until nothing new comes in: up from every kept row, down (to
    // `children`) from rows kept for their own sake. A cursor per key and leaf: only rows found
    // since it last ran.
    let mut fks = Vec::new();
    for r in reader.query(FKS_SQL, &[]).await.map_err(pg)? {
        let (child, parent) = (r.get::<_, i64>(0) as u32, r.get::<_, i64>(1) as u32);
        let fk = ForeignKey { child, parent, child_cols: r.get(2), parent_cols: r.get(3), ops: r.get(4) };
        anyhow::ensure!(fk.ops.len() == fk.child_cols.len() && fk.parent_cols.len() == fk.child_cols.len(), "a foreign key's columns and operators don't pair up in the parent's catalog");
        if rels.contains_key(&child) && rels.contains_key(&parent) {
            fks.push(fk);
        }
    }
    // The relations the database doesn't declare, followed as its foreign keys are, once the
    // catalog says their tables and columns are there and comparable.
    if !relations.is_empty() {
        let input = super::relations::input(relations)?;
        let rows: Vec<String> = reader.query(super::relations::SQL, &[&input]).await.map_err(pg)?.iter().map(|r| r.get(0)).collect();
        for c in super::relations::checked(relations, &rows)? {
            relation_tables(&c, |oid| rels.get(&oid).map(|r| r.unit))?;
            fks.push(ForeignKey { child: c.from_oid, parent: c.to_oid, child_cols: c.from_sql, parent_cols: c.to_sql, ops: c.ops });
        }
    }
    let comes_with = |fk: &ForeignKey| children.get(&rels[&fk.child].unit).is_some_and(|p| p.contains(&rels[&fk.parent].unit));
    for (child, parents) in &rules.children {
        for p in parents {
            let (c, p_oid) = (by_name[child.as_str()].0, by_name[p.as_str()].0);
            anyhow::ensure!(fks.iter().any(|fk| rels[&fk.child].unit == c && rels[&fk.parent].unit == p_oid), "the subset's rules have {child} come with {p}, but no foreign key or relation of {child}'s references {p}");
        }
    }
    // A partitioned table's rows are its top table's partitions' (a key declared on a partition
    // that is itself partitioned reads its siblings' too: rows that only keep more).
    let leaves_of = |rel: u32| -> Vec<u32> { if rels[&rel].partitioned { under.get(&rels[&rel].unit).cloned().unwrap_or_default() } else { vec![rel] } };
    let mut up: HashMap<(usize, u32), usize> = HashMap::new();
    let mut down: HashMap<(usize, u32), usize> = HashMap::new();
    loop {
        let mut moved = false;
        for (i, fk) in fks.iter().enumerate() {
            let (child, parent) = (&rels[&fk.child], &rels[&fk.parent]);
            let what = || format!("following {}'s foreign key to {}, on the parent", child.name, parent.name);
            // Up: the parent rows the child's kept rows reference.
            for leaf in leaves_of(fk.child) {
                let at = up.entry((i, leaf)).or_default();
                let new: Vec<Tid> = chosen.leaves[&leaf].kept[*at..].to_vec();
                *at += new.len();
                let sql = format!(
                    "SELECT p.tableoid::int8, p.ctid::text FROM {} p WHERE EXISTS (SELECT FROM ONLY {} c WHERE c.ctid = ANY ($1::text[]::tid[]) AND {})",
                    parent.from(),
                    chosen.leaves[&leaf].sql,
                    fk.matches()
                );
                for ids in new.chunks(BATCH) {
                    moved |= keep_found(reader, &sql, Some(ids), &mut chosen, false).await.with_context(what)?;
                }
            }
            // Down: the child rows that reference the parent's rows kept for their own sake.
            if !comes_with(fk) {
                continue;
            }
            for leaf in leaves_of(fk.parent) {
                let at = down.entry((i, leaf)).or_default();
                let new: Vec<Tid> = chosen.leaves[&leaf].subjects[*at..].to_vec();
                *at += new.len();
                let sql = format!(
                    "SELECT c.tableoid::int8, c.ctid::text FROM {} c WHERE EXISTS (SELECT FROM ONLY {} p WHERE p.ctid = ANY ($1::text[]::tid[]) AND {})",
                    child.from(),
                    chosen.leaves[&leaf].sql,
                    fk.matches()
                );
                for ids in new.chunks(BATCH) {
                    moved |= keep_found(reader, &sql, Some(ids), &mut chosen, true).await.with_context(what)?;
                }
            }
        }
        if !moved {
            break;
        }
    }

    // The sequences' values, as of the same snapshot.
    let sequences: Vec<(String, i64)> = reader.query(SEQUENCES_SQL, &[]).await.map_err(pg)?.iter().map(|r| (r.get(0), r.get(1))).collect();
    Ok((chosen, sequences))
}

/// The chosen rows into the branch, in one transaction as a replica, then its sequences past
/// the parent's values and the copied rows'.
async fn write(reader: &Client, writer: &Client, chosen: &mut Chosen, sequences: Vec<(String, i64)>, copied: &mut Copied) -> anyhow::Result<()> {
    // Roll's own `COPY`s of the chosen rows run none of the project's code, and a table kept
    // whole can take longer than one statement may: only the deadline bounds them.
    reader.batch_execute("SET LOCAL statement_timeout = 0").await.map_err(pg)?;
    writer.batch_execute("BEGIN; SET LOCAL session_replication_role = replica").await.map_err(pg)?;
    for l in chosen.leaves.values_mut().filter(|l| !l.kept.is_empty() && !l.columns.is_empty()) {
        let cols = l.columns.join(", ");
        let into = format!("COPY {} ({cols}) FROM STDIN (FORMAT binary)", l.sql);
        let name = l.sql.clone();
        let what = || format!("copying {name}");
        if l.whole {
            copied.rows += pipe(reader, writer, &format!("COPY (SELECT {cols} FROM ONLY {}) TO STDOUT (FORMAT binary)", l.sql), &into).await.with_context(what)?;
        } else {
            let mut kept = std::mem::take(&mut l.kept);
            kept.sort_unstable();
            for chunk in kept.chunks(BATCH) {
                let list: Vec<String> = chunk.iter().map(|(b, o)| format!("\"({b},{o})\"")).collect();
                let out = format!("COPY (SELECT {cols} FROM ONLY {} WHERE ctid = ANY ('{{{}}}'::tid[])) TO STDOUT (FORMAT binary)", l.sql, list.join(","));
                copied.rows += pipe(reader, writer, &out, &into).await.with_context(what)?;
            }
        }
        copied.tables += 1;
    }
    reader.batch_execute("COMMIT").await.map_err(pg)?;

    let mut value: BTreeMap<String, i64> = sequences.into_iter().collect();
    for r in writer.query(OWNED_SQL, &[]).await.map_err(pg)? {
        let (seq, table, column, ascending): (String, String, String, bool) = (r.get(0), r.get(1), r.get(2), r.get(3));
        let agg = if ascending { "max" } else { "min" };
        let edge: Option<i64> = writer.query_one(&format!("SELECT pg_catalog.{agg}({column})::int8 FROM {table}"), &[]).await.map_err(|e| rows_error(&e)).with_context(|| format!("reading {table}'s {column}"))?.get(0);
        if let Some(edge) = edge {
            let v = value.entry(seq).or_insert(edge);
            *v = if ascending { (*v).max(edge) } else { (*v).min(edge) };
        }
    }
    for (seq, v) in &value {
        writer
            .execute(
                "SELECT pg_catalog.setval(q.seqrelid, GREATEST(q.seqmin, LEAST(q.seqmax, $2::int8)), true) FROM pg_catalog.pg_sequence q WHERE q.seqrelid = pg_catalog.to_regclass($1)",
                &[seq, v],
            )
            .await
            .map_err(pg)
            .with_context(|| format!("setting {seq}"))?;
    }
    writer.batch_execute("COMMIT").await.map_err(pg)?;
    Ok(())
}

/// Each row a statement on the parent finds, `(tableoid, ctid)`, kept (`subject`: for its own
/// sake) as it streams in; `ids` is its `$1`, as a `ctid` list. Whether any is new.
async fn keep_found(reader: &Client, sql: &str, ids: Option<&[Tid]>, chosen: &mut Chosen, subject: bool) -> anyhow::Result<bool> {
    let list: Option<Vec<String>> = ids.map(|ids| ids.iter().map(|(b, o)| format!("({b},{o})")).collect());
    let params: Vec<&(dyn ToSql + Sync)> = list.iter().map(|l| l as &(dyn ToSql + Sync)).collect();
    let rows = reader.query_raw(sql, params).await.map_err(|e| read_error(&e))?;
    futures::pin_mut!(rows);
    let mut moved = false;
    while let Some(r) = rows.next().await {
        let r = r.map_err(|e| read_error(&e))?;
        moved |= chosen.keep(r.get::<_, i64>(0) as u32, tid(r.get(1))?, subject)?;
    }
    Ok(moved)
}

/// One `COPY … TO STDOUT` on the parent streamed into one `COPY … FROM STDIN` on the branch: the
/// rows written.
async fn pipe(reader: &Client, writer: &Client, out: &str, into: &str) -> anyhow::Result<u64> {
    let source = reader.copy_out(out).await.map_err(|e| rows_error(&e))?;
    let sink = writer.copy_in::<_, bytes::Bytes>(into).await.map_err(|e| rows_error(&e))?;
    futures::pin_mut!(source, sink);
    while let Some(chunk) = source.next().await {
        sink.send(chunk.map_err(|e| rows_error(&e))?).await.map_err(|e| rows_error(&e))?;
    }
    sink.finish().await.map_err(|e| rows_error(&e))
}

/// `"(12,3)"`, a `ctid` as text.
fn tid(text: String) -> anyhow::Result<Tid> {
    let bad = || anyhow::anyhow!("{text:?} isn't a ctid");
    let (b, o) = text.trim_start_matches('(').trim_end_matches(')').split_once(',').ok_or_else(bad)?;
    Ok((b.parse().map_err(|_| bad())?, o.parse().map_err(|_| bad())?))
}

/// `uri` (a branch's connection string, with a login or none) signed in as `login` instead.
fn as_role(uri: &str, login: &Login) -> anyhow::Result<String> {
    let mut u = url::Url::parse(uri).map_err(|_| anyhow::anyhow!("a branch's connection string isn't a URL"))?;
    u.set_username(&login.role).map_err(|_| anyhow::anyhow!("a branch's connection string takes no user"))?;
    u.set_password(Some(&login.password)).map_err(|_| anyhow::anyhow!("a branch's connection string takes no password"))?;
    Ok(u.to_string())
}

/// A session from a connection string pg-control handed out (TLS where it says `sslmode=require`),
/// pinned at connect ([`catalog_only`] for Postgres `pg_version`, after the string's own options,
/// which name the endpoint).
async fn connect(uri: &str, pg_version: u32) -> anyhow::Result<Client> {
    // Never the string in an error: it holds a password.
    let mut config: tokio_postgres::Config = uri.parse().map_err(|_| anyhow::anyhow!("a connection string pg-control handed out doesn't parse"))?;
    let options = match config.get_options().filter(|o| !o.trim().is_empty()) {
        Some(o) => format!("{o} {}", catalog_only(pg_version)),
        None => catalog_only(pg_version).to_string(),
    };
    config.options(&options);
    if config.get_ssl_mode() == SslMode::Disable {
        let (client, conn) = config.connect(tokio_postgres::NoTls).await.map_err(pg)?;
        tokio::spawn(conn);
        return Ok(client);
    }
    let tls = tokio_postgres_rustls::MakeRustlsConnect::new(crate::secrets::outside::tls_config(None).map_err(|e| anyhow::anyhow!(e))?);
    let (client, conn) = config.connect(tls).await.map_err(pg)?;
    tokio::spawn(conn);
    Ok(client)
}

/// A statement over rows failed: its SQLSTATE only. Postgres's message can carry a row's values
/// (`invalid input syntax for type integer: "…"`), and the error reaches the preview's viewers.
fn rows_error(e: &tokio_postgres::Error) -> anyhow::Error {
    match e.code() {
        Some(code) => anyhow::anyhow!("SQLSTATE {}", code.code()),
        None => anyhow::anyhow!("{e}"),
    }
}

/// [`rows_error`] for the reading role's statements, where a statement canceled
/// (`query_canceled`) most likely ran past [`Limits::statement`].
fn read_error(e: &tokio_postgres::Error) -> anyhow::Error {
    match e.code() {
        Some(c) if *c == tokio_postgres::error::SqlState::QUERY_CANCELED => anyhow::anyhow!(
            "SQLSTATE {}: canceled, as a statement reading the parent runs for at most {}: give the rule a cheaper condition, index the foreign key it follows, or branch this database instead",
            c.code(),
            human(limits().statement)
        ),
        _ => rows_error(e),
    }
}

/// Postgres's own message (never a connection string), for statements over the catalog only.
fn pg(e: tokio_postgres::Error) -> anyhow::Error {
    anyhow::anyhow!(e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string()))
}
