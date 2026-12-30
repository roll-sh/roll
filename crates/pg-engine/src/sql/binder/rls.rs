//! Row-level security (rowsecurity.c): policy USING quals filter what a statement reads or
//! targets, WITH CHECK options validate what it writes.

use super::{Binder, Clause, Scope, table_rel};
use crate::catalog::{Policy, Table};
use crate::error::{Error, Result, code};
use crate::sql::expr::Expr;
use crate::sql::plan::RlsCheck;
use crate::types::Value;
use std::sync::Arc;

/// polcmd values.
pub const SELECT: char = 'r';
pub const INSERT: char = 'a';
pub const UPDATE: char = 'w';
pub const DELETE: char = 'd';

/// list_append_unique: a check there already isn't made twice (FOR ALL's, which is UPDATE's and SELECT's).
fn once(out: &mut Vec<RlsCheck>, c: RlsCheck) {
    let same = |o: &RlsCheck| o.policy == c.policy && o.conflict == c.conflict && format!("{:?}", o.expr) == format!("{:?}", c.expr);
    if !out.iter().any(same) {
        out.push(c);
    }
}

impl Binder<'_, '_> {
    /// check_enable_rls: whether `t`'s policies apply to the role the statement checks as.
    pub(crate) fn rls_enabled(&self, t: &Table) -> Result<bool> {
        if !t.rls {
            return Ok(false);
        }
        let user = self.check_as.unwrap_or_else(|| self.ctx.current_user());
        let cat = &self.cat;
        if cat.is_superuser(user) || cat.roles.get(&user).is_some_and(|r| r.bypass_rls) {
            return Ok(false);
        }
        let owner = cat.has_privs_of_role(user, t.owner, self.ctx.db_owner());
        if owner && !self.ctx.sess.forces_rls(t) {
            return Ok(false);
        }
        if self
            .ctx
            .sess
            .settings
            .borrow()
            .get_raw("row_security")
            .as_deref()
            == Some("off")
        {
            let e = Error::new(
                code::INSUFFICIENT_PRIVILEGE,
                format!(
                    "query would be affected by row-level security policy for table \"{}\"",
                    t.name
                ),
            );
            return Err(if owner {
                e.hint("To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW LEVEL SECURITY.")
            } else {
                e
            });
        }
        Ok(true)
    }

