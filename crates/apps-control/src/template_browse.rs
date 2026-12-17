//! The Data tab's table browser (docs/apps/README.md, "Data tab"; Supabase's table editor,
//! Railway's data view): `POST …/template/query {browse}` reads one table sorted, filtered and a
//! page at a time. roll builds the read from the structured ask, never from text the browser
//! wrote, and runs it as any query runs (the same checks, bounds, audit and `reveal`), so the
//! browser adds no way to run anything.
//!
//! Every column it names must be one the table's columns read answers
//! ([`Apps::template_columns`], [`Apps::pg_columns`]), or it's a 400 before anything else runs.
//! Names are quoted (MySQL's backticks and Postgres' double quotes, each doubled inside); values
//! never reach SQL as text: MySQL's are hex literals, Postgres' dollar-quoted constants with a tag
//! the value doesn't hold, MongoDB's JSON strings (and the number or ObjectId they spell).

use crate::data_source::Source;
use crate::integrations::Acting;
use crate::template::Template;
use crate::template_data::{MAX_NAME, name_ok};
use crate::{Apps, Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// The most filters and sorts a browse takes, and the furthest row it starts at.
pub const MAX_FILTERS: usize = 10;
pub const MAX_SORTS: usize = 3;
pub const MAX_OFFSET: u64 = 1_000_000;
/// The longest value a filter takes.
pub const MAX_VALUE: usize = 4096;

/// `browse`: one table (`database` a template's, `schema` a linked Postgres', `public` by
/// default), sorted by up to [`MAX_SORTS`] columns, kept to the rows every filter matches, from
/// row `offset`.
#[derive(Deserialize, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct Browse {
    pub table: String,
    pub database: Option<String>,
    pub schema: Option<String>,
    #[serde(default)]
    pub sort: Vec<SortBy>,
    #[serde(default)]
    pub filters: Vec<Filter>,
    #[serde(default)]
    pub offset: u64,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct SortBy {
    pub column: String,
    #[serde(default)]
    pub desc: bool,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub column: String,
    pub op: Op,
    /// The value `eq`, `ne`, `lt`, `gt` and `contains` compare with; none for `is_null` and `not_null`.
    pub value: Option<String>,
}

#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Gt,
    Contains,
    IsNull,
    NotNull,
}

impl Op {
    fn takes_value(self) -> bool {
        !matches!(self, Op::IsNull | Op::NotNull)
    }
}

impl Browse {
    /// The checks that need no database: names, counts, the offset, and each filter's value.
    pub fn check(&self, source: &Source) -> Result<()> {
        let bad = |why: String| Err(Error::BadRequest(why));
        match (source, &self.database, &self.schema) {
            (Source::Template, _, Some(_)) => return bad("schema names a linked Postgres' schema (with source pg:<ref>); a template's is database".into()),
            (Source::Pg(_), Some(_), _) => return bad("a linked Postgres' schema is schema, not database".into()),
            _ => {}
        }
        let names = [Some(&self.table), self.database.as_ref(), self.schema.as_ref()];
        if names.into_iter().flatten().chain(self.columns()).any(|n| !name_ok(n)) {
            return bad(format!("a table's, database's, schema's and column's names are 1–{MAX_NAME} bytes with no control character"));
        }
        if self.filters.len() > MAX_FILTERS || self.sort.len() > MAX_SORTS {
            return bad(format!("a browse takes at most {MAX_FILTERS} filters and {MAX_SORTS} sorts"));
        }
        if self.offset > MAX_OFFSET {
            return bad(format!("offset is at most {MAX_OFFSET}: filter or sort to reach rows further in"));
        }
        for f in &self.filters {
            match (f.op.takes_value(), &f.value) {
                (true, None) => return bad(format!("a filter on {} takes a value to compare with", f.column)),
                (false, Some(_)) => return bad("is_null and not_null take no value".into()),
                (_, Some(v)) if v.len() > MAX_VALUE || v.contains('\0') => return bad(format!("a filter's value is at most {} KiB with no NUL", MAX_VALUE >> 10)),
                _ => {}
            }
        }
        Ok(())
    }

