//! One shard a search reads ([`Target`]), and the one place a shard is marked as read through
//! a loopback remote ([`loopback_targets`]): the mark is private to this module, so nothing else
//! in `crate::search` can hand out a loopback's shards without its check.

use std::sync::Arc;

use search_index::search::Searcher;

use super::{SearchRequest, query};
use crate::engine::{IndexEngine, ShardEngine};
use crate::error::EsResult;
use crate::meta::{ClusterState, IndexMeta};
use crate::rest::Ctx;

/// One shard to search.
#[derive(Clone)]
pub struct Target {
    pub idx: Arc<IndexMeta>,
    pub engine: Arc<IndexEngine>,
    pub shard: Arc<ShardEngine>,
    /// Its alias filter and the reader's document level security.
    pub filter: query::DocFilter,
    pub boost: f32,
    /// A point-in-time searcher (scrolls, PITs); `None` = the shard's current one.
    pub searcher: Option<Searcher>,
    /// The document and field level security of the reader (its documents are in
    /// `filter` already).
    pub security: Option<crate::xpack::security::dls::ReadSecurity>,
    /// The loopback remote a cross-cluster search reads this shard through (`None`: a local
    /// shard). Display only: `idx` keeps the real index, which security and queries on
    /// `_index` read, as the remote's own shard would. Private to this module, where only
    /// [`loopback_targets`] sets it, after the loopback's expressions are authorized: a shard read
    /// through a loopback is never one its reader wasn't checked for.
    cluster: Option<Arc<str>>,
    /// The alias a linked cluster reaches this shard by ([`SearchRequest::reached_as`]): the
    /// request's own `_index` (its queries, sorts, aggregation keys, scripts, and an alias's
    /// filter, as on an Elasticsearch remote's shard) reads `alias:index` here. Matching
    /// only. The index is shown by its own name (the linking cluster adds its alias to what
    /// it prints), nothing is authorized by it, and a restriction that reads `_index` (a
    /// role's query, the link's key's, a bounding alias's filter) is built without it
    /// ([`query::QueryCtx::for_security`]): the alias is the linking cluster's word, and its
    /// word never moves a bound.
    seen_as: Option<Arc<str>>,
}

impl Target {
    /// A local shard (never a loopback's: [`loopback_targets`] makes those).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn local(idx: Arc<IndexMeta>, engine: Arc<IndexEngine>, shard: Arc<ShardEngine>, filter: query::DocFilter, boost: f32, searcher: Option<Searcher>, security: Option<crate::xpack::security::dls::ReadSecurity>) -> Target {
        Target { idx, engine, shard, filter, boost, searcher, security, cluster: None, seen_as: None }
    }

    /// This shard as a linked cluster's request reaches it ([`Target::seen_as`]).
    pub(super) fn reached_as(mut self, alias: Option<Arc<str>>) -> Target {
        self.seen_as = alias;
        self
    }

    /// The alias of the loopback remote the shard is read through (`None`: a local shard).
    pub fn alias(&self) -> Option<&str> {
        self.cluster.as_deref()
    }

    /// The remote the request's own `_index` reads this shard as: the loopback it is read
    /// through, or the alias a linked cluster reaches it by (`None`: a local shard).
    pub fn remote(&self) -> Option<Arc<str>> {
        self.cluster.clone().or_else(|| self.seen_as.clone())
    }

    /// The index as responses name it: `alias:index` for a loopback remote's shard.
    pub fn shown(&self) -> String {
        match &self.cluster {
            Some(alias) => format!("{alias}:{}", self.idx.name),
            None => self.idx.name.clone(),
        }
    }

}

/// The action a loopback's expressions are authorized as: `_search/template`'s, `_rank_eval`'s
/// and a point in time's own (as the request's own check authorizes their local indices), a
/// search for every other API (`_count` is one).
fn action(ctx: &Ctx) -> String {
    match ctx.api.name() {
        api @ ("search_template" | "rank_eval" | "open_point_in_time") => crate::xpack::security::privileges::action_of(api).1,
        _ => "indices:data/read/search".to_string(),
    }
}

