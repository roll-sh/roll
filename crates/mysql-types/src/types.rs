//! A column's or an expression's type.

use crate::charset::Charset;
use crate::collation::Collation;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// The type of a bare `NULL`.
    Null,
    TinyInt,
    SmallInt,
    MediumInt,
    Int,
    BigInt,
    Decimal,
    Float,
    Double,
    Bit,
    Year,
    Date,
    Time,
    DateTime,
    Timestamp,
    /// `CHAR`, and `BINARY` when the collation is `binary`. The same holds for the next five.
    Char,
    VarChar,
    TinyText,
    Text,
    MediumText,
    LongText,
    Enum,
    Set,
    Json,
    Geometry,
}

/// `scale` of a FLOAT, DOUBLE or string whose number of decimals isn't fixed.
pub const NOT_FIXED: u8 = 31;

/// A type as the protocol's column definition says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wire {
    pub code: u8,
    /// NOT_NULL and the key flags are the column's, not the type's: add them.
    pub flags: u16,
    pub collation: u16,
    pub length: u32,
    pub decimals: u8,
}

/// What a value is. A [`crate::Value`] means nothing without it: an ENUM's value is its number, a
/// string's bytes are in its collation's character set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Type {
    pub kind: Kind,
    pub unsigned: bool,
    pub zerofill: bool,
    /// Integers: display width. DECIMAL: precision. FLOAT and DOUBLE: display width. BIT: bits.
    /// CHAR and VARCHAR: characters. TEXT and BLOB: bytes. ENUM and SET: the longest text's characters.
    pub length: u32,
    /// DECIMAL, FLOAT, DOUBLE: digits after the point ([`NOT_FIXED`] when none were asked for).
    /// TIME, DATETIME, TIMESTAMP: digits of the second's fraction.
    pub scale: u8,
    /// `binary` for everything that isn't text.
    pub collation: Collation,
    /// ENUM's and SET's members, in the collation's character set.
    pub members: Option<Arc<[Arc<[u8]>]>>,
    /// An `x'…'` or `b'…'` literal (a VARBINARY): its bytes are a number where one is wanted.
    pub literal_bits: bool,
    /// A date or a time that is a column's or a program's variable, as it is: a YEAR takes its number, 20240229, which is none, and a whole number
    /// 20240229000000 of a DATE. Of any other it's the year, and 20240229.
    pub stored: bool,
    /// The text of a date or a time, NULLIF's: a number is made of its digits, `10:20:30` is 102030. And a date or a time that IF, a subquery and
    /// the like hand on: a YEAR or a whole number takes it as its text.
    pub dated: bool,
    /// Where a DOUBLE is wanted any text of it is one, the number it begins with or 0, without a warning or the end of a strict
    /// change: a column of a TEXT or a BLOB, and what COALESCE chose. (Of a DOUBLE or FLOAT itself: its text has as much room as
    /// `length` says, a UNION's with texts.)
    pub loose: bool,
    /// A DOUBLE or FLOAT whose text is a calculated number's: a DOUBLE's digits, in 22 characters. Only an argument has it: what a query
    /// gives out is [`Type::given_out`].
    pub calculated: bool,
}

impl Type {
    pub fn new(kind: Kind) -> Type {
        let (length, scale) = match kind {
            Kind::TinyInt => (4, 0),
            Kind::SmallInt => (6, 0),
            Kind::MediumInt => (9, 0),
            Kind::Int => (11, 0),
            Kind::BigInt => (20, 0),
            Kind::Decimal => (10, 0),
            Kind::Float => (12, NOT_FIXED),
            Kind::Double => (22, NOT_FIXED),
            Kind::Bit | Kind::Char => (1, 0),
            Kind::Year => (4, 0),
            Kind::Date => (10, 0),
            Kind::Time => (10, 0),
            Kind::DateTime | Kind::Timestamp => (19, 0),
            Kind::TinyText => (255, 0),
            Kind::Text => (65_535, 0),
            Kind::MediumText => (16_777_215, 0),
            Kind::LongText | Kind::Json | Kind::Geometry => (u32::MAX, 0),
            Kind::Null | Kind::VarChar | Kind::Enum | Kind::Set => (0, 0),
        };
        // A YEAR column is filled up to four digits; one that was computed isn't.
        Type { kind, unsigned: kind == Kind::Year || kind == Kind::Bit, zerofill: kind == Kind::Year, length, scale, collation: Collation::BINARY, members: None, literal_bits: false, stored: false, dated: false, loose: false, calculated: false }
    }

