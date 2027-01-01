//! `LOAD DATA LOCAL INFILE`: a client's file, read as it comes and written as rows of an INSERT.
//!
//! The file's fields are the rows of a table made for the statement, a few megabytes at a time, and
//! `INSERT INTO t (a, b) SELECT a, b FROM` it does the rest: types, defaults, triggers, keys. All of the file is
//! one statement: an error undoes it whole.
//!
//! LOCAL never fails for a value or a duplicate, unless it says REPLACE: the server has no way to stop a client
//! that is sending, so MySQL takes the row as INSERT IGNORE does. A file of the server's own can't be read: it has none.

use crate::api::{Done, Sink};
use crate::catalog::{Column, DefaultValue, Relation, Table};
use crate::dml::Changed;
use crate::kept::Kept;
use crate::names::Name;
use crate::session::Session;
use crate::statement::undone;
use crate::walk::{self, Names};
use mysql_parser::ast::{self, ColumnName, Expr, ExprKind, Ident, LoadTarget};
use mysql_types::{Charset, Collation, Error, Kind, Result, Row, Type, Value, Warnings};
use std::sync::Arc;

/// Text that is made rows of at once.
const BATCH: usize = 2 << 20;

/// The longest row.
const LONGEST: usize = 256 << 20;

/// How the file is written.
struct Format {
    field_end: Vec<u8>,
    enclosed: Option<u8>,
    escape: Option<u8>,
    line_start: Vec<u8>,
    line_end: Vec<u8>,
    /// How many fields end a line where lines end as fields do.
    width: usize,
}

/// A field, `None` for NULL.
type Field = Option<Vec<u8>>;

impl Format {
    fn of(f: &ast::FileFormat, width: usize) -> Result<Format> {
        let one = |s: &Option<Vec<u8>>, otherwise: Option<u8>| match s.as_deref() {
            None => Ok(otherwise),
            Some([]) => Ok(None),
            Some([b]) => Ok(Some(*b)),
            Some(_) => Err(Error::new(1083, "Field separator argument is not what is expected; check the manual")),
        };
        let field_end = f.fields_terminated.clone().unwrap_or_else(|| b"\t".to_vec());
        let enclosed = one(&f.enclosed, None)?;
        if field_end.is_empty() && enclosed.is_none() {
            return Err(Error::unsupported("LOAD DATA of fields of a fixed width"));
        }
        let line_end = match f.lines_terminated.as_deref() {
            None => b"\n".to_vec(),
            Some([]) => field_end.clone(),
            Some(e) => e.to_vec(),
        };
        Ok(Format { field_end, enclosed, escape: one(&f.escaped, Some(b'\\'))?, line_start: f.lines_starting.clone().unwrap_or_default(), line_end, width })
    }

