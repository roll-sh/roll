//! Definitions from statements: what CREATE TABLE makes of its text, and what it refuses.

use crate::catalog::{Action, Check, Column, DefaultValue, ForeignKey, Generated, Index, IndexKind, IndexPart, StoredType, Table, same_name};
use crate::plan::{Origin, Output};
use mysql_parser::print::{self, Style};
use mysql_parser::ast::{self, ColumnDefault, IndexKey, IntSize, Literal, TableElement, TableOption, TypeKind};
use mysql_types::types::NOT_FIXED;
use mysql_types::{Collation, Env, Error, Kind, Result, Text, Type, Value, cast, value};

/// Columns and indexes a table may have, as InnoDB does.
const MAX_COLUMNS: usize = 1017;
const MAX_INDEXES: usize = 64;
const MAX_PARTS: usize = 16;
/// Bytes of a key part, and of a whole key.
const MAX_KEY: u64 = 3072;

/// What a table is made in.
pub struct Context<'a> {
    pub env: &'a mut Env,
    /// The schema's default.
    pub collation: Collation,
    pub now_ms: i64,
}

/// A table without an id yet.
pub fn create_table(schema: &str, c: &ast::CreateTable, cx: &mut Context) -> Result<Table> {
    create_table_with(schema, c, &[], cx)
}

/// And with a query's columns after its own, but for those it has by name.
pub fn create_table_with(schema: &str, c: &ast::CreateTable, answers: &[Output], cx: &mut Context) -> Result<Table> {
    let mut t = Table { schema: schema.into(), name: c.name.name.name.clone(), version: 1, created_ms: cx.now_ms, ..Table::NONE };
    check_name(&t.name)?;
    let collation = options(&mut t, &c.options, cx.collation, cx.env)?;
    t.collation = collation.id();

    // Indexes come after all columns, in the order the server keeps: the primary key first, then
    // unique ones, then the others.
    let mut indexes: Vec<ast::IndexDef> = Vec::new();
    for e in &c.elements {
        match e {
            TableElement::Column(d) => {
                if t.column(&d.name.name).is_some() {
                    return Err(Error::new(1060, format!("Duplicate column name '{}'", d.name.name)));
                }
                let column = column(d, t.next_column, collation, cx)?;
                t.next_column += 1;
                t.columns.push(column);
                if d.primary {
                    indexes.push(own_index(&d.name, ast::IndexKind::Primary));
                }
                if d.unique {
                    indexes.push(own_index(&d.name, ast::IndexKind::Unique));
                }
            }
            TableElement::Index(i) => indexes.push(i.clone()),
            TableElement::ForeignKey(_) | TableElement::Check(_) => {}
        }
    }
    let own = t.columns.len();
    for o in answers {
        if t.columns[..own].iter().any(|c| same_name(&c.name, &o.name)) {
            continue;
        }
        if t.column(&o.name).is_some() {
            return Err(Error::new(1060, format!("Duplicate column name '{}'", o.name)));
        }
        let c = answered(o, t.next_column, cx.env.mode.no_zero_date);
        t.columns.push(c);
        t.next_column += 1;
    }
    if indexes.iter().filter(|i| i.kind == ast::IndexKind::Primary).count() > 1 {
        return Err(Error::new(1068, "Multiple primary key defined"));
    }
    // Those without a name get one in the order they were written, from the names before them.
    let mut names: Vec<String> = Vec::new();
    for i in indexes.iter_mut().filter(|i| i.kind != ast::IndexKind::Primary) {
        if let (None, Some(IndexKey::Column { name, .. })) = (i.name.as_ref().or(i.constraint.as_ref()), i.parts.first().map(|p| &p.key)) {
            let first = t.column(&name.name).map_or(&name.name, |c| &c.name);
            i.name = Some(ast::Ident { name: crate::catalog::free_index_name(first, |n| names.iter().any(|m| same_name(m, n))), span: name.span });
        }
        names.extend(i.name.as_ref().or(i.constraint.as_ref()).map(|n| n.name.clone()));
    }
    indexes.sort_by_key(|i| match i.kind {
        ast::IndexKind::Primary => 0,
        ast::IndexKind::Unique => 1,
        _ => 2,
    });
    for i in &indexes {
        add_index(&mut t, i)?;
    }
    for e in &c.elements {
        match e {
            TableElement::ForeignKey(f) => drop(add_foreign_key(&mut t, f, Some(schema))?),
            TableElement::Check(c) => add_check(&mut t, c)?,
            TableElement::Column(d) => d.checks.iter().try_for_each(|c| add_check(&mut t, c))?,
            TableElement::Index(_) => {}
        }
    }
    t.tidy_parts();
    cluster(&mut t);
    check_columns(&t)?;
    Ok(t)
}

/// A column for what a query answers: a table's column as it is (without its AUTO_INCREMENT), or an
/// expression's type as a column can have it. (All as 8.4.13 does it: tests/compat/sql/ddl/columns_of_a_query.sql.)
fn answered(o: &Output, id: u32, no_zero_date: bool) -> Column {
    if let Some(s) = &o.source {
        let c = s.table.columns[s.column].clone();
        // A view's column has its collation from the view, not written.
        let ty = StoredType { inherited_collation: c.ty.inherited_collation || s.view.is_some(), ..c.ty };
        let default = default_of(o, &ty.to_type().unwrap_or_else(|_| o.ty.clone()), no_zero_date);
        return Column { id, name: o.name.clone(), ty, nullable: o.nullable, default, auto_increment: false, generated: None, absent: None, invisible: false, ..c };
    }
    let mut ty = o.ty.clone();
    (ty.literal_bits, ty.dated, ty.unsigned) = (false, false, ty.unsigned && ty.is_numeric());
    if o.origin == Origin::Joined {
        // (Its type counts each character twice as wide as it may be.)
        let wide = ty.charset().max_len();
        ty = Type::varchar(ty.length / wide / wide, ty.collation);
    }
    match ty.kind {
        Kind::Null => ty = Type::varchar(0, Collation::BINARY),
        // (A column's length, not a calculated one's: how its text is written depends on that.)
        Kind::Float | Kind::Double if ty.scale == NOT_FIXED => ty.length = Type::new(ty.kind).length,
        // (It takes what its name says, however little the query's own values may have.)
        Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText => ty.length = Type::new(ty.kind).length,
        // What is no longer than an INT is one.
        Kind::BigInt => {
            let most = match o.origin {
                Origin::Computed => 11,
                Origin::Named => 9,
                _ => 0,
            };
            ty = Type::int(if ty.length <= most { Kind::Int } else { Kind::BigInt }, ty.unsigned);
        }
        Kind::TinyInt | Kind::SmallInt | Kind::MediumInt if o.origin == Origin::Computed => ty = Type::int(Kind::Int, ty.unsigned),
        Kind::VarChar if ty.length > 512 && o.origin != Origin::Found => ty = cast::text_type(ty.length.saturating_mul(ty.charset().max_len()), ty.collation),
        _ => {}
    }
    let default = default_of(o, &ty, no_zero_date);
    Column { nullable: o.nullable, default, ty: StoredType::of(&ty, true), ..Column::plain(id, &o.name, &ty) }
}

