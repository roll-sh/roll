//! Definitions from statements: what CREATE TABLE makes of its text, and what it refuses.

use crate::catalog::{Column, DefaultValue, Index, IndexKind, IndexPart, StoredType, Table, same_name};
use mysql_parser::ast::{self, ColumnDefault, IndexKey, IntSize, Literal, TableElement, TableOption, TypeKind};
use mysql_types::types::NOT_FIXED;
use mysql_types::{Collation, Env, Error, Kind, Result, Type, Value, cast, value};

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
    if c.partitioning.is_some() {
        return Err(Error::unsupported("PARTITION BY"));
    }
    let mut t = Table {
        id: 0,
        schema: schema.into(),
        name: c.name.name.name.clone(),
        columns: vec![],
        indexes: vec![],
        foreign_keys: vec![],
        checks: vec![],
        collation: 0,
        comment: String::new(),
        options: vec![],
        next_column: 0,
        next_index: 0,
        version: 1,
        created_ms: cx.now_ms,
        dropped: vec![],
        stats: None,
    };
    check_name(&t.name)?;
    let collation = options(&mut t, &c.options, cx)?;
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
                if !d.checks.is_empty() {
                    return Err(Error::unsupported("CHECK constraints"));
                }
                let column = column(d, t.next_column, collation, cx)?;
                t.next_column += 1;
                t.columns.push(column);
                let one = |kind| ast::IndexDef {
                    kind,
                    constraint: None,
                    name: None,
                    parts: vec![ast::IndexPart { key: IndexKey::Column { name: d.name.clone(), length: None }, desc: false }],
                    options: Default::default(),
                    span: d.name.span,
                };
                if d.primary {
                    indexes.push(one(ast::IndexKind::Primary));
                }
                if d.unique {
                    indexes.push(one(ast::IndexKind::Unique));
                }
            }
            TableElement::Index(i) => indexes.push(i.clone()),
            TableElement::ForeignKey(_) => return Err(Error::unsupported("FOREIGN KEY constraints")),
            TableElement::Check(_) => return Err(Error::unsupported("CHECK constraints")),
        }
    }
    if t.columns.is_empty() {
        return Err(Error::new(4028, "A table must have at least one visible column."));
    }
    if t.columns.iter().all(|c| c.invisible) {
        return Err(Error::new(4028, "A table must have at least one visible column."));
    }
    if t.columns.len() > MAX_COLUMNS {
        return Err(Error::new(1117, "Too many columns"));
    }
    if indexes.iter().filter(|i| i.kind == ast::IndexKind::Primary).count() > 1 {
        return Err(Error::new(1068, "Multiple primary key defined"));
    }
    indexes.sort_by_key(|i| match i.kind {
        ast::IndexKind::Primary => 0,
        ast::IndexKind::Unique => 1,
        _ => 2,
    });
    for i in &indexes {
        add_index(&mut t, i)?;
    }
    cluster(&mut t);
    auto_column(&t)?;
    Ok(t)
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

