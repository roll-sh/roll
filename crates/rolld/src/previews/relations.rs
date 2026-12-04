//! Relations the database doesn't declare (`roll_previews::settings::Relation`: an ORM's keys,
//! with no foreign key constraint; Tonic's and Neosync's virtual foreign keys) as a database's
//! catalog has their columns, before a subset follows one or masking carries a key's rule along
//! one. Read from the catalog alone, with only the catalog's names in reach: by the subset's
//! reading role in its snapshot (pinned as `subset.rs` says), and on a branch being masked as the
//! superuser ([`super::Su`], `NO_TRIGGERS`), as its foreign keys are.
//!
//! Each pair of columns is compared with its key's type's own equality, as Postgres picks a
//! foreign key's (`conpfeqop`): the key's type's default B-tree operator class (one its type is
//! binary-coercible to, or the polymorphic one of an array, enum or range), and in that class's
//! family the equality taking the key's type then the referencing column's (or the key's own
//! twice where the referencing column's type is binary-coercible to it). A relation naming a
//! table or a column the database doesn't have, or two types with no such equality, is an error
//! naming the relation.

use roll_previews::settings::{Relation, RelationSide};

/// A relation as the catalog has it.
#[derive(Debug)]
pub(super) struct Checked {
    /// As the settings write it, for errors.
    pub relation: String,
    pub from: RelationSide,
    pub to: RelationSide,
    pub from_oid: u32,
    pub to_oid: u32,
    /// `from`'s and `to`'s columns, quoted.
    pub from_sql: Vec<String>,
    pub to_sql: Vec<String>,
    /// Pair by pair: the equality, `OPERATOR(schema.op)`, taking `to`'s column first.
    pub ops: Vec<String>,
    /// Pair by pair: both columns are one type, whose equality is byte equality (as
    /// `data.rs`'s `byte_equal_sql` says of a key's index).
    pub byte_equal: Vec<bool>,
    /// `to`'s table, then each table it's a partition or child of, upward.
    pub references: Vec<(String, String)>,
}

impl Checked {
    /// The relation as masking carries a key's rule along it: a key `ON UPDATE NO ACTION` that
    /// nothing enforces.
    pub fn foreign_key(&self) -> roll_previews::mask::ForeignKey {
        roll_previews::mask::ForeignKey {
            name: self.relation.clone(),
            table: (self.from.schema.clone(), self.from.table.clone()),
            columns: self.from.columns.clone(),
            references: self.references.clone(),
            referenced: self.to.columns.clone(),
            byte_equal: self.byte_equal.clone(),
            on_update: roll_previews::mask::OnUpdate::NoAction,
            enforced: false,
            relation: true,
        }
    }
}

/// What [`SQL`] reads, as a JSON array of pairs: `[{r, n, fs, ft, fc, ts, tt, tc}]` (the
/// relation's index, the pair's, and each side's schema, table and column).
pub(super) fn input(relations: &[Relation]) -> anyhow::Result<String> {
    let mut pairs = Vec::new();
    for (r, rel) in relations.iter().enumerate() {
        let (from, to) = rel.sides().map_err(|e| anyhow::anyhow!("relations: {e}"))?;
        for (n, (fc, tc)) in from.columns.iter().zip(&to.columns).enumerate() {
            pairs.push(serde_json::json!({ "r": r, "n": n, "fs": from.schema, "ft": from.table, "fc": fc, "ts": to.schema, "tt": to.table, "tc": tc }));
        }
    }
    Ok(serde_json::Value::Array(pairs).to_string())
}

/// [`SQL`] with its input inline (hex, so no quoting or `standard_conforming_strings` reaches
/// it), as the superuser ([`super::NO_TRIGGERS`]) for at most 10 s.
pub(super) fn sql_inline(input: &str) -> String {
    format!("{}SET statement_timeout = '10s'; {}", pg_control::roles::NO_TRIGGERS, inline(SQL, input))
}

/// `sql` with its JSON input (`$1::text::pg_catalog.json`) inline, as hex, so no quoting or
/// `standard_conforming_strings` reaches it.
pub(super) fn inline(sql: &str, input: &str) -> String {
    let hex: String = input.bytes().map(|b| format!("{b:02x}")).collect();
    let at = format!("pg_catalog.convert_from(pg_catalog.decode('{hex}', 'hex'), 'UTF8')::pg_catalog.json");
    sql.replace("$1::text::pg_catalog.json", &at)
}