    /// The columns it names, sorts' then filters'.
    fn columns(&self) -> impl Iterator<Item = &String> {
        self.sort.iter().map(|s| &s.column).chain(self.filters.iter().map(|f| &f.column))
    }

    fn value(f: &Filter) -> &str {
        f.value.as_deref().unwrap_or_default()
    }
}

/// A MySQL identifier: backticks around it, each one inside doubled.
fn mysql_name(n: &str) -> String {
    format!("`{}`", n.replace('`', "``"))
}

/// A MySQL value as a hex literal with a character set introducer (`_utf8mb4 X'…'`): nothing in
/// it is SQL, and as a literal it takes the column's collation, so it compares with any column.
fn mysql_value(v: &str) -> String {
    format!("_utf8mb4 X'{}'", v.bytes().map(|b| format!("{b:02x}")).collect::<String>())
}

/// What the table's columns read says a browse builds with ([`crate::template_data::Columns`]):
/// the tiebreak its order ends with, the table's primary key (`unique`) else every column, so a
/// page never repeats or skips a row between two reads (review 33, finding 7; one the browse
/// sorts by already isn't repeated); and its binary columns (MySQL's, shown as `0x…`), which `eq`
/// and `ne` compare as that text (review 33, nit 2). Names the server read, never the request's.
#[derive(Clone, Copy, Default)]
pub struct Shape<'a> {
    pub columns: &'a [String],
    pub unique: bool,
    pub binary: &'a [String],
}

impl Shape<'_> {
    fn rest<'b>(&'b self, b: &'b Browse) -> impl Iterator<Item = &'b String> {
        self.columns.iter().filter(|c| !b.sort.iter().any(|s| &s.column == *c))
    }
}

/// `browse` as one MySQL statement reading at most `rows` rows.
pub fn mysql(b: &Browse, rows: usize, key: Shape<'_>) -> String {
    let table = match &b.database {
        Some(d) => format!("{}.{}", mysql_name(d), mysql_name(&b.table)),
        None => mysql_name(&b.table),
    };
    let wheres: Vec<String> = b
        .filters
        .iter()
        .map(|f| {
            let (c, v) = (mysql_name(&f.column), Browse::value(f));
            // A binary column is shown as its hex (`--binary-as-hex`): compared as that text.
            let c = if key.binary.contains(&f.column) && matches!(f.op, Op::Eq | Op::Ne) { format!("CONCAT('0x', HEX({c}))") } else { c };
            match f.op {
                Op::Eq => format!("{c} = {}", mysql_value(v)),
                Op::Ne => format!("{c} <> {}", mysql_value(v)),
                Op::Lt => format!("{c} < {}", mysql_value(v)),
                Op::Gt => format!("{c} > {}", mysql_value(v)),
                // `!` escapes LIKE's own `%` and `_` (and itself): a `\` is plain text then,
                // whatever the session's sql_mode says of backslashes.
                Op::Contains => {
                    let escaped: String = v.chars().flat_map(|ch| if matches!(ch, '!' | '%' | '_') { vec!['!', ch] } else { vec![ch] }).collect();
                    format!("{c} LIKE {} ESCAPE '!'", mysql_value(&format!("%{escaped}%")))
                }
                Op::IsNull => format!("{c} IS NULL"),
                Op::NotNull => format!("{c} IS NOT NULL"),
            }
        })
        .collect();
    let mut q = format!("SELECT * FROM {table}");
    if !wheres.is_empty() {
        q += &format!(" WHERE {}", wheres.join(" AND "));
    }
    let order: Vec<String> = b.sort.iter().map(|s| format!("{}{}", mysql_name(&s.column), if s.desc { " DESC" } else { "" })).chain(key.rest(b).map(|c| mysql_name(c))).collect();
    if !order.is_empty() {
        q += &format!(" ORDER BY {}", order.join(", "));
    }
    q + &format!(" LIMIT {rows} OFFSET {}", b.offset)
}

