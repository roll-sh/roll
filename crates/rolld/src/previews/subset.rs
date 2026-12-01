//! A Postgres preview branch's `subset` mode (Tonic's and Neosync's subsetting): a structure-only
//! branch (pg-control's `schema_only`), then the rows the project's rules choose, copied in from
//! the parent with every foreign key holding.
//!
//! The rows are chosen on the parent, in one `REPEATABLE READ READ ONLY` transaction (one
//! snapshot, so a row and the rows it references are read as of one moment), by a login role
//! made for this one subset that holds only `pg_read_all_data` and `BYPASSRLS` (row security
//! would hide rows a kept row references). A `WHERE` from the rules, and any function or operator
//! it or a foreign key's comparison reaches, runs with that role's rights only: a function that
//! does `RESET ROLE` stays that role, and it can write nothing. Nothing is made on the parent but
//! that role (dropped after; stale ones past their `VALID UNTIL` with the next subset).
//!
//! Each table's own rows are its rule's (`all`, a share sampled with `TABLESAMPLE BERNOULLI`, a
//! `WHERE`), and a table without one gets the default share (none, for one in `children`).
//! Then, until nothing new comes in: every row a kept row references is kept (up its foreign
//! keys to the roots), and for a table in `children` its rows that reference a row of the
//! tables named there kept for its own sake (a table's share, or a child of one) are kept for
//! their own sake too. Rows are known by `(tableoid, ctid)`, which
//! is stable within the snapshot, so a table needs no primary key. Only the rows found new since
//! a foreign key was last followed are followed again.
//!
//! The rows go to the branch with binary `COPY`, table by table straight from the parent's
//! session to the branch's, through rolld: nothing else of the parent is read or copied. The
//! branch is written as the project's superuser (the tables are the branch's role's, and a
//! session with no triggers needs a superuser) under the rules for roll's own SQL there:
//! pg-control's take-back first, only the catalog's names, `session_replication_role = replica`
//! (no ordinary trigger, no foreign key check: the rows are whole already, in any order), every
//! `ENABLE ALWAYS` or `ENABLE REPLICA` trigger of a written table switched off and put back as it
//! was, and a table whose rows would make Postgres evaluate a function no superuser owns (a
//! CHECK, an index's expression, a generated column, a domain, a partition key) refused, naming
//! it, before anything is written. It's one transaction: a subset that fails leaves the branch
//! as structure only. Sequences are set past both the parent's values and the copied rows'.
//!
//! Partitioned tables are a table: their rule is their partitions' (each partition's rows are
//! read and written as its own). Extensions' tables are copied whole unless a rule says
//! otherwise (reference data an extension loads). Materialized views that are populated on the
//! parent are refreshed (as their owner, as masking does). Refused, saying so: a database that
//! holds large objects (nothing says which rows point at one), and a partitioned table with a
//! foreign table among its partitions.

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use roll_previews::settings::{SubsetRule, TableRule};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use tokio_postgres::Client;
use tokio_postgres::config::SslMode;

use super::{Api, seg};

