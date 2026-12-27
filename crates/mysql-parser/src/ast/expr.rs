//! Expressions.

use bytes::Bytes;
use super::*;

#[derive(Debug, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

/// By hand: each level asks for stack.
impl Clone for Expr {
    fn clone(&self) -> Expr {
        crate::deeper(|| Expr { kind: self.kind.clone(), span: self.span })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExprKind {
    Literal(Literal),
    /// `?`, counted from 0 in the order of the text.
    Param(u32),
    /// A column, or in a stored program one of its variables or parameters.
    Column(ColumnName),
    /// `@name`.
    UserVar(Ident),
    /// `@name := value`.
    AssignUserVar { name: Ident, value: Box<Expr> },
    /// `@@name`, `@@global.name`, `@@session.cache.name` (`base` is `cache`).
    SystemVar { scope: Option<Scope>, base: Option<Ident>, name: Ident },

    /// Two or more, none of them an `And` itself.
    And(Vec<Expr>),
    /// Two or more, none of them an `Or` itself.
    Or(Vec<Expr>),
    Not(Box<Expr>),
    Unary { op: UnaryOp, expr: Box<Expr> },
    Binary { op: BinaryOp, left: Box<Expr>, right: Box<Expr> },
    /// `left op ANY (query)` (`SOME` too) and `left op ALL (query)`.
    Quantified { op: BinaryOp, all: bool, left: Box<Expr>, query: Box<Query> },
    IsNull { expr: Box<Expr>, not: bool },
    /// `IS [NOT] TRUE | FALSE | UNKNOWN` (`None`).
    IsTruth { expr: Box<Expr>, value: Option<bool>, not: bool },
    Between { expr: Box<Expr>, low: Box<Expr>, high: Box<Expr>, not: bool },
    InList { expr: Box<Expr>, list: Vec<Expr>, not: bool },
    InQuery { expr: Box<Expr>, query: Box<Query>, not: bool },
    Like { expr: Box<Expr>, pattern: Box<Expr>, escape: Option<Box<Expr>>, not: bool },
    /// `value MEMBER OF (array)`.
    MemberOf { value: Box<Expr>, array: Box<Expr> },
    /// `(a, b)` and `ROW(a, b)`: two or more.
    Row(Vec<Expr>),
    /// `(SELECT …)` where a value, or a row, is expected.
    Subquery(Box<Query>),
    Exists(Box<Query>),
    Case { operand: Option<Box<Expr>>, whens: Vec<(Expr, Expr)>, otherwise: Option<Box<Expr>> },

    /// `CAST(expr AS ty)`, `CONVERT(expr, ty)` and `BINARY expr`. `array` is a multi-valued index's
    /// `AS UNSIGNED ARRAY`; `at_zone` the zone of `CAST(expr AT TIME ZONE '…' AS DATETIME)`.
    Cast { expr: Box<Expr>, ty: CastType, array: bool, at_zone: Option<Vec<u8>> },
    /// `CONVERT(expr USING charset)`.
    ConvertUsing { expr: Box<Expr>, charset: Ident },
    Collate { expr: Box<Expr>, collation: Ident },

    /// `date + INTERVAL n unit`, `DATE_ADD`, `ADDDATE`, `TIMESTAMPADD`; `subtract` for the others.
    DateAdd { date: Box<Expr>, amount: Box<Expr>, unit: IntervalUnit, subtract: bool },
    /// `TIMESTAMPDIFF(unit, from, to)`.
    TimestampDiff { unit: IntervalUnit, from: Box<Expr>, to: Box<Expr> },
    Extract { unit: IntervalUnit, expr: Box<Expr> },
    /// `GET_FORMAT(DATE, 'EUR')`.
    GetFormat { kind: FormatKind, locale: Box<Expr> },
    Trim { side: TrimSide, remove: Option<Box<Expr>>, expr: Box<Expr> },
    /// `CHAR(77, 121 USING utf8mb4)`.
    Char { args: Vec<Expr>, charset: Option<Ident> },
    /// `WEIGHT_STRING(expr AS CHAR(n))`.
    WeightString { expr: Box<Expr>, cast: Option<(WeightCast, u64)> },
    Match { columns: Vec<ColumnName>, against: Box<Expr>, mode: MatchMode },
    /// `JSON_VALUE(doc, path RETURNING ty … ON EMPTY … ON ERROR)`.
    JsonValue(Box<JsonValue>),
    /// `VALUES(col)` in ON DUPLICATE KEY UPDATE.
    Values(ColumnName),
    /// `DEFAULT(col)`; without a column, `DEFAULT` as a whole value of INSERT or UPDATE.
    Default(Option<ColumnName>),

    /// Every other function: built in, loaded or stored. A built-in's name is lower case and the one
    /// the server prints (`ceil` is `ceiling`); any other keeps its case.
    Func { name: ObjectName, args: Vec<Expr> },
    Aggregate(Box<Aggregate>),
    Window(Box<WindowCall>),
}

/// `column`, `table.column` or `schema.table.column`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ColumnName {
    pub schema: Option<Ident>,
    pub table: Option<Ident>,
    pub name: Ident,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Literal {
    Null,
    Bool(bool),
    Int(u64),
    /// Digits with a point, or an integer over `u64`: `.5`, `1.`, `99999999999999999999`.
    Decimal(String),
    /// With an exponent, as written: `1e3`. It parses as an `f64`, and is finite.
    Float(String),
    /// Escapes undone and neighbours joined. `charset` is an introducer (`_utf8mb4'…'`, `N'…'`).
    /// (A long one may be a part of the text: [`crate::parse_shared`].)
    String { value: Bytes, charset: Option<Ident> },
    /// `X'4D79'` and `0x4D79`.
    Hex { value: Bytes, charset: Option<Ident> },
    /// `b'101'` and `0b101`, as big-endian bytes; `bits` is how many digits were written.
    Bit { value: Bytes, bits: u32, charset: Option<Ident> },
    /// `DATE '…'`, `TIME '…'`, `TIMESTAMP '…'` and ODBC's `{d '…'}`.
    Temporal { kind: TemporalKind, value: Vec<u8> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemporalKind {
    Date,
    Time,
    Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    /// `~`
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Xor,
    Eq,
    /// `<=>`
    NullSafeEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitOr,
    BitAnd,
    BitXor,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    /// `DIV`
    IntDiv,
    /// `%`, `MOD` and `MOD(a, b)`
    Mod,
}

impl BinaryOp {
    /// `=`, `<=>`, `<>`, `<`, `<=`, `>`, `>=`.
    pub fn is_comparison(self) -> bool {
        use BinaryOp::*;
        matches!(self, Eq | NullSafeEq | Ne | Lt | Le | Gt | Ge)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CastType {
    Binary(Option<u64>),
    /// `charset`, when there is one, is [`Charset::Named`], or NATIONAL's; `binary` would make it `Binary`.
    Char { length: Option<u64>, charset: Option<Charset> },
    Signed,
    Unsigned,
    Date,
    Year,
    /// With its fractional digits.
    Time(Option<u32>),
    DateTime(Option<u32>),
    Decimal { precision: Option<u32>, scale: Option<u32> },
    Float,
    Double,
    Json,
    Geometry(GeometryType),
}

/// What follows CHARACTER SET.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Charset {
    Named(Ident),
    /// `BINARY` after a type (`CHAR(10) CHARACTER SET x BINARY`, `CHAR(10) BINARY`): the set's
    /// `_bin` collation.
    NamedBinary(Option<Ident>),
    /// `ASCII` (latin1), `UNICODE` (ucs2), `BYTE` (binary) and NATIONAL (utf8mb3), by the set they stand for.
    Short(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GeometryType {
    Geometry,
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    GeometryCollection,
}

/// The `SQL_TSI_…` spellings are these too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntervalUnit {
    Microsecond,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
    SecondMicrosecond,
    MinuteMicrosecond,
    MinuteSecond,
    HourMicrosecond,
    HourSecond,
    HourMinute,
    DayMicrosecond,
    DaySecond,
    DayMinute,
    DayHour,
    YearMonth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FormatKind {
    Date,
    Time,
    DateTime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrimSide {
    Both,
    Leading,
    Trailing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WeightCast {
    Char,
    Binary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MatchMode {
    NaturalLanguage,
    NaturalLanguageWithExpansion,
    Boolean,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JsonValue {
    pub doc: Expr,
    pub path: Expr,
    pub returning: Option<CastType>,
    pub on_empty: Option<OnJson>,
    pub on_error: Option<OnJson>,
}

/// What a JSON path that finds nothing, or fails, gives.
#[derive(Clone, Debug, PartialEq)]
pub enum OnJson {
    Null,
    Error,
    Default(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Aggregate {
    pub func: AggregateFunc,
    pub distinct: bool,
    /// Empty only for `COUNT(*)`. Several for `COUNT(DISTINCT a, b)`, `GROUP_CONCAT(a, b)` and
    /// `JSON_OBJECTAGG(key, value)`.
    pub args: Vec<Expr>,
    /// `GROUP_CONCAT`'s.
    pub order_by: Vec<OrderItem>,
    /// `GROUP_CONCAT`'s, when written: the default is a comma.
    pub separator: Option<Vec<u8>>,
    pub over: Option<Over>,
}

/// `STD` and `STDDEV` are `StddevPop`, `VARIANCE` is `VarPop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AggregateFunc {
    Count,
    Sum,
    Avg,
    Min,
    Max,
    BitAnd,
    BitOr,
    BitXor,
    StddevPop,
    StddevSamp,
    VarPop,
    VarSamp,
    GroupConcat,
    JsonArrayAgg,
    JsonObjectAgg,
}

/// A function that only exists with OVER.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowCall {
    pub func: WindowFunc,
    pub args: Vec<Expr>,
    pub over: Over,
}

/// `IGNORE NULLS` and `FROM LAST`, which the server doesn't support, are the parser's error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowFunc {
    RowNumber,
    Rank,
    DenseRank,
    PercentRank,
    CumeDist,
    Ntile,
    Lag,
    Lead,
    FirstValue,
    LastValue,
    NthValue,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Over {
    /// `OVER w`
    Named(Ident),
    /// `OVER (…)`
    Spec(WindowSpec),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowSpec {
    /// The window it builds on: `(w ORDER BY a)`.
    pub base: Option<Ident>,
    pub partition_by: Vec<Expr>,
    pub order_by: Vec<OrderItem>,
    pub frame: Option<Frame>,
    pub span: Span,
}

/// `EXCLUDE` and `GROUPS`, which the server doesn't support, are the parser's error.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub unit: FrameUnit,
    pub start: FrameBound,
    /// Absent when only the start was written: CURRENT ROW.
    pub end: Option<FrameBound>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameUnit {
    Rows,
    Range,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrameBound {
    UnboundedPreceding,
    Preceding(FrameOffset),
    CurrentRow,
    Following(FrameOffset),
    UnboundedFollowing,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FrameOffset {
    Rows(Expr),
    Interval(Expr, IntervalUnit),
}
