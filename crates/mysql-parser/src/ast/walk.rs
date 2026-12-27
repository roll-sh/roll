//! Going through a tree, one level at a time: the caller recurses.

use super::*;

impl Expr {
    /// Calls `f` for each expression right under this one, in the order of the text. What is in a
    /// subquery isn't under it: see [`Expr::query_mut`].
    pub fn children_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        use ExprKind::*;
        match &mut self.kind {
            Literal(_) | Param(_) | Column(_) | UserVar(_) | SystemVar { .. } | Subquery(_) | Exists(_) | Values(_)
            | Default(_) => {}
            AssignUserVar { value: expr, .. }
            | Not(expr)
            | Unary { expr, .. }
            | Quantified { left: expr, .. }
            | IsNull { expr, .. }
            | IsTruth { expr, .. }
            | InQuery { expr, .. }
            | Cast { expr, .. }
            | ConvertUsing { expr, .. }
            | Collate { expr, .. }
            | Extract { expr, .. }
            | GetFormat { locale: expr, .. }
            | WeightString { expr, .. }
            | Match { against: expr, .. } => f(expr),
            And(list) | Or(list) | Row(list) | Char { args: list, .. } | Func { args: list, .. } => {
                list.iter_mut().for_each(f)
            }
            Binary { left: a, right: b, .. }
            | MemberOf { value: a, array: b }
            | DateAdd { date: a, amount: b, .. }
            | TimestampDiff { from: a, to: b, .. } => {
                f(a);
                f(b);
            }
            Between { expr, low, high, .. } => {
                f(expr);
                f(low);
                f(high);
            }
            InList { expr, list, .. } => {
                f(expr);
                list.iter_mut().for_each(f);
            }
            Like { expr, pattern, escape, .. } => {
                f(expr);
                f(pattern);
                escape.iter_mut().for_each(|e| f(e));
            }
            Case { operand, whens, otherwise } => {
                operand.iter_mut().for_each(|e| f(e));
                for (when, then) in whens {
                    f(when);
                    f(then);
                }
                otherwise.iter_mut().for_each(|e| f(e));
            }
            Trim { remove, expr, .. } => {
                remove.iter_mut().for_each(|e| f(e));
                f(expr);
            }
            JsonValue(value) => {
                f(&mut value.doc);
                f(&mut value.path);
                for on in [&mut value.on_empty, &mut value.on_error] {
                    if let Some(OnJson::Default(expr)) = on {
                        f(expr);
                    }
                }
            }
            Aggregate(aggregate) => {
                aggregate.args.iter_mut().for_each(&mut *f);
                aggregate.order_by.iter_mut().for_each(|o| f(&mut o.expr));
                if let Some(Over::Spec(spec)) = &mut aggregate.over {
                    spec.children_mut(f);
                }
            }
            Window(window) => {
                window.args.iter_mut().for_each(&mut *f);
                if let Over::Spec(spec) = &mut window.over {
                    spec.children_mut(f);
                }
            }
        }
    }

    /// The query this expression holds itself: a subquery's, EXISTS', IN's or ANY's.
    pub fn query_mut(&mut self) -> Option<&mut Query> {
        match &mut self.kind {
            ExprKind::Subquery(query)
            | ExprKind::Exists(query)
            | ExprKind::InQuery { query, .. }
            | ExprKind::Quantified { query, .. } => Some(query),
            _ => None,
        }
    }
}

impl WindowSpec {
    /// As [`Expr::children_mut`].
    pub fn children_mut(&mut self, f: &mut dyn FnMut(&mut Expr)) {
        self.partition_by.iter_mut().for_each(&mut *f);
        self.order_by.iter_mut().for_each(|o| f(&mut o.expr));
        if let Some(frame) = &mut self.frame {
            for bound in [Some(&mut frame.start), frame.end.as_mut()].into_iter().flatten() {
                match bound {
                    FrameBound::Preceding(FrameOffset::Rows(expr) | FrameOffset::Interval(expr, _))
                    | FrameBound::Following(FrameOffset::Rows(expr) | FrameOffset::Interval(expr, _)) => f(expr),
                    _ => {}
                }
            }
        }
    }
}
