//! Calls, and what else begins with a word in an expression.
//!
//! The server's grammar knows some functions by keyword: those are a syntax error (1064) with the
//! wrong number of arguments. For the others the engine counts (1582), as it knows them all.

use super::*;

impl Parser<'_> {
    /// An operand that begins with a keyword, or with a function's name that touches its `(`.
    #[inline(never)]
    pub fn word(&mut self) -> Res<ExprKind> {
        let call_follows = self.peek(1) == Tok::LParen;
        let Tok::Kw(kw) = self.tok.kind else { return self.spaceless() };
        match kw {
            Kw::NULL | Kw::TRUE | Kw::FALSE => return self.literal().map(ExprKind::Literal),
            Kw::DATE | Kw::TIME | Kw::TIMESTAMP if self.peek(1) == Tok::String => {
                return self.literal().map(ExprKind::Literal);
            }
            Kw::CASE => return self.case(),
            Kw::EXISTS => {
                self.advance();
                return Ok(ExprKind::Exists(Box::new(self.subquery()?)));
            }
            Kw::MATCH => return self.match_against(),
            Kw::CURRENT_TIMESTAMP | Kw::LOCALTIME | Kw::LOCALTIMESTAMP => return self.clock("now", true),
            Kw::CURRENT_TIME => return self.clock("curtime", true),
            Kw::UTC_TIME => return self.clock("utc_time", true),
            Kw::UTC_TIMESTAMP => return self.clock("utc_timestamp", true),
            Kw::CURRENT_DATE => return self.clock("curdate", false),
            Kw::UTC_DATE => return self.clock("utc_date", false),
            Kw::CURRENT_USER => return self.clock("current_user", false),
            _ if !call_follows => {
                // `DEFAULT` alone is parsed where it may be; every other word is a name, or wrong.
                return if kw.is_reserved() { Err(self.error_after_word()) } else { self.name() };
            }
            _ => {}
        }
        // `name(`
        let fixed = |p: &mut Self, name: &str, min: usize, max: usize| {
            p.advance();
            Ok(call(name, p.args(min, max)?))
        };
        match kw {
            Kw::AVG => {
                self.advance();
                self.aggregate(AggregateFunc::Avg)
            }
            Kw::ROW_NUMBER => self.window(WindowFunc::RowNumber),
            Kw::RANK => self.window(WindowFunc::Rank),
            Kw::DENSE_RANK => self.window(WindowFunc::DenseRank),
            Kw::PERCENT_RANK => self.window(WindowFunc::PercentRank),
            Kw::CUME_DIST => self.window(WindowFunc::CumeDist),
            Kw::NTILE => self.window(WindowFunc::Ntile),
            Kw::LAG => self.window(WindowFunc::Lag),
            Kw::LEAD => self.window(WindowFunc::Lead),
            Kw::FIRST_VALUE => self.window(WindowFunc::FirstValue),
            Kw::LAST_VALUE => self.window(WindowFunc::LastValue),
            Kw::NTH_VALUE => self.window(WindowFunc::NthValue),

            Kw::ROW => {
                self.advance();
                Ok(ExprKind::Row(self.args(2, usize::MAX)?))
            }
            Kw::DEFAULT => {
                self.advance();
                Ok(ExprKind::Default(Some(self.in_parens(Self::column_name)?)))
            }
            Kw::VALUES => {
                self.advance();
                Ok(ExprKind::Values(self.in_parens(Self::column_name)?))
            }
            Kw::CONVERT => self.convert(),
            Kw::CHAR | Kw::CHARACTER => {
                self.advance();
                self.in_parens(|p| {
                    let args = p.exprs()?;
                    let charset = if p.eat_kw(Kw::USING) { Some(p.charset_or_alias()?) } else { None };
                    Ok(ExprKind::Char { args, charset })
                })
            }
            Kw::GET_FORMAT => {
                self.advance();
                self.in_parens(|p| {
                    let kind = match p.expect_any(&[Kw::DATE, Kw::TIME, Kw::DATETIME, Kw::TIMESTAMP])? {
                        Kw::DATE => FormatKind::Date,
                        Kw::TIME => FormatKind::Time,
                        _ => FormatKind::DateTime,
                    };
                    p.expect(Tok::Comma)?;
                    Ok(ExprKind::GetFormat { kind, locale: Box::new(p.expr()?) })
                })
            }
            Kw::TIMESTAMPADD => {
                self.advance();
                self.in_parens(|p| {
                    let unit = p.simple_unit()?;
                    p.expect(Tok::Comma)?;
                    let amount = Box::new(p.expr()?);
                    p.expect(Tok::Comma)?;
                    Ok(ExprKind::DateAdd { date: Box::new(p.expr()?), amount, unit, subtract: false })
                })
            }
            Kw::TIMESTAMPDIFF => {
                self.advance();
                self.in_parens(|p| {
                    let unit = p.simple_unit()?;
                    p.expect(Tok::Comma)?;
                    let from = Box::new(p.expr()?);
                    p.expect(Tok::Comma)?;
                    Ok(ExprKind::TimestampDiff { unit, from, to: Box::new(p.expr()?) })
                })
            }
            Kw::WEIGHT_STRING => {
                self.advance();
                self.in_parens(|p| {
                    let expr = Box::new(p.expr()?);
                    let mut cast = None;
                    if p.eat_kw(Kw::AS) {
                        let to = match p.expect_any(&[Kw::CHAR, Kw::BINARY])? {
                            Kw::CHAR => WeightCast::Char,
                            _ => WeightCast::Binary,
                        };
                        cast = Some((to, p.in_parens(Self::number)?));
                    }
                    Ok(ExprKind::WeightString { expr, cast })
                })
            }
            Kw::JSON_VALUE => self.json_value(),
            Kw::MOD => {
                self.advance();
                let [left, right] = self.args_n()?;
                Ok(binary(BinaryOp::Mod, left, right))
            }

            Kw::DATE => {
                self.advance();
                let [expr] = self.args_n()?;
                let expr = Box::new(expr);
                Ok(ExprKind::Cast { expr, ty: CastType::Date, array: false, at_zone: None })
            }
            Kw::DATABASE | Kw::SCHEMA => fixed(self, "database", 0, 0),
            Kw::USER => fixed(self, "user", 0, 0),
            Kw::DAY | Kw::SQL_TSI_DAY => fixed(self, "dayofmonth", 1, 1),
            Kw::ASCII | Kw::CHARSET | Kw::COLLATION | Kw::HOUR | Kw::MICROSECOND | Kw::MINUTE | Kw::MONTH
            | Kw::QUARTER | Kw::REVERSE | Kw::SECOND | Kw::TIME | Kw::YEAR | Kw::SQL_TSI_HOUR | Kw::SQL_TSI_MINUTE
            | Kw::SQL_TSI_MONTH | Kw::SQL_TSI_QUARTER | Kw::SQL_TSI_SECOND | Kw::SQL_TSI_YEAR => {
                let name = kw.text().trim_start_matches("SQL_TSI_").to_ascii_lowercase();
                fixed(self, &name, 1, 1)
            }
            Kw::ROW_COUNT => fixed(self, "row_count", 0, 0),
            Kw::LEFT | Kw::RIGHT | Kw::REPEAT | Kw::TRUNCATE | Kw::POINT => {
                fixed(self, &kw.text().to_ascii_lowercase(), 2, 2)
            }
            Kw::LOG | Kw::TIMESTAMP => fixed(self, &kw.text().to_ascii_lowercase(), 1, 2),
            Kw::WEEK | Kw::SQL_TSI_WEEK => fixed(self, "week", 1, 2),
            Kw::FORMAT => fixed(self, "format", 2, 3),
            Kw::IF | Kw::REPLACE => fixed(self, &kw.text().to_ascii_lowercase(), 3, 3),
            Kw::INSERT => fixed(self, "insert", 4, 4),
            Kw::COALESCE | Kw::GROUPING | Kw::LINESTRING | Kw::MULTILINESTRING | Kw::MULTIPOINT
            | Kw::MULTIPOLYGON | Kw::POLYGON => fixed(self, &kw.text().to_ascii_lowercase(), 1, usize::MAX),
            Kw::GEOMCOLLECTION | Kw::GEOMETRYCOLLECTION => fixed(self, "geomcollection", 0, usize::MAX),
            _ => Err(self.error_after_word()),
        }
    }

    /// The word can't stand here: an error at it if it is reserved, else at what follows it.
    fn error_after_word(&mut self) -> ParseError {
        let reserved = matches!(self.tok.kind, Tok::Kw(kw) if kw.is_reserved());
        // These begin something that isn't there.
        let begins = [
            Kw::DEFAULT, Kw::ROW, Kw::VALUES, Kw::CONVERT, Kw::CHAR, Kw::CHARACTER, Kw::DATABASE, Kw::SCHEMA, Kw::LEFT,
            Kw::RIGHT, Kw::IF, Kw::REPEAT, Kw::REPLACE, Kw::INSERT, Kw::MOD,
        ];
        if !reserved || self.at_any(&begins) {
            self.advance();
        }
        self.error()
    }

    /// The functions of [`Tok::Func`].
    fn spaceless(&mut self) -> Res<ExprKind> {
        let token = self.advance();
        let name = String::from_utf8_lossy(self.text(token)).to_ascii_lowercase();
        let func = match name.as_str() {
            "count" => AggregateFunc::Count,
            "sum" => AggregateFunc::Sum,
            "min" => AggregateFunc::Min,
            "max" => AggregateFunc::Max,
            "bit_and" => AggregateFunc::BitAnd,
            "bit_or" => AggregateFunc::BitOr,
            "bit_xor" => AggregateFunc::BitXor,
            "std" | "stddev" | "stddev_pop" => AggregateFunc::StddevPop,
            "stddev_samp" => AggregateFunc::StddevSamp,
            "variance" | "var_pop" => AggregateFunc::VarPop,
            "var_samp" => AggregateFunc::VarSamp,
            "group_concat" => AggregateFunc::GroupConcat,
            "json_arrayagg" => AggregateFunc::JsonArrayAgg,
            "json_objectagg" => AggregateFunc::JsonObjectAgg,
            "st_collect" => return Err(ParseError::unsupported("ST_COLLECT")),
            "now" | "sysdate" | "curtime" => return self.clock_args(&name),
            "curdate" | "session_user" | "system_user" => {
                self.args(0, 0)?;
                return Ok(call(if name == "curdate" { "curdate" } else { "user" }, Vec::new()));
            }
            "adddate" | "date_add" | "subdate" | "date_sub" => {
                let days = matches!(name.as_str(), "adddate" | "subdate");
                return self.date_arithmetic(days, matches!(name.as_str(), "subdate" | "date_sub"));
            }
            "cast" => return self.cast(),
            "extract" => {
                return self.in_parens(|p| {
                    let unit = p.interval_unit()?;
                    p.expect_kw(Kw::FROM)?;
                    Ok(ExprKind::Extract { unit, expr: Box::new(p.expr()?) })
                });
            }
            "position" => {
                return self.in_parens(|p| {
                    let what = p.bit_expr()?;
                    p.expect_kw(Kw::IN)?;
                    Ok(call("locate", vec![what, p.expr()?]))
                });
            }
            "trim" => return self.trim(),
            // substr, substring, mid
            _ => return self.substring(),
        };
        self.aggregate(func)
    }

    // Arguments.

    /// `(a, b)`: at least `min` and at most `max`, or an error where one is missing or too many.
    pub fn args(&mut self, min: usize, max: usize) -> Res<Vec<Expr>> {
        self.expect(Tok::LParen)?;
        let mut args = Vec::new();
        if min > 0 || !self.at(Tok::RParen) {
            loop {
                if args.len() == max {
                    return Err(self.error());
                }
                args.push(self.expr()?);
                if self.at(Tok::Comma) && args.len() < max {
                    self.advance();
                } else if self.at(Tok::RParen) && args.len() >= min {
                    break;
                } else {
                    return Err(self.error());
                }
            }
        }
        self.expect(Tok::RParen)?;
        Ok(args)
    }

    fn args_n<const N: usize>(&mut self) -> Res<[Expr; N]> {
        let args = self.args(N, N)?;
        args.try_into().map_err(|_| self.error())
    }

    /// `name(…)`, whose name is no keyword.
    pub fn named_function(&mut self) -> Res<ExprKind> {
        let token = self.tok;
        if !matches!(token.kind, Tok::Word | Tok::Quoted) {
            self.advance();
            return Err(self.error());
        }
        let mut name = self.any_word()?;
        let args = self.args(0, usize::MAX)?;
        if crate::lexer::is_spaceless(name.name.as_bytes()) {
            // Not touching its `(`, it was the name of a stored function, which it can't be.
            let message = format!(
                "FUNCTION {} does not exist. Check the 'Function Name Parsing and Resolution' section in the \
                 Reference Manual",
                name.name
            );
            return Err(ParseError::new(1630, "42000", message));
        }
        let Some(builtin) = crate::builtins::canonical(&name.name) else {
            return Ok(ExprKind::Func { name: ObjectName { schema: None, name }, args });
        };
        name.name = builtin.to_owned();
        Ok(crate::builtins::rewrite(name, args))
    }

    // Functions with words of their own.

    /// `NOW(3)` and its kind: the digits are a number, never an expression.
    fn clock_args(&mut self, name: &str) -> Res<ExprKind> {
        self.expect(Tok::LParen)?;
        let mut args = Vec::new();
        if !self.at(Tok::RParen) {
            let start = self.tok.start;
            let digits = ExprKind::Literal(Literal::Int(self.number()?));
            args.push(Expr { kind: digits, span: self.since(start) });
        }
        self.expect(Tok::RParen)?;
        Ok(call(name, args))
    }

    /// `CURRENT_TIMESTAMP` and its kind, which may go without parentheses.
    pub fn clock(&mut self, name: &str, digits: bool) -> Res<ExprKind> {
        self.advance();
        if !self.at(Tok::LParen) {
            return Ok(call(name, Vec::new()));
        }
        if digits { self.clock_args(name) } else { Ok(call(name, self.args(0, 0)?)) }
    }

    fn case(&mut self) -> Res<ExprKind> {
        self.advance();
        let operand = if self.at_kw(Kw::WHEN) { None } else { Some(Box::new(self.expr()?)) };
        let mut whens = Vec::new();
        while whens.is_empty() || self.at_kw(Kw::WHEN) {
            self.expect_kw(Kw::WHEN)?;
            let when = self.expr()?;
            self.expect_kw(Kw::THEN)?;
            whens.push((when, self.expr()?));
        }
        let otherwise = if self.eat_kw(Kw::ELSE) { Some(Box::new(self.expr()?)) } else { None };
        self.expect_kw(Kw::END)?;
        Ok(ExprKind::Case { operand, whens, otherwise })
    }

    fn match_against(&mut self) -> Res<ExprKind> {
        self.advance();
        let columns = if self.at(Tok::LParen) {
            self.in_parens(|p| p.list(Self::column_name))?
        } else {
            self.list(Self::column_name)?
        };
        self.expect_kw(Kw::AGAINST)?;
        self.in_parens(|p| {
            let against = Box::new(p.bit_expr()?);
            let mut mode = MatchMode::NaturalLanguage;
            if p.eat_kw(Kw::IN) {
                if p.eat_kw(Kw::BOOLEAN) {
                    p.expect_kw(Kw::MODE)?;
                    mode = MatchMode::Boolean;
                } else {
                    p.expect_kws(&[Kw::NATURAL, Kw::LANGUAGE, Kw::MODE])?;
                }
            }
            if mode == MatchMode::NaturalLanguage && p.eat_kws(&[Kw::WITH, Kw::QUERY, Kw::EXPANSION])? {
                mode = MatchMode::NaturalLanguageWithExpansion;
            }
            Ok(ExprKind::Match { columns, against, mode })
        })
    }

    /// `CAST(`, after its name.
    fn cast(&mut self) -> Res<ExprKind> {
        self.in_parens(|p| {
            let expr = Box::new(p.expr()?);
            if p.eat_kws(&[Kw::AT, Kw::TIME, Kw::ZONE])? {
                p.eat_kw(Kw::INTERVAL);
                let at_zone = Some(p.string()?);
                p.expect_kws(&[Kw::AS, Kw::DATETIME])?;
                let ty = CastType::DateTime(p.digits()?);
                return Ok(ExprKind::Cast { expr, ty, array: false, at_zone });
            }
            p.expect_kw(Kw::AS)?;
            let ty = p.cast_type()?;
            Ok(ExprKind::Cast { expr, ty, array: p.eat_kw(Kw::ARRAY), at_zone: None })
        })
    }

    fn convert(&mut self) -> Res<ExprKind> {
        self.advance();
        self.in_parens(|p| {
            let expr = Box::new(p.expr()?);
            if p.eat_kw(Kw::USING) {
                return Ok(ExprKind::ConvertUsing { expr, charset: p.charset_or_alias()? });
            }
            p.expect(Tok::Comma)?;
            Ok(ExprKind::Cast { expr, ty: p.cast_type()?, array: false, at_zone: None })
        })
    }

    /// `DATE_ADD(d, INTERVAL n unit)`, and `ADDDATE(d, days)`.
    fn date_arithmetic(&mut self, days: bool, subtract: bool) -> Res<ExprKind> {
        self.in_parens(|p| {
            let date = Box::new(p.expr()?);
            p.expect(Tok::Comma)?;
            // `INTERVAL (1, 2)` can't be told from the function here without its unit: it needs one.
            if p.at_kw(Kw::INTERVAL) || !days {
                p.expect_kw(Kw::INTERVAL)?;
                let amount = Box::new(p.expr()?);
                return Ok(ExprKind::DateAdd { date, amount, unit: p.interval_unit()?, subtract });
            }
            Ok(ExprKind::DateAdd { date, amount: Box::new(p.expr()?), unit: IntervalUnit::Day, subtract })
        })
    }

    fn trim(&mut self) -> Res<ExprKind> {
        self.in_parens(|p| {
            let side = match p.eat_any(&[Kw::BOTH, Kw::LEADING, Kw::TRAILING]) {
                Some(Kw::LEADING) => Some(TrimSide::Leading),
                Some(Kw::TRAILING) => Some(TrimSide::Trailing),
                other => other.map(|_| TrimSide::Both),
            };
            let (sided, side) = (side.is_some(), side.unwrap_or(TrimSide::Both));
            if sided && p.eat_kw(Kw::FROM) {
                return Ok(ExprKind::Trim { side, remove: None, expr: Box::new(p.expr()?) });
            }
            let first = Box::new(p.expr()?);
            if sided || p.at_kw(Kw::FROM) {
                p.expect_kw(Kw::FROM)?;
                return Ok(ExprKind::Trim { side, remove: Some(first), expr: Box::new(p.expr()?) });
            }
            Ok(ExprKind::Trim { side, remove: None, expr: first })
        })
    }

    /// `SUBSTRING(s, at, n)`, `SUBSTRING(s FROM at FOR n)`
    fn substring(&mut self) -> Res<ExprKind> {
        self.in_parens(|p| {
            let mut args = vec![p.expr()?];
            let before_length = if p.eat_kw(Kw::FROM) {
                Tok::Kw(Kw::FOR)
            } else {
                p.expect(Tok::Comma)?;
                Tok::Comma
            };
            args.push(p.expr()?);
            if p.eat(before_length) {
                args.push(p.expr()?);
            }
            Ok(call("substr", args))
        })
    }

    fn json_value(&mut self) -> Res<ExprKind> {
        self.advance();
        self.in_parens(|p| {
            let doc = p.expr()?;
            p.expect(Tok::Comma)?;
            let start = p.tok.start;
            let path = Literal::String { value: p.string()?.into(), charset: None };
            let path = Expr { kind: ExprKind::Literal(path), span: p.since(start) };
            let returning = if p.eat_kw(Kw::RETURNING) { Some(p.cast_type()?) } else { None };
            let (on_empty, on_error) = p.on_json(false)?;
            Ok(ExprKind::JsonValue(Box::new(JsonValue { doc, path, returning, on_empty, on_error })))
        })
    }

    /// `NULL ON EMPTY DEFAULT 1 ON ERROR`, in this order, either absent. JSON_TABLE's defaults are
    /// strings, which are JSON.
    pub fn on_json(&mut self, strings: bool) -> Res<(Option<OnJson>, Option<OnJson>)> {
        let mut answers = (None, None);
        while answers.1.is_none() && self.at_any(&[Kw::NULL, Kw::ERROR, Kw::DEFAULT]) {
            let answer = match self.advance().kind {
                Tok::Kw(Kw::NULL) => OnJson::Null,
                Tok::Kw(Kw::ERROR) => OnJson::Error,
                _ => {
                    if self.at_kw(Kw::NULL) || strings && !self.at(Tok::String) {
                        return Err(self.error());
                    }
                    OnJson::Default(self.signed_literal()?)
                }
            };
            self.expect_kw(Kw::ON)?;
            if answers.0.is_none() && self.eat_kw(Kw::EMPTY) {
                answers.0 = Some(answer);
            } else {
                self.expect_kw(Kw::ERROR)?;
                answers.1 = Some(answer);
            }
        }
        Ok(answers)
    }

    /// A literal that may have a sign.
    pub fn signed_literal(&mut self) -> Res<Expr> {
        let start = self.tok.start;
        let sign = self.tok.kind;
        if !self.eat(Tok::Minus) && !self.eat(Tok::Plus) {
            let kind = ExprKind::Literal(self.literal()?);
            return Ok(Expr { kind, span: self.since(start) });
        }
        if !matches!(self.tok.kind, Tok::Int | Tok::Decimal | Tok::Float) {
            return Err(self.error());
        }
        let number = self.tok.start;
        let kind = ExprKind::Literal(self.literal()?);
        let expr = Expr { kind, span: self.since(number) };
        if sign == Tok::Plus {
            return Ok(expr);
        }
        let kind = ExprKind::Unary { op: UnaryOp::Neg, expr: Box::new(expr) };
        Ok(Expr { kind, span: self.since(start) })
    }

    // Aggregates and windows.

    /// An aggregate's arguments, after its name.
    fn aggregate(&mut self, func: AggregateFunc) -> Res<ExprKind> {
        use AggregateFunc::*;
        self.expect(Tok::LParen)?;
        let concat = func == GroupConcat;
        let may_distinct = concat || matches!(func, Count | Sum | Avg | Min | Max);
        let distinct = may_distinct && self.eat_kw(Kw::DISTINCT);
        if !concat && !(distinct && func == Count) {
            self.eat_kw(Kw::ALL);
        }
        let mut args = Vec::new();
        if !(func == Count && !distinct && self.eat(Tok::Star)) {
            args.push(self.expr()?);
        }
        if concat || func == Count && distinct {
            while self.eat(Tok::Comma) {
                args.push(self.expr()?);
            }
        } else if func == JsonObjectAgg {
            self.expect(Tok::Comma)?;
            args.push(self.expr()?);
        }
        let mut order_by = Vec::new();
        let mut separator = None;
        if concat {
            order_by = self.order_by()?;
            if self.eat_kw(Kw::SEPARATOR) {
                separator = Some(match self.tok.kind {
                    Tok::Hex | Tok::Bit => match self.literal()? {
                        Literal::Hex { value, .. } | Literal::Bit { value, .. } => value.into(),
                        _ => Vec::new(),
                    },
                    _ => self.string()?,
                });
            }
        }
        self.expect(Tok::RParen)?;
        let over = if self.eat_kw(Kw::OVER) { Some(self.over()?) } else { None };
        if over.is_some() && distinct {
            return Err(ParseError::unsupported("<window function>(DISTINCT ..)"));
        }
        if over.is_some() && concat {
            return Err(ParseError::unsupported("group_concat as window function"));
        }
        // Of the least and the greatest value it takes nothing away.
        let distinct = distinct && !matches!(func, Min | Max);
        Ok(ExprKind::Aggregate(Box::new(Aggregate { func, distinct, args, order_by, separator, over })))
    }

    fn window(&mut self, func: WindowFunc) -> Res<ExprKind> {
        use WindowFunc::*;
        self.advance();
        self.expect(Tok::LParen)?;
        let mut args = Vec::new();
        match func {
            RowNumber | Rank | DenseRank | PercentRank | CumeDist => {}
            Ntile => args.push(self.count_argument(false)?),
            Lag | Lead => {
                args.push(self.expr()?);
                if self.eat(Tok::Comma) {
                    args.push(self.count_argument(false)?);
                    if self.eat(Tok::Comma) {
                        args.push(self.expr()?);
                    }
                }
            }
            FirstValue | LastValue => args.push(self.expr()?),
            NthValue => {
                args.push(self.expr()?);
                self.expect(Tok::Comma)?;
                args.push(self.count_argument(true)?);
            }
        }
        self.expect(Tok::RParen)?;
        if func == NthValue && self.eat_kw(Kw::FROM) && self.expect_any(&[Kw::FIRST, Kw::LAST])? == Kw::LAST {
            return Err(ParseError::unsupported("FROM LAST"));
        }
        if matches!(func, Lag | Lead | FirstValue | LastValue | NthValue)
            && let Some(kw) = self.eat_any(&[Kw::RESPECT, Kw::IGNORE])
        {
            self.expect_kw(Kw::NULLS)?;
            if kw == Kw::IGNORE {
                return Err(ParseError::unsupported("IGNORE NULLS"));
            }
        }
        self.expect_kw(Kw::OVER)?;
        Ok(ExprKind::Window(Box::new(WindowCall { func, args, over: self.over()? })))
    }

    /// An integer, a parameter or a variable: how many rows.
    fn count_argument(&mut self, null: bool) -> Res<Expr> {
        let start = self.tok.start;
        let kind = match self.tok.kind {
            Tok::Kw(Kw::NULL) if null => ExprKind::Literal(self.literal()?),
            Tok::UserVar => ExprKind::UserVar(self.user_var()?),
            _ => return self.limit_value(),
        };
        Ok(Expr { kind, span: self.since(start) })
    }

    fn over(&mut self) -> Res<Over> {
        if self.at(Tok::LParen) { Ok(Over::Spec(self.window_spec()?)) } else { Ok(Over::Named(self.ident()?)) }
    }

    pub fn window_spec(&mut self) -> Res<WindowSpec> {
        let start = self.tok.start;
        self.expect(Tok::LParen)?;
        let base = if self.at_ident() { Some(self.ident()?) } else { None };
        let partition_by =
            if self.eat_kws(&[Kw::PARTITION, Kw::BY])? { self.exprs()? } else { Vec::new() };
        let order_by = self.order_by()?;
        let frame = match self.eat_any(&[Kw::ROWS, Kw::RANGE, Kw::GROUPS]) {
            Some(Kw::ROWS) => Some(self.frame(FrameUnit::Rows)?),
            Some(Kw::RANGE) => Some(self.frame(FrameUnit::Range)?),
            Some(_) => return Err(ParseError::unsupported("GROUPS")),
            None => None,
        };
        self.expect(Tok::RParen)?;
        Ok(WindowSpec { base, partition_by, order_by, frame, span: self.since(start) })
    }

    fn frame(&mut self, unit: FrameUnit) -> Res<Frame> {
        let frame = if self.eat_kw(Kw::BETWEEN) {
            let start = self.frame_bound(true)?;
            self.expect_kw(Kw::AND)?;
            Frame { unit, start, end: Some(self.frame_bound(true)?) }
        } else {
            Frame { unit, start: self.frame_bound(false)?, end: None }
        };
        if self.eat_kw(Kw::EXCLUDE) {
            return Err(ParseError::unsupported("EXCLUDE"));
        }
        Ok(frame)
    }

    /// `between`: it may be a FOLLOWING one.
    fn frame_bound(&mut self, between: bool) -> Res<FrameBound> {
        let sides: &[Kw] = if between { &[Kw::PRECEDING, Kw::FOLLOWING] } else { &[Kw::PRECEDING] };
        if self.eat_kws(&[Kw::CURRENT, Kw::ROW])? {
            return Ok(FrameBound::CurrentRow);
        }
        if self.eat_kw(Kw::UNBOUNDED) {
            let preceding = self.expect_any(sides)? == Kw::PRECEDING;
            return Ok(if preceding { FrameBound::UnboundedPreceding } else { FrameBound::UnboundedFollowing });
        }
        let offset = if self.eat_kw(Kw::INTERVAL) {
            let amount = self.expr()?;
            FrameOffset::Interval(amount, self.interval_unit()?)
        } else {
            let start = self.tok.start;
            let kind = match self.tok.kind {
                Tok::Param => self.expr()?.kind,
                Tok::Int | Tok::Decimal | Tok::Float => ExprKind::Literal(self.literal()?),
                _ => return Err(self.error()),
            };
            FrameOffset::Rows(Expr { kind, span: self.since(start) })
        };
        let preceding = self.expect_any(sides)? == Kw::PRECEDING;
        Ok(if preceding { FrameBound::Preceding(offset) } else { FrameBound::Following(offset) })
    }

    // Units.

    pub fn interval_unit(&mut self) -> Res<IntervalUnit> {
        use IntervalUnit::*;
        let unit = match self.tok.kind {
            Tok::Kw(Kw::SECOND_MICROSECOND) => SecondMicrosecond,
            Tok::Kw(Kw::MINUTE_MICROSECOND) => MinuteMicrosecond,
            Tok::Kw(Kw::MINUTE_SECOND) => MinuteSecond,
            Tok::Kw(Kw::HOUR_MICROSECOND) => HourMicrosecond,
            Tok::Kw(Kw::HOUR_SECOND) => HourSecond,
            Tok::Kw(Kw::HOUR_MINUTE) => HourMinute,
            Tok::Kw(Kw::DAY_MICROSECOND) => DayMicrosecond,
            Tok::Kw(Kw::DAY_SECOND) => DaySecond,
            Tok::Kw(Kw::DAY_MINUTE) => DayMinute,
            Tok::Kw(Kw::DAY_HOUR) => DayHour,
            Tok::Kw(Kw::YEAR_MONTH) => YearMonth,
            _ => return self.simple_unit(),
        };
        self.advance();
        Ok(unit)
    }

    /// The units of one part, which TIMESTAMPADD takes.
    fn simple_unit(&mut self) -> Res<IntervalUnit> {
        use IntervalUnit::*;
        let unit = match self.tok.kind {
            Tok::Kw(Kw::MICROSECOND) => Microsecond,
            Tok::Kw(Kw::SECOND | Kw::SQL_TSI_SECOND) => Second,
            Tok::Kw(Kw::MINUTE | Kw::SQL_TSI_MINUTE) => Minute,
            Tok::Kw(Kw::HOUR | Kw::SQL_TSI_HOUR) => Hour,
            Tok::Kw(Kw::DAY | Kw::SQL_TSI_DAY) => Day,
            Tok::Kw(Kw::WEEK | Kw::SQL_TSI_WEEK) => Week,
            Tok::Kw(Kw::MONTH | Kw::SQL_TSI_MONTH) => Month,
            Tok::Kw(Kw::QUARTER | Kw::SQL_TSI_QUARTER) => Quarter,
            Tok::Kw(Kw::YEAR | Kw::SQL_TSI_YEAR) => Year,
            _ => return Err(self.error()),
        };
        self.advance();
        Ok(unit)
    }
}
