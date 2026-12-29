//! What the names of a stored definition resolve to (`Binder::refs`).
//!
//! Postgres stores views, rules, defaults, constraints … as trees that name objects by oid
//! and columns by attnum, so a rename shows in them and they keep working. The engine stores
//! their SQL text; a rename binds each definition that may name the object, recording where
//! (by source location) every relation, column, function, type and reg* literal was resolved,
//! and rewrites the names that resolved to the renamed object (`session::ddl::stored`).
//!
//! Only the definition's own text is recorded: the views it reads and the policies applied
//! along the way are bound from texts of their own (whose locations mean something else).

use super::Binder;

/// How a relation was named.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelUse {
    /// A FROM item.
    From,
    /// The target of INSERT / UPDATE / DELETE / MERGE.
    Target,
}

/// A relation name (`RangeVar`) and what it resolved to.
#[derive(Clone, Debug)]
pub struct RelRef {
    pub loc: i32,
    pub oid: u32,
    pub how: RelUse,
    /// The RangeVar has an alias (written, or one the engine added).
    pub aliased: bool,
}

/// A column reference (`ColumnRef`) and the column it resolved to.
#[derive(Clone, Debug)]
pub struct ColRef {
    pub loc: i32,
    /// The relation (table or view) and the column's number in it (0: not a column of a
    /// relation, as a subquery's).
    pub rel: u32,
    pub attnum: i16,
    /// Where the column came from (`ScopeCol::src`): a FROM item's location, -1 the relation
    /// itself (a statement's target, a stored expression's table, OLD / NEW), None anything
    /// else (subquery and join outputs, renamed columns).
    pub src: Option<i32>,
    /// Qualifying names written before the column's.
    pub quals: usize,
    /// The name it was found by.
    pub name: String,
    /// The name of the relation it was qualified by (its range-table name).
    pub refname: String,
}

/// A whole-row or star reference qualified by a relation (`t.*`, a bare `t`).
#[derive(Clone, Debug)]
pub struct RowRef {
    pub loc: i32,
    pub rel: u32,
    pub src: Option<i32>,
    pub quals: usize,
    pub refname: String,
}

/// A reg* literal: the location of its A_Const, the catalog it names (pg_depend class), the object, and
/// what it says there.
#[derive(Clone, Debug)]
pub struct LitRef {
    pub loc: i32,
    pub class: u32,
    pub oid: u32,
    pub value: String,
}

/// Everything recorded while binding one text.
#[derive(Clone, Debug, Default)]
pub struct RefLog {
    /// Whether the recorded text is being bound: from the start when it is no definition yet, else within the
    /// first definition entered.
    pub inside: bool,
    /// How many other definitions, function bodies ... are being bound within it, whose locations are in
    /// their own texts.
    pub away: usize,
    /// `view_stack` depth of the recorded text.
    pub depth: usize,
    pub rels: Vec<RelRef>,
    pub cols: Vec<ColRef>,
    pub rows: Vec<RowRef>,
    /// Columns a JOIN USING / NATURAL joins on: (FROM item location, relation, attnum).
    pub usings: Vec<(i32, u32, i16)>,
    /// User function calls: (FuncCall location, function oid).
    pub funcs: Vec<(i32, u32)>,
    /// Type names: (TypeName location, type oid).
    pub types: Vec<(i32, u32)>,
    /// reg* literals.
    pub literals: Vec<LitRef>,
    /// User operators written without a schema: (A_Expr location, operator oid).
    pub opers: Vec<(i32, u32)>,
    /// User collations of COLLATE clauses: (CollateClause location, collation oid).
    pub colls: Vec<(i32, u32)>,
    /// Target columns of INSERT / UPDATE SET: (ResTarget location, relation, attnum).
    pub targets: Vec<(i32, u32, i16)>,
    /// Columns that are conflict targets by name: (InferClause location, which of its elements, relation, attnum).
    pub infers: Vec<(i32, usize, u32, i16)>,
    /// WITH query names (a relation renamed to one of them must stay qualified).
    pub ctes: Vec<String>,
    /// Select-list stars (ColumnRef location) and the references naming the columns they
    /// stand for (None: not all can be named).
    pub stars: Vec<(i32, Option<Vec<(Vec<String>, String)>>)>,
    /// Columns read by no name of theirs alone: through a star over a relation that is itself in scope (OLD, NEW), or of
    /// a relation's row (`(t).a`, `(t).*`). The relation and the column's number: a name the text has may be another's now.
    pub starred: Vec<(u32, i16)>,
    /// Joins (`JoinRec`).
    pub joins: Vec<JoinRec>,
    /// ROWS FROM of several functions without an alias (`ast::function_at` of the first): the columns' names.
    pub calls: Vec<(i32, Vec<String>)>,
    /// NATURAL joins (`ast::join_place`) and the columns they join on.
    pub naturals: Vec<((i32, i32), Vec<String>)>,
}