/// What a subset copied.
#[derive(Debug, Default)]
pub struct Copied {
    pub rows: u64,
    pub tables: usize,
    /// Choosing the rows on the parent, and copying them (sequences and views included).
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

impl Leaf {
    fn keep(&mut self, t: Tid, subject: bool) -> bool {
        let new = self.seen.insert(t);
        if new {
            self.kept.push(t);
        }
        if subject && self.own.insert(t) {
            self.subjects.push(t);
        }
        new
    }
}

#[derive(Debug)]
struct ForeignKey {
    child: u32,
    parent: u32,
    child_cols: Vec<String>,
    parent_cols: Vec<String>,
}

/// How many row ids one query carries.
const BATCH: usize = 20_000;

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

/// Foreign keys as declared (a partition's copies of its table's left out), with their columns.
const FKS_SQL: &str = r"
SELECT k.conrelid::int8, k.confrelid::int8,
       ARRAY(SELECT format('%I', a.attname) FROM unnest(k.conkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.conrelid AND a.attnum = u.n ORDER BY u.i),
       ARRAY(SELECT format('%I', a.attname) FROM unnest(k.confkey) WITH ORDINALITY AS u (n, i) JOIN pg_attribute a ON a.attrelid = k.confrelid AND a.attnum = u.n ORDER BY u.i)
  FROM pg_constraint k WHERE k.contype = 'f' AND k.conparentid = 0";

/// The parent's sequences with a value, `(name, last value)`.
const SEQUENCES_SQL: &str = r"
SELECT format('%I.%I', schemaname, sequencename), last_value FROM pg_sequences
 WHERE last_value IS NOT NULL AND schemaname NOT IN ('pg_catalog', 'information_schema') AND schemaname NOT LIKE 'pg\_%'";

/// The parent's populated materialized views.
const MATVIEWS_SQL: &str = r"
SELECT format('%I.%I', schemaname, matviewname) FROM pg_matviews
 WHERE ispopulated AND schemaname NOT IN ('pg_catalog', 'information_schema') AND schemaname NOT LIKE 'pg\_%' ORDER BY 1";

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

/// Copy the rows `rules` choose from the parent branch (`from`: its endpoint id and superuser
/// connection string) into its structure-only branch (`to`: its superuser connection string).
pub async fn copy(api: &Api, from: (&str, &str), to: &str, rules: &SubsetRule) -> anyhow::Result<Copied> {
    let (from_ep, from_uri) = from;
    // A login of its own on the parent for this subset: reads only, past row security, for an
    // hour at most. The parent's stale ones go first.
    let role = pg_control::ids::new_id("roll_subset");
    let password = pg_control::ids::new_password();
    let until = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let query = format!("/v1/endpoints/{}/query", seg(from_ep));
    let made = format!(
        "{no_triggers}DO $roll$ DECLARE r record; BEGIN FOR r IN SELECT rolname FROM pg_catalog.pg_roles WHERE rolname LIKE 'roll\\_subset\\_%' AND rolvaliduntil < now() LOOP \
           EXECUTE pg_catalog.format('DROP ROLE %I', r.rolname); END LOOP; END $roll$; \
         CREATE ROLE {role} LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION BYPASSRLS CONNECTION LIMIT 1 PASSWORD '{verifier}' VALID UNTIL '{until}' IN ROLE pg_read_all_data; \
         ALTER ROLE {role} SET default_transaction_read_only = on; ALTER ROLE {role} SET idle_in_transaction_session_timeout = '5min'",
        no_triggers = pg_control::roles::NO_TRIGGERS,
        verifier = pg_control::roles::scram_verifier(&password),
    );
    api.post(&query, json!({ "sql": made })).await.context("making the subset's reading role on the parent")?;
    let out = async {
        let reader = connect(&as_role(from_uri, &role, &password)?).await.context("reading the parent")?;
        let writer = connect(to).await.context("writing the branch")?;
        copy_between(&reader, &writer, rules).await
    }
    .await;
    // Its session is over (the clients are dropped): the role goes, best effort (one left
    // behind can't log in after its hour, and the next subset drops it).
    let _ = api.post(&query, json!({ "sql": format!("{}DROP ROLE IF EXISTS {role}", pg_control::roles::NO_TRIGGERS) })).await;
    out
}

/// [`copy`] between a session on the parent that can only read (`reader`) and the branch's
/// superuser's (`writer`).
pub async fn copy_between(reader: &Client, writer: &Client, rules: &SubsetRule) -> anyhow::Result<Copied> {
    let started = std::time::Instant::now();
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
    let mut leaves: BTreeMap<u32, Leaf> = BTreeMap::new();
    for r in reader.query(LEAVES_SQL, &[]).await.map_err(pg)? {
        leaves.insert(r.get::<_, i64>(0) as u32, Leaf { sql: r.get(1), columns: r.get(2), ..Default::default() });
    }
    // Each top table's leaves.
    let mut under: HashMap<u32, Vec<u32>> = HashMap::new();
    for oid in leaves.keys() {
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
                    let l = leaves.get_mut(leaf).expect("a leaf");
                    l.whole = true;
                    for r in reader.query(&format!("SELECT ctid::text FROM ONLY {}", l.sql), &[]).await.map_err(pg)? {
                        l.keep(tid(r.get(0))?, true);
                    }
                }
                continue;
            }
        };
        let rows = reader.query(&sql, &[]).await.map_err(|e| anyhow::anyhow!("{}'s rule: {}", rel.name, pg_text(&e)))?;
        for r in rows {
            if let Some(l) = leaves.get_mut(&(r.get::<_, i64>(0) as u32)) {
                l.keep(tid(r.get(1))?, true);
            }
        }
    }

    // Following the foreign keys until nothing new comes in: up from every kept row, down (to
    // `children`) from rows kept for their own sake. A cursor per key and leaf: only rows found
    // since it last ran.
    let mut fks = Vec::new();
    for r in reader.query(FKS_SQL, &[]).await.map_err(pg)? {
        let (child, parent) = (r.get::<_, i64>(0) as u32, r.get::<_, i64>(1) as u32);
        if rels.contains_key(&child) && rels.contains_key(&parent) {
            fks.push(ForeignKey { child, parent, child_cols: r.get(2), parent_cols: r.get(3) });
        }
    }
    let comes_with = |fk: &ForeignKey| children.get(&rels[&fk.child].unit).is_some_and(|p| p.contains(&rels[&fk.parent].unit));
    for (child, parents) in &rules.children {
        for p in parents {
            let (c, p_oid) = (by_name[child.as_str()].0, by_name[p.as_str()].0);
            anyhow::ensure!(fks.iter().any(|fk| rels[&fk.child].unit == c && rels[&fk.parent].unit == p_oid), "the subset's rules have {child} come with {p}, but no foreign key of {child}'s references {p}");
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
            // Up: the parent rows the child's kept rows reference.
            for leaf in leaves_of(fk.child) {
                let at = up.entry((i, leaf)).or_default();
                let new: Vec<Tid> = leaves[&leaf].kept[*at..].to_vec();
                *at += new.len();
                let pc: Vec<String> = fk.parent_cols.iter().map(|c| format!("p.{c}")).collect();
                let cc: Vec<String> = fk.child_cols.iter().map(|c| format!("c.{c}")).collect();
                let sql = format!(
                    "SELECT p.tableoid::int8, p.ctid::text FROM {} p WHERE ({}) IN (SELECT {} FROM ONLY {} c WHERE c.ctid = ANY ($1::text[]::tid[]))",
                    parent.from(), pc.join(", "), cc.join(", "), leaves[&leaf].sql
                );
                moved |= follow(reader, &sql, &new, &mut leaves, false).await?;
            }
            // Down: the child rows that reference the parent's rows kept for their own sake.
            if !comes_with(fk) {
                continue;
            }
            for leaf in leaves_of(fk.parent) {
                let at = down.entry((i, leaf)).or_default();
                let new: Vec<Tid> = leaves[&leaf].subjects[*at..].to_vec();
                *at += new.len();
                let pc: Vec<String> = fk.parent_cols.iter().map(|c| format!("p.{c}")).collect();
                let cc: Vec<String> = fk.child_cols.iter().map(|c| format!("c.{c}")).collect();
                let sql = format!(
                    "SELECT c.tableoid::int8, c.ctid::text FROM {} c WHERE ({}) IN (SELECT {} FROM ONLY {} p WHERE p.ctid = ANY ($1::text[]::tid[]))",
                    child.from(), cc.join(", "), pc.join(", "), leaves[&leaf].sql
                );
                moved |= follow(reader, &sql, &new, &mut leaves, true).await?;
            }
        }
        if !moved {
            break;
        }
    }

    // The sequences' values and the populated materialized views, as of the same snapshot.
    let sequences: Vec<(String, i64)> = reader.query(SEQUENCES_SQL, &[]).await.map_err(pg)?.iter().map(|r| (r.get(0), r.get(1))).collect();
    let matviews: Vec<String> = reader.query(MATVIEWS_SQL, &[]).await.map_err(pg)?.iter().map(|r| r.get(0)).collect();

    let chose = std::time::Instant::now();
    // The branch: roll's own session there, then one transaction.
    writer.batch_execute(pg_control::roles::TAKE_BACK).await.map_err(|e| anyhow::anyhow!("pinning roll's session on the branch: {}", pg_text(&e)))?;
    writer.batch_execute("BEGIN").await.map_err(pg)?;
    let written: Vec<String> = leaves.values().filter(|l| !l.kept.is_empty() && !l.columns.is_empty()).map(|l| l.sql.clone()).collect();
    if let Some(r) = writer.query_opt(OWNER_CODE_SQL, &[&written]).await.map_err(pg)? {
        let (what, f, owner): (String, String, String) = (r.get(0), r.get(1), r.get(2));
        anyhow::bail!(
            "a subset is written as the superuser, and writing its rows would run the database's own code: {what} calls {f}, which {owner} owns, and no superuser does. Make the function a superuser's, or branch this database instead"
        );
    }
    let live: Vec<(String, String, String)> = writer.query(LIVE_TRIGGERS_SQL, &[&written]).await.map_err(pg)?.iter().map(|r| (r.get(0), r.get(1), r.get(2))).collect();
    for (table, trigger, _) in &live {
        writer.batch_execute(&format!("ALTER TABLE ONLY {table} DISABLE TRIGGER {trigger}")).await.map_err(pg)?;
    }
    let mut copied = Copied { chose_ms: (chose - started).as_millis(), ..Default::default() };
    for l in leaves.values().filter(|l| !l.kept.is_empty() && !l.columns.is_empty()) {
        let cols = l.columns.join(", ");
        let into = format!("COPY {} ({cols}) FROM STDIN (FORMAT binary)", l.sql);
        if l.whole {
            copied.rows += pipe(reader, writer, &format!("COPY (SELECT {cols} FROM ONLY {}) TO STDOUT (FORMAT binary)", l.sql), &into).await.with_context(|| format!("copying {}", l.sql))?;
        } else {
            let mut kept = l.kept.clone();
            kept.sort_unstable();
            for chunk in kept.chunks(BATCH) {
                let list: Vec<String> = chunk.iter().map(|(b, o)| format!("\"({b},{o})\"")).collect();
                let out = format!("COPY (SELECT {cols} FROM ONLY {} WHERE ctid = ANY ('{{{}}}'::tid[])) TO STDOUT (FORMAT binary)", l.sql, list.join(","));
                copied.rows += pipe(reader, writer, &out, &into).await.with_context(|| format!("copying {}", l.sql))?;
            }
        }
        copied.tables += 1;
    }
    reader.batch_execute("COMMIT").await.map_err(pg)?;

    // Sequences past the parent's values and the copied rows'.
    let mut value: BTreeMap<String, i64> = sequences.into_iter().collect();
    for r in writer.query(OWNED_SQL, &[]).await.map_err(pg)? {
        let (seq, table, column, ascending): (String, String, String, bool) = (r.get(0), r.get(1), r.get(2), r.get(3));
        let agg = if ascending { "max" } else { "min" };
        let edge: Option<i64> = writer.query_one(&format!("SELECT pg_catalog.{agg}({column})::int8 FROM {table}"), &[]).await.map_err(pg)?.get(0);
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
            .map_err(pg)?;
    }
    for (table, trigger, how) in &live {
        let how = if how == "A" { "ENABLE ALWAYS" } else { "ENABLE REPLICA" };
        writer.batch_execute(&format!("ALTER TABLE ONLY {table} {how} TRIGGER {trigger}")).await.map_err(pg)?;
    }
    writer.batch_execute("COMMIT").await.map_err(pg)?;
    // A materialized view refreshes as its owner (the branch's role), never as the superuser.
    for v in &matviews {
        writer.batch_execute(&format!("REFRESH MATERIALIZED VIEW {v}")).await.map_err(|e| anyhow::anyhow!("refreshing {v}: {}", pg_text(&e)))?;
    }
    copied.copied_ms = chose.elapsed().as_millis();
    Ok(copied)
}

