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
//! the value doesn't hold, MongoDB's JSON strings (and the number or ObjectId they spell). A
//! `before` or `after` value is a date (or a date and time) the server reads and writes again from
//! its digits, never the request's text.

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
    /// The value `eq`, `ne`, `lt`, `gt`, `contains`, `before` and `after` compare with, or the key
    /// `has_key` looks for; none for `is_null`, `not_null`, `is_true` and `is_false`.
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
    /// A date or timestamp earlier than the value's ([`moment`]).
    Before,
    /// A date or timestamp later than the value's.
    After,
    IsTrue,
    IsFalse,
    /// A JSON object holding the key `value` at its top (Postgres' `?` on an object, MySQL's
    /// `JSON_CONTAINS_PATH`, MongoDB's `$exists`). An array, a string or a number never has one,
    /// but on MongoDB, whose path steps into arrays, an array of objects one of which has the key
    /// does, as an array does for a key of digits (its element there).
    HasKey,
}

impl Op {
    fn takes_value(self) -> bool {
        !matches!(self, Op::IsNull | Op::NotNull | Op::IsTrue | Op::IsFalse)
    }
}

/// A `before` or `after` value as the server writes it again: `YYYY-MM-DD`, or that and a time
/// (`T` or a space, `HH:MM`, then `:SS` and up to six digits of a fraction, as a browser's date
/// and datetime-local inputs write them) as `YYYY-MM-DD HH:MM:SS[.ffffff]`. No time zone: the
/// database's own (MySQL's session's, Postgres' `TimeZone`; MongoDB's UTC). Only digits, `-`,
/// `:`, `.` and a space come out, so it's safe as SQL text; none for anything else, a day the
/// month hasn't (`2024-04-31`, `2023-02-29`) too.
pub(crate) fn moment(v: &str) -> Option<String> {
    let b = v.as_bytes();
    let digits = |from: usize, n: usize| b.get(from..from + n).filter(|d| d.iter().all(u8::is_ascii_digit)).map(|d| d.iter().fold(0u32, |a, x| a * 10 + u32::from(x - b'0')));
    let at = |i: usize, c: u8| b.get(i) == Some(&c);
    let (year, month, day) = (digits(0, 4)?, digits(5, 2)?, digits(8, 2)?);
    let days = match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if !at(4, b'-') || !at(7, b'-') || !(1..=12).contains(&month) || !(1..=days).contains(&day) {
        return None;
    }
    if b.len() == 10 {
        return Some(v.to_string());
    }
    let (hour, minute) = (digits(11, 2)?, digits(14, 2)?);
    if !(at(10, b'T') || at(10, b' ')) || !at(13, b':') || hour > 23 || minute > 59 {
        return None;
    }
    let second = match b.len() {
        16 => 0,
        _ if at(16, b':') => digits(17, 2).filter(|s| *s <= 59)?,
        _ => return None,
    };
    let fraction = match &v[16.min(v.len())..] {
        r if r.len() <= 3 => "",
        r => r[3..].strip_prefix('.').filter(|f| (1..=6).contains(&f.len()) && f.bytes().all(|d| d.is_ascii_digit()))?,
    };
    Some(format!("{} {hour:02}:{minute:02}:{second:02}{}{fraction}", &v[..10], if fraction.is_empty() { "" } else { "." }))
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
                (_, Some(v)) if matches!(f.op, Op::Before | Op::After) && moment(v).is_none() => return bad(format!("before and after take a date, YYYY-MM-DD, or a date and time, YYYY-MM-DDTHH:MM[:SS[.ffffff]], not {v:?}")),
                (_, Some(v)) if f.op == Op::HasKey && v.is_empty() => return bad("has_key takes the key to look for".into()),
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
                Op::IsTrue => format!("{c} IS TRUE"),
                Op::IsFalse => format!("{c} IS FALSE"),
                // A date alone is a DATE, with a time a DATETIME: either compares with a DATE,
                // DATETIME or TIMESTAMP column. One that isn't a moment matches nothing (check
                // refused it already).
                Op::Before | Op::After => match moment(v) {
                    Some(m) => format!("{c} {} {}'{m}'", if f.op == Op::Before { "<" } else { ">" }, if m.len() == 10 { "DATE" } else { "TIMESTAMP" }),
                    None => "FALSE".into(),
                },
                // The path `$."<key>"`, the key a JSON string (its `"` and `\` escaped), sent as hex.
                Op::HasKey => format!("JSON_CONTAINS_PATH({c}, 'one', {})", mysql_value(&format!("$.{}", Value::String(v.to_string())))),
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
                Op::IsTrue => format!("{c} IS TRUE"),
                Op::IsFalse => format!("{c} IS FALSE"),
                // Untyped, as `lt` and `gt` are: it takes the column's type (a date, a timestamp
                // in the session's zone).
                Op::Before | Op::After => match moment(v) {
                    Some(m) => format!("{c} {} {}", op(if f.op == Op::Before { "<" } else { ">" }), pg_value(&m)),
                    None => "false".into(),
                },
                // `json` and `jsonb` alike (text holding JSON too). An object's key only: `?`
                // alone also takes a string in a top-level array, or a string (review 34, nit 3).
                Op::HasKey => format!("(pg_catalog.jsonb_typeof({c}::pg_catalog.jsonb) {} 'object' AND {c}::pg_catalog.jsonb {} {})", op("="), op("?"), pg_value(v)),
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
            Ok(match f.op {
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
                Op::IsTrue => json!({ f.column.as_str(): true }),
                Op::IsFalse => json!({ f.column.as_str(): false }),
                // A BSON date in UTC, to the millisecond (a JavaScript date's own).
                Op::Before | Op::After => {
                    let m = moment(v).ok_or_else(|| Error::BadRequest(format!("before and after take a date, not {v:?}")))?;
                    let at = format!("{}T{}Z", &m[..10], if m.len() == 10 { "00:00:00" } else { &m[11..m.len().min(23)] });
                    one(if f.op == Op::Before { "$lt" } else { "$gt" }, json!({ "$date": at }))
                }
                // `<field>.<key>` is a path: a key with a `.` (or starting with `$`) reads as more.
                Op::HasKey => match v.contains('.') || v.starts_with('$') {
                    false => json!({ format!("{}.{v}", f.column): { "$exists": true } }),
                    true => return Err(Error::BadRequest(format!("has_key on MongoDB takes a key with no . that doesn't start with $, not {v:?}"))),
                },
            })
        })
        .collect::<Result<_>>()?;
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
        assert!(mysql(&browse(Op::IsNull, None), 1, Shape { columns: &all, unique: false, binary: &[] }).ends_with("ORDER BY `a``b\"c'd\\e%f_g!h$v$i` DESC, `a` LIMIT 1 OFFSET 200"));
        assert_eq!(postgres(&plain, 101, Shape { columns: &pk, unique: true, binary: &[] }), "SELECT * FROM \"public\".\"t\" ORDER BY \"id\" LIMIT 101 OFFSET 100");
        assert!(postgres(&plain, 1, Shape { columns: &all, unique: false, binary: &[] }).contains("ORDER BY \"a\"::pg_catalog.text, \"a`b\"\"c'd\\e%f_g!h$v$i\"::pg_catalog.text LIMIT"));
        let q: Value = serde_json::from_str(&mongo(&plain, 1).unwrap()).unwrap();
        assert_eq!(q["sort"], json!([["_id", 1]]));
    }

    /// The type-aware operators (README, "Data tab"): a date the server writes again from its
    /// digits, a boolean, a JSON key sent as hex or dollar-quoted, on each source.
    #[test]
    fn dates_booleans_and_json_keys_are_built_by_the_server() {
        assert_eq!(moment("2024-02-29").as_deref(), Some("2024-02-29"));
        assert_eq!(moment("2024-02-29T07:05").as_deref(), Some("2024-02-29 07:05:00"));
        assert_eq!(moment("2024-02-29 07:05:09.123456").as_deref(), Some("2024-02-29 07:05:09.123456"));
        assert_eq!(moment("2000-02-29").as_deref(), Some("2000-02-29"));
        assert_eq!(moment("2024-04-30").as_deref(), Some("2024-04-30"));
        for bad in ["2023-02-29", "2024-04-31", "2024-02-30", "1900-02-29", "2024-11-31T10:00", "2024-13-01", "2024-01-01T24:00", "2024-01-01T10:00Z", "2024-01-01'; DROP TABLE t; --", "2024-01-01 10:00:00.", "２０２４-01-01", "", HOSTILE] {
            assert_eq!(moment(bad), None, "{bad}");
            let b = browse(Op::Before, Some(bad));
            assert!(b.check(&Source::Template).is_err(), "{bad}");
            assert!(mysql(&b, 1, Shape::default()).contains(" WHERE FALSE ORDER"), "never the request's text");
            assert!(postgres(&b, 1, Shape::default()).contains(" WHERE false ORDER"));
            assert!(mongo(&b, 1).is_err());
        }
        let c = "`a``b\"c'd\\e%f_g!h$v$i`";
        let at = |op, v| mysql(&browse(op, Some(v)), 1, Shape::default());
        assert!(at(Op::Before, "2024-01-02").contains(&format!("WHERE {c} < DATE'2024-01-02' ORDER")), "{}", at(Op::Before, "2024-01-02"));
        assert!(at(Op::After, "2024-01-02T03:04").contains(&format!("WHERE {c} > TIMESTAMP'2024-01-02 03:04:00' ORDER")));
        assert!(mysql(&browse(Op::IsTrue, None), 1, Shape::default()).contains(&format!("WHERE {c} IS TRUE ORDER")));
        // The key a JSON string in the path `$."…"`, all of it hex.
        let path: String = "$.\"a`b\\\"c'd\\\\e%f_g!h$v$i\"".bytes().map(|b| format!("{b:02x}")).collect();
        let q = at(Op::HasKey, HOSTILE);
        assert!(q.contains(&format!("WHERE JSON_CONTAINS_PATH({c}, 'one', _utf8mb4 X'{path}') ORDER")), "{q}");
        assert!(crate::template_data::mysql_statement(&q).is_ok(), "{q}");
        let pc = "\"a`b\"\"c'd\\e%f_g!h$v$i\"";
        assert!(postgres(&browse(Op::After, Some("2024-01-02 03:04:05.5")), 1, Shape::default()).contains(&format!("WHERE {pc} OPERATOR(pg_catalog.>) $v$2024-01-02 03:04:05.5$v$ ORDER")));
        assert!(postgres(&browse(Op::IsFalse, None), 1, Shape::default()).contains(&format!("WHERE {pc} IS FALSE ORDER")));
        assert!(postgres(&browse(Op::HasKey, Some(HOSTILE)), 1, Shape::default()).contains(&format!("WHERE (pg_catalog.jsonb_typeof({pc}::pg_catalog.jsonb) OPERATOR(pg_catalog.=) 'object' AND {pc}::pg_catalog.jsonb OPERATOR(pg_catalog.?) $v1${HOSTILE}$v1$) ORDER")));
        let filter = |op, v: Option<&str>| serde_json::from_str::<Value>(&mongo(&browse(op, v), 1).unwrap()).unwrap()["filter"]["$and"][0].clone();
        assert_eq!(filter(Op::Before, Some("2024-01-02")), json!({ HOSTILE: { "$lt": { "$date": "2024-01-02T00:00:00Z" } } }));
        assert_eq!(filter(Op::After, Some("2024-01-02T03:04:05.123456")), json!({ HOSTILE: { "$gt": { "$date": "2024-01-02T03:04:05.123Z" } } }));
        assert_eq!(filter(Op::IsTrue, None), json!({ HOSTILE: true }));
        assert_eq!(filter(Op::HasKey, Some("plan")), json!({ format!("{HOSTILE}.plan"): { "$exists": true } }));
        assert!(mongo(&browse(Op::HasKey, Some("a.b")), 1).is_err() && mongo(&browse(Op::HasKey, Some("$where")), 1).is_err(), "a key is one key");
        assert!(!browse(Op::IsTrue, Some("x")).check(&Source::Template).is_ok(), "is_true takes no value");
        assert!(!browse(Op::HasKey, Some("")).check(&Source::Template).is_ok(), "a key to look for");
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