    pub fn int(kind: Kind, unsigned: bool) -> Type {
        let mut t = Type::new(kind);
        t.unsigned = unsigned;
        if unsigned && kind != Kind::BigInt {
            t.length -= 1;
        }
        t
    }

    pub fn decimal(precision: u32, scale: u8) -> Type {
        Type { length: precision, scale, ..Type::new(Kind::Decimal) }
    }

    /// DECIMAL(65, 30), which is what is calculated with a parameter: it says nothing of the digits.
    pub fn is_widest(&self) -> bool {
        self.kind == Kind::Decimal && self.length == 65 && self.scale == 30
    }

    pub fn double() -> Type {
        Type::new(Kind::Double)
    }

    /// TIME, DATETIME or TIMESTAMP with `fsp` digits of fraction.
    pub fn temporal(kind: Kind, fsp: u8) -> Type {
        let mut t = Type::new(kind);
        t.scale = fsp;
        t.length += if fsp > 0 { fsp as u32 + 1 } else { 0 };
        t
    }

    /// CHAR, VARCHAR or a TEXT of `length` (as [`Type::length`] counts it) in `collation`.
    pub fn string(kind: Kind, length: u32, collation: Collation) -> Type {
        Type { length, collation, ..Type::new(kind) }
    }

    pub fn varchar(length: u32, collation: Collation) -> Type {
        Type::string(Kind::VarChar, length, collation)
    }

    /// The type of `x'…'` (`hex`) and `b'…'` of `bytes` bytes. As a number the first is unsigned.
    pub fn bits_literal(bytes: u32, hex: bool) -> Type {
        Type { literal_bits: true, unsigned: hex, ..Type::varchar(bytes, Collation::BINARY) }
    }

    /// ENUM or SET. The members are in `collation`'s character set.
    pub fn members(kind: Kind, members: Vec<Vec<u8>>, collation: Collation) -> Type {
        let cs = collation.charset();
        let lens = members.iter().map(|m| cs.chars(m) as u32);
        let length = if kind == Kind::Set {
            lens.sum::<u32>() + (members.len() as u32).saturating_sub(1)
        } else {
            lens.max().unwrap_or(0)
        };
        let members: Arc<[Arc<[u8]>]> = members.into_iter().map(Arc::from).collect();
        Type { length, collation, members: Some(members), ..Type::new(kind) }
    }

    pub fn charset(&self) -> Charset {
        self.collation.charset()
    }

    pub fn is_integer(&self) -> bool {
        matches!(self.kind, Kind::TinyInt | Kind::SmallInt | Kind::MediumInt | Kind::Int | Kind::BigInt | Kind::Year | Kind::Bit)
    }

    pub fn is_real(&self) -> bool {
        matches!(self.kind, Kind::Float | Kind::Double)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_real() || self.kind == Kind::Decimal
    }

    /// The type as that of a table's column.
    pub fn of_column(self) -> Type {
        // (MySQL takes some words of a VARCHAR too, by their length: of four bytes in a long one, of two in a short one.)
        Type { loose: matches!(self.kind, Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText), ..self }
    }

    /// Of a value that was chosen or computed: the year 0 is `0`, and `0000` only as a column has it.
    pub fn computed(self) -> Type {
        Type { zerofill: self.zerofill && self.kind != Kind::Year, ..self }
    }

    /// Of a DOUBLE or FLOAT that was calculated, or that IFNULL, GREATEST or MAX hands on as if it was.
    pub fn calculated(self) -> Type {
        // (What IF took from a column has the column's room no longer.)
        Type { calculated: self.is_real() && self.scale == NOT_FIXED, ..self.given_out() }
    }

    /// Of a query's column, whose number is a FLOAT or a DOUBLE like any other.
    pub fn given_out(self) -> Type {
        if !self.is_real() { return self; }
        Type { calculated: false, loose: false, length: if self.loose { 23 } else { self.length }, ..self }
    }

