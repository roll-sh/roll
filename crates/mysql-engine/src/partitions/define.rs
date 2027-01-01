//! Making and changing partitions: what CREATE TABLE and ALTER TABLE say of them, and the rows that move.

use super::{By, MOST, Once, Part, Partition, Partitioning, Said, not_managed};
use crate::api::Sink;
use crate::bind::rules::Rules;
use crate::catalog::store::Change;
use crate::catalog::{IndexKind, Relation, Table, same_name};
use crate::dml::Writer;
use crate::error::from_store;
use crate::exec::{Cx, Expressions};
use crate::family::name_of;
use crate::names::Name;
use crate::rows::Rows;
use crate::session::Session;
use kv_store::{LockMode, ScanOptions, Span};
use mysql_parser::ast::{self, AlterAction as A, BinaryOp, ExprKind as E, PartitionBound, PartitionBy, PartitionTask as T, PartitionValues, UnaryOp};
use mysql_types::{Error, Kind, Result, Type, Value, cast, value};
use std::sync::Arc;

/// The functions the manual allows in a partitioning expression, besides `EXTRACT`.
const ALLOWED: [&str; 22] = [
    "abs", "ceiling", "datediff", "day", "dayofmonth", "dayofweek", "dayofyear", "floor", "hour", "microsecond", "minute", "mod", "month",
    "quarter", "second", "time_to_sec", "to_days", "to_seconds", "unix_timestamp", "weekday", "year", "yearweek",
];

fn syntax(what: &str) -> Error {
    Error::new(1064, format!("{what} near '' at line 1"))
}

fn duplicate(name: &str) -> Error {
    Error::new(1517, format!("Duplicate partition name {name}"))
}

fn in_list(verb: &str) -> Error {
    Error::new(1507, format!("Error in list of partitions to {verb}"))
}

/// Why an expression can't divide a table.
fn check(t: &Table, e: &ast::Expr) -> Result<()> {
    if !crate::walk::any(e, &mut |e| matches!(e.kind, E::Column(_))) {
        return Err(Error::new(1486, "Constant, random or timezone-dependent expressions in (sub)partitioning function are not allowed"));
    }
    let blob = |ty: Type| ty.is_blob() || ty.kind == Kind::Json;
    if crate::walk::any(e, &mut |e| matches!(&e.kind, E::Column(c) if t.column(&c.name.name).and_then(|c| c.ty.to_type().ok()).is_some_and(blob))) {
        return Err(Error::new(1502, "A BLOB field is not allowed in partition function"));
    }
    // (A column alone is refused for its type, where it is.)
    if matches!(e.kind, E::Column(_)) { Ok(()) } else { allowed(t, e, None) }
}

/// The columns a function gives the same for whoever asks, and whenever, by their types. `None`: any.
fn same_for_all(e: &ast::Expr) -> Option<&'static [&'static str]> {
    use ast::IntervalUnit as U;
    const DAYS: &[&str] = &["date", "datetime"];
    const TIMES: &[&str] = &["time", "datetime"];
    match &e.kind {
        E::Func { name, .. } => match name.name.name.as_str() {
            "datediff" | "day" | "dayofmonth" | "dayofweek" | "dayofyear" | "month" | "quarter" | "to_days" | "to_seconds" | "weekday" | "year" | "yearweek" => Some(DAYS),
            "hour" | "microsecond" | "minute" | "second" | "time_to_sec" => Some(TIMES),
            // Which day a moment is on depends on who asks; its number of seconds doesn't.
            "unix_timestamp" => Some(&["timestamp"]),
            _ => None,
        },
        E::Extract { unit, .. } => Some(match unit {
            U::Year | U::Quarter | U::Month | U::Day | U::YearMonth => DAYS,
            // Which week it is is a setting of the session's.
            U::Week => &[],
            U::DayHour | U::DayMinute | U::DaySecond | U::DayMicrosecond => &["datetime"],
            _ => TIMES,
        }),
        _ => None,
    }
}

