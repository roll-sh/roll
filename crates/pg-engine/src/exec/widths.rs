//! Checked builds: every plan node's rows are as wide as its plan says.
//!
//! A node may leave a column nothing above it reads NULL (`need`), never out: the nodes above
//! number columns by position, a join its inner side's after all of its outer side's. A hash
//! join that made rows of no columns, nothing reading any, gave the join above it another
//! column's values. So each node opened in a checked build is wrapped in one that forwards
//! everything and checks each row it hands up, against what its reader agreed with it where one
//! asked for other rows (`project_columns`, `compute_in_workers`). Rows handed up another way (stored, flat, parts of a parallel scan) aren't
//! rows of values yet.

use super::*;

pub(super) struct Width {
    inner: BoxNode,
    width: usize,
    /// The values its reader asked it to compute after them (`compute_in_workers`): in a row
    /// all or none.
    extra: usize,
    plan: Arc<Plan>,
}

impl Width {
    /// `node`, opened for `plan`, checked: unless it is a data-modifying statement's (its rows
    /// are its RETURNING's).
    pub(super) fn wrap(node: BoxNode, plan: &Arc<Plan>) -> BoxNode {
        if plan.writes() {
            return node;
        }
        Box::new(Width { inner: node, width: crate::sql::binder::plan_width(plan), extra: 0, plan: plan.clone() })
    }

    #[track_caller]
    fn check(&self, n: usize) {
        assert!(n == self.width || n == self.width + self.extra, "a row of {n} columns from a plan of {}: {:?}", self.width, self.plan);
    }
}

impl Node for Width {
    fn next(&mut self, ctx: &ExecCtx) -> Result<Option<Row>> {
        let r = self.inner.next(ctx)?;
        if let Some(r) = &r {
            self.check(r.len());
        }
        Ok(r)
    }

    fn skip_rows(&mut self, n: u64, ctx: &ExecCtx) -> Result<u64> {
        self.inner.skip_rows(n, ctx)
    }

    fn next_run(&mut self, out: &mut Vec<Row>, ctx: &ExecCtx) -> Result<bool> {
        let had = out.len();
        let more = self.inner.next_run(out, ctx)?;
        out[had..].iter().for_each(|r| self.check(r.len()));
        Ok(more)
    }