    /// The policies on `t` for `cmd` that apply to the checking role: (permissive in
    /// reverse name order, as RelationBuildRowSecurity's list has them; restrictive in name
    /// order, sort_policies_by_name).
    fn rls_policies(&self, t: &Table, cmd: char) -> (Vec<Arc<Policy>>, Vec<Arc<Policy>>) {
        let user = self.check_as.unwrap_or_else(|| self.ctx.current_user());
        let dbo = self.ctx.db_owner();
        let mut all: Vec<Arc<Policy>> = self
            .cat
            .policies
            .values()
            .filter(|p| p.table == t.oid && (p.cmd == '*' || p.cmd == cmd))
            .filter(|p| {
                p.roles.contains(&0)
                    || p.roles
                        .iter()
                        .any(|r| self.cat.has_privs_of_role(user, *r, dbo))
            })
            .cloned()
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let (mut perm, restr): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| p.permissive);
        perm.reverse();
        (perm, restr)
    }

    /// Whether a policy of `t` reads a system column (`USING (ctid IN ...)`): the scans
    /// its quals filter must carry them.
    pub(crate) fn policies_read_sys(&self, t: &Table) -> bool {
        t.rls
            && self.cat.policies.values().any(|p| {
                p.table == t.oid
                    && p.qual.iter().chain(p.with_check.iter()).any(|q| {
                        q.look_expr().is_ok_and(|n| n.mentions_sys_column())
                    })
            })
    }

    /// Bind a policy expression over `t`'s row, as a query level of its own; its system
    /// columns are at `sys` in that row.
    fn bind_policy(&mut self, t: &Arc<Table>, d: &crate::catalog::Def, sys: Option<usize>) -> Result<Expr> {
        if self.rls_stack.contains(&t.oid) {
            return Err(Error::new(
                "42P17",
                format!(
                    "infinite recursion detected in policy for relation \"{}\"",
                    t.name
                ),
            ));
        }
        let (n, mode) = d.look_expr()?.apart();
        self.rls_stack.push(t.oid);
        // The policy's reads of its own table don't count as the statement's (they'd make
        // SELECT policies apply).
        let as_user = self.check_as;
        let own = |p: &&mut super::perms::RelPerm| p.oid == t.oid && p.as_user == as_user;
        let before = self
            .perms
            .rels
            .iter_mut()
            .find(own)
            .map(|p| p.select_cols.clone());
        let r = self.with_mode(mode, |b| b.policy_expr(t, &n, sys, true)).0;
        if let Some(p) = self.perms.rels.iter_mut().find(own) {
            p.select_cols = before.unwrap_or_default();
        }
        self.rls_stack.pop();
        r
    }

    /// A policy's expression over `t`'s row, in a level of its own (its system columns at `sys` in
    /// that row), with names found by the binder's mode. `applied`: by a statement, its virtual columns their expressions, as the
    /// rewriter has them: what a row keeps in their place is what they gave the session that wrote it.
    pub(crate) fn policy_expr(&mut self, t: &Arc<Table>, n: &pg_query::protobuf::Node, sys: Option<usize>, applied: bool) -> Result<Expr> {
        let mut rel = table_rel(t, &t.name, Some(self.cat.schema_name(t.schema).to_string()));
        self.own_columns(t, &mut rel)?;
        if applied {
            self.virtual_columns(t, &mut rel)?;
        }
        rel.sys_col = sys;
        self.level_of_its_own(Scope { rels: vec![rel] }, |b| {
            let e = b.seeing_sys(n, |b| b.in_clause(Clause::Policy, |b| b.bind_expr(n)))?;
            b.coerce_bool(e, "POLICY")
        })
    }

    /// What came of `rls_using`'s asking for `t`'s policies (`optimize::police`).
    pub(crate) fn rls_answer(&self, t: &Table, levels: Option<&[Expr]>) -> crate::sql::plan::Policed {
        use crate::sql::plan::Policed;
        match levels {
            Some(l) if super::optimize::policies_ask(l) => Policed::Listed,
            None if t.rls && self.only_analyzed() => Policed::Analyzed,
            _ => Policed::Free,
        }
    }

    /// Policies aren't part of a query's dependencies, nor of a query only analyzed (a view's: the rewriter adds them when it
    /// runs).
    fn only_analyzed(&self) -> bool {
        self.deps.is_some() || self.unplanned || self.following
    }

    /// add_security_quals: what rows of `t` a `cmd` may see, a security level each: the restrictive
    /// policies' quals, then the permissive ones' together (None when RLS doesn't apply). `also`: those of
    /// another command too, the same ones once (list_append_unique).
    pub(crate) fn rls_using(&mut self, t: &Arc<Table>, cmd: char, also: Option<char>) -> Result<Option<Vec<Expr>>> {
        if self.only_analyzed() || !self.rls_enabled(t)? {
            return Ok(None);
        }
        // (The statement's own quals now sit above a security level.)
        super::optimize::mark_statement_rls();
        let (mut levels, mut texts) = (Vec::new(), Vec::new());
        for cmd in std::iter::once(cmd).chain(also) {
            let (perm, restr) = self.rls_policies(t, cmd);
            let restrictive = restr.iter().map(|p| std::slice::from_ref(p));
            for level in restrictive.chain([&perm[..]]) {
                let quals: Vec<&crate::catalog::Def> = level.iter().filter_map(|p| p.qual.as_ref()).collect();
                if quals.is_empty() && level.iter().any(|p| !p.permissive) {
                    continue;
                }
                let same = |had: &Vec<crate::catalog::Def>| had.len() == quals.len() && had.iter().zip(&quals).all(|(a, b)| a.same_as(b));
                if texts.iter().any(same) {
                    continue;
                }
                let text = quals.iter().map(|q| (*q).clone()).collect();
                let mut ors = quals.into_iter().map(|q| self.bind_policy(t, q, self.rls_sys)).collect::<Result<Vec<_>>>()?;
                levels.push(match ors.len() {
                    // (No permissive policy: nothing is allowed, whatever the others say.)
                    0 => return Ok(Some(vec![Expr::bool(false)])),
                    1 => ors.pop().unwrap(),
                    _ => Expr::Or(ors),
                });
                texts.push(text);
            }
        }
        Ok(Some(levels))
    }

    /// add_with_check_options: checks a written row of `t` must pass. `force_using` uses the
    /// USING quals (SELECT visibility, ON CONFLICT's existing row) instead of WITH CHECK.
    pub(crate) fn rls_checks(
        &mut self,
        t: &Arc<Table>,
        cmd: char,
        force_using: bool,
        conflict: bool,
        out: &mut Vec<RlsCheck>,
    ) -> Result<()> {
        // (`Binder::stand_in`)
        if self.following {
            return Ok(());
        }
        let (perm, restr) = self.rls_policies(t, cmd);
        let pick = |p: &Policy| {
            if !force_using && p.with_check.is_some() {
                p.with_check.clone()
            } else {
                p.qual.clone()
            }
        };
        let mut ors = Vec::new();
        for p in &perm {
            if let Some(q) = pick(p) {
                ors.push(self.bind_policy(t, &q, Some(t.columns.len()))?);
            }
        }
        if ors.is_empty() {
            once(out, RlsCheck {
                policy: None,
                table: t.name.clone(),
                expr: Expr::Const(Value::Bool(false), crate::types::DataType::Bool),
                conflict,
            });
            return Ok(());
        }
        let expr = if ors.len() == 1 {
            ors.pop().unwrap()
        } else {
            Expr::Or(ors)
        };
        once(out, RlsCheck {
            policy: None,
            table: t.name.clone(),
            expr,
            conflict,
        });
        for p in &restr {
            if let Some(q) = pick(p) {
                let expr = self.bind_policy(t, &q, Some(t.columns.len()))?;
                once(out, RlsCheck {
                    policy: Some(p.name.clone()),
                    table: t.name.clone(),
                    expr,
                    conflict,
                });
            }
        }
        Ok(())
    }

    /// Runs `f` as the role whose row security a write to the relation the statement names, `view`'s
    /// table through it, is under: the owner of the innermost view, the statement's own role with
    /// security_invoker (rewriteTargetView's checkAsUser). So with the views it was rewritten through.
    pub(crate) fn as_target_role<R>(&mut self, view: Option<&super::views::ViewBase>, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let saved = self.check_as;
        if let Some((v, ..)) = view.and_then(|v| v.layers.last()) {
            self.check_as = self.view_role(v);
        } else if let Some(p) = &self.written_through.needs {
            self.check_as = p.as_user;
        }
        let r = f(self);
        self.check_as = saved;
        r
    }

    /// A column of the statement's target, or its row, is read at `loc`.
    pub(crate) fn note_target(&mut self, of_target: bool, loc: i32) {
        self.target_read |= of_target;
        if of_target && let Some(l) = &mut self.target_refs {
            l.push(loc);
        }
    }

    /// Whether the statement being bound needs SELECT on its target. Rewritten through views: whether it did
    /// as written, whatever the views' conditions, its own now, read.
    pub(crate) fn reads_target(&self) -> bool {
        match &self.written_through.needs {
            Some(p) => p.privs & crate::catalog::acl::SELECT != 0,
            None => self.target_read,
        }
    }

    /// Binds a statement that writes, `f`, whose target is its own: a statement in its WITH, or in a
    /// rule's action, has another.
    pub(crate) fn for_own_target<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let outer = std::mem::take(&mut self.target_read);
        let own = self.target_refs.as_ref().map(|_| Vec::new());
        let outer_refs = std::mem::replace(&mut self.target_refs, own);
        let r = f(self);
        let refs = std::mem::replace(&mut self.target_refs, outer_refs);
        self.own_target = (std::mem::replace(&mut self.target_read, outer), refs.unwrap_or_default());
        r
    }
}
