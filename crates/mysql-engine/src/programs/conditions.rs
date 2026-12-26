//! Conditions a program raises and asks about: SIGNAL, RESIGNAL, GET DIAGNOSTICS.

use crate::session::Session;
use mysql_parser::ast::{self, ConditionItem, ConditionValue, DiagnosticsItems, SignalItem, StatementItem};
use mysql_types::error::{Level, Signal, Warning};
use mysql_types::{Collation, Error, Kind, Result, Type, Value, cast, value};
use std::sync::Arc;

pub const NO_DATA: &str = "No data - zero rows fetched, selected, or processed";

/// The most characters of a message, and of the other items.
const MESSAGE: usize = 128;
const ITEM: usize = 64;

/// A SQLSTATE's first two characters: `01` warns, `02` found nothing, `00` is no condition.
pub fn class_of(state: &str) -> &str {
    state.get(..2).unwrap_or("HY")
}

fn name_of(i: SignalItem) -> &'static str {
    match i {
        SignalItem::ClassOrigin => "CLASS_ORIGIN",
        SignalItem::SubclassOrigin => "SUBCLASS_ORIGIN",
        SignalItem::ConstraintCatalog => "CONSTRAINT_CATALOG",
        SignalItem::ConstraintSchema => "CONSTRAINT_SCHEMA",
        SignalItem::ConstraintName => "CONSTRAINT_NAME",
        SignalItem::CatalogName => "CATALOG_NAME",
        SignalItem::SchemaName => "SCHEMA_NAME",
        SignalItem::TableName => "TABLE_NAME",
        SignalItem::ColumnName => "COLUMN_NAME",
        SignalItem::CursorName => "CURSOR_NAME",
        SignalItem::MessageText => "MESSAGE_TEXT",
        SignalItem::MysqlErrno => "MYSQL_ERRNO",
    }
}

impl Session {
    pub(crate) async fn signal(&mut self, again: bool, condition: Option<&ConditionValue>, items: &[(SignalItem, ast::Expr)], params: &[(Value, Type)]) -> Result<()> {
        if again && self.programs.handling().is_none() {
            return Err(Error::new(1645, "RESIGNAL when handler not active"));
        }
        let (mut code, mut message, mut others) = (None, None, Vec::new());
        for (item, e) in items {
            let name = name_of(*item);
            let wrong = |to: &str| Error::new(1231, format!("Variable '{name}' can't be set to the value of '{to}'"));
            let (v, ty) = self.values(std::slice::from_ref(e), params).await?.pop().expect("one value");
            let mut env = self.env();
            let Some(text) = value::text(&v, &ty, &env.zone).map(|b| ty.charset().decode_lossy(&b).into_owned()) else { return Err(wrong("NULL")) };
            if *item == SignalItem::MysqlErrno {
                let n = cast::to_i64(&v, &ty, &mut env)?;
                code = Some(u16::try_from(n).ok().filter(|n| *n > 0).ok_or_else(|| wrong(&text))?);
                continue;
            }
            let most = if *item == SignalItem::MessageText { MESSAGE } else { ITEM };
            let mut text = text;
            if let Some((end, _)) = text.char_indices().nth(most) {
                let e = Error::new(1648, format!("Data too long for condition item '{name}'"));
                if self.vars.has_mode("STRICT_TRANS_TABLES") || self.vars.has_mode("STRICT_ALL_TABLES") {
                    return Err(e);
                }
                self.warnings.warn(e.code, e.message);
                text.truncate(end);
            }
            if *item == SignalItem::MessageText { message = Some(text) } else { others.push((name, text)) }
        }

        let state = match condition {
            None => None,
            Some(ConditionValue::SqlState(s)) => Some(*s),
            // In a program its steps have the SQLSTATE of the name.
            Some(ConditionValue::Named(n)) => return Err(Error::new(1319, format!("Undefined CONDITION: {}", n.name))),
            Some(_) => return Err(Error::new(1646, "SIGNAL/RESIGNAL can only use a CONDITION defined with SQLSTATE")),
        };
        let raised = match state {
            Some(state) => {
                let (of_class, text) = match &state[..2] {
                    b"01" => (1642, "Unhandled user-defined warning condition"),
                    b"02" => (1643, "Unhandled user-defined not found condition"),
                    _ => (1644, "Unhandled user-defined exception condition"),
                };
                let level = if &state[..2] == b"01" { Level::Warning } else { Level::Error };
                Warning {
                    level, code: code.unwrap_or(of_class), message: message.unwrap_or_else(|| text.into()),
                    signal: Some(Arc::new(Signal { state, items: others })),
                }
            }
            // What the handler is for, with other words.
            None => {
                let mut w = self.programs.handling().expect("looked for above").cause.clone();
                if !others.is_empty() || code.is_some() {
                    let state = w.sqlstate().as_bytes().try_into().unwrap_or(*b"HY000");
                    let origins = || vec![("CLASS_ORIGIN", item_of(&w, SignalItem::ClassOrigin)), ("SUBCLASS_ORIGIN", item_of(&w, SignalItem::SubclassOrigin))];
                    let mut all = w.signal.as_ref().map_or_else(origins, |s| s.items.clone());
                    all.retain(|(n, _)| !others.iter().any(|(o, _)| o == n));
                    all.extend(others);
                    w.signal = Some(Arc::new(Signal { state, items: all }));
                }
                w.code = code.unwrap_or(w.code);
                w.message = message.unwrap_or(w.message);
                w
            }
        };
        if again {
            // The conditions the handler began with, and this one in its cause's place or after them.
            let h = self.programs.handling().expect("looked for above");
            let (mut all, cause) = (h.stacked.clone(), h.cause.clone());
            match all.kept.iter_mut().rfind(|w| **w == cause) {
                Some(w) if state.is_none() => *w = raised.clone(),
                _ if state.is_none() || raised.level == Level::Warning => all.add(raised.clone()),
                // The session notes an error as it goes out.
                _ => {}
            }
            self.warnings = all;
        } else if raised.level == Level::Warning {
            self.warnings.add(raised.clone());
        }
        match raised.level {
            Level::Error => Err(Error { code: raised.code, message: raised.message, signal: raised.signal }),
            _ => Ok(()),
        }
    }

