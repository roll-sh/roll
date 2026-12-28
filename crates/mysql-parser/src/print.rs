//! A tree as SQL again, in the server's own style: what SHOW CREATE VIEW, SHOW CREATE TABLE and
//! information_schema show, and what parses to the same meaning.
//!
//! It prints the tree it is given. What the server changes in a view before it prints it is
//! [`crate::view::canonical`]'s.

use std::fmt::Write;

use crate::ast::*;
use crate::builtins;

/// How to print.
#[derive(Clone, Copy, Debug, Default)]
pub struct Style<'a> {
    /// The character set to say before each string that says none. A table's own expressions
    /// (generated columns, CHECK, DEFAULT) are kept with it: `concat(_utf8mb4'x',`a`)`.
    pub charset: Option<&'a str>,
    /// Names as `"name"`: what `sql_mode`'s ANSI_QUOTES makes of them.
    pub ansi_quotes: bool,
}

/// `` `name` ``
pub fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// `'text'`, with the escapes the server writes; bytes that are no UTF-8 as `0x…`.
pub fn string(bytes: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(bytes) else { return hex(bytes) };
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for c in text.chars() {
        match c {
            '\0' => out.push_str("\\0"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\x1a' => out.push_str("\\Z"),
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

/// As [`ident`], in a style.
pub fn name(name: &str, style: Style<'_>) -> String {
    if style.ansi_quotes { format!("\"{}\"", name.replace('"', "\"\"")) } else { ident(name) }
}

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "X''".to_owned();
    }
    bytes.iter().fold("0x".to_owned(), |mut out, b| {
        let _ = write!(out, "{b:02X}");
        out
    })
}

pub fn expr(expr: &Expr, style: Style<'_>) -> String {
    let mut p = Printer { out: String::new(), style };
    p.expr(expr);
    p.out
}

/// A query whose columns say their names (`AS`), as a view's and a derived table's do. An INTO isn't
/// printed: a query that is kept has none.
pub fn query(query: &Query, style: Style<'_>) -> String {
    let mut p = Printer { out: String::new(), style };
    p.query(query, true);
    p.out
}

/// `varchar(10) character set utf8mb4`
pub fn data_type(ty: &DataType) -> String {
    let mut p = Printer { out: String::new(), style: Style::default() };
    p.data_type(ty);
    p.out
}

/// `DAY_HOUR`
pub fn unit(unit: IntervalUnit) -> &'static str {
    use IntervalUnit::*;
    match unit {
        Microsecond => "MICROSECOND",
        Second => "SECOND",
        Minute => "MINUTE",
        Hour => "HOUR",
        Day => "DAY",
        Week => "WEEK",
        Month => "MONTH",
        Quarter => "QUARTER",
        Year => "YEAR",
        SecondMicrosecond => "SECOND_MICROSECOND",
        MinuteMicrosecond => "MINUTE_MICROSECOND",
        MinuteSecond => "MINUTE_SECOND",
        HourMicrosecond => "HOUR_MICROSECOND",
        HourSecond => "HOUR_SECOND",
        HourMinute => "HOUR_MINUTE",
        DayMicrosecond => "DAY_MICROSECOND",
        DaySecond => "DAY_SECOND",
        DayMinute => "DAY_MINUTE",
        DayHour => "DAY_HOUR",
        YearMonth => "YEAR_MONTH",
    }
}

pub fn operator(op: BinaryOp) -> &'static str {
    use BinaryOp::*;
    match op {
        Xor => "xor",
        Eq => "=",
        NullSafeEq => "<=>",
        Ne => "<>",
        Lt => "<",
        Le => "<=",
        Gt => ">",
        Ge => ">=",
        BitOr => "|",
        BitAnd => "&",
        BitXor => "^",
        Shl => "<<",
        Shr => ">>",
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        IntDiv => "DIV",
        Mod => "%",
    }
}

fn aggregate_name(func: AggregateFunc) -> &'static str {
    use AggregateFunc::*;
    match func {
        Count => "count",
        Sum => "sum",
        Avg => "avg",
        Min => "min",
        Max => "max",
        BitAnd => "bit_and",
        BitOr => "bit_or",
        BitXor => "bit_xor",
        StddevPop => "std",
        StddevSamp => "stddev_samp",
        VarPop => "variance",
        VarSamp => "var_samp",
        GroupConcat => "group_concat",
        JsonArrayAgg => "json_arrayagg",
        JsonObjectAgg => "json_objectagg",
    }
}

fn window_name(func: WindowFunc) -> &'static str {
    use WindowFunc::*;
    match func {
        RowNumber => "row_number",
        Rank => "rank",
        DenseRank => "dense_rank",
        PercentRank => "percent_rank",
        CumeDist => "cume_dist",
        Ntile => "ntile",
        Lag => "lag",
        Lead => "lead",
        FirstValue => "first_value",
        LastValue => "last_value",
        NthValue => "nth_value",
    }
}