/// A Postgres identifier: double quotes around it, each one inside doubled.
fn pg_name(n: &str) -> String {
    format!("\"{}\"", n.replace('"', "\"\""))
}

/// A Postgres value as a dollar-quoted constant (`$v$…$v$`) whose tag the value doesn't hold:
/// nothing in its body is read as SQL or as an escape, whatever `standard_conforming_strings`
/// says, and as an untyped constant it takes the column's type (an integer compares as one).
fn pg_value(v: &str) -> String {
    let mut n = 0u32;
    loop {
        let tag = if n == 0 { "$v$".to_string() } else { format!("$v{n}$") };
        // The tag closes only where it's put: not inside the value, nor across its end.
        if format!("{v}{tag}").find(&tag) == Some(v.len()) {
            return format!("{tag}{v}{tag}");
        }
        n += 1;
    }
}

/// `browse` as one Postgres statement reading at most `rows` rows, its operators and functions
/// `pg_catalog`'s whatever the database's `search_path` holds. A tiebreak of every column orders
/// each as its text (a `json` or `point` column has no order of its own).
pub fn postgres(b: &Browse, rows: usize, key: Shape<'_>) -> String {
    let table = format!("{}.{}", pg_name(b.schema.as_deref().unwrap_or("public")), pg_name(&b.table));
    let op = |o: &str| format!("OPERATOR(pg_catalog.{o})");
    let wheres: Vec<String> = b
        .filters
        .iter()
        .map(|f| {
            let (c, v) = (pg_name(&f.column), Browse::value(f));
            match f.op {
                Op::Eq => format!("{c} {} {}", op("="), pg_value(v)),
                Op::Ne => format!("{c} {} {}", op("<>"), pg_value(v)),
                Op::Lt => format!("{c} {} {}", op("<"), pg_value(v)),
                Op::Gt => format!("{c} {} {}", op(">"), pg_value(v)),
                Op::Contains => format!("pg_catalog.strpos({c}::pg_catalog.text, {}) {} 0", pg_value(v), op(">")),
                Op::IsNull => format!("{c} IS NULL"),
                Op::NotNull => format!("{c} IS NOT NULL"),
            }
        })
        .collect();
    let mut q = format!("SELECT * FROM {table}");
    if !wheres.is_empty() {
        q += &format!(" WHERE {}", wheres.join(" AND "));
    }
    let tie = |c: &String| if key.unique { pg_name(c) } else { format!("{}::pg_catalog.text", pg_name(c)) };
    let order: Vec<String> = b.sort.iter().map(|s| format!("{}{}", pg_name(&s.column), if s.desc { " DESC" } else { "" })).chain(key.rest(b).map(tie)).collect();
    if !order.is_empty() {
        q += &format!(" ORDER BY {}", order.join(", "));
    }
    q + &format!(" LIMIT {rows} OFFSET {}", b.offset)
}

/// What a MongoDB filter's value matches: the string, and the number or ObjectId it spells (a
/// field holding `30` or an `_id` matches as its text is typed).
fn mongo_values(v: &str) -> Vec<Value> {
    let mut out = vec![json!(v)];
    if let Ok(Value::Number(n)) = serde_json::from_str::<Value>(v.trim()) {
        out.push(Value::Number(n));
    }
    if v.len() == 24 && v.bytes().all(|b| b.is_ascii_hexdigit()) {
        out.push(json!({ "$oid": v }));
    }
    out
}

