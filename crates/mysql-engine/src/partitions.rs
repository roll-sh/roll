//! PARTITION BY: which of a table's partitions a row is in, and which of them a query needs.
//!
//! A partition is the first part of every key of its table. A partitioned table has one more column that
//! nobody sees ([`Table::as_written`] is without it): the number of the row's partition, and each of its
//! indexes begins with it. So a partition's rows lie together in every index, a unique key is looked for in
//! the one partition it can be in, a partition goes as a range of each index, and a query reads the ranges
//! of the partitions its conditions leave ([`Wanted`]).
//!
//! Partitions' numbers are the table's own and never given twice: one that is emptied gets a new one.
//!
//! KEY partitioning has a hash of its own. Which partition a row is in, which nobody can rely on, may
//! differ from MySQL; that equal keys are in one, and a query's answer, don't.

mod define;
pub use define::answers_rows;

use crate::catalog::{Column, IndexKind, IndexPart, Table, keys, same_name};
use crate::exec::eval::{Scope, Stop};
use crate::plan::{Expr, ExprKind};
use mysql_types::codec::{KeyPart, encode_key};
use mysql_types::{DateTime, Env, Error, Kind, Result, Row, Type, Value, cast, value};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::{Arc, OnceLock};

/// Partitions a table may have, those within others too.
pub const MOST: usize = 8192;

/// More combinations of `IN` lists aren't looked at one by one.
const COMBINATIONS: usize = 256;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Partitioning {
    /// The id of the column that has a row's partition.
    pub column: u32,
    pub by: By,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sub: Option<By>,
    pub partitions: Vec<Partition>,
    /// SHOW CREATE TABLE has them one by one, not only how many there are.
    pub listed: bool,
    /// And those within them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sub_listed: bool,
    /// The next partition's number.
    pub next: u32,
    /// The rules its rows were divided by, which is [`RULES`] when it's made. Nothing writes them yet: none is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<u32>,
    #[serde(skip)]
    pub bound: Once,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    /// The expression as the server prints it, here and below.
    Hash { linear: bool, expr: String },
    /// No columns: those of the key that keeps the rows.
    Key { linear: bool, algorithm: Option<u32>, columns: Vec<String> },
    Range(String),
    RangeColumns(Vec<String>),
    List(String),
    ListColumns(Vec<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Partition {
    pub name: String,
    /// RANGE's end, or each of LIST's values: a text for each column, as SHOW CREATE TABLE has it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Vec<String>>,
    #[serde(default)]
    pub said: Said,
    /// Its own number; or those of the partitions within it, in their order.
    pub parts: Vec<Part>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Part {
    pub id: u32,
    /// Empty when the partition isn't divided.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default)]
    pub said: Said,
}

/// Options that change nothing here, and are shown.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Said {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rows: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_rows: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
}

/// The definition bound to its table's columns, once for all who read the table.
#[derive(Clone, Debug, Default)]
pub struct Once(pub Arc<OnceLock<Arc<Placed>>>);

impl PartialEq for Once {
    fn eq(&self, _: &Once) -> bool {
        true
    }
}

impl By {
    /// As information_schema has it.
    pub fn method(&self) -> &'static str {
        match self {
            By::Hash { linear: false, .. } => "HASH",
            By::Hash { linear: true, .. } => "LINEAR HASH",
            By::Key { linear: false, .. } => "KEY",
            By::Key { linear: true, .. } => "LINEAR KEY",
            By::Range(_) => "RANGE",
            By::RangeColumns(_) => "RANGE COLUMNS",
            By::List(_) => "LIST",
            By::ListColumns(_) => "LIST COLUMNS",
        }
    }

    pub fn expression(&self) -> Option<String> {
        match self {
            By::Hash { expr, .. } | By::Range(expr) | By::List(expr) => Some(expr.clone()),
            By::Key { columns, .. } | By::RangeColumns(columns) | By::ListColumns(columns) => {
                (!columns.is_empty()).then(|| columns.iter().map(|c| crate::show::quoted(c)).collect::<Vec<_>>().join(","))
            }
        }
    }

    pub fn hashes(&self) -> bool {
        matches!(self, By::Hash { .. } | By::Key { .. })
    }

    pub fn ranges(&self) -> bool {
        matches!(self, By::Range(_) | By::RangeColumns(_))
    }

    fn sql(&self) -> String {
        let names = |c: &[String]| c.iter().map(|n| name(n)).collect::<Vec<_>>().join(",");
        match self {
            By::Hash { linear, expr } => format!("{}HASH ({expr})", if *linear { "LINEAR " } else { "" }),
            By::Key { linear, algorithm, columns } => {
                let algorithm = algorithm.filter(|a| *a == 1).map_or("", |_| "ALGORITHM = 1 ");
                format!("{}KEY {algorithm}({})", if *linear { "LINEAR " } else { "" }, names(columns))
            }
            By::Range(e) => format!("RANGE ({e})"),
            By::List(e) => format!("LIST ({e})"),
            By::RangeColumns(c) => format!("RANGE  COLUMNS({})", names(c)),
            By::ListColumns(c) => format!("LIST  COLUMNS({})", names(c)),
        }
    }
}

/// A name in quotes only where it needs them.
fn name(n: &str) -> String {
    let bare = n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80) && !n.bytes().all(|b| b.is_ascii_digit());
    if bare && !mysql_parser::is_keyword(n) { n.into() } else { crate::show::quoted(n) }
}