fn allowed(t: &Table, e: &ast::Expr, asks: Option<&[&str]>) -> Result<()> {
    let varies = || Err(Error::new(1486, "Constant, random or timezone-dependent expressions in (sub)partitioning function are not allowed"));
    let ok = match &e.kind {
        // (Of anything else a function of dates makes a date as the session does.)
        k if asks.is_some() && !matches!(k, E::Column(_)) => return varies(),
        E::Literal(_) => true,
        E::Column(c) => match (t.column(&c.name.name), asks) {
            (Some(c), Some(kinds)) if !kinds.contains(&&*c.ty.kind) => return varies(),
            (Some(c), None) if c.ty.kind == "timestamp" => return varies(),
            _ => true,
        },
        E::Unary { op: UnaryOp::Neg, .. } | E::Extract { .. } => true,
        // (It would be a number as its collation reads it.)
        E::Binary { op: BinaryOp::IntDiv, left, right } if [left, right].into_iter().any(|e| is_text(t, e)) => false,
        E::Binary { op, .. } => matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::IntDiv | BinaryOp::Mod),
        E::Func { name, .. } => name.schema.is_none() && ALLOWED.contains(&name.name.name.as_str()),
        _ => false,
    };
    if !ok {
        return Err(Error::new(1564, "This partition function is not allowed"));
    }
    // How YEARWEEK counts is said beside its date.
    let mode = |n: usize| n > 0 && matches!(&e.kind, E::Func { name, .. } if name.name.name == "yearweek");
    crate::walk::children(e).into_iter().enumerate().try_for_each(|(n, c)| allowed(t, c, same_for_all(e).filter(|_| !mode(n))))
}

/// A column of texts that have a collation.
fn is_text(t: &Table, e: &ast::Expr) -> bool {
    let E::Column(c) = &e.kind else { return false };
    let ty = t.column(&c.name.name).and_then(|c| c.ty.to_type().ok());
    ty.is_some_and(|ty| ty.is_string() && !ty.is_binary() || matches!(ty.kind, Kind::Enum | Kind::Set))
}

fn by(t: &Table, p: &PartitionBy) -> Result<By> {
    let expr = |e: &ast::Expr| check(t, e).and_then(|_| crate::ddl::kept(e, false));
    let names = |c: &[ast::Ident]| -> Result<Vec<String>> {
        let mut out: Vec<String> = Vec::with_capacity(c.len());
        for c in c {
            let Some(c) = t.column(&c.name) else { return Err(Error::new(1488, "Field in list of fields for partition function not found in table")) };
            if out.contains(&c.name) {
                return Err(Error::new(1652, "Duplicate partition field name"));
            }
            out.push(c.name.clone());
        }
        Ok(out)
    };
    Ok(match p {
        PartitionBy::Hash { linear, expr: e } => By::Hash { linear: *linear, expr: expr(e)? },
        PartitionBy::Key { linear, algorithm, columns } => By::Key { linear: *linear, algorithm: *algorithm, columns: names(columns)? },
        PartitionBy::Range(e) => By::Range(expr(e)?),
        PartitionBy::List(e) => By::List(expr(e)?),
        PartitionBy::RangeColumns(c) => By::RangeColumns(names(c)?),
        PartitionBy::ListColumns(c) => By::ListColumns(names(c)?),
    })
}

fn said(options: &[ast::PartitionOption]) -> Said {
    let mut s = Said::default();
    for o in options {
        match o {
            ast::PartitionOption::Comment(c) => s.comment = String::from_utf8_lossy(c).into(),
            ast::PartitionOption::MaxRows(n) => s.max_rows = Some(*n),
            ast::PartitionOption::MinRows(n) => s.min_rows = Some(*n),
            // Every engine is this one, and nothing is kept in files.
            _ => {}
        }
    }
    s
}

impl Partitioning {
    /// The functions of a table whose columns were given other types, which they may not take: what a text says of a
    /// year depends on who asks.
    pub(crate) fn check_again(&self, t: &Table) -> Result<()> {
        for b in std::iter::once(&self.by).chain(&self.sub) {
            if let By::Hash { expr, .. } | By::Range(expr) | By::List(expr) = b {
                let parsed = mysql_parser::parse(format!("DO {expr}").as_bytes(), &mysql_parser::Mode::default()).map_err(crate::error::from_parser)?;
                // (Of a column by itself the type is all there is to it, and its own check says so.)
                if let ast::StatementKind::Do(list) = &parsed.statement.kind && !matches!(list[0].kind, E::Column(_)) {
                    check(t, &list[0])?;
                }
            }
        }
        Ok(())
    }