    pub(crate) async fn get_diagnostics(&mut self, g: &ast::GetDiagnostics, params: &[(Value, Type)]) -> Result<()> {
        let area = match g.stacked {
            false => self.warnings.clone(),
            true => self.programs.handling().ok_or_else(|| Error::new(1687, "GET STACKED DIAGNOSTICS when handler not active"))?.stacked.clone(),
        };
        let number = |n: u64| (Value::UInt(n), Type::int(Kind::BigInt, true));
        match &g.what {
            DiagnosticsItems::Statement(items) => {
                for (var, item) in items {
                    let (v, ty) = match item {
                        StatementItem::Number => number(area.kept.len() as u64),
                        StatementItem::RowCount => (Value::Int(self.row_count), Type::int(Kind::BigInt, false)),
                    };
                    self.give(var, v, ty)?;
                }
            }
            DiagnosticsItems::Condition { number: which, items } => {
                let (v, ty) = self.values(std::slice::from_ref(which), params).await?.pop().expect("one value");
                let n = cast::to_i64(&v, &ty, &mut self.env())?;
                let Some(w) = usize::try_from(n).ok().and_then(|n| area.kept.get(n.checked_sub(1)?)) else {
                    // It says so, and is no error itself.
                    self.warnings.push(Level::Error, 1758, "Invalid condition number");
                    return Ok(());
                };
                for (var, item) in items {
                    let (v, ty) = match item {
                        ConditionItem::Signal(SignalItem::MysqlErrno) => number(w.code as u64),
                        ConditionItem::Signal(i) => text(&item_of(w, *i)),
                        ConditionItem::ReturnedSqlState => text(w.sqlstate()),
                    };
                    self.give(var, v, ty)?;
                }
            }
        }
        Ok(())
    }
}

fn text(s: &str) -> (Value, Type) {
    (Value::str(s), Type::varchar(s.chars().count() as u32, Collation::DEFAULT))
}

fn item_of(w: &Warning, i: SignalItem) -> String {
    let name = name_of(i);
    if let Some((_, given)) = w.signal.iter().flat_map(|s| &s.items).find(|(n, _)| *n == name) {
        return given.clone();
    }
    match i {
        SignalItem::MessageText => w.message.clone(),
        // Of what SIGNAL raised only what it said is known. The standard's classes begin with 0 to 4 and
        // A to H.
        _ if w.signal.is_some() => String::new(),
        SignalItem::ClassOrigin | SignalItem::SubclassOrigin => {
            let standard = w.sqlstate().bytes().next().is_some_and(|c| matches!(c, b'0'..=b'4' | b'A'..=b'H'));
            if standard { "ISO 9075" } else { "MySQL" }.into()
        }
        _ => String::new(),
    }
}