impl Said {
    fn sql(&self) -> String {
        let mut s = String::new();
        if let Some(n) = self.max_rows {
            let _ = write!(s, " MAX_ROWS = {n}");
        }
        if let Some(n) = self.min_rows {
            let _ = write!(s, " MIN_ROWS = {n}");
        }
        if !self.comment.is_empty() {
            let _ = write!(s, " COMMENT = '{}'", self.comment.replace('\\', "\\\\").replace('\'', "\\'"));
        }
        s + " ENGINE = InnoDB"
    }
}

impl Partition {
    /// `7`, `1,'b'`, `NULL,2,4`, `('x',1),('y',NULL)`
    pub fn description(&self, by: &By) -> Option<String> {
        let several = self.values.first()?.len() > 1 && !by.ranges();
        let one = |v: &Vec<String>| if several { format!("({})", v.join(",")) } else { v.join(",") };
        Some(self.values.iter().map(one).collect::<Vec<_>>().join(","))
    }

    fn sql(&self, by: &By, subs: bool) -> String {
        let mut s = format!("PARTITION {}", name(&self.name));
        if by.ranges() {
            let end = self.values[0].join(",");
            let _ = match (by, end.as_str()) {
                (By::Range(_), "MAXVALUE") => write!(s, " VALUES LESS THAN MAXVALUE"),
                _ => write!(s, " VALUES LESS THAN ({end})"),
            };
        } else if let Some(values) = self.description(by) {
            let _ = write!(s, " VALUES IN ({values})");
        }
        if subs {
            let list: Vec<String> = self.parts.iter().map(|p| format!("SUBPARTITION {}{}", name(&p.name), p.said.sql())).collect();
            let _ = write!(s, "\n ({})", list.join(",\n  "));
        } else {
            s += &self.said.sql();
        }
        s
    }
}

impl Partitioning {
    /// What SHOW CREATE TABLE has after a table's options.
    pub fn sql(&self) -> String {
        let columns = matches!(self.by, By::RangeColumns(_) | By::ListColumns(_));
        let mut s = format!("\n/*!50{}00 PARTITION BY {}", if columns { 5 } else { 1 }, self.by.sql());
        if let Some(sub) = &self.sub {
            let _ = write!(s, "\nSUBPARTITION BY {}", sub.sql());
            if !self.sub_listed {
                let _ = write!(s, "\nSUBPARTITIONS {}", self.partitions[0].parts.len());
            }
        }
        if self.listed {
            let list: Vec<String> = self.partitions.iter().map(|p| p.sql(&self.by, self.sub_listed)).collect();
            let _ = write!(s, "\n({})", list.join(",\n "));
        } else {
            let _ = write!(s, "\nPARTITIONS {}", self.partitions.len());
        }
        s + " */"
    }

    /// The numbers of the partitions a statement names, those within others too.
    pub fn named(&self, n: &str) -> Option<Vec<u32>> {
        if let Some(p) = self.partitions.iter().find(|p| same_name(&p.name, n)) {
            return Some(p.parts.iter().map(|p| p.id).collect());
        }
        self.partitions.iter().flat_map(|p| &p.parts).find(|p| !p.name.is_empty() && same_name(&p.name, n)).map(|p| vec![p.id])
    }