    /// Names are used once, and there aren't too many.
    fn check(&self) -> Result<()> {
        let mut seen: Vec<String> = Vec::new();
        let names = self.partitions.iter().map(|p| &p.name).chain(self.partitions.iter().flat_map(|p| &p.parts).map(|p| &p.name));
        for n in names.filter(|n| !n.is_empty()) {
            crate::ddl::check_name(n).map_err(|_| Error::new(1567, "Incorrect partition name"))?;
            seen.push(n.to_lowercase());
        }
        seen.sort();
        if let Some(w) = seen.windows(2).find(|w| w[0] == w[1]) {
            return Err(duplicate(&w[0]));
        }
        if self.ids().count() > MOST {
            return Err(Error::new(1499, "Too many partitions (including subpartitions) were defined"));
        }
        Ok(())
    }

    /// Partitions no statement describes: `p3`, `p4`.
    fn plain(&mut self, count: u64) -> Result<Vec<Partition>> {
        if count > MOST as u64 {
            return Err(Error::new(1499, "Too many partitions (including subpartitions) were defined"));
        }
        let mut out = Vec::new();
        let mut at = self.partitions.len();
        while (out.len() as u64) < count {
            let name = format!("p{at}");
            at += 1;
            if self.partitions.iter().all(|p| !same_name(&p.name, &name)) {
                let id = self.take();
                out.push(Partition { name, parts: vec![Part { id, ..Part::default() }], ..Partition::default() });
            }
        }
        Ok(out)
    }

    /// New numbers for all of them: every row is to be put in its place again.
    fn renumber(&mut self) -> Vec<u32> {
        let old: Vec<u32> = self.ids().collect();
        let mut next = self.next;
        for p in self.partitions.iter_mut().flat_map(|p| &mut p.parts) {
            p.id = next;
            next += 1;
        }
        self.next = next;
        old
    }
}

impl Session {
    /// `PARTITION BY …` of a table as it is written; the table with its partitions.
    pub(crate) async fn partitioned(&mut self, mut t: Table, p: &ast::Partitioning) -> Result<Table> {
        let main = by(&t, &p.by)?;
        let sub = p.sub.as_ref().map(|(s, _)| by(&t, s)).transpose()?;
        if sub.is_some() && main.hashes() {
            return Err(Error::new(1500, "It is only possible to mix RANGE/LIST partitioning with HASH/KEY partitioning for subpartitioning"));
        }
        if p.count == Some(0) {
            return Err(Error::new(1504, "Number of partitions = 0 is not an allowed value"));
        }
        if p.partitions.is_empty() && !main.hashes() {
            return Err(Error::new(1492, format!("For {} partitions each partition must be defined", if main.ranges() { "RANGE" } else { "LIST" })));
        }
        if p.count.is_some_and(|n| !p.partitions.is_empty() && n != p.partitions.len() as u64) {
            return Err(syntax("Wrong number of partitions defined, mismatch with previous setting"));
        }
        let within = match &p.sub {
            None => 0,
            Some((_, Some(0))) => return Err(Error::new(1504, "Number of subpartitions = 0 is not an allowed value")),
            Some((_, Some(n))) => usize::try_from(*n).unwrap_or(usize::MAX),
            Some((_, None)) => p.partitions.first().map_or(1, |p| p.subpartitions.len().max(1)),
        };
        if within > MOST {
            return Err(Error::new(1499, "Too many partitions (including subpartitions) were defined"));
        }
        let column = t.next_column;
        t.next_column += 1;
        let mut made = Partitioning {
            column, by: main, sub, partitions: vec![], listed: !p.partitions.is_empty(),
            sub_listed: p.partitions.iter().any(|p| !p.subpartitions.is_empty()), next: 1, rules: crate::catalog::rules_now(), bound: Once::default(),
        };
        made.partitions = match p.partitions.is_empty() {
            true => made.plain(p.count.unwrap_or(1))?,
            false => self.definitions(&t, &mut made, &p.partitions, within).await?,
        };
        made.check()?;
        t.partitioning = Some(made);
        t.divided(None)
    }

