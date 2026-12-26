//! Expressions that an index has: of a functional index, or of a generated column in one. Where a query
//! says such an expression, the column stands for it, and the planner finds the index.

use super::*;
use crate::planner::{From, Item};

/// An expression over the join's row, and the slot that has its value.
pub(super) type Part = (Expr, usize);

impl Binder<'_> {
    pub(super) fn part_values(&mut self, items: &[Item]) -> Bound<Vec<Part>> {
        let mut out = Vec::new();
        for i in items {
            let Item::Table { table, first_slot, .. } = i else { continue };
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
                    if matches!(e.kind, ExprKind::Const(_) | ExprKind::Slot(_)) || e.ty != c.ty.to_type()? {
                        continue;
                    }
                    e.change(&mut |e| if let ExprKind::Slot(n) = &mut e.kind { *n += first_slot });
                    out.push((e, first_slot + at));
                }
                Ok(())
            })();
            self.blocks.pop();
            bound?;
        }
        Ok(out)
    }
}

pub(super) fn put_parts(from: &mut From, parts: &[Part]) {
    from.conditions_mut().into_iter().for_each(|e| put_part(e, parts));
}

pub(super) fn put_part(e: &mut Expr, parts: &[Part]) {
    if parts.is_empty() {
        return;
    }
    e.change(&mut |e| {
        if let Some((_, slot)) = parts.iter().find(|(p, _)| same(p, e)) {
            e.kind = ExprKind::Slot(*slot);
        }
    });
}

/// The two have one value in every row. `a` is as the definition keeps it, where some things are
/// spelled out.
fn same(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Const(x), ExprKind::Const(y)) => x == y && a.ty.kind == b.ty.kind,
        (ExprKind::Slot(x), ExprKind::Slot(y)) => x == y,
        _ if a.ty != b.ty => false,
        (ExprKind::Cast(x), ExprKind::Cast(y)) => same(x, y),
        (ExprKind::Call { function: f, args: x }, ExprKind::Call { function: g, args: y }) => match (f.0.name(), g.0.name()) {
            ("json_unquote", "->>") => matches!(&x[..], [Expr { kind: ExprKind::Call { function, args }, .. }] if matches!(function.0.name(), "json_extract" | "->") && all(args, y)),
            (f, g) => (f == g || matches!((f, g), ("cast", "date") | ("json_extract", "->"))) && all(x, y),
        },
        (x, y) => x == y,
    }
}

fn all(a: &[Expr], b: &[Expr]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// The first function in a definition's expression whose value isn't its arguments' alone.
pub fn disallowed(e: &Expr) -> Option<String> {
    let mut found = None;
    e.any(&mut |e| {
        found = match &e.kind {
            // Of a time it is only a number; of none, it is now.
            ExprKind::Call { function, args } if function.0.volatility() != mysql_types::func::Volatility::Immutable && (args.is_empty() || function.0.name() != "unix_timestamp") => {
                Some(function.0.name().to_string())
            }
            ExprKind::Stored(call, _) => Some(format!("`{}`", call.routine.name)),
            _ => None,
        };
        found.is_some()
    });
    found
}