    /// The first row of `b` and where it ends. `None`: it isn't whole yet, or at the file's `end` there
    /// is none.
    fn row(&self, b: &[u8], end: bool) -> Option<(Vec<Field>, usize)> {
        let mut at = 0;
        if !self.line_start.is_empty() {
            at = b.windows(self.line_start.len()).position(|w| w == self.line_start)? + self.line_start.len();
        }
        if at == b.len() {
            return None;
        }
        // Whether a mark is at a place; `None` when the bytes there don't say yet.
        let is = |at: usize, mark: &[u8]| {
            let there = &b[at.min(b.len())..];
            if there.len() < mark.len() && !end && mark.starts_with(there) { None } else { Some(!mark.is_empty() && there.starts_with(mark)) }
        };
        let mut fields = Vec::new();
        loop {
            // One field, up to the mark after it.
            let mut field = Vec::new();
            let quote = self.enclosed.filter(|q| b.get(at) == Some(q));
            at += quote.is_some() as usize;
            let mut null = false;
            let begins = at;
            let mut open = quote.is_some();
            let over = loop {
                if !open {
                    if self.line_end != self.field_end && is(at, &self.line_end)? {
                        at += self.line_end.len();
                        break true;
                    }
                    if is(at, &self.field_end)? {
                        at += self.field_end.len();
                        break false;
                    }
                }
                let Some(&x) = b.get(at) else {
                    if !end {
                        return None;
                    }
                    break true;
                };
                if Some(x) == self.escape && b.get(at + 1).is_none() && !end {
                    return None;
                }
                match b.get(at + 1) {
                    Some(&y) if Some(x) == self.escape => {
                        null = y == b'N' && at == begins;
                        at += 2;
                        field.push(match y {
                            b'0' => 0,
                            b'b' => 8,
                            b'n' => b'\n',
                            b'r' => b'\r',
                            b't' => b'\t',
                            b'Z' => 26,
                            y => y,
                        });
                        continue;
                    }
                    // Twice in a field in quotes it is itself, once and before a mark the field's end.
                    next if open && Some(x) == quote => {
                        if next.is_none() && !end {
                            return None;
                        }
                        if next == Some(&x) {
                            at += 1;
                        } else if next.is_none() || is(at + 1, &self.field_end)? || is(at + 1, &self.line_end)? {
                            open = false;
                            at += 1;
                            continue;
                        }
                    }
                    _ => {}
                }
                null = false;
                field.push(x);
                at += 1;
            };
            // `\N`, and where fields may be in quotes the word without them.
            let null = quote.is_none() && (null && field == b"N" || self.enclosed.is_some() && field == b"NULL" && b[begins..].starts_with(b"NULL"));
            fields.push((!null).then_some(field));
            if over || self.line_end == self.field_end && fields.len() == self.width {
                return Some((fields, at));
            }
        }
    }
}

/// The file as it comes.
struct File<'a> {
    sink: &'a mut dyn Sink,
    format: Format,
    text: Vec<u8>,
    at: usize,
    ended: bool,
    /// What is read of it and not written yet, in what the database's statements may keep.
    kept: Kept,
    rows: usize,
}

impl File<'_> {
    async fn row(&mut self) -> Result<Option<Vec<Field>>> {
        loop {
            if let Some((row, n)) = self.format.row(&self.text[self.at..], self.ended) {
                self.at += n;
                return Ok(Some(row));
            }
            if self.ended {
                return Ok(None);
            }
            self.text.drain(..self.at);
            self.at = 0;
            // Twice as much each time: a long row isn't looked at again for every packet of it.
            let enough = (self.text.len() * 2).max(64 << 10);
            while self.text.len() < enough && !self.ended {
                match self.sink.file_chunk().await? {
                    Some(b) => {
                        self.kept.set(self.text.len() + b.len() + self.rows)?;
                        self.text.extend_from_slice(&b);
                    }
                    None => self.ended = true,
                }
            }
            if self.text.len() > LONGEST {
                return Err(Error::new(1153, "Got a packet bigger than 'max_allowed_packet' bytes"));
            }
        }
    }
}

/// `SET b = @x`: what the file has for `@x`.
struct FromFile<'a>(&'a [LoadTarget]);

impl Names for FromFile<'_> {
    fn column(&mut self, _: &mut ColumnName) {}
    fn table(&mut self, _: &mut ast::NamedTable) {}
    fn items(&mut self, _: &mut Vec<ast::SelectItem>) {}
    fn join(&mut self, _: &mut ast::Join) {}
    fn expression(&mut self, e: &mut Expr) {
        let ExprKind::UserVar(v) = &e.kind else { return };
        if self.0.iter().any(|t| matches!(t, LoadTarget::UserVar(u) if u.name.eq_ignore_ascii_case(&v.name))) {
            e.kind = ExprKind::Column(plain(&variable(&v.name)));
        }
    }
}

/// What a column gets where the file has nothing for it, or a NULL that it doesn't take.
#[derive(Default)]
struct Otherwise {
    is_column: bool,
    value: Value,
    /// It takes no NULL: its name.
    required: Option<String>,
}