    /// Partitions as a statement defines them, `within` each so many (0: they aren't divided).
    async fn definitions(&mut self, t: &Table, p: &mut Partitioning, list: &[ast::PartitionDef], within: usize) -> Result<Vec<Partition>> {
        let types = match &p.by {
            By::RangeColumns(c) | By::ListColumns(c) => Some(c.iter().filter_map(|c| t.column(c)).map(|c| c.ty.to_type()).collect::<Result<Vec<_>>>()?),
            _ => None,
        };
        let mut out = Vec::with_capacity(list.len());
        for d in list {
            let name = d.name.name.clone();
            let values = match (&d.values, &p.by) {
                (None, By::Hash { .. } | By::Key { .. }) => vec![],
                (Some(PartitionValues::LessThan(ends)), By::Range(_) | By::RangeColumns(_)) => {
                    let mut row = Vec::with_capacity(ends.len());
                    for (n, e) in ends.iter().enumerate() {
                        row.push(match e {
                            PartitionBound::MaxValue => "MAXVALUE".to_string(),
                            PartitionBound::Value(e) => match self.constant(e, &name, types.as_ref().map(|t| t.get(n))).await? {
                                t if t == "NULL" => return Err(Error::new(1566, "Not allowed to use NULL value in VALUES LESS THAN")),
                                t => t,
                            },
                        });
                    }
                    vec![row]
                }
                (Some(PartitionValues::In(rows)), By::List(_) | By::ListColumns(_)) => {
                    let mut all = Vec::with_capacity(rows.len());
                    for r in rows {
                        let mut row = Vec::with_capacity(r.len());
                        for (n, e) in r.iter().enumerate() {
                            row.push(self.constant(e, &name, types.as_ref().map(|t| t.get(n))).await?);
                        }
                        all.push(row);
                    }
                    // NULL stands first.
                    if types.is_none() {
                        all.sort_by_key(|r| r[0] != "NULL");
                    }
                    all
                }
                (Some(PartitionValues::LessThan(_)), _) => return Err(Error::new(1480, "Only RANGE PARTITIONING can use VALUES LESS THAN in partition definition")),
                (Some(PartitionValues::In(_)), _) => return Err(Error::new(1480, "Only LIST PARTITIONING can use VALUES IN in partition definition")),
                (None, by) if by.ranges() => return Err(syntax("Syntax error: RANGE PARTITIONING requires definition of VALUES LESS THAN for each partition")),
                (None, _) => return Err(syntax("Syntax error: LIST PARTITIONING requires definition of VALUES IN for each partition")),
            };
            if values.iter().any(|v| v.len() != types.as_ref().map_or(1, Vec::len)) {
                return Err(Error::new(1653, "Inconsistency in usage of column lists for partitioning"));
            }
            if !d.subpartitions.is_empty() && d.subpartitions.len() != within {
                return Err(syntax("Wrong number of subpartitions defined, mismatch with previous setting"));
            }
            let parts = (0..within.max(1)).map(|n| {
                let (name, said) = match d.subpartitions.get(n) {
                    Some((name, options)) => (name.name.clone(), said(options)),
                    None if within > 0 => (format!("{name}sp{n}"), said(&d.options)),
                    None => (String::new(), Said::default()),
                };
                Part { id: p.take(), name, said }
            }).collect();
            out.push(Partition { name, values, said: said(&d.options), parts });
        }
        Ok(out)
    }

    /// A value a partition is defined by, as it's shown. `column`: the type of its column, of COLUMNS.
    async fn constant(&mut self, e: &ast::Expr, partition: &str, column: Option<Option<&Type>>) -> Result<String> {
        let (v, from) = self.alone(e, &[]).await?
            .ok_or_else(|| Error::new(1486, "Constant, random or timezone-dependent expressions in (sub)partitioning function are not allowed"))?;
        if v.is_null() {
            return Ok("NULL".into());
        }
        let Some(ty) = column else {
            return match v {
                Value::Int(n) => Ok(n.to_string()),
                Value::UInt(n) => Ok(n.to_string()),
                _ => Err(Error::new(1697, format!("VALUES value for partition '{partition}' must have type INT"))),
            };
        };
        let wrong = || Error::new(1654, "Partition column values of incorrect type");
        let ty = ty.ok_or_else(|| Error::new(1653, "Inconsistency in usage of column lists for partitioning"))?;
        let fits = match ty.kind {
            _ if ty.is_integer() => matches!(v, Value::Int(_) | Value::UInt(_)),
            Kind::Date | Kind::DateTime => from.is_string() || from.has_date(),
            _ => from.is_string(),
        };
        if !fits {
            return Err(wrong());
        }
        let mut env = self.env();
        (env.writing, env.mode.strict) = (true, true);
        let v = cast::store(&v, &from, ty, "", &mut env).map_err(|_| wrong())?;
        let text = value::text(&v, ty, &env.zone).unwrap_or_default();
        Ok(if ty.is_integer() { String::from_utf8_lossy(&text).into() } else { crate::show::string(&ty.charset().decode_lossy(&text)) })
    }