    pub fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.partitions.iter().flat_map(|p| &p.parts).map(|p| p.id)
    }

    /// `p0,p1_s0`, as EXPLAIN has them.
    pub fn names(&self, ids: &[u32]) -> String {
        let all = self.partitions.iter().flat_map(|p| p.parts.iter().map(move |s| (p, s)));
        let its = all.filter(|(_, s)| ids.contains(&s.id)).map(|(p, s)| if s.name.is_empty() { p.name.clone() } else { format!("{}_{}", p.name, s.name) });
        its.collect::<Vec<_>>().join(",")
    }

    pub fn take(&mut self) -> u32 {
        self.next += 1;
        self.next - 1
    }

    /// The columns it reads, by name; `t` as it is written.
    pub fn columns(&self, t: &Table) -> Vec<String> {
        let mut out = Vec::new();
        for by in std::iter::once(&self.by).chain(&self.sub) {
            match by {
                By::Hash { expr, .. } | By::Range(expr) | By::List(expr) => out.extend(names_in(expr)),
                By::Key { columns, .. } if columns.is_empty() => {
                    let parts = t.indexes.first().filter(|i| i.kind != IndexKind::Hidden).map_or(&[][..], |i| &i.parts);
                    out.extend(parts.iter().filter_map(|p| t.column_by_id(p.column)).map(|c| c.name.clone()));
                }
                By::Key { columns, .. } | By::RangeColumns(columns) | By::ListColumns(columns) => out.extend(columns.iter().cloned()),
            }
        }
        out
    }

    /// Those that have to keep their names: `KEY ()` has whatever its key has.
    fn fixed(&self, t: &Table) -> Vec<String> {
        let own = |by: &By| !matches!(by, By::Key { columns, .. } if columns.is_empty());
        let only = Partitioning { sub: self.sub.clone().filter(own), ..self.clone() };
        if own(&self.by) { only.columns(t) } else { only.sub.map_or(vec![], |by| Partitioning { by, sub: None, ..self.clone() }.columns(t)) }
    }
}

/// The columns of an expression the server printed: the names in quotes that aren't text.
pub fn names_in(expr: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = expr;
    while let Some(at) = rest.find('`') {
        let mut name = String::new();
        let mut c = rest[at + 1..].char_indices().peekable();
        let mut end = rest.len();
        while let Some((n, x)) = c.next() {
            match x {
                '`' if c.peek().is_some_and(|(_, y)| *y == '`') => {
                    name.push('`');
                    c.next();
                }
                '`' => {
                    end = at + 1 + n + 1;
                    break;
                }
                x => name.push(x),
            }
        }
        out.push(name);
        rest = &rest[end..];
    }
    out
}

impl Table {
    /// The parts of an index that its definition names.
    pub fn parts<'a>(&self, i: &'a crate::catalog::Index) -> &'a [IndexPart] {
        &i.parts[self.within(i)..]
    }

    /// How many parts stand before those: the partition, or none.
    pub fn within(&self, i: &crate::catalog::Index) -> usize {
        self.partitioning.as_ref().is_some_and(|p| i.parts.first().is_some_and(|q| q.column == p.column)) as usize
    }

    /// The table without what partitions put in it: as it was defined.
    pub fn as_written(&self) -> Cow<'_, Table> {
        let Some(p) = &self.partitioning else { return Cow::Borrowed(self) };
        let mut t = self.clone();
        t.columns.retain(|c| c.id != p.column);
        for i in &mut t.indexes {
            i.parts.retain(|q| q.column != p.column);
        }
        if let Some(s) = &mut t.stats {
            // What was counted of an index begins with the partition too.
            for d in Arc::make_mut(s).distinct.values_mut().filter(|d| !d.is_empty()) {
                d.remove(0);
            }
        }
        Cow::Owned(t)
    }

    /// The other way: a table as it is written gets its partitions' column and key parts. `old` is the
    /// table it was; its rows stay where they are unless they are copied.
    pub fn divided(mut self, old: Option<(&Table, bool)>) -> Result<Table> {
        let Some(p) = &self.partitioning else { return Ok(self) };
        if let Some((old, copied)) = old {
            for n in p.fixed(&old.as_written()) {
                let same = self.column(&n).is_some_and(|c| copied || old.column(&n).is_some_and(|o| o.id == c.id));
                if !same {
                    return Err(Error::new(3855, format!("Column '{n}' has a partitioning function dependency and cannot be dropped or renamed.")));
                }
            }
        }
        if !self.foreign_keys.is_empty() {
            return Err(no_foreign_keys());
        }
        if self.indexes.iter().any(|i| i.kind == IndexKind::FullText) {
            return Err(Error::new(1214, "The used table type doesn't support FULLTEXT indexes"));
        }
        let its: Vec<u32> = p.columns(&self).iter().filter_map(|n| self.column(n)).map(|c| c.id).collect();
        for i in self.indexes.iter().filter(|i| i.is_unique() && i.kind != IndexKind::Hidden) {
            if !its.iter().all(|c| i.parts.iter().any(|q| q.column == *c && q.prefix.is_none())) {
                let what = if i.kind == IndexKind::Primary { "PRIMARY KEY" } else { "UNIQUE INDEX" };
                return Err(Error::new(1503, format!("A {what} must include all columns in the table's partitioning function (prefixed columns are not considered).")));
            }
        }
        let column = p.column;
        self.columns.push(Column { invisible: true, ..Column::plain(column, "", &id_type()) });
        for i in &mut self.indexes {
            i.parts.insert(0, IndexPart { column, prefix: None, desc: false });
        }
        // It was bound to other columns, maybe.
        self.partitioning.as_mut().expect("just seen").bound = Once::default();
        Ok(self)
    }
}