    fn projected_tail(&mut self) -> Option<nodes::ProjectedTail<'_>> {
        self.inner.projected_tail()
    }

    fn count_rest(&mut self, ctx: &ExecCtx) -> Result<Option<u64>> {
        self.inner.count_rest(ctx)
    }

    fn each_stored(&mut self, f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_stored(f, ctx)
    }

    fn each_keyed(&mut self, f: &mut dyn FnMut(&[u8], Stored<'_>) -> Result<()>, rest: Option<&mut dyn Rest>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_keyed(f, rest, ctx)
    }

    fn each_picked(&mut self, f: &mut dyn FnMut(Stored<'_>) -> Result<bool>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_picked(f, ctx)
    }

    fn each_column(&mut self, col: usize, f: &mut dyn FnMut(&Value) -> Result<()>, ctx: &ExecCtx) -> Result<Option<()>> {
        self.inner.each_column(col, f, ctx)
    }

    fn rescan(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.inner.rescan(ctx)
    }

    fn can_rescan(&self) -> bool {
        self.inner.can_rescan()
    }

    fn restartable(&self, ctx: &ExecCtx) -> bool {
        self.inner.restartable(ctx)
    }

    fn park(&mut self) {
        self.inner.park()
    }

    fn restart(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.inner.restart(ctx)
    }

    fn adopt(&mut self, plan: &Arc<Plan>) -> bool {
        self.inner.adopt(plan)
    }

    fn restrict_keys(&mut self, col: usize, keys: &[u32], ctx: &ExecCtx) -> Result<()> {
        self.inner.restrict_keys(col, keys, ctx)
    }

    fn end(&mut self, ctx: &ExecCtx, stmt: bool) -> Result<()> {
        self.inner.end(ctx, stmt)
    }

    fn prefetch(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.inner.prefetch(ctx)
    }

    fn dml_table(&self) -> Option<Arc<crate::catalog::Table>> {
        self.inner.dml_table()
    }

    fn captures(&self) -> bool {
        self.inner.captures()
    }

    fn take_captured(&mut self) -> Vec<trigger::AfterRow> {
        self.inner.take_captured()
    }

    fn add_captured(&mut self, rows: Vec<trigger::AfterRow>) {
        self.inner.add_captured(rows)
    }

    fn pipeline(&mut self, above: Vec<Arc<pipe::Stage>>, spec: Option<Arc<partial::Spec>>, ctx: &ExecCtx) -> Result<Option<u8>> {
        self.inner.pipeline(above, spec, ctx)
    }

    fn compute_in_workers(&mut self, c: Computed, ctx: &ExecCtx) -> Result<Option<usize>> {
        let extra = c.extra.len();
        let took = self.inner.compute_in_workers(c, ctx)?;
        if let Some(n) = took {
            (self.width, self.extra) = (n, extra);
        }
        Ok(took)
    }

    fn has_flat(&self) -> bool {
        self.inner.has_flat()
    }

    fn next_flat(&mut self, ctx: &ExecCtx) -> Result<Option<(Vec<Value>, usize)>> {
        self.inner.next_flat(ctx)
    }

    fn stored_rows(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.inner.stored_rows(ctx)
    }

    fn stored_rows_picked(&mut self, ctx: &ExecCtx) -> Result<bool> {
        self.inner.stored_rows_picked(ctx)
    }

    fn next_stored_batch(&mut self, ctx: &ExecCtx) -> Result<Option<StoredBatch>> {
        self.inner.next_stored_batch(ctx)
    }

    fn topk_below(&mut self, t: TopWish) -> bool {
        self.inner.topk_below(t)
    }

    fn take_skipped(&mut self) -> usize {
        self.inner.take_skipped()
    }

    fn pending_bitmap(&self, ctx: &ExecCtx) -> bool {
        self.inner.pending_bitmap(ctx)
    }

    fn replay_bitmap(&mut self, ctx: &ExecCtx) -> Result<()> {
        self.inner.replay_bitmap(ctx)
    }

    fn next_item(&mut self, ctx: &ExecCtx) -> Result<Option<pipe::Item>> {
        let r = self.inner.next_item(ctx)?;
        // (Of a parallel pipeline: a row its workers joined already, of a level above.)
        if let Some(pipe::Item::Row(r, pipe::ALL)) = &r {
            self.check(r.len());
        }
        Ok(r)
    }

    fn key_order(&self) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.key_order()
    }

    fn equal_cols(&self) -> Vec<(usize, usize)> {
        self.inner.equal_cols()
    }

    fn output_order(&self, ctx: &ExecCtx) -> Option<Vec<(usize, bool, bool)>> {
        self.inner.output_order(ctx)
    }

    fn project_columns(&mut self, cols: &[u32], ctx: &ExecCtx) -> bool {
        let took = self.inner.project_columns(cols, ctx);
        if took {
            self.width = cols.len();
        }
        took
    }

    fn row_width(&self) -> Option<usize> {
        self.inner.row_width()
    }

    fn read_whole(&mut self, ctx: &ExecCtx) {
        self.inner.read_whole(ctx)
    }

    fn read_whole_for(&mut self, agg: Option<&agg::AggNode>, ctx: &ExecCtx) {
        self.inner.read_whole_for(agg, ctx)
    }

    fn chunks_for_whole(&self) -> bool {
        self.inner.chunks_for_whole()
    }

    fn whole_in_order(&mut self, ctx: &ExecCtx) {
        self.inner.whole_in_order(ctx)
    }

    fn projection(&self) -> Option<&[Expr]> {
        self.inner.projection()
    }

    fn pipeline_projected(&mut self, spec: Arc<partial::Spec>, ctx: &ExecCtx) -> Result<Option<u8>> {
        self.inner.pipeline_projected(spec, ctx)
    }

    fn semi_matches(&mut self, col: usize, built: &pipe::Built, ctx: &ExecCtx) -> Result<Option<Vec<(u32, u32)>>> {
        self.inner.semi_matches(col, built, ctx)
    }
}