    /// An ALTER TABLE that is about partitions alone. `None`: it isn't, or is the copying ALTER's.
    pub(crate) async fn alter_partitions(&mut self, a: &ast::AlterTable, old: &Table) -> Result<bool> {
        let action = match &a.actions[..] {
            [A::PartitionBy(_) | A::RemovePartitioning] => return Ok(false),
            [action @ (A::AddPartitions(_) | A::AddPartitionCount(_) | A::DropPartitions(_) | A::CoalescePartitions(_)
                | A::ReorganizePartitions { .. } | A::ExchangePartition { .. } | A::Partitions { .. })] => action,
            _ => return Ok(false),
        };
        crate::online::partitions(a, action)?;
        let mut p = old.partitioning.clone().ok_or_else(not_managed)?;
        let written = old.as_written().into_owned();
        let hashes = p.by.hashes();
        let each_defined = || Error::new(1492, format!("For {} partitions each partition must be defined", if p.by.ranges() { "RANGE" } else { "LIST" }));
        let within = if p.sub.is_some() { p.partitions[0].parts.len() } else { 0 };
        // Partitions whose rows go, and whose rows are put in their place again.
        let (mut gone, mut moved): (Vec<u32>, Vec<u32>) = (vec![], vec![]);
        match action {
            A::AddPartitions(list) => {
                let new = self.definitions(&written, &mut p, list, within).await?;
                p.partitions.extend(new);
                if hashes {
                    moved = p.renumber();
                }
            }
            A::AddPartitionCount(_) if !hashes => return Err(each_defined()),
            A::AddPartitionCount(0) => return Err(Error::new(1514, "At least one partition must be added")),
            A::AddPartitionCount(n) => {
                let new = p.plain(*n)?;
                p.partitions.extend(new);
                moved = p.renumber();
            }
            A::DropPartitions(_) if hashes => return Err(Error::new(1512, "DROP PARTITION can only be used on RANGE/LIST partitions")),
            A::DropPartitions(names) => {
                for n in names {
                    let at = p.partitions.iter().position(|p| same_name(&p.name, &n.name)).ok_or_else(|| in_list("DROP"))?;
                    gone.extend(p.partitions.remove(at).parts.iter().map(|p| p.id));
                }
                if p.partitions.is_empty() {
                    return Err(Error::new(1508, "Cannot remove all partitions, use DROP TABLE instead"));
                }
            }
            A::CoalescePartitions(_) if !hashes => return Err(Error::new(1509, "COALESCE PARTITION can only be used on HASH/KEY partitions")),
            A::CoalescePartitions(0) => return Err(Error::new(1515, "At least one partition must be coalesced")),
            A::CoalescePartitions(n) if *n >= p.partitions.len() as u64 => return Err(Error::new(1508, "Cannot remove all partitions, use DROP TABLE instead")),
            A::CoalescePartitions(n) => {
                moved = p.renumber_and_keep(p.partitions.len() - *n as usize);
            }
            A::ReorganizePartitions { names, into } => {
                if names.is_empty() {
                    if !hashes {
                        return Err(Error::new(1511, "REORGANIZE PARTITION without parameters can only be used on auto-partitioned tables using HASH PARTITIONs"));
                    }
                    return Ok(true);
                }
                if hashes {
                    return Err(Error::new(1510, "REORGANIZE PARTITION can only be used to reorganize partitions not to change their numbers"));
                }
                let mut places = names.iter().map(|n| p.partitions.iter().position(|p| same_name(&p.name, &n.name)).ok_or_else(|| in_list("REORGANIZE"))).collect::<Result<Vec<_>>>()?;
                places.sort_unstable();
                if places.windows(2).any(|w| w[0] == w[1]) {
                    return Err(in_list("REORGANIZE"));
                }
                let (first, last) = (places[0], *places.last().expect("one at least"));
                if p.by.ranges() && last - first + 1 != places.len() {
                    return Err(Error::new(1519, "When reorganizing a set of partitions they must be in consecutive order"));
                }
                let new = self.definitions(&written, &mut p, into, within).await?;
                let ends = p.partitions[last].values.clone();
                let was_last = last + 1 == p.partitions.len();
                for at in places.iter().rev() {
                    moved.extend(p.partitions.remove(*at).parts.iter().map(|p| p.id));
                }
                let new_end = new.last().map(|p| p.values.clone());
                p.partitions.splice(first..first, new);
                if p.by.ranges() && new_end.as_ref() != Some(&ends) {
                    let total = || Error::new(1520, "Reorganize of range partitions cannot change total ranges except for last partition where it can extend the range");
                    if !was_last {
                        return Err(total());
                    }
                    // Beside each other the old end and the new one say whether it reaches as far.
                    let two = [ends, new_end.unwrap_or_default()].map(|values| Partition { values, parts: vec![Part::default()], ..Partition::default() });
                    let both = Table { partitioning: Some(Partitioning { partitions: two.into(), sub: None, bound: Once::default(), ..p.clone() }), ..written.clone() };
                    self.rules_of(&both.divided(None)?).await.map_err(|e| if e.code == 1493 || e.code == 1481 { total() } else { e })?;
                }
            }
            A::Partitions { what: T::Truncate, names } => {
                gone = the_named(&p, names, |n| Error::new(1735, format!("Unknown partition '{n}' in table '{}'", old.name)))?;
                for part in p.partitions.iter_mut().flat_map(|p| &mut p.parts).filter(|p| gone.contains(&p.id)) {
                    part.id = p.next;
                    p.next += 1;
                }
            }
            A::Partitions { what: T::Rebuild, names } => {
                the_named(&p, names, |_| in_list("REBUILD"))?;
                return Ok(true);
            }
            A::Partitions { what: T::Discard | T::Import, .. } => return Err(Error::unsupported("tablespaces")),
            A::ExchangePartition { name, table, validation } => return self.exchange(old, &p, &name.name, table, *validation != Some(false)).await.map(|_| true),
            _ => return Err(Error::unsupported("this change of partitions")),
        }
        p.check()?;
        p.bound = Once::default();
        let new = Table { partitioning: Some(p), version: old.version + 1, stats: None, ..written }.divided(None)?;
        let rules = self.rules_of(&new).await?;
        let engine = self.engine.clone();
        let mut change = engine.catalog.change()?;
        if !moved.is_empty() {
            self.engine.has_room(&old.name)?;
            change.tx.grows(true);
            self.place_again(&change, old, &new, &rules, &moved).await.map_err(crate::error::full_of(&old.name))?;
            change.tx.grows(false);
        }
        for id in gone.into_iter().chain(moved) {
            change.drop_partition(old, id)?;
        }
        change.put_table(new, Some(old)).await?;
        change.commit().await?;
        Ok(true)
    }