/// That of the column behind it, or none if that has none. Anything else has NULL or the zero of its type.
fn default_of(o: &Output, ty: &Type, no_zero_date: bool) -> Option<DefaultValue> {
    let is_lost = |h: &crate::plan::Handed| match h.default {
        Some(DefaultValue::Text { .. }) => h.merged,
        Some(DefaultValue::Null) => true,
        _ => false,
    };
    if let Some(h) = o.handed().filter(|h| !is_lost(h)) {
        return h.default;
    }
    let zero = match ty.kind {
        Kind::Json | Kind::Geometry => None,
        Kind::Bit => return Some(if o.nullable { DefaultValue::Null } else { DefaultValue::Text { text: "b'0'".into(), literal: true } }),
        Kind::Year => Some("0000".into()),
        // (Its first member.)
        Kind::Enum => ty.members.as_ref().and_then(|m| m.first()).map(|m| ty.charset().decode_lossy(m).into_owned()),
        Kind::Time => Some(fraction("00:00:00", ty.scale)),
        Kind::Date if !no_zero_date => Some("0000-00-00".into()),
        Kind::DateTime | Kind::Timestamp if !no_zero_date => Some(fraction("0000-00-00 00:00:00", ty.scale)),
        Kind::Decimal => Some(fraction("0", ty.scale)),
        _ if ty.is_blob() || ty.is_temporal() => None,
        _ => Some(if ty.is_numeric() { "0".into() } else { String::new() }),
    };
    if o.nullable { Some(DefaultValue::Null) } else { zero.map(|text| DefaultValue::Text { text, literal: false }) }
}

fn fraction(whole: &str, digits: u8) -> String {
    if digits == 0 { whole.into() } else { format!("{whole}.{}", "0".repeat(digits as usize)) }
}

/// What holds for the columns of every table, made or changed.
pub fn check_columns(t: &Table) -> Result<()> {
    if t.columns.iter().all(|c| c.invisible) {
        return Err(Error::new(4028, "A table must have at least one visible column."));
    }
    if t.columns.len() > MAX_COLUMNS || t.next_column > u16::MAX as u32 {
        return Err(Error::new(1117, "Too many columns"));
    }
    if row_bytes(t) > MAX_ROW {
        return Err(Error::new(1118, format!("Row size too large. The maximum row size for the used table type, not counting BLOBs, is {MAX_ROW}. This includes storage overhead, check the manual. You have to change some columns to TEXT or BLOBs")));
    }
    auto_column(t)
}

const MAX_ROW: u64 = 65_535;

/// What MySQL counts of a row at most: each column as it stores it (virtual ones too), of a TEXT its length and an address, and a bit for each
/// that may be NULL.
fn row_bytes(t: &Table) -> u64 {
    let nullable = t.columns.iter().filter(|c| c.nullable).count() as u64;
    let of = |c: &Column| -> u64 {
        let Ok(ty) = c.ty.to_type() else { return 0 };
        let members = c.ty.members.len();
        let fraction = (ty.scale.min(6) as u64).div_ceil(2);
        let text = ty.length as u64 * ty.charset().max_len() as u64;
        // Nine digits in four bytes, on each side of the point.
        let digits = |n: u64| n / 9 * 4 + (n % 9).div_ceil(2);
        match ty.kind {
            Kind::Null => 0,
            Kind::TinyInt | Kind::Year => 1,
            Kind::SmallInt => 2,
            Kind::MediumInt | Kind::Date => 3,
            Kind::Int | Kind::Float => 4,
            Kind::BigInt | Kind::Double => 8,
            Kind::Decimal => digits((ty.length - ty.scale as u32) as u64) + digits(ty.scale as u64),
            Kind::Bit => (ty.length as u64).div_ceil(8),
            Kind::Time => 3 + fraction,
            Kind::Timestamp => 4 + fraction,
            Kind::DateTime => 5 + fraction,
            Kind::Char => text,
            Kind::VarChar => text + if text > 255 { 2 } else { 1 },
            Kind::TinyText => 9,
            Kind::Text => 10,
            Kind::MediumText => 11,
            Kind::LongText | Kind::Json | Kind::Geometry => 12,
            Kind::Enum => if members > 255 { 2 } else { 1 },
            Kind::Set => match members.div_ceil(8) as u64 {
                n @ 0..=4 => n,
                _ => 8,
            },
        }
    };
    nullable.div_ceil(8) + t.columns.iter().map(of).sum::<u64>()
}

/// `a INT UNIQUE`: the index of one column by itself.
pub fn own_index(column: &ast::Ident, kind: ast::IndexKind) -> ast::IndexDef {
    let key = IndexKey::Column { name: column.clone(), length: None };
    ast::IndexDef { kind, constraint: None, name: None, parts: vec![ast::IndexPart { key, desc: false }], options: Default::default(), span: column.span }
}

/// `AUTO_INCREMENT = n`: the last one counts.
pub fn auto_increment_option(list: &[TableOption]) -> Option<u64> {
    list.iter().rev().find_map(|o| match o {
        TableOption::AutoIncrement(n) => Some(*n),
        _ => None,
    })
}

/// An expression as the server keeps it: columns by name alone, strings with their character set.
pub fn kept(e: &ast::Expr, condition: bool) -> Result<String> {
    let mut e = e.clone();
    if condition { mysql_parser::view::condition(&mut e) } else { mysql_parser::view::value(&mut e) }
    Ok(print::expr(&e, Style { charset: Some("utf8mb4"), ..Style::default() }))
}