pub fn not_managed() -> Error {
    Error::new(1505, "Partition management on a not partitioned table is not possible")
}

pub fn no_foreign_keys() -> Error {
    Error::new(1506, "Foreign keys are not yet supported in conjunction with partitioning")
}

/// The type of a partition's number.
fn id_type() -> Type {
    Type::int(Kind::Int, true)
}

/// The entries of an index that are a partition's.
pub fn prefix(table: u32, index: u32, partition: u32) -> Vec<u8> {
    let mut k = keys::index(table, index);
    encode_key(&Value::UInt(partition as u64), &KeyPart { ty: id_type(), prefix: None, desc: false }, &mut k).expect("a number has a key");
    k
}

// -- where a row goes

/// A definition bound: what is evaluated for a row, and which partition that is.
#[derive(Debug)]
pub struct Placed {
    pub main: Function,
    pub sub: Option<Function>,
    /// By partition, then by the one within it.
    pub ids: Vec<Vec<u32>>,
}

/// Over the table's row alone.
#[derive(Debug)]
pub struct Function {
    pub args: Vec<Expr>,
    pub how: How,
}

#[derive(Debug)]
pub enum How {
    Hash { linear: bool, count: usize },
    Key { linear: bool, count: usize },
    /// Each partition's end, as a key.
    Range(Vec<Vec<u8>>),
    /// Every value there is, as a key, with its partition.
    List(BTreeMap<Vec<u8>, usize>),
}

impl PartialEq for Placed {
    fn eq(&self, o: &Placed) -> bool {
        std::ptr::eq(self, o)
    }
}

/// Above every key.
const TOP: u8 = 0xff;

impl Function {
    /// It is an expression that gives a whole number, not a list of columns.
    fn is_number(&self) -> bool {
        self.args.len() == 1 && !matches!(self.how, How::Key { .. }) && self.args[0].ty.is_integer()
    }

    /// Values as they sort.
    pub fn key(&self, values: &[Value], env: &mut Env) -> Result<Vec<u8>> {
        let types: Vec<Type> = self.args.iter().map(|a| a.ty.clone()).collect();
        key(self.is_number(), values, &types, env)
    }

    fn place(&self, values: &[Value], env: &mut Env) -> Result<Option<usize>> {
        let (n, linear, count) = match &self.how {
            How::Range(ends) => {
                let k = self.key(values, env)?;
                let at = ends.partition_point(|e| *e <= k);
                return Ok((at < ends.len()).then_some(at));
            }
            How::List(all) => return Ok(all.get(&self.key(values, env)?).copied()),
            // (A real server puts NULL where this number goes, whatever the manual says.)
            How::Hash { linear, count } if values[0].is_null() => (i64::MIN as i128, linear, count),
            How::Hash { linear, count } => (cast::to_i128(&values[0], &self.args[0].ty, env)?, linear, count),
            How::Key { linear, count } => {
                // FNV-1a over the key: values that are equal in the column's collation have one.
                let k = self.key(values, env)?;
                let h = k.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x0100_0000_01b3));
                ((h ^ h >> 32) as i128, linear, count)
            }
        };
        if !linear {
            return Ok(Some((n.unsigned_abs() % *count as u128) as usize));
        }
        // The manual's LINEAR HASH: the lowest bits, one fewer while that is no partition.
        let mut mask = count.next_power_of_two() - 1;
        let mut at = n as u64 as usize & mask;
        while at >= *count {
            mask >>= 1;
            at &= mask;
        }
        Ok(Some(at))
    }
}