    /// The rows of some partitions, each in the partition the new definition has for it.
    async fn place_again(&mut self, change: &Change<'_>, old: &Table, new: &Table, rules: &Rules, from: &[u32]) -> Result<()> {
        let to = Rows::new(Arc::new(new.clone()))?;
        let all: Vec<usize> = (0..old.columns.len()).collect();
        let mut env = self.env();
        let mut none = crate::kept::UserVars::default();
        let mut cx = Cx::new(&change.tx, &mut env, &mut none, &self.killer, &self.engine);
        let w = Writer::new(&to, &cx);
        let (at, place) = rules.partition.as_ref().expect("a partitioned table");
        let mut expressions = Expressions::new(Arc::from([]));
        let mut row = vec![Value::Null; new.columns.len()];
        for id in from {
            let range = Span::prefix(super::prefix(old.id, old.clustered().id, *id));
            let mut scan = change.tx.scan(range.into(), ScanOptions::default()).map_err(from_store)?;
            loop {
                let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                for (key, stored) in batch.iter() {
                    cx.step().await?;
                    to.decode(stored, &all, &mut row)?;
                    row[*at] = expressions.value(&mut cx, place, &row).await?;
                    let key = to.key_again(&row, key)?;
                    if let Err(d) = w.insert(&row, key, LockMode::Shared).await? {
                        return Err(w.duplicate(&d, &row, cx.env));
                    }
                }
            }
        }
        Ok(())
    }

