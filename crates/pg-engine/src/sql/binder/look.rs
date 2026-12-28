//! A stored definition's tree, to look at.

use super::ast;
use super::decisions::Mode;
use crate::catalog::Def;
use crate::error::Result;
use crate::sql::parse::Trees;
use pg_query::NodeEnum;
use pg_query::protobuf::Node;
use std::sync::Arc;

/// What `Def::look` gives. What a binder takes is a `Node`, and this is none: bound under the statement's
/// search path, a definition would mean what whoever runs the statement makes of its names. The tree comes
/// out with the mode that reads the definition's table only (`apart`).
pub(crate) struct Look {
    tree: Tree,
    mode: Mode,
    /// Its text's length: how deep the tree may be.
    len: usize,
}

/// The tree itself, shared with whoever else uses the definition.
pub(crate) struct Tree {
    trees: Arc<Trees>,
    expr: bool,
}

impl std::ops::Deref for Tree {
    type Target = Node;

    fn deref(&self) -> &Node {
        ast::kept_node(&self.trees, self.expr).expect("looked at when it was parsed")
    }
}

impl Def {
    /// The statement it holds. (To bind it, `Binder::bind_def`.)
    pub(crate) fn look(&self) -> Result<Look> {
        self.looked(false)
    }

    /// `look` of a definition that is an expression. (To bind it, `Binder::bind_def_at`.)
    pub(crate) fn look_expr(&self) -> Result<Look> {
        self.looked(true)
    }

    fn looked(&self, expr: bool) -> Result<Look> {
        self.uses.usable()?;
        // (Those without a table of their own share one.)
        let kept = self.has_table().then_some(&self.uses.tree);
        let trees = match kept.and_then(|k| k.of(&self.sql)) {
            Some(trees) => trees,
            None => {
                let trees = ast::kept_tree(&self.sql, expr, self.has_table())?;
                if let Some(k) = kept {
                    k.keep(&self.sql, &trees);
                }
                trees
            }
        };
        Ok(Look { tree: Tree { trees, expr }, mode: self.mode(), len: self.sql.len() })
    }
}

impl Look {
    /// The tree, and how to bind it: `Binder::with_mode`, with this mode.
    pub(crate) fn apart(self) -> (Tree, Mode) {
        (self.tree, self.mode)
    }

    /// What it is.
    pub(crate) fn kind(&self) -> Option<&NodeEnum> {
        ast::inner(&self.tree)
    }

    /// The name an index gives a key that is this expression (FigureIndexColname).
    pub(crate) fn index_colname(&self) -> Option<String> {
        super::figure_index_colname(&self.tree)
    }

    pub(crate) fn mentions_sys_column(&self) -> bool {
        super::mentions_sys_column(&self.tree, Some(self.len))
    }

    /// Whether PostgreSQL keeps the query a level of its own (`own_query_level`).
    pub(super) fn own_query_level(&self, plan: &crate::sql::plan::Plan) -> bool {
        super::select::own_query_level(&self.tree, plan)
    }

    /// The conditions it is an AND of.
    pub(crate) fn conjuncts(&self) -> Vec<Node> {
        let mut out = Vec::new();
        ast::conjuncts(&self.tree, &mut out);
        out
    }
}