impl RefLog {
    /// `again` is written as `first`, which was bound, and isn't bound for itself (an ORDER BY item that is an item of the select
    /// list): what was noted of the one is so of the other, each at its place.
    pub(crate) fn repeat(&mut self, first: &pg_query::protobuf::Node, again: &pg_query::protobuf::Node) {
        fn places(n: &pg_query::protobuf::Node) -> Vec<i32> {
            let text = format!("{n:?}");
            text.split("location: ").skip(1).filter_map(|x| x.split(|c: char| c != '-' && !c.is_ascii_digit()).next()?.parse().ok()).collect()
        }
        let (from, to) = (places(first), places(again));
        if from.len() != to.len() {
            return;
        }
        let at: std::collections::HashMap<i32, i32> = from.into_iter().zip(to).filter(|(a, _)| *a >= 0).collect();
        let now = |loc: i32| at.get(&loc).copied();
        fn more<T: Clone>(list: &mut Vec<T>, f: impl Fn(&mut T) -> Option<()>) {
            let new: Vec<T> = list.iter().filter_map(|x| { let mut x = x.clone(); f(&mut x).map(|()| x) }).collect();
            list.extend(new);
        }
        let set = |loc: &mut i32| -> Option<()> { *loc = now(*loc)?; Some(()) };
        let src = |s: &mut Option<i32>| if let Some(n) = s.and_then(now) { *s = Some(n) };
        more(&mut self.rels, |x| set(&mut x.loc));
        more(&mut self.cols, |x| { src(&mut x.src); set(&mut x.loc) });
        more(&mut self.rows, |x| { src(&mut x.src); set(&mut x.loc) });
        more(&mut self.usings, |x| set(&mut x.0));
        more(&mut self.funcs, |x| set(&mut x.0));
        more(&mut self.types, |x| set(&mut x.0));
        more(&mut self.literals, |x| set(&mut x.loc));
        more(&mut self.opers, |x| set(&mut x.0));
        more(&mut self.colls, |x| set(&mut x.0));
        more(&mut self.stars, |x| set(&mut x.0));
        more(&mut self.joins, |j| {
            j.members.iter_mut().try_for_each(|m| set(m))?;
            j.usings.iter_mut().for_each(|u| { src(&mut u.1.0); src(&mut u.2.0) });
            (!j.members.is_empty()).then_some(())
        });
        more(&mut self.calls, |x| set(&mut x.0));
        more(&mut self.naturals, |x| { set(&mut x.0.0)?; set(&mut x.0.1) });
    }
}

/// A join, as recorded.
#[derive(Clone, Debug, Default)]
pub struct JoinRec {
    /// The FROM item locations of the relations under it (what it is known by).
    pub members: Vec<i32>,
    /// Its column aliases' count (0: none), and what each of its columns is (relation and
    /// attnum; 0 for none) when it has some.
    pub aliases: usize,
    pub cols: Vec<(u32, i16)>,
    /// A FULL join, or one whose merged columns needed a coercion: its USING columns aren't
    /// plain columns of its inputs (`has_dangerous_join_using`).
    pub dangerous: bool,
    /// USING columns: the name, and each side's column (`ScopeCol::src` and attnum).
    pub usings: Vec<(String, (Option<i32>, i16), (Option<i32>, i16))>,
}

impl JoinRec {
    /// The FROM item locations of the relations under it, in order.
    pub fn members(&self) -> Vec<i32> {
        let mut m = self.members.clone();
        m.sort_unstable();
        m
    }
}

/// What `ScopeCol::src` holds for USING column `i` of recorded join `join` (a merged
/// column, as a side of an enclosing USING).
pub fn merged_src(join: usize, i: usize) -> i32 {
    -2 - (join as i32 * 64 + i as i32)
}


impl Binder<'_, '_> {
    /// Another text is bound from here (`Binder::with_mode`), or the recorded one: what `leave_text` undoes.
    pub(crate) fn enter_text(&mut self) -> Option<bool> {
        let log = self.refs.as_deref_mut()?;
        let own = !std::mem::replace(&mut log.inside, true);
        log.away += usize::from(!own);
        Some(own)
    }

    pub(crate) fn leave_text(&mut self, own: Option<bool>) {
        if let (Some(own), Some(log)) = (own, self.refs.as_deref_mut()) {
            log.inside = !own;
            log.away -= usize::from(!own);
        }
    }

    /// The log to record into, when binding the recorded text itself.
    pub(crate) fn ref_log(&mut self) -> Option<&mut RefLog> {
        let depth = self.view_stack.len();
        let nested = !self.rls_stack.is_empty() || !self.rule_events.is_empty();
        match self.refs.as_deref_mut() {
            Some(log) if log.inside && log.away == 0 && log.depth == depth && !nested => Some(log),
            _ => None,
        }
    }

    pub(crate) fn note_rel_ref(&mut self, loc: i32, oid: u32, how: RelUse, aliased: bool) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.rels.push(RelRef {
                loc,
                oid,
                how,
                aliased,
            });
        }
    }

    pub(crate) fn note_func_ref(&mut self, loc: i32, oid: u32) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.funcs.push((loc, oid));
        }
    }

    pub(crate) fn note_oper_ref(&mut self, loc: i32, oid: u32) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.opers.push((loc, oid));
        }
    }

    pub(crate) fn note_type_ref(&mut self, loc: i32, oid: u32) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.types.push((loc, oid));
        }
    }

    /// A CREATE COLLATION collation named by a COLLATE clause (at `loc`, its keyword).
    pub(crate) fn note_coll_ref(&mut self, loc: i32, oid: u32) {
        if loc >= 0
            && let Some(log) = self.ref_log()
        {
            log.colls.push((loc, oid));
        }
    }
}