    /// `EXCHANGE PARTITION p WITH TABLE t`: the rows of each become the other's.
    async fn exchange(&mut self, old: &Table, p: &Partitioning, partition: &str, with: &ast::ObjectName, validate: bool) -> Result<()> {
        self.engine.has_room(&old.name)?;
        let name = self.full_name(with)?;
        let other = match self.temporary.get(&name).is_some() {
            true => return Err(Error::new(1733, format!("Table to exchange with partition is temporary: '{}'", name.name))),
            false => self.base_table(&name).await?,
        };
        if other.partitioning.is_some() {
            return Err(Error::new(1732, format!("Table to exchange with partition is partitioned: '{}'", name.name)));
        }
        if !other.foreign_keys.is_empty() || !self.engine.catalog.children(&name).await?.is_empty() {
            return Err(Error::new(1740, format!("Table to exchange with partition has foreign key references: '{}'", name.name)));
        }
        if p.sub.is_some() && p.partitions.iter().any(|p| same_name(&p.name, partition)) {
            return Err(Error::new(1734, "Subpartitioned table, use subpartition instead of partition"));
        }
        let id = p.named(partition).ok_or_else(|| Error::new(1735, format!("Unknown partition '{partition}' in table '{}'", old.name)))?[0];
        let mine = old.as_written().into_owned();
        let same = |a: &Table, b: &Table| {
            let columns = |t: &Table| t.columns.iter().map(|c| (c.name.to_lowercase(), c.ty.kind.clone(), c.ty.unsigned, c.ty.length, c.ty.scale, c.ty.collation, c.ty.members.clone(), c.nullable, c.generated.clone())).collect::<Vec<_>>();
            let indexes = |t: &Table| {
                let mut all: Vec<_> = t.indexes.iter().map(|i| {
                    let parts: Vec<_> = i.parts.iter().map(|p| (t.column_by_id(p.column).map(|c| c.name.to_lowercase()), p.prefix, p.desc)).collect();
                    (i.name.clone(), i.is_unique(), parts)
                }).collect();
                all.sort();
                all
            };
            columns(a) == columns(b) && indexes(a) == indexes(b)
        };
        if !same(&mine, &other) {
            return Err(Error::new(1736, "Tables have different definitions"));
        }

        let mut p = p.clone();
        let fresh = p.take();
        for part in p.partitions.iter_mut().flat_map(|p| &mut p.parts).filter(|p| p.id == id) {
            part.id = fresh;
        }
        p.bound = Once::default();
        let new = Table { partitioning: Some(p), version: old.version + 1, stats: None, ..mine }.divided(None)?;
        let rules = self.rules_of(&new).await?;
        let engine = self.engine.clone();
        let mut change = engine.catalog.change()?;
        let theirs = Table { id: engine.catalog.new_table_id(&self.killer).await?, version: other.version + 1, stats: None, ..other.clone() };
        let (from, to) = (Rows::new(Arc::new(old.clone()))?, Rows::new(Arc::new(theirs.clone()))?);
        let (back, into) = (Rows::new(Arc::new(other.clone()))?, Rows::new(Arc::new(new.clone()))?);
        let mut env = self.env();
        let mut none = crate::kept::UserVars::default();
        let mut cx = Cx::new(&change.tx, &mut env, &mut none, &self.killer, &self.engine);
        let (at, place) = rules.partition.as_ref().expect("a partitioned table");
        let mut expressions = Expressions::new(Arc::from([]));
        let all: Vec<usize> = (0..other.columns.len()).collect();
        let out = Span::prefix(super::prefix(old.id, old.clustered().id, id));
        let numbers = self.engine.db.counter(old.id as u64 | crate::statement::HIDDEN).await.map_err(from_store)?;
        for (range, a, b) in [(out, &from, &to), (back.indexes[0].span.clone(), &back, &into)] {
            let goes_in = std::ptr::eq(b, &into);
            let w = Writer::new(b, &cx);
            let mut scan = change.tx.scan(range.into(), ScanOptions::default()).map_err(from_store)?;
            loop {
                let batch = self.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
                if batch.is_empty() {
                    break;
                }
                for (key, stored) in batch.iter() {
                    cx.step().await?;
                    // The partition's column is the last.
                    let mut row = vec![Value::Null; b.table.columns.len()];
                    a.decode(stored, &all, &mut row)?;
                    if goes_in {
                        row[*at] = Value::UInt(fresh as u64);
                        if validate && expressions.value(&mut cx, place, &row).await? != row[*at] {
                            return Err(Error::new(1737, "Found a row that does not match the partition"));
                        }
                    }
                    // A row without a key is known by its number, in all of its table: the other partitions may have it.
                    let key = if goes_in && old.clustered().kind == IndexKind::Hidden {
                        b.key(&row, Some(numbers.take(1, 1, 1, u64::MAX).ok_or_else(|| Error::new(1114, format!("The table '{}' is full", old.name)))?))?
                    } else {
                        b.key_again(&row, key)?
                    };
                    if let Err(d) = w.insert(&row, key, LockMode::Shared).await? {
                        return Err(w.duplicate(&d, &row, cx.env));
                    }
                }
            }
        }
        change.drop_partition(old, id)?;
        change.drop_rows(&other).await?;
        self.count_on(&[old, &other], &[&new, &theirs]).await?;
        change.put_table(new, Some(old)).await?;
        change.put_table(theirs, Some(&other)).await?;
        change.commit().await?;
        Ok(())
    }