fn key(number: bool, values: &[Value], types: &[Type], env: &mut Env) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (v, ty) in values.iter().zip(types) {
        match number {
            true if v.is_null() => out.push(0),
            // Signed or not, one order.
            true => {
                out.push(1);
                out.extend_from_slice(&((cast::to_i128(v, ty, env)? as u128) ^ 1 << 127).to_be_bytes());
            }
            false => encode_key(v, &KeyPart { ty: ty.clone(), prefix: None, desc: false }, &mut out)?,
        }
    }
    Ok(out)
}

/// The key of a RANGE's end. `None` is MAXVALUE.
pub fn end(number: bool, values: &[Option<Value>], types: &[Type], env: &mut Env) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (v, ty) in values.iter().zip(types) {
        match v {
            Some(v) => out.extend(key(number, std::slice::from_ref(v), std::slice::from_ref(ty), env)?),
            None => out.push(TOP),
        }
    }
    Ok(out)
}

impl Placed {
    /// The expressions of [`ExprKind::Partition`].
    pub fn args(&self) -> Vec<Expr> {
        self.main.args.iter().chain(self.sub.iter().flat_map(|s| &s.args)).cloned().collect()
    }

    /// The number of a row's partition; 1526 when it has none.
    pub fn partition(&self, values: &[Value], env: &mut Env) -> Result<Value> {
        let (main, sub) = values.split_at(self.main.args.len());
        let Some(at) = self.main.place(main, env)? else {
            let shown = match main {
                [v] if self.main.is_number() => value::text(v, &self.main.args[0].ty, &env.zone).map_or("NULL".into(), |t| String::from_utf8_lossy(&t).to_string()),
                _ => "from column_list".into(),
            };
            return Err(Error::new(1526, format!("Table has no partition for value {shown}")));
        };
        let within = match &self.sub {
            Some(s) => s.place(sub, env)?.expect("a hash has a partition for every value"),
            None => 0,
        };
        Ok(Value::UInt(self.ids[at][within] as u64))
    }

    pub fn count(&self) -> usize {
        self.ids.iter().map(Vec::len).sum()
    }
}

// -- which partitions a query reads

/// A partitioned table in FROM: how it's divided, and `PARTITION (p0, p1)`.
#[derive(Clone, Debug)]
pub struct Chosen {
    pub placed: Arc<Placed>,
    pub only: Option<Arc<[u32]>>,
}

/// What a scan reads of a partitioned table.
#[derive(Clone, Debug)]
pub struct Wanted {
    pub chosen: Chosen,
    pub main: Known,
    pub sub: Known,
}

/// What the conditions say of a function's columns. The other sides are known before the row is.
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant, reason = "a scan has two")]
pub enum Known {
    Nothing,
    /// Each column it reads is one of these.
    Equal(Vec<(usize, Vec<Expr>)>),
    /// Its first column lies between these, which are in it where it says so.
    Between { column: usize, low: Option<(Expr, bool)>, high: Option<(Expr, bool)> },
}

impl Known {
    fn values(&self) -> Vec<&Expr> {
        match self {
            Known::Nothing => vec![],
            Known::Equal(list) => list.iter().flat_map(|(_, v)| v).collect(),
            Known::Between { low, high, .. } => low.iter().chain(high).map(|(e, _)| e).collect(),
        }
    }
}

/// A function that is greater, or the same, where its only column is greater: a bound of the column is one
/// of the function.
#[derive(Clone, Copy)]
pub struct Follows {
    pub column: usize,
    /// It is the column.
    itself: bool,
    /// Dates with a zero in them (`2024-01-00`), which lie among the others, are NULL to it.
    no_zeros: bool,
}