/// `browse` as a MongoDB `find` (JSON) reading at most `rows` documents. A field is never an
/// operator: a column starting with `$` is a 400. Its sort is a list of `[field, 1 | -1]`, so
/// its order survives (an object's keys don't, through JSON here); `contains` is a `$regex` of
/// the value with every character a regex reads escaped.
pub fn mongo(b: &Browse, rows: usize) -> Result<String> {
    if let Some(c) = b.columns().find(|c| c.starts_with('$')) {
        return Err(Error::BadRequest(format!("{c} isn't a field a browse takes: a field starting with $ reads as an operator")));
    }
    let conds: Vec<Value> = b
        .filters
        .iter()
        .map(|f| {
            let v = Browse::value(f);
            let one = |op: &str, x: Value| json!({ f.column.as_str(): { op: x } });
            match f.op {
                Op::Eq => one("$in", Value::Array(mongo_values(v))),
                Op::Ne => one("$nin", Value::Array(mongo_values(v))),
                Op::Lt | Op::Gt => {
                    let op = if f.op == Op::Lt { "$lt" } else { "$gt" };
                    json!({ "$or": mongo_values(v).into_iter().map(|x| one(op, x)).collect::<Vec<_>>() })
                }
                Op::Contains => {
                    let escaped: String = v.chars().flat_map(|ch| if "\\^$.|?*+()[]{}".contains(ch) { vec!['\\', ch] } else { vec![ch] }).collect();
                    one("$regex", json!(escaped))
                }
                Op::IsNull => json!({ f.column.as_str(): null }),
                Op::NotNull => one("$ne", Value::Null),
            }
        })
        .collect();
    let mut q = json!({ "find": b.table, "limit": rows });
    if !conds.is_empty() {
        q["filter"] = json!({ "$and": conds });
    }
    // Ending with `_id`, unique in every collection, so pages hold still.
    let mut sort: Vec<Value> = b.sort.iter().map(|s| json!([s.column, if s.desc { -1 } else { 1 }])).collect();
    if !b.sort.iter().any(|s| s.column == "_id") {
        sort.push(json!(["_id", 1]));
    }
    q["sort"] = Value::Array(sort);
    if b.offset > 0 {
        q["skip"] = json!(b.offset);
    }
    if let Some(d) = &b.database {
        q["database"] = json!(d);
    }
    Ok(q.to_string())
}

