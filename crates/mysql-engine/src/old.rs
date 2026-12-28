//! What the server says is old in a statement, and will be gone one day. It says so as it reads a text: when a statement
//! is prepared and not when it runs, and when a program is made and not when it is called.
//! ([`VALUES`] is found when names are looked up: each time.)

use crate::typing::{NATIONAL, old_charset};
use crate::walk::Names;
use mysql_parser::ast::{self, CastType, Charset, ColumnName, Expr, ExprKind as A, Join, Literal, NamedTable, Select, SelectItem};
use std::borrow::Cow;
use std::collections::BTreeMap;

pub const VALUES: &str = "'VALUES function' is deprecated and will be removed in a future release. Please use an alias (INSERT INTO ... VALUES (...) AS alias) and replace VALUES(col) in the ON DUPLICATE KEY UPDATE clause with alias.col instead";

pub type Note = (u16, Cow<'static, str>);

/// Of the expression itself, not of those in it. `text` is the statement's, and where it begins.
pub fn in_expression(e: &Expr, (text, from): (&[u8], u32)) -> Option<Note> {
    let named = |c: &str| old_charset(c).map(|(code, m)| (code, m.into()));
    let old = |m: &'static str| Some((1287, m.into()));
    match &e.kind {
        // `N`, `_utf8` or its own name: that is where the parser has it from.
        A::Literal(Literal::String { charset: Some(c), .. }) if c.name == "utf8mb3" => match c.span.end - c.span.start {
            1 => Some((NATIONAL.0, NATIONAL.1.into())),
            5 => named("utf8"),
            _ => named("utf8mb3"),
        },
        A::AssignUserVar { .. } => old("Setting user variables within expressions is deprecated and will be removed in a future release. Consider alternatives: 'SET variable=expression, ...', or 'SELECT expression(s) INTO variables(s)'."),
        A::SystemVar { base, name, .. } => {
            let full = base.as_ref().map_or(name.name.clone(), |b| format!("{}.{}", b.name, name.name));
            crate::vars::deprecated(&full).map(|m| (1287, m.into()))
        }
        A::Cast { ty: CastType::Char { charset: Some(Charset::Short("utf8mb3")), .. }, .. } => Some((NATIONAL.0, NATIONAL.1.into())),
        A::Cast { ty: CastType::Char { charset: Some(Charset::Named(c)), .. }, .. } => named(&c.name),
        A::Cast { .. } => {
            let own = text.get(e.span.start.saturating_sub(from) as usize..)?;
            if own.len() > 6 && own[..6].eq_ignore_ascii_case(b"binary") { old("'BINARY expr' is deprecated and will be removed in a future release. Please use CAST instead") } else { None }
        }
        A::ConvertUsing { charset, .. } => named(&charset.name),
        A::Char { charset: Some(c), .. } => named(&c.name),
        A::Func { name, .. } if name.schema.is_none() && name.name.name.eq_ignore_ascii_case("found_rows") => old("FOUND_ROWS() is deprecated and will be removed in a future release. Consider using COUNT(*) instead."),
        _ => None,
    }
}

/// Of a SELECT's options.
pub fn in_select(s: &Select) -> Option<Note> {
    if s.options.calc_found_rows {
        Some((1287, "SQL_CALC_FOUND_ROWS is deprecated and will be removed in a future release. Consider using two separate queries instead.".into()))
    } else if s.options.no_cache {
        Some((1681, "'SQL_NO_CACHE' is deprecated and will be removed in a future release.".into()))
    } else {
        None
    }
}

/// All there is in a program, by where it stands.
pub struct Old<'a> {
    pub text: (&'a [u8], u32),
    pub notes: BTreeMap<u32, Note>,
}

impl Names for Old<'_> {
    fn column(&mut self, _: &mut ColumnName) {}
    fn table(&mut self, _: &mut NamedTable) {}
    fn items(&mut self, _: &mut Vec<SelectItem>) {}
    fn join(&mut self, _: &mut Join) {}

    fn select(&mut self, s: &ast::Select) {
        self.notes.extend(in_select(s).map(|n| (s.span.start, n)));
    }

    fn expression(&mut self, e: &mut Expr) {
        self.notes.extend(in_expression(e, self.text).map(|n| (e.span.start, n)));
    }
}