pub fn follows(f: &Function) -> Option<Follows> {
    if !matches!(f.how, How::Range(_) | How::List(_)) {
        return None;
    }
    match &f.args[0].kind {
        ExprKind::Slot(column) => Some(Follows { column: *column, itself: true, no_zeros: false }),
        ExprKind::Call { function, args } if args.len() == 1 => {
            let ExprKind::Slot(column) = args[0].kind else { return None };
            let of_day = matches!(args[0].ty.kind, Kind::Date | Kind::DateTime);
            let (grows, no_zeros) = match function.0.name() {
                "year" => (of_day, false),
                "to_days" | "to_seconds" => (of_day, true),
                "unix_timestamp" => (args[0].ty.kind == Kind::Timestamp, false),
                _ => (false, false),
            };
            grows.then_some(Follows { column, itself: false, no_zeros })
        }
        _ => None,
    }
}

/// So many values are looked at one by one, and no more.
pub fn few(list: &[(usize, Vec<Expr>)]) -> bool {
    list.iter().try_fold(1usize, |n, (_, v)| n.checked_mul(v.len().max(1)).filter(|n| *n <= COMBINATIONS)).is_some()
}

impl Wanted {
    /// Values it has to be given, in the order [`Wanted::ids`] takes them.
    pub fn values(&self) -> Vec<&Expr> {
        self.main.values().into_iter().chain(self.sub.values()).collect()
    }

    /// Known when it is planned: no more than one partition is read, so an index gives its order.
    pub fn is_one(&self) -> bool {
        let one = |k: &Known, count: usize| count == 1 || matches!(k, Known::Equal(l) if l.iter().all(|(_, v)| v.len() == 1));
        let p = &self.chosen.placed;
        self.chosen.only.as_ref().is_some_and(|o| o.len() <= 1) || one(&self.main, p.ids.len()) && one(&self.sub, p.ids[0].len())
    }

    /// About how many partitions are read, of how many.
    pub fn about(&self) -> (f64, f64) {
        let all = self.chosen.placed.count() as f64;
        let most = self.chosen.only.as_ref().map_or(all, |o| o.len() as f64);
        let part = |k: &Known, count: usize| match k {
            Known::Nothing => count as f64,
            Known::Equal(l) => (l.iter().map(|(_, v)| v.len() as f64).product::<f64>()).min(count as f64),
            Known::Between { low: Some(_), high: Some(_), .. } => (count as f64 * 0.1).max(1.0),
            Known::Between { .. } => (count as f64 * 0.4).max(1.0),
        };
        let p = &self.chosen.placed;
        ((part(&self.main, p.ids.len()) * part(&self.sub, p.ids[0].len())).clamp(1.0, most.max(1.0)), all)
    }

    /// The partitions there can be rows in, in their order. `given`: what [`Wanted::values`] are now;
    /// `None` when they aren't known, and then every one is.
    pub fn ids(&self, given: Option<Vec<Value>>, types: &[Type], env: &mut Env) -> Vec<u32> {
        let p = &self.chosen.placed;
        let before = env.warnings.clone();
        let mut given = given.map(Vec::into_iter);
        let mut some = |f: &Function, k: &Known, count: usize| -> Vec<usize> {
            let Some(g) = &mut given else { return (0..count).collect() };
            let values: Vec<Value> = g.take(k.values().len()).collect();
            // What can't be said now is for the condition itself to say.
            f.chosen(k, values, types, env).ok().flatten().unwrap_or_else(|| (0..count).collect())
        };
        let mains = some(&p.main, &self.main, p.ids.len());
        let subs = p.sub.as_ref().map_or(vec![0], |s| some(s, &self.sub, p.ids[0].len()));
        env.warnings = before;
        let all = mains.iter().flat_map(|m| subs.iter().map(|s| p.ids[*m][*s]));
        all.filter(|id| self.chosen.only.as_ref().is_none_or(|o| o.contains(id))).collect()
    }
}

