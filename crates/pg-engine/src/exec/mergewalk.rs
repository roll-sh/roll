//! A merge join's inner side read as the join comes to it (nodeMergejoin.c): the rows of one key at a time, and one row past them.
//!
//! `HashJoinNode` can run a planned Merge Join by reading its inner side whole into a table, which the sorted outer rows probe.
//! `Walk` reads what ExecMergeJoin would read, which may be far less: the outer side ends before the inner one does, or somebody
//! above stops reading (a LIMIT). Where all of it is read it takes less time as well, no table being built. For inner, left, semi
//! and anti joins of two inputs that come sorted by the keys' values.

use super::nodes::{bpchar_keys, compare_as};
use super::pipe::{Norm, norm};
use super::{BoxNode, ExecCtx, Row};
use crate::error::Result;
use crate::sql::expr::{Expr, eval};
use crate::sql::plan::SortKey;
use crate::types::Value;
use std::cmp::Ordering;

/// Where the inner side stands to an outer row's keys.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum At {
    /// `row(0)` and on have them.
    Match,
    /// No inner row has.
    Past,
    /// Nor any that a later outer row has.
    End,
}

pub(super) struct Walk {
    node: BoxNode,
    rkeys: Vec<Expr>,
    rnorm: Vec<Norm>,
    keys: Vec<SortKey>,
    bpchar: Vec<bool>,
    /// The rows read so far of key `key` (what ExecMergeJoin marks and restores to), and whether there may be more.
    group: Vec<Row>,
    key: Vec<Value>,
    open: bool,
    /// The row read after them, with its keys.
    ahead: Option<(Row, Vec<Value>)>,
    done: bool,
}

impl Walk {
    pub fn new(node: BoxNode, rkeys: Vec<Expr>, rnorm: Vec<Norm>, keys: Vec<SortKey>) -> Walk {
        let bpchar = bpchar_keys(&keys);
        Walk { node, rkeys, rnorm, keys, bpchar, group: Vec::new(), key: Vec::new(), open: false, ahead: None, done: false }
    }

    /// Whether an outer row of keys `k`, one of them NULL, ends the join: a NULL in the first that sorts last (MJEVAL_ENDOFJOIN).
    pub fn null_ends(&self, k: &[Value]) -> bool {
        k[0].is_null() && !self.keys[0].nulls_first
    }

    fn cmp(&self, a: &[Value], b: &[Value], ctx: &ExecCtx) -> Result<Ordering> {
        for (i, k) in self.keys.iter().enumerate() {
            let o = match (&a[i], &b[i]) {
                (Value::Int8(x), Value::Int8(y)) if k.using.is_none() => if k.desc { y.cmp(x) } else { x.cmp(y) },
                (x, y) => compare_as(x, y, k, self.bpchar[i], ctx)?,
            };
            if o != Ordering::Equal {
                return Ok(o);
            }
        }
        Ok(Ordering::Equal)
    }

    /// One inner row read, into `ahead`. Nothing there after: its keys can't match (a NULL in them), or it was the last (`done`).
    fn pull(&mut self, ctx: &ExecCtx) -> Result<()> {
        ctx.check()?;
        let Some(r) = self.node.next(ctx)? else {
            self.done = true;
            return Ok(());
        };
        let mut k = Vec::with_capacity(self.rkeys.len());
        for (e, n) in self.rkeys.iter().zip(&self.rnorm) {
            k.push(norm(eval(e, &r, ctx)?, *n));
        }
        if self.null_ends(&k) {
            self.done = true;
        } else if !k.iter().any(Value::is_null) {
            self.ahead = Some((r, k));
        }
        Ok(())
    }

    /// On to the first inner row whose keys aren't before `k`, an outer row's, none of them NULL.
    pub fn seek(&mut self, k: &[Value], ctx: &ExecCtx) -> Result<At> {
        if !self.group.is_empty() {
            match self.cmp(k, &self.key, ctx)? {
                Ordering::Equal => return Ok(At::Match),
                Ordering::Greater => self.group.clear(),
                Ordering::Less => return Err(crate::error::internal("mergejoin input data is out of order")),
            }
        }
        self.open = false;
        loop {
            let Some((_, ahead)) = &self.ahead else {
                if self.done {
                    return Ok(At::End);
                }
                self.pull(ctx)?;
                continue;
            };
            match self.cmp(k, ahead, ctx)? {
                Ordering::Less => return Ok(At::Past),
                Ordering::Greater => self.ahead = None,
                Ordering::Equal => {
                    let (r, key) = self.ahead.take().expect("a row read");
                    self.group.push(r);
                    self.key = key;
                    self.open = true;
                    return Ok(At::Match);
                }
            }
        }
    }

    /// Row `i` of the keys sought last, read now if none came so far before.
    pub fn row(&mut self, i: usize, ctx: &ExecCtx) -> Result<Option<&Row>> {
        if i >= self.group.len() && self.open {
            // (A row whose keys can't match ends them, as EXEC_MJ_NEXTINNER's: the one after it isn't read for them.)
            if self.ahead.is_none() && !self.done {
                self.pull(ctx)?;
            }
            self.open = match &self.ahead {
                Some((_, k)) => self.cmp(&self.key, k, ctx)? == Ordering::Equal,
                None => false,
            };
            if self.open {
                self.group.extend(self.ahead.take().map(|(r, _)| r));
            }
        }
        Ok(self.group.get(i))
    }
}