fn geometry(kind: GeometryType) -> &'static str {
    match kind {
        GeometryType::Geometry => "geometry",
        GeometryType::Point => "point",
        GeometryType::LineString => "linestring",
        GeometryType::Polygon => "polygon",
        GeometryType::MultiPoint => "multipoint",
        GeometryType::MultiLineString => "multilinestring",
        GeometryType::MultiPolygon => "multipolygon",
        GeometryType::GeometryCollection => "geometrycollection",
    }
}

struct Printer<'a> {
    out: String,
    style: Style<'a>,
}

impl Printer<'_> {
    fn put(&mut self, text: &str) {
        self.out.push_str(text);
    }

    fn ident(&mut self, name: &Ident) {
        let name = self::name(&name.name, self.style);
        self.put(&name);
    }

    fn string(&mut self, bytes: &[u8]) {
        let text = string(bytes);
        self.put(&text);
    }

    /// Each of `items` with `each`, and `separator` between.
    fn list<T>(&mut self, items: &[T], separator: &str, mut each: impl FnMut(&mut Self, &T)) {
        for (i, item) in items.iter().enumerate() {
            if i > 0 {
                self.put(separator);
            }
            each(self, item);
        }
    }

    fn idents(&mut self, names: &[Ident]) {
        self.list(names, ",", Self::ident);
    }

    fn exprs(&mut self, exprs: &[Expr]) {
        self.list(exprs, ",", Self::expr);
    }

    fn object(&mut self, name: &ObjectName) {
        if let Some(schema) = &name.schema {
            self.ident(schema);
            self.put(".");
        }
        self.ident(&name.name);
    }

    fn column(&mut self, name: &ColumnName) {
        for part in [&name.schema, &name.table].into_iter().flatten() {
            self.ident(part);
            self.put(".");
        }
        self.ident(&name.name);
    }

    // Expressions.

    /// `(a op b)`, and so on for the other shapes: the server puts parentheses around them all.
    fn infix(&mut self, left: &Expr, op: &str, right: &Expr) {
        self.put("(");
        self.operand(left);
        self.put(" ");
        self.put(op);
        self.put(" ");
        self.operand(right);
        self.put(")");
    }

    /// A side of an operator. The server prints these without parentheses, which would read as
    /// something else there.
    fn operand(&mut self, expr: &Expr) {
        let open = match &expr.kind {
            ExprKind::InQuery { .. } | ExprKind::Quantified { .. } | ExprKind::MemberOf { .. } => true,
            ExprKind::IsTruth { expr, .. } => matches!(expr.kind, ExprKind::Exists(_)),
            _ => false,
        };
        if open {
            self.put("(");
        }
        self.expr(expr);
        if open {
            self.put(")");
        }
    }

    fn suffix(&mut self, expr: &Expr, text: &str) {
        self.put("(");
        self.operand(expr);
        self.put(text);
        self.put(")");
    }

    fn call(&mut self, name: &str, args: &[Expr]) {
        self.put(name);
        self.put("(");
        self.exprs(args);
        self.put(")");
    }

    fn expr(&mut self, expr: &Expr) {
        crate::deeper(|| self.expr_here(expr));
    }

    #[inline(never)]
    fn expr_here(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Literal(literal) => self.literal(literal),
            ExprKind::Param(_) => self.put("?"),
            ExprKind::Column(name) => self.column(name),
            ExprKind::UserVar(name) => {
                self.put("@");
                self.ident(name);
            }
            ExprKind::AssignUserVar { name, value } => {
                self.put("(@");
                self.ident(name);
                self.put(":=");
                self.expr(value);
                self.put(")");
            }
            ExprKind::SystemVar { scope, base, name } => {
                self.put("@@");
                self.put(match scope {
                    None => "",
                    Some(Scope::Session) => "session.",
                    Some(_) => "global.",
                });
                if let Some(base) = base {
                    self.ident(base);
                    self.put(".");
                }
                self.ident(name);
            }
            ExprKind::And(parts) | ExprKind::Or(parts) => {
                let word = if matches!(expr.kind, ExprKind::And(_)) { " and " } else { " or " };
                self.put("(");
                self.list(parts, word, Self::expr);
                self.put(")");
            }
            ExprKind::Not(inner) if matches!(inner.kind, ExprKind::Exists(_)) => {
                self.put("(not ");
                self.expr(inner);
                self.put(")");
            }
            ExprKind::Not(inner) => {
                self.put("(not(");
                self.expr(inner);
                self.put("))");
            }
            ExprKind::Unary { op, expr } => {
                self.put(if *op == UnaryOp::Neg { "-(" } else { "~(" });
                self.expr(expr);
                self.put(")");
            }
            ExprKind::Binary { op, left, right } => self.infix(left, operator(*op), right),
            ExprKind::Quantified { op, all, left, query } => {
                self.operand(left);
                let _ = write!(self.out, " {} {} (", operator(*op), if *all { "all" } else { "any" });
                self.query(query, false);
                self.put(")");
            }
            ExprKind::IsNull { expr, not } => self.suffix(expr, if *not { " is not null" } else { " is null" }),
            ExprKind::IsTruth { expr, value, not } => {
                let value = match value {
                    Some(true) => "true",
                    Some(false) => "false",
                    None => "unknown",
                };
                let text = format!(" is {}{value}", if *not { "not " } else { "" });
                if matches!(expr.kind, ExprKind::Exists(_)) {
                    self.expr(expr);
                    return self.put(&text);
                }
                self.suffix(expr, &text);
            }
            ExprKind::Between { expr, low, high, not } => {
                self.put("(");
                self.operand(expr);
                self.put(if *not { " not between " } else { " between " });
                self.operand(low);
                self.put(" and ");
                self.operand(high);
                self.put(")");
            }
            ExprKind::InList { expr, list, not } => {
                self.put("(");
                self.operand(expr);
                self.put(if *not { " not in (" } else { " in (" });
                self.exprs(list);
                self.put("))");
            }
            ExprKind::InQuery { expr, query, not } => {
                self.operand(expr);
                self.put(if *not { " not in (" } else { " in (" });
                self.query(query, false);
                self.put(")");
            }
            ExprKind::Like { expr, pattern, escape, not } => {
                self.put("(");
                self.operand(expr);
                self.put(if *not { " not like " } else { " like " });
                self.operand(pattern);
                if let Some(escape) = escape {
                    self.put(" escape ");
                    self.operand(escape);
                }
                self.put(")");
            }
            ExprKind::MemberOf { value, array } => {
                self.operand(value);
                self.put(" member of (");
                self.expr(array);
                self.put(")");
            }
            ExprKind::Row(values) => self.call("", values),
            ExprKind::Subquery(query) => {
                self.put("(");
                self.query(query, false);
                self.put(")");
            }
            ExprKind::Exists(query) => {
                self.put("exists(");
                self.query(query, false);
                self.put(")");
            }
            ExprKind::Case { operand, whens, otherwise } => {
                self.put("(case ");
                if let Some(operand) = operand {
                    self.expr(operand);
                    self.put(" ");
                }
                for (when, then) in whens {
                    self.put("when ");
                    self.expr(when);
                    self.put(" then ");
                    self.expr(then);
                    self.put(" ");
                }
                if let Some(otherwise) = otherwise {
                    self.put("else ");
                    self.expr(otherwise);
                    self.put(" ");
                }
                self.put("end)");
            }
            ExprKind::Func { name, args } if name.schema.is_none() && builtins::is_builtin(&name.name.name) => {
                self.call(&name.name.name, args)
            }
            ExprKind::Func { name, args } => {
                self.object(name);
                self.call("", args);
            }
            ExprKind::Aggregate(aggregate) => self.aggregate(aggregate),
            ExprKind::Window(window) => {
                self.call(window_name(window.func), &window.args);
                self.over(&window.over);
            }
            _ => self.special(expr),
        }
    }

    /// The functions with words of their own.
    fn special(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Cast { expr, ty, array, at_zone } => {
                self.put("cast(");
                self.expr(expr);
                if let Some(zone) = at_zone {
                    self.put(" at time zone ");
                    self.string(zone);
                }
                self.put(" as ");
                match ty {
                    // (With a space, and only there.)
                    CastType::Decimal { precision, scale } if *array => self.put(&format!("decimal({}, {})", precision.unwrap_or(10), scale.unwrap_or(0))),
                    _ => self.cast_type(ty, "charset"),
                }
                self.put(if *array { " array)" } else { ")" });
            }
            ExprKind::ConvertUsing { expr, charset } => {
                self.put("convert(");
                self.expr(expr);
                let _ = write!(self.out, " using {})", charset.name);
            }
            ExprKind::Collate { expr, collation } => self.suffix(expr, &format!(" collate {}", collation.name)),
            ExprKind::DateAdd { date, amount, unit: u, subtract } => {
                self.put("(");
                self.operand(date);
                self.put(if *subtract { " - interval " } else { " + interval " });
                self.operand(amount);
                let _ = write!(self.out, " {})", unit(*u).to_ascii_lowercase());
            }
            ExprKind::TimestampDiff { unit: u, from, to } => {
                let _ = write!(self.out, "timestampdiff({},", unit(*u));
                self.expr(from);
                self.put(",");
                self.expr(to);
                self.put(")");
            }
            ExprKind::Extract { unit: u, expr } => {
                let _ = write!(self.out, "extract({} from ", unit(*u).to_ascii_lowercase());
                self.expr(expr);
                self.put(")");
            }
            ExprKind::GetFormat { kind, locale } => {
                self.put(match kind {
                    FormatKind::Date => "get_format(DATE, ",
                    FormatKind::Time => "get_format(TIME, ",
                    FormatKind::DateTime => "get_format(DATETIME, ",
                });
                self.expr(locale);
                self.put(")");
            }
            ExprKind::Trim { side, remove, expr } => {
                self.put(match (side, remove) {
                    (TrimSide::Both, None) => "trim(",
                    (TrimSide::Both, _) => "trim(both ",
                    (TrimSide::Leading, _) => "trim(leading ",
                    (TrimSide::Trailing, _) => "trim(trailing ",
                });
                if let Some(remove) = remove {
                    self.expr(remove);
                    self.put(" ");
                }
                if remove.is_some() || *side != TrimSide::Both {
                    self.put("from ");
                }
                self.expr(expr);
                self.put(")");
            }
            ExprKind::Char { args, charset } => {
                self.put("char(");
                self.exprs(args);
                if let Some(charset) = charset {
                    let _ = write!(self.out, " using {}", charset.name);
                }
                self.put(")");
            }
            ExprKind::WeightString { expr, cast } => {
                self.put("weight_string(");
                self.expr(expr);
                if let Some((to, length)) = cast {
                    let to = if *to == WeightCast::Char { "char" } else { "binary" };
                    let _ = write!(self.out, " as {to}({length})");
                }
                self.put(")");
            }
            ExprKind::Match { columns, against, mode } => {
                self.put("(match ");
                self.list(columns, ",", Self::column);
                self.put(" against (");
                self.expr(against);
                self.put(match mode {
                    MatchMode::NaturalLanguage => "))",
                    MatchMode::NaturalLanguageWithExpansion => " with query expansion))",
                    MatchMode::Boolean => " in boolean mode))",
                });
            }
            ExprKind::JsonValue(value) => {
                self.put("json_value(");
                self.expr(&value.doc);
                self.put(", ");
                // The path is the function's own syntax, which takes no character set.
                match &value.path.kind {
                    ExprKind::Literal(Literal::String { value, .. }) => self.string(value),
                    _ => self.expr(&value.path),
                }
                if let Some(ty) = &value.returning {
                    self.put(" returning ");
                    self.cast_type(ty, "character set");
                }
                self.on_json(&value.on_empty, &value.on_error);
                self.put(")");
            }
            ExprKind::Values(column) => {
                self.put("values(");
                self.column(column);
                self.put(")");
            }
            ExprKind::Default(Some(column)) => {
                self.put("default(");
                self.column(column);
                self.put(")");
            }
            _ => self.put("default"),
        }
    }

    fn on_json(&mut self, on_empty: &Option<OnJson>, on_error: &Option<OnJson>) {
        for (on, what) in [(on_empty, " on empty"), (on_error, " on error")] {
            match on {
                None => continue,
                Some(OnJson::Null) => self.put(" null"),
                Some(OnJson::Error) => self.put(" error"),
                Some(OnJson::Default(value)) => {
                    self.put(" default ");
                    // A literal with its sign, not an expression.
                    match &value.kind {
                        ExprKind::Unary { expr, .. } => {
                            self.put("-");
                            self.expr(expr);
                        }
                        ExprKind::Literal(Literal::String { value, .. }) => self.string(value),
                        _ => self.expr(value),
                    }
                }
            }
            self.put(what);
        }
    }

    fn literal(&mut self, literal: &Literal) {
        match literal {
            Literal::Null => self.put("NULL"),
            Literal::Bool(value) => self.put(if *value { "true" } else { "false" }),
            Literal::Int(n) => {
                let _ = write!(self.out, "{n}");
            }
            // `.5` is `0.5`, `1.` is `1`, `007.0` is `7.0`.
            Literal::Decimal(text) => {
                let text = text.strip_suffix('.').unwrap_or(text).trim_start_matches('0');
                if text.is_empty() || text.starts_with('.') {
                    self.put("0");
                }
                self.put(text);
            }
            Literal::Float(text) => self.put(text),
            Literal::String { value, charset } => {
                match (charset, self.style.charset) {
                    (Some(charset), _) => {
                        let _ = write!(self.out, "_{}", charset.name);
                    }
                    (None, Some(charset)) => {
                        let _ = write!(self.out, "_{charset}");
                    }
                    (None, None) => {}
                }
                if std::str::from_utf8(value).is_err() && self.out.ends_with(|c: char| c.is_ascii_alphanumeric()) {
                    self.put(" ");
                }
                self.string(value);
            }
            Literal::Hex { value, charset } | Literal::Bit { value, charset, .. } => {
                if let Some(charset) = charset {
                    let _ = write!(self.out, "_{}", charset.name);
                    if std::str::from_utf8(value).is_ok() {
                        return self.string(value);
                    }
                    self.put(" ");
                }
                self.put(&hex(value));
            }
            Literal::Temporal { kind, value } => {
                self.put(match kind {
                    TemporalKind::Date => "DATE",
                    TemporalKind::Time => "TIME",
                    TemporalKind::Timestamp => "TIMESTAMP",
                });
                self.string(value);
            }
        }
    }

    fn aggregate(&mut self, aggregate: &Aggregate) {
        self.put(aggregate_name(aggregate.func));
        self.put(if aggregate.distinct { "(distinct " } else { "(" });
        if aggregate.args.is_empty() {
            self.put("0");
        }
        self.exprs(&aggregate.args);
        if aggregate.func == AggregateFunc::GroupConcat {
            if !aggregate.order_by.is_empty() {
                self.put(" order by ");
                self.list(&aggregate.order_by, ",", |p, item| {
                    p.expr(&item.expr);
                    p.put(if item.desc { " DESC" } else { " ASC" });
                });
            }
            self.put(" separator ");
            self.string(aggregate.separator.as_deref().unwrap_or(b","));
        }
        self.put(")");
        if let Some(over) = &aggregate.over {
            self.over(over);
        }
    }

    fn over(&mut self, over: &Over) {
        self.put(" OVER ");
        match over {
            Over::Named(name) => self.ident(name),
            Over::Spec(spec) => self.window_spec(spec),
        }
    }

    fn window_spec(&mut self, spec: &WindowSpec) {
        self.put("(");
        if let Some(base) = &spec.base {
            self.ident(base);
            self.put(" ");
        }
        if !spec.partition_by.is_empty() {
            self.put("PARTITION BY ");
            self.exprs(&spec.partition_by);
            self.put(" ");
        }
        if !spec.order_by.is_empty() {
            self.put("ORDER BY ");
            self.order_items(&spec.order_by);
            self.put(" ");
        }
        if let Some(frame) = &spec.frame {
            self.put(if frame.unit == FrameUnit::Rows { "ROWS BETWEEN " } else { "RANGE BETWEEN " });
            self.frame_bound(&frame.start);
            self.put(" AND ");
            self.frame_bound(frame.end.as_ref().unwrap_or(&FrameBound::CurrentRow));
        }
        self.put(") ");
    }

    fn frame_bound(&mut self, bound: &FrameBound) {
        let (offset, side) = match bound {
            FrameBound::UnboundedPreceding => return self.put("UNBOUNDED PRECEDING"),
            FrameBound::UnboundedFollowing => return self.put("UNBOUNDED FOLLOWING"),
            FrameBound::CurrentRow => return self.put("CURRENT ROW"),
            FrameBound::Preceding(offset) => (offset, " PRECEDING"),
            FrameBound::Following(offset) => (offset, " FOLLOWING"),
        };
        match offset {
            FrameOffset::Rows(n) => self.expr(n),
            FrameOffset::Interval(amount, u) => {
                self.put("INTERVAL ");
                self.expr(amount);
                let _ = write!(self.out, " {} ", unit(*u).to_ascii_lowercase());
            }
        }
        self.put(side);
    }

    fn order_items(&mut self, items: &[OrderItem]) {
        self.list(items, ",", |p, item| {
            p.expr(&item.expr);
            if item.desc {
                p.put(" desc");
            }
        });
    }

    // Types.

    /// `charset_word`: CAST says `charset`, RETURNING `character set`.
    fn cast_type(&mut self, ty: &CastType, charset_word: &str) {
        let length = |n: &Option<u64>| n.map_or(String::new(), |n| format!("({n})"));
        let digits = |n: &Option<u32>| n.filter(|n| *n > 0).map_or(String::new(), |n| format!("({n})"));
        let text = match ty {
            CastType::Binary(n) => format!("char{} {charset_word} binary", length(n)),
            CastType::Char { length: n, charset } => {
                // A kept expression says what the session said without a word.
                let own = self.style.charset.filter(|_| charset_word == "charset").map(str::to_owned);
                let charset = charset.as_ref().and_then(charset_text).map(|c| c.to_string()).or(own);
                format!("char{}{}", length(n), charset.map_or(String::new(), |c| format!(" {charset_word} {c}")))
            }
            CastType::Signed => "signed".to_owned(),
            CastType::Unsigned => "unsigned".to_owned(),
            CastType::Date => "date".to_owned(),
            CastType::Year => "year".to_owned(),
            CastType::Time(n) => format!("time{}", digits(n)),
            CastType::DateTime(n) => format!("datetime{}", digits(n)),
            CastType::Decimal { precision, scale } => {
                format!("decimal({},{})", precision.unwrap_or(10), scale.unwrap_or(0))
            }
            CastType::Float => "float".to_owned(),
            CastType::Double => "double".to_owned(),
            CastType::Json => "json".to_owned(),
            CastType::Geometry(kind) => geometry(*kind).to_owned(),
        };
        self.put(&text);
    }

    fn data_type(&mut self, ty: &DataType) {
        let n64 = |n: &Option<u64>| n.map_or(String::new(), |n| format!("({n})"));
        let n32 = |n: &Option<u32>| n.map_or(String::new(), |n| format!("({n})"));
        let pair = |d: &Option<(u32, u32)>| d.map_or(String::new(), |(m, d)| format!("({m},{d})"));
        let sign = |unsigned: &bool, zerofill: &bool| {
            format!("{}{}", if *unsigned { " unsigned" } else { "" }, if *zerofill { " zerofill" } else { "" })
        };
        let members = |list: &[Vec<u8>]| {
            let list: Vec<String> =
                list.iter().map(|m| format!("'{}'", String::from_utf8_lossy(m).replace('\'', "''"))).collect();
            list.join(",")
        };
        let text = match &ty.kind {
            TypeKind::Int { size, width, unsigned, zerofill } => {
                let name = match size {
                    IntSize::Bool | IntSize::Tiny => "tinyint",
                    IntSize::Small => "smallint",
                    IntSize::Medium => "mediumint",
                    IntSize::Int => "int",
                    IntSize::Big => "bigint",
                };
                // The width of integers is gone, but for `tinyint(1)` and ZEROFILL.
                let shown = width.filter(|w| *zerofill || matches!(size, IntSize::Bool | IntSize::Tiny) && *w == 1 && !unsigned);
                format!("{name}{}{}", n32(&shown), sign(unsigned, zerofill))
            }
            TypeKind::Decimal { precision, scale, unsigned, zerofill } => {
                let digits = (precision.unwrap_or(10), scale.unwrap_or(0));
                format!("decimal{}{}", pair(&Some(digits)), sign(unsigned, zerofill))
            }
            TypeKind::Float { digits, unsigned, zerofill } => {
                format!("float{}{}", pair(digits), sign(unsigned, zerofill))
            }
            TypeKind::Double { digits, unsigned, zerofill } => {
                format!("double{}{}", pair(digits), sign(unsigned, zerofill))
            }
            TypeKind::Bit(n) => format!("bit({})", n.unwrap_or(1)),
            TypeKind::Date => "date".to_owned(),
            TypeKind::Time(n) => format!("time{}", n32(&n.filter(|n| *n > 0))),
            TypeKind::DateTime(n) => format!("datetime{}", n32(&n.filter(|n| *n > 0))),
            TypeKind::Timestamp(n) => format!("timestamp{}", n32(&n.filter(|n| *n > 0))),
            TypeKind::Year => "year".to_owned(),
            TypeKind::Char(n) => format!("char({})", n.unwrap_or(1)),
            TypeKind::VarChar(n) => format!("varchar({n})"),
            TypeKind::Binary(n) => format!("binary({})", n.unwrap_or(1)),
            TypeKind::VarBinary(n) => format!("varbinary({n})"),
            TypeKind::TinyText => "tinytext".to_owned(),
            TypeKind::Text(n) => format!("text{}", n64(n)),
            TypeKind::MediumText => "mediumtext".to_owned(),
            TypeKind::LongText => "longtext".to_owned(),
            TypeKind::TinyBlob => "tinyblob".to_owned(),
            TypeKind::Blob(n) => format!("blob{}", n64(n)),
            TypeKind::MediumBlob => "mediumblob".to_owned(),
            TypeKind::LongBlob => "longblob".to_owned(),
            TypeKind::Enum(list) => format!("enum({})", members(list)),
            TypeKind::Set(list) => format!("set({})", members(list)),
            TypeKind::Json => "json".to_owned(),
            TypeKind::Geometry(kind) => geometry(*kind).to_owned(),
        };
        self.put(&text);
        if let Some(charset) = ty.charset.as_ref().and_then(charset_text) {
            let _ = write!(self.out, " character set {charset}");
        }
        if let Some(collate) = &ty.collate {
            let _ = write!(self.out, " collate {}", collate.name);
        }
    }

    // Queries.

    /// `named`: the columns say their names.
    fn query(&mut self, query: &Query, named: bool) {
        if let Some(with) = &query.with {
            self.put(if with.recursive { "with recursive " } else { "with " });
            self.list(&with.tables, ", ", |p, table| {
                p.ident(&table.name);
                p.column_list(&table.columns);
                p.put(" as (");
                p.query(&table.query, true);
                p.put(")");
            });
            self.put(" ");
        }
        self.body(&query.body, named);
        if !query.order_by.is_empty() {
            self.put(" order by ");
            self.order_items(&query.order_by);
        }
        if let Some(limit) = &query.limit {
            self.put(" limit ");
            if let Some(offset) = &limit.offset {
                self.expr(offset);
                self.put(",");
            }
            self.expr(&limit.count);
        }
        for lock in &query.locking {
            self.put(if lock.strength == LockStrength::Update { " for update" } else { " for share" });
            if !lock.of.is_empty() {
                self.put(" of ");
                self.list(&lock.of, ",", Self::object);
            }
            self.put(match lock.wait {
                LockWait::Wait => "",
                LockWait::NoWait => " nowait",
                LockWait::SkipLocked => " skip locked",
            });
        }
    }

    /// `` (`a`,`b`)`` after a name, if there are any.
    fn column_list(&mut self, columns: &[Ident]) {
        if !columns.is_empty() {
            self.put(" (");
            self.idents(columns);
            self.put(")");
        }
    }

    fn body(&mut self, body: &QueryBody, named: bool) {
        crate::deeper(|| self.body_here(body, named));
    }

    fn body_here(&mut self, body: &QueryBody, named: bool) {
        match body {
            QueryBody::Select(select) => self.select(select, named),
            QueryBody::Values(rows) => {
                self.put("values ");
                self.list(rows, ",", |p, row| p.call("row", row));
            }
            QueryBody::Table(name) => {
                self.put("table ");
                self.object(name);
            }
            QueryBody::Nested(query) => {
                self.put("(");
                self.query(query, named);
                self.put(")");
            }
            QueryBody::SetOperation(operation) => self.set_operation(operation, named),
        }
    }

    /// The server shows what came before in parentheses wherever the operation changes, and a UNION
    /// DISTINCT makes every UNION before it one.
    fn set_operation(&mut self, operation: &SetOperation, named: bool) {
        // Runs of the same operation; each is the first side of the next.
        let mut runs: Vec<(SetOp, bool, Vec<&QueryBody>)> = Vec::new();
        for arm in &operation.rest {
            if arm.op == SetOp::Union && !arm.all {
                while let [.., below, top] = runs.as_mut_slice()
                    && below.0 == SetOp::Union
                    && top.0 == SetOp::Union
                {
                    below.2.append(&mut top.2);
                    runs.pop();
                }
                if let Some(last) = runs.last_mut().filter(|run| run.0 == SetOp::Union) {
                    last.1 = false;
                }
            }
            match runs.last_mut() {
                Some((op, all, bodies)) if *op == arm.op && *all == arm.all => bodies.push(&arm.body),
                _ => runs.push((arm.op, arm.all, vec![&arm.body])),
            }
        }
        for _ in 1..runs.len() {
            self.put("(");
        }
        self.side(&operation.first, named);
        for (i, (op, all, bodies)) in runs.iter().enumerate() {
            if i > 0 {
                self.put(")");
            }
            for body in bodies {
                self.put(match op {
                    SetOp::Union => " union ",
                    SetOp::Except => " except ",
                    SetOp::Intersect => " intersect ",
                });
                if *all {
                    self.put("all ");
                }
                self.side(body, named);
            }
        }
    }

    fn side(&mut self, body: &QueryBody, named: bool) {
        let nested = matches!(body, QueryBody::SetOperation(_));
        if nested {
            self.put("(");
        }
        self.body(body, named);
        if nested {
            self.put(")");
        }
    }

    fn select(&mut self, select: &Select, named: bool) {
        self.put("select ");
        if !select.hints.is_empty() {
            self.put("/*+ ");
            for hint in &select.hints {
                let _ = match hint {
                    Hint::MaxExecutionTime(ms) => write!(self.out, "MAX_EXECUTION_TIME({ms}) "),
                    Hint::QueryBlockName(name) => write!(self.out, "QB_NAME({}) ", ident(&name.name)),
                    Hint::Other { name, args } => write!(self.out, "{name}({args}) "),
                    Hint::SetVar { name, value } => {
                        let _ = write!(self.out, "SET_VAR({}=", name.name);
                        self.literal(value);
                        write!(self.out, ") ")
                    }
                };
            }
            self.put("*/ ");
        }
        let options = &select.options;
        for (set, word) in [
            (options.straight_join, "straight_join "),
            (options.high_priority, "high_priority "),
            (options.distinct, "distinct "),
            (options.small_result, "sql_small_result "),
            (options.big_result, "sql_big_result "),
            (options.buffer_result, "sql_buffer_result "),
            (options.no_cache, "sql_no_cache "),
            (options.calc_found_rows, "sql_calc_found_rows "),
        ] {
            if set {
                self.put(word);
            }
        }
        self.list(&select.items, ",", |p, item| match item {
            SelectItem::Wildcard { schema, table, .. } => {
                for part in [schema, table].into_iter().flatten() {
                    p.ident(part);
                    p.put(".");
                }
                p.put("*");
            }
            SelectItem::Expr { expr, alias, name } => {
                p.expr(expr);
                if named || alias.is_some() {
                    let _ = write!(p.out, " AS {}", self::name(name, p.style));
                }
            }
        });
        if !select.from.is_empty() {
            self.put(" from ");
            self.tables(&select.from);
        } else if select.filter.is_some() {
            self.put(" from DUAL ");
        }
        if let Some(filter) = &select.filter {
            self.put(" where ");
            self.expr(filter);
        }
        if !select.group_by.is_empty() {
            self.put(" group by ");
            self.exprs(&select.group_by);
            if select.rollup {
                self.put(" with rollup");
            }
        }
        if let Some(having) = &select.having {
            self.put(" having ");
            self.expr(having);
        }
        if !select.windows.is_empty() {
            self.put(" window ");
            self.list(&select.windows, ",", |p, (name, spec)| {
                p.ident(name);
                p.put(" AS ");
                p.window_spec(spec);
            });
        }
    }

    /// Tables between commas are joined, from left to right.
    fn tables(&mut self, tables: &[TableRef]) {
        for _ in 1..tables.len() {
            self.put("(");
        }
        for (i, table) in tables.iter().enumerate() {
            if i > 0 {
                self.put(" join ");
            }
            self.table(table);
            if i > 0 {
                self.put(")");
            }
        }
    }

    fn table(&mut self, table: &TableRef) {
        crate::deeper(|| self.table_here(table));
    }

    fn table_here(&mut self, table: &TableRef) {
        match &table.kind {
            TableRefKind::Table(table) => {
                self.object(&table.name);
                if !table.partitions.is_empty() {
                    self.put(" PARTITION (");
                    self.idents(&table.partitions);
                    self.put(")");
                }
                if let Some(alias) = &table.alias {
                    self.put(" ");
                    self.ident(alias);
                }
                self.index_hints(&table.index_hints);
            }
            TableRefKind::Derived { lateral, query, alias, columns } => {
                self.put(if *lateral { "lateral (" } else { "(" });
                self.query(query, true);
                self.put(") ");
                self.ident(alias);
                self.column_list(columns);
            }
            TableRefKind::JsonTable(table) => {
                self.put("json_table(");
                self.expr(&table.doc);
                self.put(", ");
                self.string(&table.path);
                self.json_columns(&table.columns);
                self.put(") ");
                self.ident(&table.alias);
            }
            TableRefKind::List(tables) => self.tables(tables),
            TableRefKind::Join(join) => {
                self.put("(");
                self.table(&join.left);
                self.put(if join.natural { " natural" } else { "" });
                self.put(match join.kind {
                    JoinKind::Inner => " join ",
                    JoinKind::Straight => " straight_join ",
                    JoinKind::Left => " left join ",
                    JoinKind::Right => " right join ",
                });
                self.table(&join.right);
                match &join.on {
                    None => {}
                    Some(JoinOn::On(on)) => {
                        self.put(" on(");
                        self.expr(on);
                        self.put(")");
                    }
                    Some(JoinOn::Using(columns)) => {
                        self.put(" using(");
                        self.idents(columns);
                        self.put(")");
                    }
                }
                self.put(")");
            }
        }
    }

    fn index_hints(&mut self, hints: &[IndexHint]) {
        for hint in hints {
            let start = format!(
                " {} INDEX{} (",
                match hint.kind {
                    IndexHintKind::Use => "USE",
                    IndexHintKind::Force => "FORCE",
                    IndexHintKind::Ignore => "IGNORE",
                },
                match hint.scope {
                    None => "",
                    Some(IndexHintScope::Join) => " FOR JOIN",
                    Some(IndexHintScope::OrderBy) => " FOR ORDER BY",
                    Some(IndexHintScope::GroupBy) => " FOR GROUP BY",
                }
            );
            if hint.indexes.is_empty() {
                self.put(&start);
                self.put(")");
            }
            // One index a hint.
            for index in &hint.indexes {
                self.put(&start);
                if index.name.eq_ignore_ascii_case("PRIMARY") {
                    self.put("PRIMARY");
                } else {
                    self.ident(index);
                }
                self.put(")");
            }
        }
    }

    fn json_columns(&mut self, columns: &[JsonTableColumn]) {
        self.put(" columns (");
        self.list(columns, ", ", |p, column| match column {
            JsonTableColumn::Ordinality(name) => {
                p.ident(name);
                p.put(" for ordinality");
            }
            JsonTableColumn::Path { name, ty, path, on_empty, on_error } => {
                p.ident(name);
                p.put(" ");
                p.data_type(ty);
                p.put(" path ");
                p.string(path);
                p.on_json(on_empty, on_error);
            }
            JsonTableColumn::Exists { name, ty, path } => {
                p.ident(name);
                p.put(" ");
                p.data_type(ty);
                p.put(" exists path ");
                p.string(path);
            }
            JsonTableColumn::Nested { path, columns } => {
                p.put("nested path ");
                p.string(path);
                p.json_columns(columns);
            }
        });
        self.put(")");
    }
}

/// The set a type's text says, without the BINARY that only picks its collation.
fn charset_text(charset: &Charset) -> Option<&str> {
    match charset {
        Charset::Named(name) => Some(&name.name),
        Charset::NamedBinary(name) => name.as_ref().map(|n| n.name.as_str()),
        Charset::Short(name) => Some(name),
    }
}