impl Function {
    /// Which partitions rows can be in, rising; `None` for all of them.
    fn chosen(&self, k: &Known, values: Vec<Value>, types: &[Type], env: &mut Env) -> Result<Option<Vec<usize>>> {
        let mut row: Row = vec![Value::Null; types.len()];
        match k {
            Known::Nothing => Ok(None),
            Known::Equal(list) => {
                let mut values = values.into_iter();
                let mut each: Vec<(usize, Vec<Value>)> = Vec::with_capacity(list.len());
                for (c, l) in list {
                    let mut its = Vec::with_capacity(l.len());
                    for (v, e) in values.by_ref().take(l.len()).zip(l) {
                        if v.is_null() {
                            its.push(v);
                            continue;
                        }
                        // A value the column can't have is in no row.
                        if let crate::exec::Place::At(v) = crate::exec::place(&v, &e.ty, &types[*c], env)? {
                            its.push(v);
                        }
                    }
                    each.push((*c, its));
                }
                let mut out = Vec::new();
                for mut n in 0..each.iter().map(|(_, v)| v.len()).product() {
                    for (c, its) in &each {
                        row[*c] = its[n % its.len()].clone();
                        n /= its.len();
                    }
                    let values = self.evaluate(&row, env)?;
                    out.extend(self.place(&values, env)?);
                }
                out.sort_unstable();
                out.dedup();
                Ok(Some(out))
            }
            Known::Between { column, low, high } => {
                use crate::exec::Place;
                let Some(Follows { itself, no_zeros, .. }) = follows(self) else { return Ok(None) };
                let ty = &types[*column];
                // The value next to one, where none can lie between them.
                let beside = |v: &Value, by| if matches!(v, Value::DateTime(_)) && !no_zeros { None } else { beside(v, ty, by) };
                let mut values = values.into_iter();
                let mut from = Vec::new();
                let mut unknown = false;
                if let Some((e, included)) = low {
                    let v = values.next().expect("a value for each");
                    let v = match crate::exec::place(&v, &e.ty, ty, env)? {
                        _ if v.is_null() => return Ok(Some(vec![])),
                        Place::Over => return Ok(Some(vec![])),
                        Place::Under => None,
                        Place::At(v) => Some(if *included { v } else { beside(&v, 1).unwrap_or(v) }),
                        // Rather one partition too many.
                        Place::Beside(v, _) => Some(v),
                    };
                    if let Some(v) = v {
                        from = self.edge(row.clone(), *column, near(v, ty, -1), itself, env)?.unwrap_or_default();
                        unknown = no_zeros;
                    }
                }
                let mut to = vec![TOP];
                if let Some((e, included)) = high {
                    let v = values.next().expect("a value for each");
                    let v = match crate::exec::place(&v, &e.ty, ty, env)? {
                        _ if v.is_null() => return Ok(Some(vec![])),
                        Place::Under => return Ok(Some(vec![])),
                        Place::Over => None,
                        Place::At(v) => Some((*included, v)),
                        Place::Beside(v, _) => Some((true, v)),
                    };
                    if let Some((included, v)) = v {
                        let under = if included { None } else { beside(&v, -1) };
                        let exact = included || under.is_some();
                        if let Some(mut k) = self.edge(row, *column, near(under.unwrap_or(v), ty, 1), itself, env)? {
                            if exact || !itself {
                                k.push(TOP);
                            }
                            to = k;
                        }
                    }
                }
                Ok(Some(match &self.how {
                    How::Range(ends) => {
                        let first = ends.partition_point(|e| *e <= from);
                        let last = ends.partition_point(|e| *e < to).min(ends.len().saturating_sub(1));
                        let zero = (unknown && first > 0).then_some(0);
                        zero.into_iter().chain(first..last + 1).collect()
                    }
                    How::List(all) => {
                        let mut out: Vec<usize> = all.iter().filter(|(k, _)| **k >= from && **k < to || unknown && k[0] == 0).map(|(_, p)| *p).collect();
                        out.sort_unstable();
                        out.dedup();
                        out
                    }
                    _ => return Ok(None),
                }))
            }
        }
    }

    /// The key of the function's first argument where its column has a value; `None` where that is NULL.
    fn edge(&self, mut row: Row, column: usize, v: Value, itself: bool, env: &mut Env) -> Result<Option<Vec<u8>>> {
        row[column] = v;
        let arg = &self.args[0];
        let v = if itself { row[column].clone() } else { evaluate(arg, &row, env)? };
        if v.is_null() {
            return Ok(None);
        }
        key(self.is_number(), &[v], std::slice::from_ref(&arg.ty), env).map(Some)
    }

    fn evaluate(&self, row: &[Value], env: &mut Env) -> Result<Vec<Value>> {
        self.args.iter().map(|a| evaluate(a, row, env)).collect()
    }
}

/// The value of an expression that is the same whenever it's asked: EXPLAIN's.
pub fn constant(e: &Expr, env: &mut Env) -> Option<Value> {
    use ExprKind::*;
    let depends = |e: &Expr| matches!(e.kind, Slot(_) | Outer(..) | UserVar(_) | AssignUserVar(..) | UserLock(..) | Stored(..) | Scalar(_) | Exists(_) | Quantified { .. } | Match(..));
    if e.any(&mut { depends }) { None } else { evaluate(e, &[], env).ok() }
}