/// Loopback remote `alias`'s shards for expressions `exprs`: authorized first, as the request's
/// own action, on the state they are resolved with
/// ([`crate::xpack::security::authorize_loopback`]). The only place a target gets its
/// loopback.
pub(super) fn loopback_targets(ctx: &Ctx, st: &ClusterState, req: &SearchRequest, alias: &str, exprs: &[String]) -> EsResult<Vec<Target>> {
    let mut r = req.clone();
    r.indices = crate::xpack::security::authorize_loopback(ctx, st, alias, &action(ctx), exprs.to_vec(), &req.opts)?;
    let alias: Arc<str> = Arc::from(alias);
    let mut out = super::shard_targets(ctx.cluster, st, &r)?;
    for t in &mut out {
        t.cluster = Some(alias.clone());
    }
    Ok(out)
}

/// The shards a planned request reads: its local expressions' and, for each loopback remote,
/// its expressions' shards, shown as `alias:index` ([`Target::cluster`]). A loopback's
/// expressions are authorized here, on the state they are planned and resolved with
/// ([`crate::xpack::security::authorize_loopback`]), so a remote that became a loopback after
/// the request's own check is checked too.
pub(super) fn planned_targets(ctx: &Ctx, st: &ClusterState, req: &SearchRequest, plan: &crate::remote::Plan) -> EsResult<Vec<Target>> {
    let mut out = Vec::new();
    if let Some(local) = &plan.local {
        let mut r = req.clone();
        r.indices = local.clone();
        out.extend(super::shard_targets(ctx.cluster, st, &r)?);
    }
    for (alias, exprs) in &plan.remote {
        out.extend(loopback_targets(ctx, st, req, alias, exprs)?);
    }
    Ok(out)
}

/// The shards a count reads on this node, which are a search's: [`planned_targets`] when its
/// expressions name a remote, the local shards otherwise. A linked remote's own expressions
/// were counted there before this ([`crate::remote::links::search`]); a pattern a link shares
/// with a loopback (`*:items`) is authorized locally, whole, and reads the loopback only, as
/// a search of it does.
pub fn counted_targets(ctx: &Ctx, st: &ClusterState, req: &SearchRequest) -> EsResult<Vec<Target>> {
    match crate::remote::plan(ctx.cluster, st, &req.indices)? {
        Some(plan) => planned_targets(ctx, st, req, &plan),
        None => super::shard_targets(ctx.cluster, st, req),
    }
}

/// The shards a scroll or a point in time opened here reads:
/// [`planned_targets`] when its expressions name a remote, the local shards otherwise.
/// Only loopbacks are read here. A linked remote has its own search ([`crate::remote::links`]),
/// which these requests don't make: naming one is refused, as naming any remote was.
pub fn reader_targets(ctx: &Ctx, st: &ClusterState, req: &SearchRequest) -> EsResult<Vec<Target>> {
    let Some(plan) = crate::remote::plan(ctx.cluster, st, &req.indices)? else {
        return super::shard_targets(ctx.cluster, st, req);
    };
    crate::meta::resolve::reject_remote(&plan.linked_expressions(&req.indices))?;
    planned_targets(ctx, st, req, &plan)
}

/// Checks the loopback remotes `req`'s expressions name before they're searched, as the search
/// checks them when they are: for an API that answers a refusal for the whole
/// request (`_rank_eval`, as its local indices' check does) rather than per search. Only a
/// refusal is answered here; anything else is the search's to report.
pub fn check_loopbacks(ctx: &Ctx, req: &SearchRequest) -> EsResult<()> {
    let st = ctx.state();
    let Ok(Some(plan)) = crate::remote::plan(ctx.cluster, &st, &req.indices) else { return Ok(()) };
    for (alias, exprs) in &plan.remote {
        if let Err(e) = crate::xpack::security::authorize_loopback(ctx, &st, alias, &action(ctx), exprs.clone(), &req.opts)
            && e.status == 403
        {
            return Err(e);
        }
    }
    Ok(())
}