    /// A BIT that COALESCE, GREATEST or a window hands on is the number, no longer its bytes.
    pub fn counted(self) -> Type {
        if self.kind == Kind::Bit { Type { length: self.length, ..Type::int(Kind::Int, true) } } else { self.computed() }
    }

    /// What an expression makes of an ENUM or a SET: its text, which sorts and compares as one. Any other type as it is.
    pub fn as_text(&self) -> Type {
        if matches!(self.kind, Kind::Enum | Kind::Set) { Type::varchar(self.length, self.collation) } else { self.clone() }
    }

    pub fn is_temporal(&self) -> bool {
        matches!(self.kind, Kind::Date | Kind::Time | Kind::DateTime | Kind::Timestamp)
    }

    /// It has a date part: DATE, DATETIME, TIMESTAMP.
    pub fn has_date(&self) -> bool {
        matches!(self.kind, Kind::Date | Kind::DateTime | Kind::Timestamp)
    }

    /// Its values are bytes: CHAR to LONGTEXT and their binary twins.
    pub fn is_string(&self) -> bool {
        matches!(self.kind, Kind::Char | Kind::VarChar | Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText)
    }

    pub fn is_blob(&self) -> bool {
        matches!(self.kind, Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText)
    }

    /// BINARY, VARBINARY or a BLOB.
    pub fn is_binary(&self) -> bool {
        self.is_string() && self.collation == Collation::BINARY
    }

    /// The most bytes a stored value has, or `None` for a type of fixed size.
    pub fn max_bytes(&self) -> Option<u64> {
        match self.kind {
            Kind::Char | Kind::VarChar => Some(self.length as u64 * self.charset().max_len() as u64),
            Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText | Kind::Json | Kind::Geometry => Some(self.length as u64),
            _ => None,
        }
    }

    /// [`Type::wire`] of a table's column, whose text says 0 decimals where a computed one's says 31.
    pub fn column_wire(&self, results: Option<Collation>) -> Wire {
        let w = self.wire(results);
        Wire { decimals: if self.is_string() || self.kind == Kind::Json { 0 } else { w.decimals }, ..w }
    }

    /// The column definition of a computed value of this type. `results` is `character_set_results`, which text is sent
    /// in; `None` sends it as it is.
    pub fn wire(&self, results: Option<Collation>) -> Wire {
        const BLOB: u16 = 16;
        const UNSIGNED: u16 = 32;
        const ZEROFILL: u16 = 64;
        const BINARY: u16 = 128;
        let text = (self.is_string() || matches!(self.kind, Kind::Enum | Kind::Set)) && !self.is_binary();
        // A computed document says utf8mb4_bin, a column's says binary.
        let json = self.kind == Kind::Json && self.collation != Collation::BINARY;
        let collation = if json { self.collation } else if text { results.unwrap_or(self.collation) } else { Collation::BINARY };
        let wide = collation.charset().max_len();
        let (code, mut flags, length) = match self.kind {
            Kind::Null => (6, 0, 0),
            Kind::TinyInt => (1, 0, self.length),
            Kind::SmallInt => (2, 0, self.length),
            Kind::MediumInt => (9, 0, self.length),
            Kind::Int => (3, 0, self.length),
            Kind::BigInt => (8, 0, self.length),
            Kind::Decimal => (246, 0, self.length + (self.scale > 0) as u32 + (!self.unsigned) as u32),
            Kind::Float => (4, 0, self.length),
            Kind::Double => (5, 0, self.length),
            Kind::Bit => (16, UNSIGNED, self.length),
            Kind::Year => (13, UNSIGNED, self.length),
            Kind::Date => (10, BINARY, self.length),
            Kind::Time => (11, BINARY, self.length),
            Kind::DateTime => (12, BINARY, self.length),
            Kind::Timestamp => (7, BINARY, self.length),
            Kind::Char => (254, 0, self.length.saturating_mul(wide)),
            Kind::VarChar => (253, 0, self.length.saturating_mul(wide)),
            // A computed text too long for a VARCHAR.
            Kind::LongText if (65_536..1 << 24).contains(&self.length) => (250, 0, self.length),
            Kind::LongText if self.length != u32::MAX => (251, 0, self.length),
            Kind::TinyText | Kind::Text | Kind::MediumText | Kind::LongText => (252, BLOB, self.length),
            Kind::Enum => (254, 256, self.length.saturating_mul(wide)),
            Kind::Set => (254, 2048, self.length.saturating_mul(wide)),
            Kind::Json => (245, if json { BINARY } else { BLOB | BINARY }, self.length),
            Kind::Geometry => (255, BLOB | BINARY, self.length),
        };
        if self.unsigned && self.is_numeric() {
            flags |= UNSIGNED;
        }
        if self.zerofill {
            flags |= ZEROFILL;
        }
        if !text && collation == Collation::BINARY {
            flags |= BINARY;
        }
        let decimals = match self.kind {
            _ if self.is_string() || self.kind == Kind::Json => 31,
            _ => self.scale,
        };
        Wire { code, flags, collation: collation.id(), length, decimals }
    }

