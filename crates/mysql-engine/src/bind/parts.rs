//! Expressions that an index has: of a functional index, or of a generated column in one. Where a query
//! compares such an expression or sorts by it, the column stands for it, and the planner finds the index.
//!
//! The column holds what the expression was when the row was written. So it stands only where that is what
//! the expression is now, whoever asks: not for a row that an outer join misses (`IFNULL(x, 0)` is 0 there, the
//! column NULL), not for a moment, which every session has in its own time zone, and not inside another
//! expression, where a quotient has more digits than a column keeps.

use super::*;
use crate::planner::{From, Item};
use mysql_types::Kind;

/// An expression over the join's row, and the slot that has its value; or that has its elements, converted to this type.
pub(super) type Part = (Expr, usize, Option<Type>);

impl Binder<'_> {
    pub(super) fn part_values(&mut self, items: &[Item]) -> Bound<Vec<Part>> {
        let mut out = Vec::new();
        for i in items {
            let Item::Table { table, first_slot, .. } = i else { continue };
            if self.block().tables.iter().any(|t| t.optional && t.merged.is_none() && t.first_slot == *first_slot) {
                continue;
            }
            let has = |c: &crate::catalog::Column| c.generated.is_some() && table.indexes.iter().any(|i| i.parts.iter().any(|p| p.column == c.id));
            if !table.columns.iter().any(has) {
                continue;
            }
            self.blocks.push(Block::default());
            let bound = (|| -> Bound<()> {
                self.add_table(table, table.name.clone(), Some(table.schema.clone()))?;
                for (at, c) in table.columns.iter().enumerate().filter(|(_, c)| has(c)) {
                    let g = c.generated.as_ref().expect("just seen");
                    let mut e = self.kept(&g.expr, "functional index")?;
                    // One of another type is changed on its way into the column.
                    let ty = c.ty.to_type()?;
                    let alike = alike(&e.ty, &ty) && e.ty.length <= ty.length;
                    if matches!(e.kind, ExprKind::Const(_) | ExprKind::Slot(_)) || !alike || varies(&e) {
                        continue;
                    }
                    e.change(&mut |e| if let ExprKind::Slot(n) = &mut e.kind { *n += first_slot });
                    out.push(match e.kind {
                        ExprKind::Elements(doc, of) => (*doc, first_slot + at, Some(of.ty.clone())),
                        _ => (e, first_slot + at, None),
                    });
                }
                Ok(())
            })();
            self.blocks.pop();
            bound?;
        }
        Ok(out)
    }
}

fn alike(a: &Type, b: &Type) -> bool {
    a.kind == b.kind && a.unsigned == b.unsigned && a.scale == b.scale && (!a.is_string() || a.collation == b.collation)
}

/// Its value depends on who asks, or has more digits than a column of its type.
fn varies(e: &Expr) -> bool {
    // What is made of a time may be a date, which is the day's that it is asked on.
    e.children().into_iter().any(|c| c.any(&mut |c| c.ty.kind == Kind::Time)) || e.any(&mut |e| match &e.kind {
        ExprKind::Slot(_) => e.ty.kind == Kind::Timestamp,
        ExprKind::Call { function, args } => match function.0.name() {
            "/" | "from_unixtime" => true,
            "week" => args.len() == 1,
            _ => false,
        },
        _ => false,
    })
}

pub(super) fn put_parts(from: &mut From, parts: &[Part], types: typing::Typing<'_>) {
    if !parts.is_empty() {
        from.conditions_mut().into_iter().for_each(|e| put_compared(e, parts, types));
    }
}

/// The whole of an expression that rows are sorted by.
pub(super) fn put_part(e: &mut Expr, parts: &[Part]) -> bool {
    match parts.iter().find(|(p, _, of)| of.is_none() && alike(&p.ty, &e.ty) && same(p, e)) {
        Some((_, slot, _)) => {
            e.kind = ExprKind::Slot(*slot);
            true
        }
        None => false,
    }
}

/// The sides of the comparisons in a condition.
fn put_compared(e: &mut Expr, parts: &[Part], types: typing::Typing<'_>) {
    let put = |e: &mut Expr| put_part(e, parts);
    e.change(&mut |e| {
        // Who asks for an element asks the converted ones, with a constant that is of their type.
        if matches!(e.kind, ExprKind::Call { .. })
            && let Some((p, slot, _)) = parts.iter().find(|(p, _, of)| of.as_ref().is_some_and(|ty| crate::array::asked(e, |x| same(p, x), ty).is_some()))
            && let ExprKind::Call { args, .. } = &mut e.kind
        {
            args.iter_mut().filter(|a| same(p, a)).for_each(|a| a.kind = ExprKind::Slot(*slot));
            return;
        }
        // A constant beside a column is read as the column's type: an index can be asked for it then.
        let again = match &mut e.kind {
            ExprKind::Compare(op, a, b, _) => (put(a) | put(b)).then(|| types.compare(*op, (**a).clone(), (**b).clone())),
            ExprKind::In(a, list, _) => put(a).then(|| types.in_list((**a).clone(), list.iter().map(|(e, _)| e.clone()).collect())),
            ExprKind::IsNull(a) => {
                put(a);
                None
            }
            _ => None,
        };
        if let Some(Ok(new)) = again {
            *e = new;
        }
    });
}

/// The two have one value in every row. `a` is as the definition keeps it, where some things are
/// spelled out.
fn same(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Const(x), ExprKind::Const(y)) => x == y && a.ty.kind == b.ty.kind,
        (ExprKind::Slot(x), ExprKind::Slot(y)) => x == y,
        (ExprKind::Cast(x), ExprKind::Cast(y)) => a.ty == b.ty && same(x, y),
        // `DATE(x)` is kept as `CAST(x AS DATE)`.
        (ExprKind::Cast(x), ExprKind::Call { function, args }) if function.0.name() == "date" && a.ty.kind == Kind::Date => same(x, &args[0]),
        (ExprKind::Call { function: f, args: x }, ExprKind::Call { function: g, args: y }) => match (f.0.name(), g.0.name()) {
            ("json_unquote", "->>") => matches!(&x[..], [Expr { kind: ExprKind::Call { function, args }, .. }] if matches!(function.0.name(), "json_extract" | "->") && all(args, y)),
            ("cast", _) if a.ty != b.ty => false,
            (f, g) => (f == g || (f, g) == ("json_extract", "->")) && all(x, y),
        },
        (x, y) => a.ty == b.ty && x == y,
    }
}

fn all(a: &[Expr], b: &[Expr]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}