pub fn add_check(t: &mut Table, c: &ast::Check) -> Result<()> {
    let name = match &c.name {
        Some(n) => n.name.clone(),
        None => free_name(&format!("{}_chk_", t.name), t.checks.iter().map(|c| c.name.as_str())),
    };
    if t.checks.iter().any(|o| same_name(&o.name, &name)) {
        return Err(Error::new(3822, format!("Duplicate check constraint name '{name}'.")));
    }
    t.checks.push(Check { name, expr: kept(&c.expr, true)?, enforced: c.enforced != Some(false) });
    Ok(())
}

/// The name the server gives: one more than the highest it gave before.
fn free_name<'a>(prefix: &str, taken: impl Iterator<Item = &'a str>) -> String {
    let highest = taken.filter_map(|n| n.strip_prefix(prefix)?.parse::<u32>().ok()).max().unwrap_or(0);
    format!("{prefix}{}", highest + 1)
}

/// A foreign key, and the index it needs. Its name. The parent is the caller's to look at.
pub fn add_foreign_key(t: &mut Table, f: &ast::ForeignKey, schema: Option<&str>) -> Result<String> {
    let r = &f.references;
    let shown = f.constraint.as_ref().or(f.name.as_ref()).map_or("foreign key without name".to_string(), |n| n.name.clone());
    if r.columns.len() != f.columns.len() {
        return Err(Error::new(1239, format!("Incorrect foreign key definition for '{shown}': Key reference and table reference don't match")));
    }
    let mut columns = Vec::with_capacity(f.columns.len());
    for c in &f.columns {
        let Some(found) = t.column(&c.name) else { return Err(Error::new(1072, format!("Key column '{}' doesn't exist in table", c.name))) };
        columns.push(found.id);
    }
    let action = |a: Option<ast::FkAction>| match a {
        None | Some(ast::FkAction::NoAction) => Ok(Action::NoAction),
        Some(ast::FkAction::Restrict) => Ok(Action::Restrict),
        Some(ast::FkAction::Cascade) => Ok(Action::Cascade),
        Some(ast::FkAction::SetNull) => Ok(Action::SetNull),
        Some(ast::FkAction::SetDefault) => Err(Error::new(1215, "Cannot add foreign key constraint")),
    };
    let (on_delete, on_update) = (action(r.on_delete)?, action(r.on_update)?);
    if (on_delete == Action::SetNull || on_update == Action::SetNull) && let Some(c) = columns.iter().filter_map(|c| t.column_by_id(*c)).find(|c| !c.nullable) {
        return Err(Error::new(1830, format!("Column '{}' cannot be NOT NULL: needed in a foreign key constraint '{shown}' SET NULL", c.name)));
    }
    let name = match &f.constraint {
        Some(n) => n.name.clone(),
        None => free_name(&format!("{}_ibfk_", t.name), t.foreign_keys.iter().map(|f| f.name.as_str())),
    };
    if t.foreign_keys.iter().any(|o| same_name(&o.name, &name)) {
        return Err(Error::new(1826, format!("Duplicate foreign key constraint name '{name}'")));
    }
    let parent_schema = r.table.schema.as_ref().map(|s| s.name.as_str()).or(schema).ok_or_else(|| Error::new(1046, "No database selected"))?.to_string();
    if crate::family::index_for(t, &columns).is_none() {
        let part = |c: &ast::Ident| ast::IndexPart { key: IndexKey::Column { name: c.clone(), length: None }, desc: false };
        let own = f.constraint.clone().or(f.name.clone());
        add_index(t, &ast::IndexDef { kind: ast::IndexKind::Plain, constraint: None, name: own, parts: f.columns.iter().map(part).collect(), options: Default::default(), span: f.span })?;
        t.indexes.last_mut().expect("just added").implicit = true;
    }
    t.foreign_keys.push(ForeignKey {
        name: name.clone(), columns, parent_schema, parent_table: r.table.name.name.clone(),
        parent_columns: r.columns.iter().map(|c| c.name.clone()).collect(), on_delete, on_update,
    });
    Ok(name)
}

/// The parent has what a foreign key names: the columns, of the same types, under a unique key.
pub fn check_parent(child: &Table, f: &ForeignKey, parent: &Table) -> Result<()> {
    if parent.partitioning.is_some() {
        return Err(crate::partitions::no_foreign_keys());
    }
    let mut ids = Vec::new();
    for (c, p) in f.columns.iter().zip(&f.parent_columns) {
        let Some(p) = parent.column(p) else {
            return Err(Error::new(3734, format!("Failed to add the foreign key constraint. Missing column '{p}' for constraint '{}' in the referenced table '{}'", f.name, parent.name)));
        };
        let c = child.column_by_id(*c).expect("a foreign key's column");
        let (a, b) = (c.ty.to_type()?, p.ty.to_type()?);
        let same = a.kind == b.kind && a.unsigned == b.unsigned && a.scale == b.scale && a.collation == b.collation
            || a.is_string() && b.is_string() && !a.is_blob() && !b.is_blob() && a.collation == b.collation;
        if !same {
            return Err(Error::new(3780, format!("Referencing column '{}' and referenced column '{}' in foreign key constraint '{}' are incompatible.", c.name, p.name, f.name)));
        }
        ids.push(p.id);
    }
    let unique = parent.indexes.iter().any(|i| i.is_unique() && i.parts.len() == ids.len() && i.parts.iter().all(|p| p.prefix.is_none() && ids.contains(&p.column)));
    if !unique {
        return Err(Error::new(6125, format!("Failed to add the foreign key constraint. Missing unique key for constraint '{}' in the referenced table '{}'", f.name, parent.name)));
    }
    Ok(())
}

/// The order SHOW has them in: what keeps the rows, then unique ones, then the others as they came.
pub fn sort_indexes(t: &mut Table) {
    let serves = |i: &Index, o: &Index| {
        o.id != i.id && o.kind != IndexKind::FullText && o.parts.len() >= i.parts.len()
            && o.parts.iter().zip(&i.parts).all(|(a, b)| a.column == b.column && a.prefix.is_none())
    };
    while let Some(at) = t.indexes.iter().position(|i| i.implicit && t.indexes.iter().any(|o| serves(i, o))) {
        t.indexes.remove(at);
    }
    let mut rest = t.indexes.split_off(1);
    rest.sort_by_key(|i| match i.kind {
        IndexKind::Unique => 0,
        IndexKind::FullText => 2,
        _ => 1,
    });
    t.indexes.append(&mut rest);
}