/// One JSON object per pair of [`input`]'s (`$1`), in its order: each side's table (its oid,
/// null where there's no such plain or partitioned table), column (null where it has none),
/// type, the pair's equality (null where there's none) and whether it's byte equality, and the
/// tables the key's is under.
pub(super) const SQL: &str = r"
WITH RECURSIVE i AS (
  SELECT (x ->> 'r')::int AS r, (x ->> 'n')::int AS n, x FROM pg_catalog.json_array_elements($1::text::pg_catalog.json) AS x),
t AS (
  SELECT i.r, i.n, i.x,
         (SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace s ON s.oid = c.relnamespace
           WHERE s.nspname = i.x ->> 'fs' AND c.relname = i.x ->> 'ft' AND c.relkind IN ('r', 'p')) AS fr,
         (SELECT c.oid FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace s ON s.oid = c.relnamespace
           WHERE s.nspname = i.x ->> 'ts' AND c.relname = i.x ->> 'tt' AND c.relkind IN ('r', 'p')) AS tr
    FROM i),
a AS (
  SELECT t.r, t.n, t.fr, t.tr, fa.attname AS fc, ta.attname AS tc, fa.atttypid AS fty, fa.atttypmod AS fmod, ta.atttypid AS tty, ta.atttypmod AS tmod, ta.attcollation AS tcoll
    FROM t LEFT JOIN pg_catalog.pg_attribute fa ON fa.attrelid = t.fr AND fa.attname = t.x ->> 'fc' AND fa.attnum > 0 AND NOT fa.attisdropped
           LEFT JOIN pg_catalog.pg_attribute ta ON ta.attrelid = t.tr AND ta.attname = t.x ->> 'tc' AND ta.attnum > 0 AND NOT ta.attisdropped),
base (typ, b) AS (
  SELECT u.ty, u.ty FROM (SELECT fty FROM a UNION SELECT tty FROM a) AS u (ty) WHERE u.ty IS NOT NULL
  UNION SELECT base.typ, y.typbasetype FROM base JOIN pg_catalog.pg_type y ON y.oid = base.b WHERE y.typtype = 'd'),
bt AS (SELECT base.typ, base.b FROM base JOIN pg_catalog.pg_type y ON y.oid = base.b WHERE y.typtype <> 'd'),
k AS (
  SELECT a.*, fb.b AS fb, tb.b AS tb,
         (SELECT oc.oid FROM pg_catalog.pg_opclass oc JOIN pg_catalog.pg_am am ON am.oid = oc.opcmethod JOIN pg_catalog.pg_type y ON y.oid = tb.b
           WHERE am.amname = 'btree' AND oc.opcdefault
             AND (oc.opcintype = tb.b
                  OR EXISTS (SELECT 1 FROM pg_catalog.pg_cast c WHERE c.castsource = tb.b AND c.casttarget = oc.opcintype AND c.castmethod = 'b')
                  OR (oc.opcintype = 'pg_catalog.anyarray'::pg_catalog.regtype AND y.typcategory = 'A')
                  OR (oc.opcintype = 'pg_catalog.anyenum'::pg_catalog.regtype AND y.typtype = 'e')
                  OR (oc.opcintype = 'pg_catalog.anyrange'::pg_catalog.regtype AND y.typtype = 'r')
                  OR (oc.opcintype = 'pg_catalog.anymultirange'::pg_catalog.regtype AND y.typtype = 'm'))
           ORDER BY oc.opcintype = tb.b DESC, oc.oid LIMIT 1) AS opc
    FROM a LEFT JOIN bt fb ON fb.typ = a.fty LEFT JOIN bt tb ON tb.typ = a.tty)