/// Run a follow query over `ids` in batches; the rows it finds are kept (`subject`: for their own
/// sake). Whether any is new.
async fn follow(reader: &Client, sql: &str, ids: &[Tid], leaves: &mut BTreeMap<u32, Leaf>, subject: bool) -> anyhow::Result<bool> {
    let mut moved = false;
    for chunk in ids.chunks(BATCH) {
        let list: Vec<String> = chunk.iter().map(|(b, o)| format!("({b},{o})")).collect();
        for r in reader.query(sql, &[&list]).await.map_err(pg)? {
            if let Some(l) = leaves.get_mut(&(r.get::<_, i64>(0) as u32)) {
                let before = l.subjects.len();
                moved |= l.keep(tid(r.get(1))?, subject) || l.subjects.len() != before;
            }
        }
    }
    Ok(moved)
}

/// One `COPY … TO STDOUT` on the parent streamed into one `COPY … FROM STDIN` on the branch: the
/// rows written.
async fn pipe(reader: &Client, writer: &Client, out: &str, into: &str) -> anyhow::Result<u64> {
    let source = reader.copy_out(out).await.map_err(pg)?;
    let sink = writer.copy_in::<_, bytes::Bytes>(into).await.map_err(pg)?;
    futures::pin_mut!(source, sink);
    while let Some(chunk) = source.next().await {
        sink.send(chunk.map_err(pg)?).await.map_err(pg)?;
    }
    sink.finish().await.map_err(pg)
}