impl Otherwise {
    fn of(c: Option<&Column>, file: Charset) -> Otherwise {
        let Some(c) = c.filter(|c| !c.auto_increment && c.generated.is_none()) else { return Otherwise { is_column: true, ..Otherwise::default() } };
        let value = match &c.default {
            Some(DefaultValue::Text { text, literal: false }) => Value::bytes(Charset::Utf8mb4.convert(text.as_bytes(), file).0),
            None if !c.nullable => c.ty.to_type().map_or(Value::Null, |ty| match () {
                _ if ty.has_date() => Value::str("0000-00-00"),
                _ if ty.is_numeric() || ty.kind == Kind::Time => Value::str("0"),
                _ if ty.kind == Kind::Enum => ty.members.iter().flat_map(|m| m.iter()).next().map_or(Value::Null, |m| Value::bytes(m.to_vec())),
                _ => Value::str(""),
            }),
            _ => Value::Null,
        };
        Otherwise { is_column: true, value, required: (!c.nullable).then(|| c.name.clone()) }
    }
}

fn variable(name: &str) -> String {
    format!("@{}", name.to_lowercase())
}

fn ident(name: &str) -> Ident {
    Ident { name: name.into(), span: Default::default() }
}

fn plain(name: &str) -> ColumnName {
    ColumnName { schema: None, table: None, name: ident(name) }
}

fn the_file() -> Name {
    Name { schema: String::new(), name: "the file".into() }
}

impl Session {
    pub(crate) async fn load_data(&mut self, l: &ast::LoadData, more: bool, sink: &mut dyn Sink) -> Result<Done> {
        if l.xml {
            return Err(Error::unsupported("LOAD XML"));
        }
        if !l.local {
            return Err(Error::new(1290, "The MySQL server is running with the --secure-file-priv option so it cannot execute this statement (this server has no files: use LOAD DATA LOCAL)"));
        }
        let charset = match &l.charset {
            Some(c) => Collation::default_of(crate::typing::charset(&c.name)?),
            None => self.vars.collation("collation_database"),
        };
        // What it's written into, and so the columns of a file that names none.
        let name = self.full_name(&l.table)?;
        let table = match self.load(&name, crate::names::Mode::Write, false).await?.as_deref() {
            Some(Relation::Table(t)) => t.clone(),
            Some(_) => return Err(Error::unsupported("LOAD DATA into a view")),
            None => return Err(Error::new(1146, format!("Table '{}.{}' doesn't exist", name.schema, name.name))),
        };
        let targets: Vec<LoadTarget> = match l.columns.is_empty() {
            true => table.columns.iter().filter(|c| !c.invisible).map(|c| LoadTarget::Column(plain(&c.name))).collect(),
            false => l.columns.clone(),
        };

        let format = Format::of(&l.format, targets.len())?;
        let text = Type::string(Kind::LongText, u32::MAX, charset);
        let (mut columns, mut into, mut items, mut otherwise) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let item = |expr: Expr| ast::SelectItem::Expr { name: String::new(), alias: None, expr };
        for (n, t) in targets.iter().enumerate() {
            let its = match t {
                LoadTarget::Column(c) => c.name.name.clone(),
                LoadTarget::UserVar(v) => variable(&v.name),
            };
            if let LoadTarget::Column(c) = t {
                into.push(c.clone());
                items.push(item(Expr { kind: ExprKind::Column(plain(&its)), span: Default::default() }));
            }
            otherwise.push(match t {
                LoadTarget::Column(c) => Otherwise::of(table.column(&c.name.name), charset.charset()),
                LoadTarget::UserVar(_) => Otherwise::default(),
            });
            columns.push(Column::plain(n as u32, &its, &text));
        }
        for a in &l.set {
            // Its default is what a column gets that nothing is said of.
            if matches!(a.value.kind, ExprKind::Default(None)) {
                continue;
            }
            let mut value = a.value.clone();
            walk::expr(&mut value, &mut FromFile(&targets));
            into.push(a.column.clone());
            items.push(item(value));
        }
        let from = ast::NamedTable { name: ast::ObjectName { schema: Some(ident("")), name: ident(&the_file().name) }, partitions: vec![], alias: None, index_hints: vec![] };
        let select = ast::Select {
            hints: vec![], options: Default::default(), items, from: vec![ast::TableRef { kind: ast::TableRefKind::Table(from), span: Default::default() }], filter: None,
            group_by: vec![], rollup: false, having: None, windows: vec![], span: Default::default(),
        };
        let query = ast::Query { with: None, body: ast::QueryBody::Select(Box::new(select)), order_by: vec![], limit: None, locking: vec![], into: None, span: Default::default() };
        let replace = l.duplicates == Some(ast::OnDuplicate::Replace);
        let insert = ast::Insert {
            hints: vec![], replace, priority: None, ignore: !replace, table: l.table.clone(), partitions: l.partitions.clone(),
            columns: Some(into), source: ast::InsertSource::Query(Box::new(query)), row_alias: None, on_duplicate: vec![],
        };
        let insert = ast::Statement { kind: ast::StatementKind::Insert(Box::new(insert)), span: Default::default() };

        sink.open_file(&l.path).await?;
        self.open_transaction()?;
        self.transaction.holds = true;
        let start = self.transaction.tx.as_deref().expect("just opened").statement();
        let made = Table { name: the_file().name, columns, ..Table::NONE };
        let mut file = File { sink, format, text: Vec::new(), at: 0, ended: false, kept: Kept::new(self.killer.room(&self.engine)), rows: 0 };
        self.loading = true;
        let out = self.load_rows(&mut file, l.skip_lines, made, &otherwise, &insert).await;
        self.loading = false;
        self.forget_lent(&the_file());
        self.rows_before = 0;
        let out = undone(self.transaction.tx.as_deref().expect("it is open"), start, out);
        self.statement_ended(&out).await?;
        let c = out?;
        self.row_count = c.affected as i64;
        if let Some(id) = c.made_id {
            self.last_insert_id = id;
        }
        // A replaced row was deleted and written.
        let deleted = c.affected.saturating_sub(c.changed);
        let info = format!("Records: {}  Deleted: {deleted}  Skipped: {}  Warnings: {}", c.found, if deleted > 0 { 0 } else { c.duplicates }, self.warnings.count);
        Ok(Done { affected_rows: c.affected, last_insert_id: c.made_id.unwrap_or(0), info, ..self.done(more) })
    }

