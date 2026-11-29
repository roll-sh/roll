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
}

impl Target {
    /// A local shard (never a loopback's: [`loopback_targets`] makes those).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn local(idx: Arc<IndexMeta>, engine: Arc<IndexEngine>, shard: Arc<ShardEngine>, filter: query::DocFilter, boost: f32, searcher: Option<Searcher>, security: Option<crate::xpack::security::dls::ReadSecurity>) -> Target {
        Target { idx, engine, shard, filter, boost, searcher, security, cluster: None }
    }

    /// The alias of the loopback remote the shard is read through (`None`: a local shard).
    pub fn alias(&self) -> Option<&str> {
        self.cluster.as_deref()
    }

    /// The loopback remote the shard is read through (`None`: a local shard).
    pub fn remote(&self) -> Option<Arc<str>> {
        self.cluster.clone()
    }

    /// The index as responses name it: `alias:index` for a loopback remote's shard.
    pub fn shown(&self) -> String {
        match &self.cluster {
            Some(alias) => format!("{alias}:{}", self.idx.name),
            None => self.idx.name.clone(),
        }
    }

}

/// The action a loopback's expressions are authorized as: `_search/template`'s and
/// `_rank_eval`'s own (as the request's own check authorizes their local indices), a search
/// for every other API.
fn action(ctx: &Ctx) -> String {
    match ctx.api.name() {
        api @ ("search_template" | "rank_eval") => crate::xpack::security::privileges::action_of(api).1,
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