/// `"(12,3)"`, a `ctid` as text.
fn tid(text: String) -> anyhow::Result<Tid> {
    let bad = || anyhow::anyhow!("{text:?} isn't a ctid");
    let (b, o) = text.trim_start_matches('(').trim_end_matches(')').split_once(',').ok_or_else(bad)?;
    Ok((b.parse().map_err(|_| bad())?, o.parse().map_err(|_| bad())?))
}

/// `uri` (a branch's superuser connection string) signed in as `role` instead.
fn as_role(uri: &str, role: &str, password: &str) -> anyhow::Result<String> {
    let mut u = url::Url::parse(uri).map_err(|_| anyhow::anyhow!("the parent's connection string isn't a URL"))?;
    u.set_username(role).map_err(|_| anyhow::anyhow!("the parent's connection string takes no user"))?;
    u.set_password(Some(password)).map_err(|_| anyhow::anyhow!("the parent's connection string takes no password"))?;
    Ok(u.to_string())
}

/// A session from a connection string pg-control handed out (TLS where it says `sslmode=require`).
pub(crate) async fn connect(uri: &str) -> anyhow::Result<Client> {
    // Never the string in an error: it holds a password.
    let config: tokio_postgres::Config = uri.parse().map_err(|_| anyhow::anyhow!("a connection string pg-control handed out doesn't parse"))?;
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

/// Postgres's own message (never a connection string).
fn pg_text(e: &tokio_postgres::Error) -> String {
    e.as_db_error().map_or_else(|| e.to_string(), |d| d.message().to_string())
}

fn pg(e: tokio_postgres::Error) -> anyhow::Error {
    anyhow::anyhow!(pg_text(&e))
}