    /// Smallest and largest value of an integer type.
    pub fn int_range(&self) -> (i64, u64) {
        let bits = match self.kind {
            Kind::TinyInt => 8,
            Kind::SmallInt => 16,
            Kind::MediumInt => 24,
            Kind::Int => 32,
            Kind::Bit => return (0, if self.length >= 64 { u64::MAX } else { (1 << self.length) - 1 }),
            Kind::Year => return (0, 2155),
            _ => 64,
        };
        if self.unsigned {
            (0, u64::MAX >> (64 - bits))
        } else {
            (i64::MIN >> (64 - bits), (i64::MAX >> (64 - bits)) as u64)
        }
    }

    /// As `SHOW COLUMNS` and `SHOW CREATE TABLE` write it, without the character set.
    pub fn sql(&self) -> String {
        let bin = self.is_binary();
        let fsp = |n: &str| if self.scale > 0 { format!("{n}({})", self.scale) } else { n.to_string() };
        let mut s = match self.kind {
            Kind::Null => "null".into(),
            Kind::TinyInt if self.length == 1 && !self.unsigned => "tinyint(1)".into(),
            Kind::TinyInt => self.int_sql("tinyint"),
            Kind::SmallInt => self.int_sql("smallint"),
            Kind::MediumInt => self.int_sql("mediumint"),
            Kind::Int => self.int_sql("int"),
            Kind::BigInt => self.int_sql("bigint"),
            Kind::Decimal => format!("decimal({},{})", self.length, self.scale),
            Kind::Float | Kind::Double => {
                let n = if self.kind == Kind::Float { "float" } else { "double" };
                if self.scale == NOT_FIXED { n.into() } else { format!("{n}({},{})", self.length, self.scale) }
            }
            Kind::Bit => format!("bit({})", self.length),
            Kind::Year => return "year".into(),
            Kind::Date => "date".into(),
            Kind::Time => fsp("time"),
            Kind::DateTime => fsp("datetime"),
            Kind::Timestamp => fsp("timestamp"),
            Kind::Char => format!("{}({})", if bin { "binary" } else { "char" }, self.length),
            Kind::VarChar => format!("{}({})", if bin { "varbinary" } else { "varchar" }, self.length),
            Kind::TinyText => if bin { "tinyblob" } else { "tinytext" }.into(),
            Kind::Text => if bin { "blob" } else { "text" }.into(),
            Kind::MediumText => if bin { "mediumblob" } else { "mediumtext" }.into(),
            Kind::LongText => if bin { "longblob" } else { "longtext" }.into(),
            Kind::Enum | Kind::Set => {
                let list: Vec<String> = self.members.iter().flat_map(|m| m.iter())
                    .map(|m| format!("'{}'", self.charset().decode_lossy(m).replace('\'', "''")))
                    .collect();
                format!("{}({})", if self.kind == Kind::Enum { "enum" } else { "set" }, list.join(","))
            }
            Kind::Json => "json".into(),
            Kind::Geometry => "geometry".into(),
        };
        if self.unsigned && self.kind != Kind::Bit {
            s.push_str(" unsigned");
        }
        if self.zerofill {
            s.push_str(" zerofill");
        }
        s
    }

    fn int_sql(&self, name: &str) -> String {
        // Widths are gone from 8.4's output unless ZEROFILL makes them mean something.
        if self.zerofill { format!("{name}({})", self.length) } else { name.into() }
    }
}