impl Apps {
    /// The read `browse` stands for on `source`, at most `rows` rows: checked, its columns among
    /// those the table's columns read answers (a 400 naming one that isn't), then built. A linked
    /// Postgres' columns are read as `who`.
    pub(crate) async fn browse_query(self: &Arc<Self>, service: &str, env: &str, source: &Source, b: &Browse, rows: usize, who: Option<&Acting>) -> Result<String> {
        b.check(source)?;
        let template = match source {
            Source::Template => Some(self.template_of(service).await?),
            Source::Pg(_) => None,
        };
        if template == Some(Template::Rabbitmq) {
            return Err(Error::BadRequest("RabbitMQ holds messages, not rows: …/template/tables lists its queues".into()));
        }
        // Read for the names it takes, and for a table's tiebreak (MongoDB's is `_id`, always).
        let known = match source {
            _ if template == Some(Template::Mongodb) && b.columns().next().is_none() => None,
            Source::Template => Some(self.template_columns(service, env, &b.table, b.database.as_deref()).await?),
            Source::Pg(r) => {
                let who = crate::template_data::pg_asker(who.cloned())?;
                Some(self.pg_columns(service, env, r, b.schema.as_deref().unwrap_or("public"), &b.table, &who).await?)
            }
        };
        if let Some(known) = &known
            && let Some(c) = b.columns().find(|c| !known.columns.contains(c))
        {
            // A collection's fields are those its first documents have (review 33, nit 3).
            return Err(Error::BadRequest(match template {
                Some(Template::Mongodb) => format!("{c} isn't a field of {}'s first {} documents", b.table, crate::template_data::FIELD_SAMPLE),
                _ => format!("{c} isn't a column of {}", b.table),
            }));
        }
        let key = known.as_ref().map_or_else(Shape::default, |k| Shape { columns: &k.key, unique: k.key_unique, binary: &k.binary });
        match template {
            Some(Template::Mysql) => Ok(mysql(b, rows, key)),
            Some(_) => mongo(b, rows),
            None => Ok(postgres(b, rows, key)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOSTILE: &str = "a`b\"c'd\\e%f_g!h$v$i";

    fn browse(op: Op, value: Option<&str>) -> Browse {
        Browse {
            table: "t`x\"y".into(),
            database: None,
            schema: None,
            sort: vec![SortBy { column: HOSTILE.into(), desc: true }],
            filters: vec![Filter { column: HOSTILE.into(), op, value: value.map(str::to_string) }],
            offset: 200,
        }
    }

    #[test]
    fn mysql_quotes_names_and_sends_values_as_hex() {
        let q = mysql(&browse(Op::Eq, Some(HOSTILE)), 101, Shape::default());
        let hex: String = HOSTILE.bytes().map(|b| format!("{b:02x}")).collect();
        assert_eq!(q, format!("SELECT * FROM `t``x\"y` WHERE `a``b\"c'd\\e%f_g!h$v$i` = _utf8mb4 X'{hex}' ORDER BY `a``b\"c'd\\e%f_g!h$v$i` DESC LIMIT 101 OFFSET 200"));
        // The run's own checks take it: one statement that reads, no `\` outside a quote.
        assert!(crate::template_data::mysql_statement(&q).is_ok(), "{q}");
        let like = mysql(&browse(Op::Contains, Some("50%_off!\\")), 101, Shape::default());
        let pattern: String = "%50!%!_off!!\\%".bytes().map(|b| format!("{b:02x}")).collect();
        assert!(like.contains(&format!("LIKE _utf8mb4 X'{pattern}' ESCAPE '!'")), "{like}");
        assert!(mysql(&browse(Op::IsNull, None), 1, Shape::default()).contains("` IS NULL ORDER"));
        // A binary column's filter compares the hex the tab shows (review 33, nit 2).
        let bin = [HOSTILE.to_string()];
        assert!(mysql(&browse(Op::Eq, Some("0x00FF")), 1, Shape { binary: &bin, ..Shape::default() }).contains("WHERE CONCAT('0x', HEX(`a``b\"c'd\\e%f_g!h$v$i`)) = _utf8mb4 X'307830304646'"));
    }

    #[test]
    fn postgres_quotes_names_and_dollar_quotes_values() {
        let q = postgres(&browse(Op::Lt, Some(HOSTILE)), 101, Shape::default());
        assert_eq!(q, format!("SELECT * FROM \"public\".\"t`x\"\"y\" WHERE \"a`b\"\"c'd\\e%f_g!h$v$i\" OPERATOR(pg_catalog.<) $v1${HOSTILE}$v1$ ORDER BY \"a`b\"\"c'd\\e%f_g!h$v$i\" DESC LIMIT 101 OFFSET 200"));
        // A tag never closes early, a value ending in part of one either.
        assert_eq!(pg_value("x$v"), "$v1$x$v$v1$");
        assert_eq!(pg_value("$v1$$v$"), "$v2$$v1$$v$$v2$");
        assert_eq!(pg_value("it's"), "$v$it's$v$");
        let c = postgres(&Browse { schema: Some("s".into()), ..browse(Op::Contains, Some("%_")) }, 5, Shape::default());
        assert!(c.contains("FROM \"s\".") && c.contains("pg_catalog.strpos(\"a`b\"\"c'd\\e%f_g!h$v$i\"::pg_catalog.text, $v$%_$v$) OPERATOR(pg_catalog.>) 0"), "{c}");
    }

    #[test]
    fn mongo_keeps_values_as_json_and_escapes_a_contains() {
        let q: Value = serde_json::from_str(&mongo(&browse(Op::Contains, Some("a.b*(c)\\")), 101).unwrap()).unwrap();
        assert_eq!(q, json!({ "find": "t`x\"y", "limit": 101, "skip": 200, "filter": { "$and": [{ HOSTILE: { "$regex": "a\\.b\\*\\(c\\)\\\\" } }] }, "sort": [[HOSTILE, -1], ["_id", 1]] }));
        let eq: Value = serde_json::from_str(&mongo(&browse(Op::Eq, Some("30")), 1).unwrap()).unwrap();
        assert_eq!(eq["filter"]["$and"][0][HOSTILE], json!({ "$in": ["30", 30] }));
        let id = "65a000000000000000000000";
        let gt: Value = serde_json::from_str(&mongo(&browse(Op::Gt, Some(id)), 1).unwrap()).unwrap();
        assert_eq!(gt["filter"]["$and"][0]["$or"][1][HOSTILE], json!({ "$gt": { "$oid": id } }));
        // The run's own checks take it.
        assert!(crate::template_data::mongo_query(&mongo(&browse(Op::NotNull, None), 1).unwrap()).is_ok());
        let op = Browse { sort: vec![SortBy { column: "$where".into(), desc: false }], ..browse(Op::IsNull, None) };
        assert!(mongo(&op, 1).is_err(), "a field is never an operator");
    }

    /// Every page ends its order with a unique tiebreak the server read (review 33, finding 7):
    /// the primary key, else every column (Postgres' as text), and MongoDB's `_id`.
    #[test]
    fn a_browse_ends_its_order_with_a_tiebreak() {
        let (pk, all) = (["id".to_string()], ["a".to_string(), HOSTILE.to_string()]);
        let plain = Browse { table: "t".into(), offset: 100, ..Browse::default() };
        assert_eq!(mysql(&plain, 101, Shape { columns: &pk, unique: true, binary: &[] }), "SELECT * FROM `t` ORDER BY `id` LIMIT 101 OFFSET 100");
        // A sort it asked for first; a key column it sorts by already isn't repeated.
        assert!(mysql(&browse(Op::IsNull, None), 1, Shape { columns: &all, unique: false, binary: &[] }).ends_with(&format!("ORDER BY `a``b\"c'd\\e%f_g!h$v$i` DESC, `a` LIMIT 1 OFFSET 200")));
        assert_eq!(postgres(&plain, 101, Shape { columns: &pk, unique: true, binary: &[] }), "SELECT * FROM \"public\".\"t\" ORDER BY \"id\" LIMIT 101 OFFSET 100");
        assert!(postgres(&plain, 1, Shape { columns: &all, unique: false, binary: &[] }).contains("ORDER BY \"a\"::pg_catalog.text, \"a`b\"\"c'd\\e%f_g!h$v$i\"::pg_catalog.text LIMIT"));
        let q: Value = serde_json::from_str(&mongo(&plain, 1).unwrap()).unwrap();
        assert_eq!(q["sort"], json!([["_id", 1]]));
    }

    #[test]
    fn a_browse_is_checked_before_it_reads() {
        let ok = |b: &Browse| b.check(&Source::Template).is_ok();
        assert!(ok(&browse(Op::Eq, Some(HOSTILE))));
        assert!(!ok(&browse(Op::Eq, Some("a\0b"))), "a NUL");
        assert!(!ok(&browse(Op::Eq, None)), "a value it needs");
        assert!(!ok(&browse(Op::IsNull, Some("x"))), "a value it doesn't take");
        assert!(!ok(&Browse { offset: MAX_OFFSET + 1, ..browse(Op::IsNull, None) }));
        assert!(!ok(&Browse { filters: vec![browse(Op::IsNull, None).filters[0].clone(); MAX_FILTERS + 1], ..Browse::default() }));
        assert!(!ok(&Browse { table: "a\nb".into(), ..browse(Op::IsNull, None) }));
        assert!(!ok(&Browse { schema: Some("s".into()), ..browse(Op::IsNull, None) }), "a template has no schema");
        assert!(Browse { database: Some("d".into()), ..browse(Op::IsNull, None) }.check(&Source::Pg("main".into())).is_err(), "a Postgres has no database");
    }
}