    /// `ALTER TABLE … ANALYZE PARTITION p` and its like, which answer rows.
    pub(crate) async fn maintain_partitions(&mut self, a: &ast::AlterTable, more: bool, sink: &mut dyn Sink) -> Result<()> {
        let [A::Partitions { what, names }] = &a.actions[..] else { unreachable!("answers rows") };
        let name = self.full_name(&a.name)?;
        let _held = self.lock_name(Name { ..name.clone() }, crate::names::Mode::Use).await?;
        let t = self.base_table(&name).await?;
        let p = t.partitioning.as_ref().ok_or_else(not_managed)?;
        let op = match what {
            T::Analyze => "analyze",
            T::Check => "check",
            T::Optimize => "optimize",
            _ => "repair",
        };
        let shown = format!("{}.{}", name.schema, name.name);
        let mut rows = Vec::new();
        let mut say = |kind: &str, message: &str| rows.push([shown.as_str(), op, kind, message].map(Value::str).to_vec());
        match the_named(p, names, |_| in_list(&shown)) {
            Err(e) => {
                say("Error", &e.message);
                say("status", "Operation failed");
            }
            Ok(_) => {
                if matches!(what, T::Optimize) {
                    say("note", "Table does not support optimize on partitions. All partitions will be rebuilt and analyzed.");
                }
                if matches!(what, T::Analyze | T::Optimize) && let Some(Relation::Table(t)) = self.engine.catalog.relation(&name.schema, &name.name).await?.as_deref() {
                    self.engine.catalog.analyze(t, crate::exec::work::Budget::reads(&self.engine, &self.killer)).await?;
                }
                say("status", "OK");
            }
        }
        debug_assert_eq!(name_of(&t), name);
        self.table(&crate::upkeep::answer(), rows, more, sink).await
    }
}

/// `ALTER TABLE … ANALYZE PARTITION p` and its like.
pub fn answers_rows(a: &ast::AlterTable) -> bool {
    matches!(&a.actions[..], [A::Partitions { what: T::Analyze | T::Check | T::Optimize | T::Repair, .. }])
}

/// The numbers of partitions by name; `ALL` is no name.
fn the_named(p: &Partitioning, names: &[ast::Ident], unknown: impl Fn(&str) -> Error) -> Result<Vec<u32>> {
    if names.is_empty() {
        return Ok(p.ids().collect());
    }
    let mut out = Vec::new();
    for n in names {
        out.extend(p.named(&n.name).ok_or_else(|| unknown(&n.name))?);
    }
    Ok(out)
}

impl Partitioning {
    /// The first `keep` of them, with new numbers; the numbers of all there were.
    fn renumber_and_keep(&mut self, keep: usize) -> Vec<u32> {
        let old: Vec<u32> = self.ids().collect();
        self.partitions.truncate(keep);
        self.renumber();
        old
    }
}