/// What names may be: 64 characters, none of them a NUL, and no space at the end.
pub fn check_name(name: &str) -> Result<()> {
    if name.chars().count() > 64 {
        return Err(Error::new(1059, format!("Identifier name '{name}' is too long")));
    }
    if name.is_empty() || name.ends_with(' ') || name.contains('\0') {
        return Err(Error::new(1103, format!("Incorrect table name '{name}'")));
    }
    Ok(())
}

pub fn options(t: &mut Table, list: &[TableOption], otherwise: Collation, env: &mut Env) -> Result<Collation> {
    let mut charset = None;
    let mut collate = None;
    for o in list {
        match o {
            // Every engine is this one; a name that is none is refused as with NO_ENGINE_SUBSTITUTION.
            TableOption::Engine(e) if e.name.eq_ignore_ascii_case("innodb") => {}
            TableOption::Engine(e) if ["myisam", "memory", "heap", "aria"].iter().any(|n| e.name.eq_ignore_ascii_case(n)) => {}
            TableOption::Engine(e) => return Err(Error::new(1286, format!("Unknown storage engine '{}'", e.name))),
            TableOption::Charset(c) => charset = Some(Collation::default_of(crate::typing::defined_charset(&c.name, env)?)),
            TableOption::Collate(c) => collate = Some(crate::typing::collation(&c.name, env)?),
            TableOption::Comment(c) => t.comment = String::from_utf8_lossy(c).into(),
            TableOption::RowFormat(f) => {
                let name = match f {
                    ast::RowFormat::Default => continue,
                    ast::RowFormat::Dynamic => "DYNAMIC",
                    ast::RowFormat::Fixed => "FIXED",
                    ast::RowFormat::Compressed => "COMPRESSED",
                    ast::RowFormat::Redundant => "REDUNDANT",
                    ast::RowFormat::Compact => "COMPACT",
                };
                t.options.push(("ROW_FORMAT".into(), name.into()));
            }
            TableOption::KeyBlockSize(n) => t.options.push(("KEY_BLOCK_SIZE".into(), n.to_string())),
            TableOption::MaxRows(n) => t.options.push(("MAX_ROWS".into(), n.to_string())),
            TableOption::MinRows(n) => t.options.push(("MIN_ROWS".into(), n.to_string())),
            TableOption::AvgRowLength(n) => t.options.push(("AVG_ROW_LENGTH".into(), n.to_string())),
            TableOption::Checksum(b) => t.options.push(("CHECKSUM".into(), (*b as u8).to_string())),
            TableOption::DelayKeyWrite(b) => t.options.push(("DELAY_KEY_WRITE".into(), (*b as u8).to_string())),
            TableOption::PackKeys(Some(b)) => t.options.push(("PACK_KEYS".into(), (*b as u8).to_string())),
            TableOption::StatsPersistent(Some(b)) => t.options.push(("STATS_PERSISTENT".into(), (*b as u8).to_string())),
            TableOption::StatsAutoRecalc(Some(b)) => t.options.push(("STATS_AUTO_RECALC".into(), (*b as u8).to_string())),
            // The counter's start is the caller's; the rest says how files are kept, and there are none.
            TableOption::AutoIncrement(_) | TableOption::PackKeys(None) | TableOption::StatsPersistent(None)
            | TableOption::StatsAutoRecalc(None) | TableOption::StatsSamplePages(_) | TableOption::Encryption(_) => {}
            other => return Err(Error::unsupported(format!("table option {other:?}").split(['(', ' ']).take(3).collect::<Vec<_>>().join(" "))),
        }
    }
    match (charset, collate) {
        (Some(a), Some(b)) if a.charset() != b.charset() => Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", b.name(), a.charset().name()))),
        (_, Some(c)) | (Some(c), None) => Ok(c),
        (None, None) => Ok(otherwise),
    }
}

pub fn column(d: &ast::ColumnDef, id: u32, table: Collation, cx: &mut Context) -> Result<Column> {
    let name = &d.name.name;
    if name.is_empty() || name.ends_with(' ') {
        return Err(Error::new(1166, format!("Incorrect column name '{name}'")));
    }
    if name.chars().count() > 64 {
        return Err(Error::new(1059, format!("Identifier name '{name}' is too long")));
    }
    let (ty, inherited) = data_type(&d.ty, name, table, cx.env)?;
    let nullable = d.nullable.unwrap_or(!d.primary) && !d.auto_increment;
    if d.primary && d.nullable == Some(true) {
        return Err(Error::new(1171, "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, use UNIQUE instead"));
    }
    let numeric = ty.is_integer() && !matches!(ty.kind, Kind::Bit | Kind::Year);
    if d.auto_increment && !numeric {
        return Err(Error::new(1063, format!("Incorrect column specifier for column '{name}'")));
    }
    let default = match &d.default {
        Some(_) if d.auto_increment => return Err(invalid_default(name)),
        Some(x) => Some(default(x, &ty, name, nullable, cx)?),
        None if nullable && d.generated.is_none() => Some(DefaultValue::Null),
        None => None,
    };
    if d.generated.is_some() && (d.default.is_some() || d.auto_increment || d.on_update.is_some()) {
        return Err(Error::new(1221, "Incorrect usage of DEFAULT and generated column"));
    }
    let generated = match &d.generated {
        Some(g) => Some(Generated { expr: kept(&g.expr, false)?, stored: g.stored, part: false }),
        None => None,
    };
    let on_update_now = match &d.on_update {
        None => None,
        Some(e) => match now_digits(e) {
            Some(n) if matches!(ty.kind, Kind::DateTime | Kind::Timestamp) && n == ty.scale => Some(n),
            _ => return Err(Error::new(1294, format!("Invalid ON UPDATE clause for '{name}' column"))),
        },
    };
    Ok(Column {
        id,
        name: name.clone(),
        ty: StoredType::of(&ty, inherited),
        nullable,
        default,
        on_update_now,
        auto_increment: d.auto_increment,
        generated,
        invisible: d.visible == Some(false),
        comment: d.comment.as_ref().map_or(String::new(), |c| String::from_utf8_lossy(c).into()),
        absent: None,
    })
}