SELECT pg_catalog.json_build_object(
  'r', k.r, 'n', k.n, 'from', k.fr::pg_catalog.int8, 'to', k.tr::pg_catalog.int8,
  'fq', pg_catalog.quote_ident(k.fc), 'tq', pg_catalog.quote_ident(k.tc),
  'ftype', pg_catalog.format_type(k.fty, k.fmod), 'ttype', pg_catalog.format_type(k.tty, k.tmod),
  'op', (SELECT pg_catalog.format('OPERATOR(%I.%s)', s.nspname, o.oprname)
           FROM pg_catalog.pg_opclass oc JOIN pg_catalog.pg_amop ao ON ao.amopfamily = oc.opcfamily
           JOIN pg_catalog.pg_operator o ON o.oid = ao.amopopr JOIN pg_catalog.pg_namespace s ON s.oid = o.oprnamespace
          WHERE oc.oid = k.opc AND ao.amopstrategy = 3 AND ao.amoplefttype = oc.opcintype
            AND (ao.amoprighttype = k.fb
                 OR (ao.amoprighttype = oc.opcintype
                     AND (k.fb = k.tb OR k.fb = oc.opcintype
                          OR EXISTS (SELECT 1 FROM pg_catalog.pg_cast c WHERE c.castsource = k.fb AND c.casttarget = oc.opcintype AND c.castmethod = 'b'))))
          ORDER BY ao.amoprighttype = k.fb DESC LIMIT 1),
  'byte_equal', COALESCE(k.fty = k.tty AND (
      SELECT ap.amproc = 'pg_catalog.btequalimage'::pg_catalog.regproc OR (ap.amproc = 'pg_catalog.btvarstrequalimage'::pg_catalog.regproc AND co.collisdeterministic)
        FROM pg_catalog.pg_opclass oc JOIN pg_catalog.pg_amproc ap ON ap.amprocfamily = oc.opcfamily AND ap.amproclefttype = oc.opcintype AND ap.amprocrighttype = oc.opcintype AND ap.amprocnum = 4
        LEFT JOIN pg_catalog.pg_collation co ON co.oid = k.tcoll
       WHERE oc.oid = k.opc), false),
  'references', ARRAY(WITH RECURSIVE up (rel, depth) AS (SELECT k.tr, 0 WHERE k.tr IS NOT NULL UNION SELECT h.inhparent, up.depth + 1 FROM up JOIN pg_catalog.pg_inherits h ON h.inhrelid = up.rel)
                      SELECT pg_catalog.json_build_array(us.nspname, uc.relname) FROM up JOIN pg_catalog.pg_class uc ON uc.oid = up.rel
                        JOIN pg_catalog.pg_namespace us ON us.oid = uc.relnamespace ORDER BY up.depth, uc.oid))::text
  FROM k ORDER BY k.r, k.n";

/// One row of [`SQL`].
#[derive(serde::Deserialize)]
struct Pair {
    r: usize,
    from: Option<i64>,
    to: Option<i64>,
    fq: Option<String>,
    tq: Option<String>,
    ftype: Option<String>,
    ttype: Option<String>,
    op: Option<String>,
    byte_equal: bool,
    references: Vec<(String, String)>,
}

/// `relations` checked against [`SQL`]'s rows (each a JSON text): every one as the catalog has
/// it, or an error naming the first that names what isn't there or can't be compared.
pub(super) fn checked(relations: &[Relation], rows: &[String]) -> anyhow::Result<Vec<Checked>> {
    let pairs: Vec<Pair> = rows.iter().map(|r| serde_json::from_str(r)).collect::<Result<_, _>>().map_err(|e| anyhow::anyhow!("a relation as the catalog has it: {e}"))?;
    let mut out = Vec::with_capacity(relations.len());
    for (i, rel) in relations.iter().enumerate() {
        let (from, to) = rel.sides().map_err(|e| anyhow::anyhow!("relations: {e}"))?;
        let mine: Vec<&Pair> = pairs.iter().filter(|p| p.r == i).collect();
        anyhow::ensure!(mine.len() == from.columns.len(), "relation {rel}: the catalog's answer doesn't pair up with its columns");
        let (from_oid, to_oid) = match (mine[0].from, mine[0].to) {
            (None, _) => anyhow::bail!("relation {rel}: the database has no table {}", from.name()),
            (_, None) => anyhow::bail!("relation {rel}: the database has no table {}", to.name()),
            (Some(f), Some(t)) => (f as u32, t as u32),
        };
        let mut c = Checked { relation: rel.to_string(), from_oid, to_oid, from_sql: vec![], to_sql: vec![], ops: vec![], byte_equal: vec![], references: mine[0].references.clone(), from: from.clone(), to: to.clone() };
        for (p, (fc, tc)) in mine.iter().zip(from.columns.iter().zip(&to.columns)) {
            let (Some(fq), Some(ftype)) = (&p.fq, &p.ftype) else { anyhow::bail!("relation {rel}: {} has no column {fc}", from.name()) };
            let (Some(tq), Some(ttype)) = (&p.tq, &p.ttype) else { anyhow::bail!("relation {rel}: {} has no column {tc}", to.name()) };
            let Some(op) = &p.op else {
                anyhow::bail!("relation {rel}: {}.{fc} ({ftype}) and {}.{tc} ({ttype}) can't be compared: {ttype} has no default B-tree equality that takes {ftype}", from.name(), to.name())
            };
            c.from_sql.push(fq.clone());
            c.to_sql.push(tq.clone());
            c.ops.push(op.clone());
            c.byte_equal.push(p.byte_equal);
        }
        out.push(c);
    }
    Ok(out)
}