    async fn load_rows(&mut self, file: &mut File<'_>, skip: u64, made: Table, otherwise: &[Otherwise], insert: &ast::Statement) -> Result<Changed> {
        let made = Arc::new(made);
        let mut all = Changed::default();
        for _ in 0..skip {
            if file.row().await?.is_none() {
                break;
            }
        }
        // REPLACE is as strict as `sql_mode` is.
        let strict = self.env().mode.strict && matches!(&insert.kind, ast::StatementKind::Insert(i) if !i.ignore);
        // An error of a row comes after those of the rows before it.
        let mut wrong = None;
        let say = |w: &mut Warnings, wrong: &mut Option<Error>, code, message: String| match strict {
            true => drop(wrong.get_or_insert(Error::new(code, message))),
            false => w.warn(code, message),
        };
        let width = made.columns.len();
        let mut count = 0;
        loop {
            let mut rows: Vec<Row> = Vec::new();
            let mut bytes = 0;
            while bytes < BATCH {
                self.killer.check()?;
                let Some(row) = file.row().await? else { break };
                count += 1;
                // (A variable that nothing was there for is NULL, and that's all.)
                for _ in otherwise.iter().skip(row.len()).filter(|o| o.is_column) {
                    say(&mut self.warnings, &mut wrong, 1261, format!("Row {count} doesn't contain data for all columns"));
                }
                if row.len() > width {
                    say(&mut self.warnings, &mut wrong, 1262, format!("Row {count} was truncated; it contained more data than there were input columns"));
                }
                bytes += row.iter().flatten().map(Vec::len).sum::<usize>() + 32 * width;
                let mut given = row.into_iter();
                let row = otherwise.iter().map(|o| match (given.next(), &o.required) {
                    (Some(Some(f)), _) => Value::bytes(f),
                    (Some(None), None) => Value::Null,
                    (Some(None), Some(column)) => {
                        say(&mut self.warnings, &mut wrong, 1263, format!("Column set to default value; NULL supplied to NOT NULL column '{column}' at row {count}"));
                        o.value.clone()
                    }
                    (None, _) => o.value.clone(),
                }).collect();
                if wrong.is_some() {
                    count -= 1;
                    break;
                }
                rows.push(row);
            }
            // (An empty file's names are to be right too.)
            if rows.is_empty() && wrong.is_none() && self.rows_before + all.found > 0 {
                return Ok(all);
            }
            let last = rows.is_empty();
            if let Some(e) = wrong.take_if(|_| last) {
                return Err(e);
            }
            // A value takes more than its text does in the file.
            file.rows = bytes;
            file.kept.set(file.text.len() + bytes)?;
            self.rows_before = count - rows.len() as u64;
            self.lend(the_file(), Arc::new(Relation::Made(made.clone(), Arc::new(rows.into()))));
            let mut env = self.env();
            let c = self.change_with(insert, &[], &mut env).await;
            self.keep_env(env);
            let c = c?;
            all.found += c.found;
            all.changed += c.changed;
            all.affected += c.affected;
            all.duplicates += c.duplicates;
            all.made_id = all.made_id.or(c.made_id);
            if let Some(e) = wrong.take() {
                return Err(e);
            }
            if last {
                return Ok(all);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(f: ast::FileFormat, text: &str) -> Vec<Vec<Option<String>>> {
        let format = Format::of(&f, 2).unwrap();
        let read = |step: usize| {
            // However the file comes, its rows are the same.
            let (mut out, mut at, mut have) = (Vec::new(), 0, 0);
            loop {
                match format.row(&text.as_bytes()[at..have], have == text.len()) {
                    Some((r, n)) => {
                        at += n;
                        out.push(r.into_iter().map(|f| f.map(|f| String::from_utf8(f).unwrap())).collect::<Vec<_>>());
                    }
                    None if have == text.len() => return out,
                    None => have = (have + step).min(text.len()),
                }
            }
        };
        let whole = read(text.len());
        assert_eq!(read(1), whole);
        assert_eq!(read(3), whole);
        whole
    }

    fn list(rows: &[&[Option<&str>]]) -> Vec<Vec<Option<String>>> {
        rows.iter().map(|r| r.iter().map(|f| f.map(String::from)).collect()).collect()
    }

    #[test]
    fn a_file_is_read_as_the_manual_says() {
        let s = Some;
        assert_eq!(rows(Default::default(), "1\ta b\t\\N\n2\t\\tx\\\\\t\\Nx\n\n3"), list(&[&[s("1"), s("a b"), None], &[s("2"), s("\tx\\"), s("Nx")], &[s("")], &[s("3")]]));
        let csv = ast::FileFormat { fields_terminated: Some(b",".to_vec()), enclosed: Some(b"\"".to_vec()), optionally_enclosed: true, lines_terminated: Some(b"\r\n".to_vec()), ..Default::default() };
        assert_eq!(rows(csv.clone(), "1,\"a \"\"q\"\", b\r\nc\",NULL\r\n\"NULL\",x\"y,\r\n"), list(&[&[s("1"), s("a \"q\", b\r\nc"), None], &[s("NULL"), s("x\"y"), s("")]]));
        assert_eq!(rows(ast::FileFormat { escaped: Some(vec![]), ..csv }, "a\\,\"b\\\"\r\n"), list(&[&[s("a\\"), s("b\\")]]));
        let odd = ast::FileFormat { fields_terminated: Some(b"||".to_vec()), lines_starting: Some(b"xx".to_vec()), lines_terminated: Some(b";".to_vec()), ..Default::default() };
        assert_eq!(rows(ast::FileFormat { lines_terminated: Some(vec![]), ..Default::default() }, "1\t2\t3\t4"), list(&[&[s("1"), s("2")], &[s("3"), s("4")]]));
        assert_eq!(rows(odd, "xx1|2||3;no;junk xx4||5;"), list(&[&[s("1|2"), s("3")], &[s("4"), s("5")]]));
    }
}