fn invalid_default(name: &str) -> Error {
    Error::new(1067, format!("Invalid default value for '{name}'"))
}

/// `NOW()`'s digits, when the expression is that.
fn now_digits(e: &ast::Expr) -> Option<u8> {
    let ast::ExprKind::Func { name, args } = &e.kind else { return None };
    match (&name.name.name[..], &args[..]) {
        ("now" | "current_timestamp", []) => Some(0),
        ("now" | "current_timestamp", [ast::Expr { kind: ast::ExprKind::Literal(Literal::Int(n)), .. }]) => u8::try_from(*n).ok().filter(|n| *n <= 6),
        _ => None,
    }
}

pub fn default(d: &ColumnDefault, ty: &Type, name: &str, nullable: bool, cx: &mut Context) -> Result<DefaultValue> {
    let e = match d {
        // `DEFAULT (1)` is an expression all the same: SHOW CREATE TABLE has its parentheses.
        ColumnDefault::Expr(e) => return Ok(DefaultValue::Expr(kept(e, false)?)),
        ColumnDefault::Value(e) => e,
    };
    if let Some(n) = now_digits(e) {
        let fits = matches!(ty.kind, Kind::DateTime | Kind::Timestamp) && n == ty.scale;
        return if fits { Ok(DefaultValue::Now(n)) } else { Err(invalid_default(name)) };
    }
    let (negative, literal) = match &e.kind {
        ast::ExprKind::Literal(l) => (false, l),
        ast::ExprKind::Unary { op: ast::UnaryOp::Neg, expr } => match &expr.kind {
            ast::ExprKind::Literal(l) => (true, l),
            _ => return Err(invalid_default(name)),
        },
        _ => return Err(invalid_default(name)),
    };
    if matches!(literal, Literal::Null) {
        return if nullable { Ok(DefaultValue::Null) } else { Err(invalid_default(name)) };
    }
    if ty.is_blob() || matches!(ty.kind, Kind::Json | Kind::Geometry) {
        return Err(Error::new(1101, format!("BLOB, TEXT, GEOMETRY or JSON column '{name}' can't have a default value")));
    }
    // The value as the column will have it: what doesn't fit is refused here, whatever the mode.
    let (v, from) = literal_value(literal, negative, cx.env)?;
    let before = (cx.env.writing, cx.env.mode);
    // (A zero date is refused by a strict mode only, and warned of by others.)
    let strict = cx.env.mode.strict;
    (cx.env.writing, cx.env.mode.strict) = (true, true);
    cx.env.mode.no_zero_date &= strict;
    cx.env.mode.no_zero_in_date &= strict;
    let warnings = cx.env.warnings.clone();
    let stored = cast::store(&v, &from, ty, name, cx.env);
    (cx.env.writing, cx.env.mode) = before;
    cx.env.warnings = warnings;
    let stored = stored.map_err(|_| invalid_default(name))?;
    if ty.kind == Kind::Bit {
        let Value::UInt(n) = stored else { return Err(invalid_default(name)) };
        return Ok(DefaultValue::Text { text: format!("b'{n:b}'"), literal: true });
    }
    if ty.is_binary() {
        let Value::Bytes(b) = &stored else { return Err(invalid_default(name)) };
        if b.iter().any(|b| !(32..127).contains(b)) {
            return Err(Error::unsupported("a default of bytes that aren't text"));
        }
    }
    let text = value::text(&stored, ty, &cx.env.zone).unwrap_or_default();
    Ok(DefaultValue::Text { text: ty.charset().decode_lossy(&text).to_string(), literal: false })
}

/// A default's literal and its type.
fn literal_value(l: &Literal, negative: bool, env: &Env) -> Result<(Value, Type)> {
    use mysql_types::Decimal;
    let int = Type::int(Kind::BigInt, false);
    Ok(match l {
        Literal::Null => (Value::Null, Type::new(Kind::Null)),
        Literal::Bool(b) => (Value::bool(*b), int),
        Literal::Int(n) => match (i64::try_from(*n), negative) {
            (Ok(n), true) => (Value::Int(-n), int),
            (Ok(n), false) => (Value::Int(n), int),
            (Err(_), false) => (Value::UInt(*n), Type::int(Kind::BigInt, true)),
            (Err(_), true) => (Value::Real(-(*n as f64)), Type::double()),
        },
        Literal::Decimal(s) => {
            let (d, _) = Decimal::parse(s.as_bytes()).ok_or_else(|| Error::new(1367, format!("Illegal DECIMAL '{s}' value found during parsing")))?;
            let ty = Type::decimal((d.int_digits() + d.scale() as u32).max(1), d.scale());
            (Value::Decimal(if negative { -d } else { d }), ty)
        }
        Literal::Float(s) => {
            let v: f64 = s.parse().map_err(|_| Error::new(1367, format!("Illegal double '{s}' value found during parsing")))?;
            (Value::Real(if negative { -v } else { v }), Type::double())
        }
        Literal::String { value, charset } => {
            let c = match charset {
                Some(c) => Collation::default_of(crate::typing::charset(&c.name)?),
                None => env.collation,
            };
            (Value::Bytes(Text::whole(value.clone())), Type::varchar(c.charset().chars(value) as u32, c))
        }
        Literal::Hex { value, .. } | Literal::Bit { value, .. } => (Value::Bytes(Text::whole(value.clone())), Type::bits_literal(value.len() as u32, matches!(l, Literal::Hex { .. }))),
        Literal::Temporal { value, .. } => (Value::bytes(value.clone()), Type::varchar(value.len() as u32, Collation::DEFAULT)),
    })
}

