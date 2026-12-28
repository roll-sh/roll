//! INSERT of many rows of literals, as dumps have them: read from the statement's text a few at a time. All at
//! once a megabyte of `(1,0,0,1)` would be hundreds, more than its database may have.
//!
//! It is one statement whatever way it is done: one savepoint, one count of its rows, and the errors MySQL has,
//! which looks at every value before it writes the first row.

use crate::dml::Changed;
use crate::error::from_parser;
use crate::kept::Kept;
use crate::session::Session;
use crate::statement::{begun, undone};
use crate::walk;
use bytes::Bytes;
use mysql_parser::ast::{Expr, ExprKind, Insert, InsertSource, Span, Statement, StatementKind};
use mysql_types::{Env, Result, Type, Value};
use std::collections::VecDeque;

/// Text of the rows that are read at once.
const SOME: usize = 32 << 10;

/// What of a statement's rows goes from some of them to the next.
#[derive(Default)]
pub struct Among {
    /// AUTO_INCREMENT's numbers of rows that IGNORE left out.
    pub spare: VecDeque<u64>,
    /// Columns that were given a NULL they don't take: a statement warns of each once.
    pub nulls: Vec<usize>,
}

/// Where in the text the rows are that come next.
struct Rows {
    text: Bytes,
    at: usize,
    most: usize,
    tree: Kept,
    planned: Option<crate::bind::Planned>,
}

impl Session {
    pub(crate) async fn insert_listed(&mut self, i: &Insert, span: Span, params: &[(Value, Type)], env: &mut Env) -> Result<Changed> {
        let text = self.text.clone();
        let its = (span.start - text.1) as usize..(span.end - text.1) as usize;
        // A subquery there is answered once for the statement.
        let whole = i.on_duplicate.iter().any(|a| walk::any(&a.value, &mut |e: &Expr| {
            matches!(e.kind, ExprKind::Subquery(_) | ExprKind::Exists(_) | ExprKind::InQuery { .. } | ExprKind::Quantified { .. })
        }));
        let rows = Rows { text: text.0.slice(its), at: 0, most: if whole { usize::MAX } else { SOME }, tree: Kept::of(&self.engine, &self.killer), planned: None };
        let some = Insert { source: InsertSource::Values(vec![]), ..i.clone() };
        let around = (self.rows_before, self.among.replace(Among::default()));
        let out = self.insert_some(some, rows, params, env).await;
        (self.rows_before, self.among) = around;
        self.text = text;
        out
    }

    async fn insert_some(&mut self, i: Insert, mut rows: Rows, params: &[(Value, Type)], env: &mut Env) -> Result<Changed> {
        let mut s = Statement { kind: StatementKind::Insert(Box::new(i)), span: Span::default() };
        self.open_transaction()?;
        self.transaction.holds = true;
        let start = begun(self.transaction.tx.as_deref().expect("just opened"), self.programs.nested.is_some());
        let mut all = Changed::default();
        self.rows_before = 0;
        while let Some(n) = self.read_some(&mut s, &mut rows)? {
            let done = self.change_with(&s, params, env).await;
            // What is warned of by its place in the text can only be in ON DUPLICATE KEY UPDATE (VALUES(a) is),
            // and is said once: the text was there while the first rows were bound.
            self.text = Default::default();
            match done {
                Ok(c) => {
                    all.found += c.found;
                    all.changed += c.changed;
                    all.affected += c.affected;
                    all.duplicates += c.duplicates;
                    all.left += c.left;
                    all.made_id = all.made_id.or(c.made_id);
                    all.given_id = c.given_id.or(all.given_id);
                }
                Err(e) => {
                    let out = undone(self.transaction.tx.as_deref().expect("it is open"), start, Err(e));
                    // One that a later row's values are refused with was there before any row was written.
                    return match self.killer.check() {
                        Ok(()) => self.bind_some(&mut s, &mut rows, n, params, env).await.and(out),
                        Err(_) => out,
                    };
                }
            }
            self.rows_before += n;
        }
        Ok(all)
    }

    /// The next rows become the statement's: how many they are.
    fn read_some(&self, s: &mut Statement, rows: &mut Rows) -> Result<Option<u64>> {
        if rows.at == rows.text.len() {
            return Ok(None);
        }
        let StatementKind::Insert(i) = &mut s.kind else { unreachable!("an INSERT") };
        // Those before go first, and what was counted of them.
        i.source = InsertSource::Values(vec![]);
        rows.tree.is(0);
        rows.planned = None;
        let (values, next) = crate::kept::rows(&rows.text.slice(rows.at..), &self.parser(), rows.most, &mut rows.tree).map_err(from_parser)?;
        rows.planned = Some(self.grown.planned(rows.tree.plan()));
        rows.at += next;
        let n = values.len() as u64;
        i.source = InsertSource::Values(values);
        Ok(Some(n))
    }

    /// The statement's rows, `n` of them, and all after them, only bound.
    async fn bind_some(&mut self, s: &mut Statement, rows: &mut Rows, mut n: u64, params: &[(Value, Type)], env: &Env) -> Result<()> {
        loop {
            self.killer.check()?;
            let StatementKind::Insert(i) = &s.kind else { unreachable!("an INSERT") };
            self.bind_insert(env, params, i).await?;
            self.rows_before += n;
            match self.read_some(s, rows)? {
                Some(more) => n = more,
                None => return Ok(()),
            }
        }
    }
}