fn options(t: &mut Table, list: &[TableOption], cx: &Context) -> Result<Collation> {
    let mut charset = None;
    let mut collate = None;
    for o in list {
        match o {
            // Every engine is this one; a name that is none is refused as with NO_ENGINE_SUBSTITUTION.
            TableOption::Engine(e) if e.name.eq_ignore_ascii_case("innodb") => {}
            TableOption::Engine(e) if ["myisam", "memory", "heap", "aria"].iter().any(|n| e.name.eq_ignore_ascii_case(n)) => {}
            TableOption::Engine(e) => return Err(Error::new(1286, format!("Unknown storage engine '{}'", e.name))),
            TableOption::Charset(c) => charset = Some(Collation::default_of(crate::typing::charset(&c.name)?)),
            TableOption::Collate(c) => collate = Some(Collation::by_name(&c.name)?),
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
        (None, None) => Ok(cx.collation),
    }
}

fn column(d: &ast::ColumnDef, id: u32, table: Collation, cx: &mut Context) -> Result<Column> {
    let name = &d.name.name;
    if name.is_empty() || name.ends_with(' ') {
        return Err(Error::new(1166, format!("Incorrect column name '{name}'")));
    }
    if name.chars().count() > 64 {
        return Err(Error::new(1059, format!("Identifier name '{name}' is too long")));
    }
    if d.generated.is_some() {
        return Err(Error::unsupported("generated columns"));
    }
    let (ty, inherited) = data_type(&d.ty, name, table)?;
    let nullable = d.nullable.unwrap_or(!d.primary) && !d.auto_increment;
    if d.primary && d.nullable == Some(true) {
        return Err(Error::new(1171, "All parts of a PRIMARY KEY must be NOT NULL; if you need NULL in a key, use UNIQUE instead"));
    }
    let numeric = ty.is_integer() && !matches!(ty.kind, Kind::Bit | Kind::Year) || ty.is_real();
    if d.auto_increment && !numeric {
        return Err(Error::new(1063, format!("Incorrect column specifier for column '{name}'")));
    }
    let default = match &d.default {
        Some(_) if d.auto_increment => return Err(invalid_default(name)),
        Some(x) => Some(default(x, &ty, name, nullable, cx)?),
        None if nullable => Some(DefaultValue::Null),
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
        generated: None,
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

fn default(d: &ColumnDefault, ty: &Type, name: &str, nullable: bool, cx: &mut Context) -> Result<DefaultValue> {
    let e = match d {
        ColumnDefault::Expr(_) => return Err(Error::unsupported("DEFAULT (expression)")),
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
    (cx.env.writing, cx.env.mode.strict) = (true, true);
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
            (Value::Decimal(if negative { d.neg() } else { d }), ty)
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
            (Value::bytes(value.clone()), Type::varchar(c.charset().chars(value) as u32, c))
        }
        Literal::Hex { value, .. } | Literal::Bit { value, .. } => (Value::bytes(value.clone()), Type::bits_literal(value.len() as u32)),
        Literal::Temporal { value, .. } => (Value::bytes(value.clone()), Type::varchar(value.len() as u32, Collation::DEFAULT)),
    })
}

/// A column's type; and whether its collation is the table's.
pub fn data_type(d: &ast::DataType, name: &str, table: Collation) -> Result<(Type, bool)> {
    let int = |size: &IntSize| match size {
        IntSize::Tiny => Kind::TinyInt,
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
            let collate = Collation::by_name(&collate.name)?;
            if let Some(c) = c {
                let cs = charset_of(c, table)?.charset();
                if cs != collate.charset() {
                    return Err(Error::new(1253, format!("COLLATION '{}' is not valid for CHARACTER SET '{}'", collate.name(), cs.name())));
                }
            }
            Some(collate)
        }
        (Some(c), None) => Some(charset_of(c, table)?),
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
            if let Some(w) = width {
                if *w > 255 {
                    return Err(Error::new(1439, format!("Display width out of range for column '{name}' (max = 255)")));
                }
                // `TINYINT(1)` is what a BOOL is; other widths mean something with ZEROFILL alone.
                if *zerofill || *size == IntSize::Tiny && *w == 1 {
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

fn charset_of(c: &ast::Charset, table: Collation) -> Result<Collation> {
    Ok(match c {
        ast::Charset::Named(n) => Collation::default_of(crate::typing::charset(&n.name)?),
        ast::Charset::Short(n) => Collation::default_of(crate::typing::charset(n)?),
        ast::Charset::NamedBinary(Some(n)) => Collation::bin_of(crate::typing::charset(&n.name)?),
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
        ast::IndexKind::FullText => return Err(Error::unsupported("FULLTEXT indexes")),
        ast::IndexKind::Spatial => return Err(Error::unsupported("SPATIAL indexes")),
    };
    if d.parts.len() > MAX_PARTS {
        return Err(Error::new(1070, format!("Too many key parts specified; max {MAX_PARTS} parts allowed")));
    }
    let mut parts: Vec<IndexPart> = Vec::with_capacity(d.parts.len());
    let mut size = 0;
    let mut first = String::new();
    for p in &d.parts {
        let IndexKey::Column { name, length } = &p.key else { return Err(Error::unsupported("functional indexes")) };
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
        comment: d.options.comment.as_ref().map_or(String::new(), |c| String::from_utf8_lossy(c).into()),
        using_written: d.options.using.is_some(),
    });
    t.next_index += 1;
    Ok(())
}

fn wrong_prefix() -> Error {
    Error::new(1089, "Incorrect prefix key; the used key part isn't a string, the used length is longer than the key part, or the storage engine doesn't support unique prefix keys")
}

fn too_long() -> Error {
    Error::new(1071, format!("Specified key was too long; max key length is {MAX_KEY} bytes"))
}

/// The index that keeps the rows goes first; a table without a fitting one gets a hidden number.
fn cluster(t: &mut Table) {
    let whole = |i: &Index| i.parts.iter().all(|p| p.prefix.is_none() && t.column_by_id(p.column).is_some_and(|c| !c.nullable));
    let found = t.indexes.iter().position(|i| i.kind == IndexKind::Primary)
        .or_else(|| t.indexes.iter().position(|i| i.kind == IndexKind::Unique && whole(i)));
    let first = match found {
        Some(at) => t.indexes.remove(at),
        None => {
            t.next_index += 1;
            Index { id: t.next_index - 1, name: "GEN_CLUST_INDEX".into(), kind: IndexKind::Hidden, parts: vec![], invisible: false, comment: String::new(), using_written: false }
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