/// A column's type; and whether its collation is the table's.
pub fn data_type(d: &ast::DataType, name: &str, table: Collation, env: &mut Env) -> Result<(Type, bool)> {
    let int = |size: &IntSize| match size {
        IntSize::Bool | IntSize::Tiny => Kind::TinyInt,
        IntSize::Small => Kind::SmallInt,
        IntSize::Medium => Kind::MediumInt,
        IntSize::Int => Kind::Int,
        IntSize::Big => Kind::BigInt,
    };
    let fsp = |n: &Option<u32>| match n.unwrap_or(0) {
        n @ 0..=6 => Ok(n as u8),
        n => Err(Error::new(1426, format!("Too-big precision {n} specified for '{name}'. Maximum is 6."))),
    };
    let own = match (&d.charset, &d.collate) {
        (c, Some(collate)) => {
            let collate = crate::typing::collation(&collate.name, env)?;
            if let Some(c) = c {
                let cs = charset_of(c, table, env)?.charset();
                if cs != collate.charset() {
                    return Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", collate.name(), cs.name())));
                }
            }
            Some(collate)
        }
        (Some(c), None) => Some(charset_of(c, table, env)?),
        (None, None) => None,
    };
    let text = own.unwrap_or(table);
    let real = |kind, digits: &Option<(u32, u32)>, unsigned: bool, zerofill: bool| -> Result<Type> {
        let mut t = Type { unsigned, zerofill, ..Type::new(kind) };
        if let Some((m, d)) = *digits {
            if d > 30 {
                return Err(Error::new(1425, format!("Too big scale {d} specified for column '{name}'. Maximum is 30.")));
            }
            if d > m {
                return Err(Error::new(1427, format!("For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column '{name}').")));
            }
            (t.length, t.scale) = (m, d as u8);
        } else {
            t.scale = NOT_FIXED;
        }
        Ok(t)
    };
    // `VARCHAR(n)`: a row has 65,535 bytes.
    let varchar = |n: u64, c: Collation| {
        let max = 65_535 / c.charset().max_len() as u64;
        if n > max {
            return Err(Error::new(1074, format!("Column length too big for column '{name}' (max = {max}); use BLOB or TEXT instead")));
        }
        Ok(Type::varchar(n as u32, c))
    };
    let char = |n: &Option<u64>, c: Collation| match n.unwrap_or(1) {
        n @ 0..=255 => Ok(Type::string(Kind::Char, n as u32, c)),
        _ => Err(Error::new(1074, format!("Column length too big for column '{name}' (max = 255); use BLOB or TEXT instead"))),
    };
    let sized = |n: &Option<u64>, c: Collation| match n.map(|n| n.saturating_mul(c.charset().max_len() as u64)) {
        None => Type::string(Kind::Text, 65_535, c),
        Some(0..=255) => Type::string(Kind::TinyText, 255, c),
        Some(256..=65_535) => Type::string(Kind::Text, 65_535, c),
        Some(65_536..=16_777_215) => Type::string(Kind::MediumText, 16_777_215, c),
        Some(_) => Type::string(Kind::LongText, u32::MAX, c),
    };
    let ty = match &d.kind {
        TypeKind::Int { size, width, unsigned, zerofill } => {
            let mut t = Type { zerofill: *zerofill, ..Type::int(int(size), *unsigned) };
            if *zerofill {
                env.warn(1681, "The ZEROFILL attribute is deprecated and will be removed in a future release. Use the LPAD function to zero-pad numbers, or store the formatted numbers in a CHAR column.");
            }
            if let Some(w) = width {
                if *w > 255 {
                    return Err(Error::new(1439, format!("Display width out of range for column '{name}' (max = 255)")));
                }
                if *size != IntSize::Bool {
                    env.warn(1681, "Integer display width is deprecated and will be removed in a future release.");
                }
                // `TINYINT(1)` is what a BOOL is; other widths mean something with ZEROFILL alone.
                if *zerofill || matches!(size, IntSize::Bool | IntSize::Tiny) && *w == 1 {
                    t.length = *w;
                }
            }
            t
        }
        TypeKind::Decimal { precision, scale, unsigned, zerofill } => {
            let (p, s) = (precision.unwrap_or(10), scale.unwrap_or(0));
            if s > 30 {
                return Err(Error::new(1425, format!("Too big scale {s} specified for column '{name}'. Maximum is 30.")));
            }
            if p > 65 {
                return Err(Error::new(1426, format!("Too-big precision {p} specified for '{name}'. Maximum is 65.")));
            }
            let p = if p == 0 { 10 } else { p };
            if s > p {
                return Err(Error::new(1427, format!("For float(M,D), double(M,D) or decimal(M,D), M must be >= D (column '{name}').")));
            }
            Type { unsigned: *unsigned, zerofill: *zerofill, ..Type::decimal(p, s as u8) }
        }
        TypeKind::Float { digits, unsigned, zerofill } => real(Kind::Float, digits, *unsigned, *zerofill)?,
        TypeKind::Double { digits, unsigned, zerofill } => real(Kind::Double, digits, *unsigned, *zerofill)?,
        TypeKind::Bit(n) => match n.unwrap_or(1) {
            0 => return Err(Error::new(3013, format!("Invalid size for column '{name}'."))),
            n @ 1..=64 => Type { length: n, ..Type::new(Kind::Bit) },
            _ => return Err(Error::new(1439, format!("Display width out of range for column '{name}' (max = 64)"))),
        },
        TypeKind::Date => Type::new(Kind::Date),
        TypeKind::Time(n) => Type::temporal(Kind::Time, fsp(n)?),
        TypeKind::DateTime(n) => Type::temporal(Kind::DateTime, fsp(n)?),
        TypeKind::Timestamp(n) => Type::temporal(Kind::Timestamp, fsp(n)?),
        TypeKind::Year => Type::new(Kind::Year),
        TypeKind::Char(n) => char(n, text)?,
        TypeKind::Binary(n) => char(n, Collation::BINARY)?,
        TypeKind::VarChar(n) => varchar(*n, text)?,
        TypeKind::VarBinary(n) => varchar(*n, Collation::BINARY)?,
        TypeKind::TinyText => Type::string(Kind::TinyText, 255, text),
        TypeKind::Text(n) => sized(n, text),
        TypeKind::MediumText => Type::string(Kind::MediumText, 16_777_215, text),
        TypeKind::LongText => Type::string(Kind::LongText, u32::MAX, text),
        TypeKind::TinyBlob => Type::string(Kind::TinyText, 255, Collation::BINARY),
        TypeKind::Blob(n) => sized(n, Collation::BINARY),
        TypeKind::MediumBlob => Type::string(Kind::MediumText, 16_777_215, Collation::BINARY),
        TypeKind::LongBlob => Type::string(Kind::LongText, u32::MAX, Collation::BINARY),
        TypeKind::Enum(m) => members(Kind::Enum, m, text, name)?,
        TypeKind::Set(m) => {
            if m.len() > 64 {
                return Err(Error::new(1097, format!("Too many strings for column {name} and SET")));
            }
            if m.iter().any(|m| m.contains(&b',')) {
                return Err(Error::new(1367, format!("Illegal set '{}' value found during parsing", String::from_utf8_lossy(m.iter().find(|m| m.contains(&b',')).unwrap()))));
            }
            members(Kind::Set, m, text, name)?
        }
        TypeKind::Json => Type::new(Kind::Json),
        TypeKind::Geometry(_) => return Err(Error::unsupported("spatial types")),
    };
    let textual = !ty.is_binary() && (ty.is_string() || matches!(ty.kind, Kind::Enum | Kind::Set));
    Ok((ty, textual && own.is_none()))
}