/// An expression that needs nothing but its row; an error when it does.
pub fn evaluate(e: &Expr, row: &[Value], env: &mut Env) -> Result<Value> {
    let mut none = crate::kept::UserVars::default();
    let mut scope = Scope { env, user_vars: &mut none, outer: &[], answers: &[], subqueries: &[], searches: &Default::default(), done: &mut Vec::new(), met: 0, shows: false };
    match scope.eval(e, row) {
        Ok(v) => Ok(v),
        Err(Stop::Failed(e)) => Err(e),
        Err(_) => Err(Error::new(1486, "Constant, random or timezone-dependent expressions in (sub)partitioning function are not allowed")),
    }
}

/// The next value of a type that has one, or the one before.
fn beside(v: &Value, ty: &Type, by: i64) -> Option<Value> {
    match v {
        Value::Int(n) => n.checked_add(by).map(Value::Int),
        Value::UInt(n) if ty.is_integer() => n.checked_add_signed(by).map(Value::UInt),
        Value::DateTime(d) if !d.has_zero_part() => {
            let step = if ty.kind == Kind::Date { 86_400_000_000 } else { 10i64.pow(6 - ty.scale.min(6) as u32) };
            DateTime::from_linear(d.linear() + by * step).map(Value::DateTime)
        }
        _ => None,
    }
}

/// One local time can be two moments, an hour apart: both are looked at.
fn near(v: Value, ty: &Type, by: i64) -> Value {
    match v {
        Value::Timestamp(t) if ty.kind == Kind::Timestamp => Value::Timestamp((t + by * 7_200_000_000).max(0)),
        v => v,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typing;

    fn function(how: How) -> Function {
        Function { args: vec![typing::column(0, Type::int(Kind::Int, false), true)], how }
    }

    #[test]
    fn hashes_are_the_manuals() {
        let mut env = Env::default();
        let mut at = |linear, count, n: i64| function(How::Hash { linear, count }).place(&[Value::Int(n)], &mut env).unwrap().unwrap();
        // From a real server: HASH(id) PARTITIONS 3, and LINEAR HASH(id) PARTITIONS 6.
        assert_eq!([-1, -2, -4, 0, 5].map(|n| at(false, 3, n)), [1, 2, 1, 0, 2]);
        let f = function(How::Hash { linear: false, count: 7 });
        assert_eq!(f.place(&[Value::Null], &mut Env::default()).unwrap(), Some(1));
        assert_eq!([0, 1, 2, 3, 4, 5, 6, 7, 8, 13, -1, -3].map(|n| at(true, 6, n)), [0, 1, 2, 3, 4, 5, 2, 3, 0, 5, 3, 5]);
    }

    #[test]
    fn a_bound_reads_the_partitions_its_rows_are_in() {
        let mut env = Env::default();
        let ints = [Type::int(Kind::Int, false)];
        let mut ends: Vec<Vec<u8>> = [10, 20, 30].map(|n| end(true, &[Some(Value::Int(n))], &ints, &mut Env::default()).unwrap()).into();
        ends.push(vec![TOP]);
        let f = function(How::Range(ends));
        let mut read = |low: Option<(i64, bool)>, high: Option<(i64, bool)>| {
            let side = |b: Option<(i64, bool)>| b.map(|(n, i)| (typing::constant(Value::Int(n), ints[0].clone()), i));
            let k = Known::Between { column: 0, low: side(low), high: side(high) };
            let values = k.values().into_iter().map(|e| match &e.kind { ExprKind::Const(v) => v.clone(), _ => unreachable!() }).collect();
            f.chosen(&k, values, &ints, &mut env).unwrap().unwrap()
        };
        assert_eq!(read(Some((10, true)), Some((20, false))), [1]);
        assert_eq!(read(Some((9, false)), Some((20, true))), [1, 2]);
        assert_eq!(read(None, Some((9, true))), [0]);
        assert_eq!(read(Some((30, true)), None), [3]);
        assert_eq!(read(Some((25, true)), Some((5, true))), [0usize; 0]);
    }

    #[test]
    fn the_columns_of_an_expression_are_its_quoted_names() {
        assert_eq!(names_in("(`id` + abs(`a``b`))"), ["id", "a`b"]);
    }
}