fn charset_of(c: &ast::Charset, table: Collation, env: &mut Env) -> Result<Collation> {
    Ok(match c {
        ast::Charset::Named(n) => Collation::default_of(crate::typing::defined_charset(&n.name, env)?),
        ast::Charset::Short(n @ "utf8mb3") => {
            env.warn(crate::typing::NATIONAL.0, crate::typing::NATIONAL.1);
            Collation::default_of(crate::typing::charset(n)?)
        }
        ast::Charset::Short(n) => Collation::default_of(crate::typing::charset(n)?),
        ast::Charset::NamedBinary(Some(n)) => Collation::bin_of(crate::typing::defined_charset(&n.name, env)?),
        ast::Charset::NamedBinary(None) => Collation::bin_of(table.charset()),
    })
}

/// ENUM's and SET's texts: without the spaces at their ends, each once.
fn members(kind: Kind, list: &[Vec<u8>], c: Collation, name: &str) -> Result<Type> {
    let mut out: Vec<Vec<u8>> = Vec::with_capacity(list.len());
    for m in list {
        let text = std::str::from_utf8(m).map_err(|_| Error::new(1300, "Invalid utf8mb4 character string in a list of values"))?.trim_end_matches(' ');
        let mut bytes = Vec::with_capacity(text.len());
        if !text.chars().all(|x| c.charset().push(x, &mut bytes)) {
            return Err(Error::new(1291, format!("Column '{name}' has a value '{text}' its character set hasn't got")));
        }
        if out.iter().any(|o| c.eq(o, &bytes)) {
            let what = if kind == Kind::Enum { "ENUM" } else { "SET" };
            return Err(Error::new(1291, format!("Column '{name}' has duplicated value '{text}' in {what}")));
        }
        out.push(bytes);
    }
    Ok(Type::members(kind, out, c))
}

/// An index of the table, checked against its columns.
pub fn add_index(t: &mut Table, d: &ast::IndexDef) -> Result<()> {
    let kind = match d.kind {
        ast::IndexKind::Primary => IndexKind::Primary,
        ast::IndexKind::Unique => IndexKind::Unique,
        ast::IndexKind::Plain => IndexKind::Plain,
        ast::IndexKind::FullText => IndexKind::FullText,
        ast::IndexKind::Spatial => return Err(Error::unsupported("SPATIAL indexes")),
    };
    let ngram = match &d.options.parser {
        None => false,
        Some(p) if kind == IndexKind::FullText && p.name.eq_ignore_ascii_case("ngram") => true,
        Some(p) => return Err(Error::new(1128, format!("Function '{}' is not defined", p.name))),
    };
    if d.parts.len() > MAX_PARTS {
        return Err(Error::new(1070, format!("Too many key parts specified; max {MAX_PARTS} parts allowed")));
    }
    let mut parts: Vec<IndexPart> = Vec::with_capacity(d.parts.len());
    let mut size = 0;
    let mut first = String::new();
    for p in &d.parts {
        let (name, length) = match &p.key {
            IndexKey::Column { name, length } => (name, length),
            IndexKey::Expr(e) => {
                let column = part_column(t.next_column, e, kind)?;
                if first.is_empty() || !t.columns.iter().any(|c| c.is_part() && parts.iter().any(|q| q.column == c.id)) {
                    first = "functional_index".into();
                }
                parts.push(IndexPart { column: column.id, prefix: None, desc: p.desc });
                t.next_column += 1;
                t.columns.push(column);
                continue;
            }
        };
        let Some(at) = t.columns.iter().position(|c| same_name(&c.name, &name.name)) else {
            return Err(Error::new(1072, format!("Key column '{}' doesn't exist in table", name.name)));
        };
        let c = &mut t.columns[at];
        if parts.iter().any(|q| q.column == c.id) {
            return Err(Error::new(1060, format!("Duplicate column name '{}'", c.name)));
        }
        if first.is_empty() {
            first = c.name.clone();
        }
        let ty = c.ty.to_type()?;
        if ty.kind == Kind::Json {
            return Err(Error::new(3152, format!("JSON column '{}' supports indexing only via generated columns on a specified JSON path.", c.name)));
        }
        if kind == IndexKind::FullText {
            // Whole texts, all of one character set and collation; a length written says nothing.
            let same = parts.first().and_then(|p: &IndexPart| t.columns.iter().find(|c| c.id == p.column)).is_none_or(|c| c.ty.to_type().is_ok_and(|f| f.collation == ty.collation));
            let c = &t.columns[at];
            if !ty.is_string() || ty.is_binary() || !same {
                return Err(Error::new(1283, format!("Column '{}' cannot be part of FULLTEXT index", c.name)));
            }
            parts.push(IndexPart { column: c.id, prefix: None, desc: false });
            continue;
        }
        if ty.is_blob() && length.is_none() {
            return Err(Error::new(1170, format!("BLOB/TEXT column '{}' used in key specification without a key length", c.name)));
        }
        let max_len = ty.charset().max_len() as u64;
        let prefix = match *length {
            None => None,
            Some(0) => return Err(Error::new(1391, format!("Key part '{}' length cannot be 0", c.name))),
            Some(_) if !ty.is_string() => return Err(wrong_prefix()),
            Some(n) if !ty.is_blob() && n > ty.length => return Err(wrong_prefix()),
            // The whole column is no prefix.
            Some(n) if !ty.is_blob() && n == ty.length => None,
            Some(n) => Some(n),
        };
        let bytes = match prefix {
            Some(n) => n as u64 * max_len,
            None => ty.max_bytes().unwrap_or(8),
        };
        if bytes > MAX_KEY {
            return Err(too_long());
        }
        size += bytes;
        if kind == IndexKind::Primary {
            // Written `NULL` by itself was refused with the column.
            c.nullable = false;
            if c.default == Some(DefaultValue::Null) {
                c.default = None;
            }
        }
        parts.push(IndexPart { column: c.id, prefix, desc: p.desc });
    }
    if size > MAX_KEY {
        return Err(too_long());
    }
    let written = d.name.as_ref().or(d.constraint.as_ref()).map(|n| n.name.clone());
    let name = match (kind, written) {
        (IndexKind::Primary, _) => "PRIMARY".to_string(),
        (_, Some(n)) if same_name(&n, "PRIMARY") => return Err(Error::new(1280, format!("Incorrect index name '{n}'"))),
        (_, Some(n)) if t.index(&n).is_some() => return Err(Error::new(1061, format!("Duplicate key name '{n}'"))),
        (_, Some(n)) => {
            check_name(&n).map_err(|_| Error::new(1280, format!("Incorrect index name '{n}'")))?;
            n
        }
        (_, None) => t.free_index_name(&first),
    };
    if t.indexes.len() == MAX_INDEXES {
        return Err(Error::new(1069, format!("Too many keys specified; max {MAX_INDEXES} keys allowed")));
    }
    if d.options.visible == Some(false) && kind == IndexKind::Primary {
        return Err(Error::new(3522, "A primary key index cannot be invisible"));
    }
    t.indexes.push(Index {
        id: t.next_index,
        name,
        kind,
        parts,
        invisible: d.options.visible == Some(false),
        implicit: false,
        ngram,
        rules: crate::catalog::rules_now(),
        comment: d.options.comment.as_ref().map_or(String::new(), |c| String::from_utf8_lossy(c).into()),
        using_written: d.options.using.is_some(),
    });
    t.next_index += 1;
    Ok(())
}

/// The column that has the values of a functional index's part. Its type is known when the table's
/// other columns are (`Session::define_rules`).
fn part_column(id: u32, e: &ast::Expr, kind: IndexKind) -> Result<Column> {
    match kind {
        IndexKind::Primary => return Err(Error::new(3756, "The primary key cannot be a functional index")),
        IndexKind::FullText => return Err(Error::new(3759, "Fulltext functional index is not supported.")),
        _ => {}
    }
    if matches!(e.kind, ast::ExprKind::Column(_)) {
        return Err(Error::new(3762, "Functional index on a column is not supported. Consider using a regular index instead."));
    }
    let generated = Some(Generated { expr: kept(e, false)?, stored: false, part: true });
    Ok(Column { generated, invisible: true, default: None, ..Column::plain(id, &format!("\0{id}"), &Type::new(Kind::Null)) })
}

/// 3837 when a functional index reads the column: then it keeps its name.
pub fn not_used(t: &Table, column: &str) -> Result<()> {
    let names = |e: &str| crate::partitions::names_in(e).iter().any(|n| same_name(n, column));
    if t.columns.iter().filter_map(Column::part).any(names) {
        return Err(Error::new(3837, format!("Column '{column}' has a functional index dependency and cannot be dropped or renamed.")));
    }
    Ok(())
}

/// The keys that functional parts are in are short enough: known once the parts have their types.
pub fn check_part_sizes(t: &Table) -> Result<()> {
    for i in t.indexes.iter().filter(|i| i.parts.iter().any(|p| t.column_by_id(p.column).is_some_and(Column::is_part))) {
        let mut size = 0;
        for p in &i.parts {
            let ty = t.column_by_id(p.column).expect("an index's column").ty.to_type()?;
            size += p.prefix.map_or_else(|| ty.max_bytes().unwrap_or(8), |n| n as u64 * ty.charset().max_len() as u64);
        }
        if size > MAX_KEY {
            return Err(too_long());
        }
    }
    Ok(())
}

fn wrong_prefix() -> Error {
    Error::new(1089, "Incorrect prefix key; the used key part isn't a string, the used length is longer than the key part, or the storage engine doesn't support unique prefix keys")
}

fn too_long() -> Error {
    Error::new(1071, format!("Specified key was too long; max key length is {MAX_KEY} bytes"))
}

/// What rows that are older than a NOT NULL column have in it: its default, or the type's zero.
pub fn first_value(c: &Column, ty: &Type, env: &mut Env) -> Result<Value> {
    match &c.default {
        None => Ok(crate::dml::zero(ty)),
        Some(DefaultValue::Now(_)) => crate::dml::now(ty, env),
        Some(DefaultValue::Text { .. }) => crate::dml::text_default(c, ty, env),
        Some(DefaultValue::Null | DefaultValue::Expr(_)) => Ok(Value::Null),
    }
}

/// Every row has a key of its own in the index: whole columns that are never NULL.
pub fn is_whole(t: &Table, i: &Index) -> bool {
    i.parts.iter().all(|p| p.prefix.is_none() && t.column_by_id(p.column).is_some_and(|c| !c.nullable))
}

/// The index that keeps the rows goes first; a table without a fitting one gets a hidden number.
pub fn cluster(t: &mut Table) {
    let found = t.indexes.iter().position(|i| i.kind == IndexKind::Primary)
        .or_else(|| t.indexes.iter().position(|i| i.kind == IndexKind::Unique && is_whole(t, i)));
    let first = match found {
        Some(at) => t.indexes.remove(at),
        None => {
            t.next_index += 1;
            Index { id: t.next_index - 1, name: "GEN_CLUST_INDEX".into(), kind: IndexKind::Hidden, parts: vec![], invisible: false, comment: String::new(), using_written: false, implicit: false, ngram: false, rules: crate::catalog::rules_now() }
        }
    };
    t.indexes.insert(0, first);
}

/// One AUTO_INCREMENT column at most, and an index that begins with it.
fn auto_column(t: &Table) -> Result<()> {
    let mut its = t.columns.iter().filter(|c| c.auto_increment);
    let Some(c) = its.next() else { return Ok(()) };
    let indexed = t.indexes.iter().any(|i| i.parts.first().is_some_and(|p| p.column == c.id));
    if its.next().is_some() || !indexed {
        return Err(Error::new(1075, "Incorrect table definition; there can be only one auto column and it must be defined as a key"));
    }
    Ok(())
}
