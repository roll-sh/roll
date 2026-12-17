//! The document level security invariant (docs/search/dls-invariant.md): **what a restriction
//! can read is changed only by a caller that reads every document of the index.**
//!
//! A restriction (a role's query, an API key's, the filter of an alias that bounds a reader) is a
//! predicate over documents, and what it matches follows from more than its text: how each name
//! in it resolves to a field, how each field is mapped and analyzed, the settings a query reads
//! when it is built, the pipelines that rewrite documents on their way in, the templates the
//! next index is made from. All of that is index metadata, and all index metadata changes in one
//! place: [`crate::Cluster::update`] replaces the cluster state. So the rule is kept there, once,
//! on the state itself, whatever API, write or job asked for the change:
//!
//! - [`Moves::between`] compares the state before with the state the update would commit and
//!   lists what moved of the **fingerprint**: everything a restriction on an index can read.
//!   The fingerprint is everything in the state but what is listed as inert, field by field:
//!   the state's types are destructured with no `..`, so a field added to one doesn't compile
//!   until it is put on one side, and a setting nobody listed is read by default.
//! - [`check`] refuses the update when something moved for an index and a caller in the
//!   request's chain reads that index under a document restriction. The chain is everyone the
//!   change is made for: the request's own principal, and those of the requests it was made
//!   inside ([`in_request`]; a request's internal calls, a job run as its owner).
//!
//! It runs under the update's lock, on the state about to be saved: no change made between a
//! check and its commit can pass it, because there is no such gap.
//!
//! Not asked which fields a restriction names: a script, a runtime field's script, a pattern
//! and `query_string` reach fields their text doesn't spell, and every earlier rule that
//! listed what a restriction reads missed a path. A caller under a restriction changes none
//! of it.
//!
//! The one place the names are asked for is the one exception ([`document_adds_fields`]): a
//! field a restriction names doesn't get its type from a writer under a restriction
//! ([`super::named`], whose list is closed: what it can't read names every field).

use super::Principal;
use super::dls::ReadSecurity;
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::meta::data_streams::{DataStream, DataStreamAlias};
use crate::meta::settings::Settings;
use crate::meta::{AliasMeta, ClusterState, IndexMeta, Metadata};
use crate::rest::Ctx;
use std::collections::BTreeMap;
use std::sync::Arc;

/// One caller of a request's chain: who it is, and the action its request was authorized as
/// (what its restrictions are asked for when it reads nothing itself).
#[derive(Clone)]
pub struct Link {
    principal: Principal,
    action: String,
}

tokio::task_local! {
    /// The callers the running request's changes are made for, outermost first. Not set for
    /// the cluster's own work (its jobs' housekeeping, a node's maintenance) and for a
    /// superuser's request made inside no other.
    static CALLERS: Arc<Vec<Link>>;
    /// Set around the one update that merges a document's dynamic mapping
    /// ([`document_adds_fields`]).
    static DOCUMENT: ();
}

/// Runs the update that merges a document's dynamic mapping into its index
/// ([`crate::write::apply_dynamic_update`]). It is the one change of a mapping a caller under
/// a restriction makes, and only as far as [`only_adds`] goes: the document adds fields, as
/// the operator's mapping lets documents (`dynamic`, its dynamic templates), nothing that was
/// mapped changes, every name reads the field it read, and no field a restriction that
/// reaches the index names is among them (but mapped as the index itself maps the
/// restriction's literal: [`typed_by_its_literals`]). Elasticsearch's own pattern for a
/// shared index (a `set_security_user` pipeline, a role query on the field it sets) has its
/// readers' first documents map the index. Any other update gets the whole rule: a route
/// that forgot to say it is a document's is refused, never let through.
pub async fn document_adds_fields<F: std::future::Future>(update: F) -> F::Output {
    DOCUMENT.scope((), update).await
}

/// Runs a request's dispatch with its principal in the chain of callers ([`check`]). A request
/// made inside another (an internal call, a job's step) keeps the outer callers: a change is
/// refused when any of them is under a restriction, whoever the innermost is. A superuser adds
/// nothing, so a request by one inside no other runs unscoped.
pub async fn in_request<F: std::future::Future>(ctx: &Ctx<'_>, f: F) -> F::Output {
    let link = ctx.principal.get().filter(|p| !p.is_superuser()).map(|p| Link { principal: p.clone(), action: super::privileges::action_of(ctx.api.name()).1 });
    let outer = CALLERS.try_with(Arc::clone).ok();
    match (outer, link) {
        (None, None) => f.await,
        (Some(chain), None) => CALLERS.scope(chain, f).await,
        (outer, Some(link)) => {
            let mut chain = outer.map(|c| (*c).clone()).unwrap_or_default();
            chain.push(link);
            CALLERS.scope(Arc::new(chain), f).await
        }
    }
}

/// Runs a job's work (a watch, a transform, a lifecycle policy's step, a connector's sync)
/// with its owner in the chain of callers, after whoever set it off
/// ([`crate::xpack::internal::as_principal`]): what the job changes, by a request of its own
/// or straight on the cluster state, is changed for the user it runs as.
pub async fn as_owner<F: std::future::Future>(owner: &Principal, f: F) -> F::Output {
    if owner.is_superuser() {
        return f.await;
    }
    let mut chain = CALLERS.try_with(|c| (**c).clone()).unwrap_or_default();
    chain.push(Link { principal: owner.clone(), action: super::dls::READ.to_string() });
    CALLERS.scope(Arc::new(chain), f).await
}

/// `f` with the chain of the request that is running now: for work a request hands to a task
/// of its own (a by-query run in the background, a restore), whose changes are still its
/// callers'. A task spawned without it is the cluster's own.
pub fn carried<F: std::future::Future>(f: F) -> impl std::future::Future<Output = F::Output> {
    let chain = CALLERS.try_with(Arc::clone).ok();
    async move {
        match chain {
            Some(chain) => CALLERS.scope(chain, f).await,
            None => f.await,
        }
    }
}

/// The index settings a restriction can't read: where an index's shards are and how many
/// copies it has, when it refreshes, flushes and merges, what it blocks, logs and caches, and
/// what the system writes when it makes the index. Every other setting is part of the
/// fingerprint: its analysis, its mode and sort, `index.mapping.*`, `index.query.*`, its
/// pipelines, its lifecycle policy (whose steps roll it over, shrink it or downsample it),
/// and whatever is added later and not listed here.
const INERT_SETTINGS: &[&str] = &[
    "index.number_of_shards",
    "index.number_of_replicas",
    "index.number_of_routing_shards",
    "index.routing_partition_size",
    "index.auto_expand_replicas",
    "index.refresh_interval",
    "index.priority",
    "index.hidden",
    "index.codec",
    "index.max_inner_result_window",
    "index.max_rescore_window",
    "index.max_docvalue_fields_search",
    "index.max_script_fields",
    "index.gc_deletes",
    "index.flush_after_merge",
    "index.verified_before_close",
    "index.load_fixed_bitset_filters_eagerly",
    "index.creation_date",
    "index.uuid",
    "index.provided_name",
    // The bounds of a time series backing index: the system's, from the stream's last one.
    "index.time_series.start_time",
    "index.time_series.end_time",
];

/// [`INERT_SETTINGS`] by prefix.
const INERT_SETTING_PREFIXES: &[&str] = &[
    "index.blocks.",
    "index.routing.allocation.",
    "index.routing.rebalance.",
    "index.unassigned.",
    "index.search.slowlog.",
    "index.indexing.slowlog.",
    "index.search.idle.",
    "index.translog.",
    "index.merge.",
    "index.store.",
    "index.recovery.",
    "index.shard.",
    "index.soft_deletes.",
    "index.requests.cache.",
    "index.queries.cache.",
    "index.write.",
    "index.version.",
    "index.resize.",
];

/// The x-pack families ([`crate::xpack::store`]) that no query and no document's indexing
/// reads: records of their own APIs, which the security privileges decide, and the state the
/// cluster keeps of its jobs. A job that changes an index runs as its owner ([`as_owner`]).
/// **Every other family is in the fingerprint of every index**, one added later included:
/// what a pipeline's processor or a query looks up (enrich policies and what they were built
/// from, trained models and their aliases, inference endpoints and their secrets, query
/// rulesets, GeoIP databases, OpenSearch's ML models and connectors), and what the cluster
/// runs on indices with nobody's rights but its own (ISM policies, logs streams).
const INERT_FAMILIES: &[&str] = &[
    // Who may read what: the security privileges' own question.
    "security.",
    "opendistro_security.",
    // Jobs and what they keep. They run as their owner, or change no index.
    "watcher.",
    "transform",
    "rollup.",
    "connector",
    "connector.",
    "connector_secret",
    "fleet_secret",
    "ml.job",
    "ml.datafeed",
    "ml.dfa",
    "ml.calendar",
    "ml.event",
    "ml.filter",
    "ml.snapshot_upgrade",
    // A lifecycle's bookkeeping. The step an index is at is the index's own
    // ([`LIFECYCLE_STEPS`]); the policies are in the fingerprint.
    "ilm.step",
    "ilm.state",
    "slm.",
    "sm.",
    "dsl.",
    "alerting.",
    "notifications.",
    "notification.",
    "autoscaling.",
    "logstash.",
    "migrate.",
    "ccr.",
    // Whether a model is deployed, and ML Commons' task ids: state, not what a model is.
    "trained_model_assignment",
    "os_ml.task",
    "os_ml.seq",
    // Read by a request's own query, never by a restriction's.
    "esql.",
    "search_application",
    "roll_chat_profile",
    "roll.",
    // An index's own ([`ISM_MANAGED`]), and the ISM loop's bookkeeping.
    "ism.managed",
    "ism.meta",
];

/// Whether x-pack family `family` is one of [`INERT_FAMILIES`]: named whole, or by a prefix
/// that ends in a dot.
pub fn inert_family(family: &str) -> bool {
    // Where the cluster notes its own one-time work on the record below.
    if family == SEED.0 {
        return true;
    }
    INERT_FAMILIES.iter().any(|i| if i.ends_with('.') { family.starts_with(i) } else { family == *i })
}

/// What a change of an x-pack family is to the check ([`FAMILIES`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FamilyClass {
    /// No query and no document's indexing reads it, and the cluster acts on no index by
    /// it: outside the fingerprint ([`INERT_FAMILIES`]). Anyone its own API lets may change it.
    Inert,
    /// A query, a pipeline's processor or an analyzer reads it, so a restriction's query
    /// may: in the fingerprint of every index. A caller under a restriction changes none.
    Read,
    /// The cluster acts on indices by it with nobody's rights but its own (a lifecycle
    /// policy, a logs stream's routing): in the fingerprint of every index too.
    Denied,
}

/// Every x-pack family the code defines, with the decision made for it, by name. A family
/// is a string, so nothing fails to compile when one is added, and one under an inert prefix
/// (`roll.`, `security.`) would be inert without anyone deciding. So
/// `tests/dls_invariant.rs` finds every family the source names and fails on one that isn't
/// here, and a test below fails when a row here says other than [`inert_family`] does. What
/// decides at run time stays [`inert_family`]: a family that isn't listed inert is in the
/// fingerprint, one built at run time too.
pub const FAMILIES: &[(&str, FamilyClass)] = &[
    ("alerting.job", FamilyClass::Inert),
    ("autoscaling.policy", FamilyClass::Inert),
    ("ccr.follow", FamilyClass::Inert),
    ("connector", FamilyClass::Inert),
    ("connector.roll", FamilyClass::Inert),
    ("connector.roll.existing", FamilyClass::Inert),
    ("connector.sync_job", FamilyClass::Inert),
    ("connector_secret", FamilyClass::Inert),
    ("dsl.checked", FamilyClass::Inert),
    ("dsl.error", FamilyClass::Inert),
    ("dsl.merged", FamilyClass::Inert),
    ("enrich.built_from", FamilyClass::Read),
    ("enrich.policy", FamilyClass::Read),
    ("esql.data_source", FamilyClass::Inert),
    ("esql.dataset", FamilyClass::Inert),
    ("esql.view", FamilyClass::Inert),
    ("fleet_secret", FamilyClass::Inert),
    ("ilm.policy", FamilyClass::Denied),
    ("ilm.state", FamilyClass::Inert),
    ("ilm.step", FamilyClass::Inert),
    ("inference", FamilyClass::Read),
    ("inference.deleted_default", FamilyClass::Read),
    ("inference.region_policy", FamilyClass::Read),
    ("inference_secret", FamilyClass::Read),
    ("ingest.geoip_database", FamilyClass::Read),
    ("ism.managed", FamilyClass::Inert),
    ("ism.meta", FamilyClass::Inert),
    ("ism.policy", FamilyClass::Denied),
    ("logstash.pipeline", FamilyClass::Inert),
    ("migrate.reindex", FamilyClass::Inert),
    ("ml.calendar", FamilyClass::Inert),
    ("ml.datafeed", FamilyClass::Inert),
    ("ml.dfa", FamilyClass::Inert),
    ("ml.event", FamilyClass::Inert),
    ("ml.filter", FamilyClass::Inert),
    ("ml.job", FamilyClass::Inert),
    ("ml.model_alias", FamilyClass::Read),
    ("ml.snapshot_upgrade", FamilyClass::Inert),
    ("ml.trained_model", FamilyClass::Read),
    ("notification.secure", FamilyClass::Inert),
    ("notifications.config", FamilyClass::Inert),
    ("opendistro_security.actiongroups", FamilyClass::Inert),
    ("opendistro_security.audit", FamilyClass::Inert),
    ("opendistro_security.internalusers", FamilyClass::Inert),
    ("opendistro_security.roles", FamilyClass::Inert),
    ("opendistro_security.rolesmapping", FamilyClass::Inert),
    ("opendistro_security.tenants", FamilyClass::Inert),
    ("os_ml.connector", FamilyClass::Read),
    ("os_ml.connector_secret", FamilyClass::Read),
    ("os_ml.model", FamilyClass::Read),
    ("os_ml.model_group", FamilyClass::Read),
    ("os_ml.seq", FamilyClass::Inert),
    ("os_ml.task", FamilyClass::Inert),
    ("query_rules", FamilyClass::Read),
    ("roll.branch", FamilyClass::Inert),
    ("roll.dls", FamilyClass::Inert),
    ("roll.tenant_owner", FamilyClass::Inert),
    ("roll_chat_profile", FamilyClass::Inert),
    ("rollup.job", FamilyClass::Inert),
    ("search_application", FamilyClass::Inert),
    ("security.api_key", FamilyClass::Inert),
    ("security.privilege", FamilyClass::Inert),
    ("security.profile", FamilyClass::Inert),
    ("security.realm", FamilyClass::Inert),
    ("security.reserved_user", FamilyClass::Inert),
    ("security.role", FamilyClass::Inert),
    ("security.role_mapping", FamilyClass::Inert),
    ("security.service_token", FamilyClass::Inert),
    ("security.settings", FamilyClass::Inert),
    ("security.token", FamilyClass::Inert),
    ("security.user", FamilyClass::Inert),
    ("slm.policy", FamilyClass::Inert),
    ("slm.state", FamilyClass::Inert),
    ("sm.meta", FamilyClass::Inert),
    ("sm.policy", FamilyClass::Inert),
    ("streams", FamilyClass::Denied),
    ("trained_model_assignment", FamilyClass::Inert),
    ("transform", FamilyClass::Inert),
    ("watcher.state", FamilyClass::Inert),
    ("watcher.watch", FamilyClass::Inert),
];

/// The decision made for `family` ([`FAMILIES`]); `None`: nobody has decided.
pub fn family_class(family: &str) -> Option<FamilyClass> {
    FAMILIES.iter().find(|(f, _)| *f == family).map(|(_, c)| *c)
}

/// Which ISM policy runs on which index, by index name: an index's own.
const ISM_MANAGED: &str = "ism.managed";

/// Where the lifecycle of an index stands, by index name, and what of each record says so:
/// ILM's step, ISM's policy and the jump a `change_policy` asked for. A lifecycle's next
/// steps run as the policy's owner or as the cluster, so whoever moves the step chooses what
/// they do: a move to a delete phase is a delete, a move to a rollover a rollover. The
/// runner's own progress is the cluster's (no caller); a caller's move (`_ilm/move`,
/// `_ilm/retry`, ISM's `add`, `remove` and `change_policy`) is the index's fingerprint moving.
const LIFECYCLE_STEPS: &[(&str, &[&str])] = &[("ilm.step", &["phase", "action", "step"]), (ISM_MANAGED, &["policy_id", "change_policy"])];

/// Whether a restriction can read index setting `key` (it isn't in [`INERT_SETTINGS`]).
pub fn reads_setting(key: &str) -> bool {
    !INERT_SETTINGS.contains(&key) && !INERT_SETTING_PREFIXES.iter().any(|p| key.starts_with(p))
}

/// The settings of `s` a restriction can read.
fn read_settings(s: &Settings) -> BTreeMap<&str, &crate::meta::settings::SettingValue> {
    s.iter().filter(|(k, _)| reads_setting(k)).map(|(k, v)| (k.as_str(), v)).collect()
}

/// The first setting a restriction can read that differs between `a` and `b`.
fn setting_moved(a: &Settings, b: &Settings) -> Option<String> {
    let (a, b) = (read_settings(a), read_settings(b));
    a.iter().find(|(k, v)| b.get(*k) != Some(v)).or_else(|| b.iter().find(|(k, _)| !a.contains_key(*k))).map(|(k, _)| k.to_string())
}

/// What of an alias a restriction can read: its filter bounds a reader that reaches the index
/// only through it, and its routing decides the shards such a reader's searches see. Which
/// index an alias writes to isn't read.
fn alias_read(a: &AliasMeta) -> (&Option<crate::json::Value>, &Option<String>, &Option<String>, &Option<bool>) {
    let AliasMeta { filter, index_routing, search_routing, is_write_index: _, is_hidden } = a;
    (filter, index_routing, search_routing, is_hidden)
}

/// What moved of one index's fingerprint between `a` and `b` (the same index before and
/// after, or the index its templates alone make and the one a request made), in words for
/// the refusal; `None` when a restriction reads both alike.
fn index_moved(a: &IndexMeta, b: &IndexMeta, adds_only: &dyn Fn(&IndexMeta, &IndexMeta) -> bool) -> Option<String> {
    // Every field, on one side or the other: a new one doesn't compile until it is placed.
    let IndexMeta {
        name: _,
        uuid: _,
        // Open or closed: a closed index is read by nobody.
        state: _,
        settings,
        mapping,
        aliases,
        version: _,
        mapping_version: _,
        settings_version: _,
        aliases_version: _,
        routing_num_shards: _,
        primary_terms: _,
        // A system index is one a role's patterns don't reach without saying so.
        system,
        recovery_source: _,
        rollover_info: _,
        // What restricted writers' documents typed: a document adds to it (with the mapping);
        // taking a path off it is stating the field's type, a mapping update's to do.
        typed_by_restricted,
        dialect: _,
    } = a;
    if !Arc::ptr_eq(mapping, &b.mapping) && **mapping != *b.mapping && !adds_only(a, b) {
        return Some(format!("{MAPPING} (a document may add fields, where the mapping is dynamic; it changes no field that is mapped and no field a name reads)"));
    }
    if !b.typed_by_restricted.is_superset(typed_by_restricted) {
        return Some("states the type of a field that a document of a writer under a restriction mapped".into());
    }
    if let Some(k) = setting_moved(settings, &b.settings) {
        return Some(format!("sets [{k}]"));
    }
    let names: std::collections::BTreeSet<&String> = aliases.keys().chain(b.aliases.keys()).collect();
    if let Some(n) = names.into_iter().find(|n| aliases.get(*n).map(alias_read) != b.aliases.get(*n).map(alias_read)) {
        return Some(format!("changes alias [{n}]"));
    }
    (*system != b.system).then(|| "changes whether the index is a system index".into())
}

/// What moved of a data stream's own fingerprint: what its next backing index is made with
/// beside its template.
fn stream_moved(a: &DataStream, b: &DataStream) -> Option<String> {
    let DataStream {
        name: _,
        // Which indices are the stream's is each index's ([`Moves::between`]).
        indices: _,
        generation: _,
        meta: _,
        hidden: _,
        // These three are the template's, taken at each rollover: the template is fingerprinted.
        system: _,
        allow_custom_routing: _,
        index_mode: _,
        replicated: _,
        // The cluster runs it on the stream's indices: retention, and downsampling.
        lifecycle,
        // Asking for a rollover at the next write: that write may be anyone's.
        rollover_on_write,
        failure_indices: _,
        failure_rollover_on_write: _,
        options: _,
        settings,
        mappings,
    } = a;
    if *mappings != b.mappings {
        return Some("changes the data stream's mappings".into());
    }
    if *lifecycle != b.lifecycle {
        return Some("changes the data stream's lifecycle".into());
    }
    if !*rollover_on_write && b.rollover_on_write {
        return Some("asks the data stream to roll over at its next write".into());
    }
    setting_moved(settings, &b.settings).map(|k| format!("sets [{k}] on the data stream"))
}

/// What an update moved of what restrictions can read.
#[derive(Default)]
pub struct Moves {
    /// What moved for every index, present or to come (`None`: nothing): a template, a
    /// pipeline, a stored script, a synonym set, a cluster setting, a family a query reads.
    pub everywhere: Option<String>,
    /// What moved for one index: the names its readers' roles reach it by (its own, its data
    /// stream's, its aliases', before and after), and what moved.
    pub indices: Vec<(Vec<String>, String)>,
}

impl Moves {
    pub fn is_empty(&self) -> bool {
        self.everywhere.is_none() && self.indices.is_empty()
    }

    /// What moved between the state before and the state an update would commit, for the
    /// indices `asked` says to look at (by the names each is reached by): the ones a caller
    /// is under a restriction on. A new index (or one made again under its name) is compared
    /// with the one `made_alone` makes for it from the state before: its templates', with
    /// nothing of a request's.
    ///
    /// `adds_only` says whether an index's mapping change is one this update may make
    /// whoever asks: a document's added fields ([`only_adds`]), and nothing for any other.
    pub fn between(
        prev: &ClusterState,
        next: &ClusterState,
        asked: &dyn Fn(&[String]) -> bool,
        made_alone: &dyn Fn(&IndexMeta) -> Option<Arc<IndexMeta>>,
        adds_only: &dyn Fn(&IndexMeta, &IndexMeta) -> bool,
    ) -> Moves {
        let mut moves = Moves { everywhere: everywhere_moved(&prev.metadata, &next.metadata), indices: Vec::new() };
        let (p, n) = (&prev.metadata, &next.metadata);
        let parent = |md: &'_ Metadata, index: &str| -> Option<String> { md.data_streams.values().find(|d| d.contains(index)).map(|d| d.name.clone()) };
        // The names an index is reached by, in either state.
        let names = |index: &str| -> Vec<String> {
            let mut out = vec![index.to_string()];
            for md in [p, n] {
                out.extend(md.indices.get(index).into_iter().flat_map(|i| i.aliases.keys().cloned()));
                // An index this update makes with an alias the state before has (a rollover's)
                // is reached as the indices that held the alias are: a caller bounded by the
                // alias's filter has no bound on a name that isn't in the state before.
                if !p.indices.contains_key(index) {
                    let carried: Vec<&String> = md.indices.get(index).into_iter().flat_map(|i| i.aliases.keys()).collect();
                    out.extend(p.indices.values().filter(|i| carried.iter().any(|a| i.aliases.contains_key(*a))).map(|i| i.name.clone()));
                }
                if let Some(ds) = parent(md, index) {
                    out.extend(md.data_stream_aliases.iter().filter(|(_, a)| a.data_streams.contains(&ds)).map(|(a, _)| a.clone()));
                    out.push(ds);
                }
            }
            out.sort();
            out.dedup();
            out
        };
        let streams_same = p.data_streams.len() == n.data_streams.len() && p.data_streams.iter().zip(n.data_streams.iter()).all(|((a, x), (b, y))| a == b && Arc::ptr_eq(x, y));
        for (name, made) in &n.indices {
            let was = p.indices.get(name);
            // Nothing of the index changed, and no data stream did: the common case, at the
            // cost of a pointer comparison an index.
            if streams_same && was.is_some_and(|w| Arc::ptr_eq(w, made)) {
                continue;
            }
            let reached = names(name);
            if !asked(&reached) {
                continue;
            }
            let what = match was {
                Some(was) if Arc::ptr_eq(was, made) => None,
                Some(was) if was.uuid == made.uuid => index_moved(was, made, adds_only),
                // Made by this update: only as its templates alone make it. An alias the state
                // before has, read the same there, is no change of the alias: a rollover
                // carries its alias to the index it makes.
                _ => match made_alone(made) {
                    Some(alone) => {
                        let mut alone = (*alone).clone();
                        for (alias, meta) in &made.aliases {
                            let carried = p.indices.values().any(|i| i.aliases.get(alias).is_some_and(|was| alias_read(was) == alias_read(meta)));
                            if carried && !alone.aliases.contains_key(alias) {
                                alone.aliases.insert(alias.clone(), meta.clone());
                            }
                        }
                        index_moved(&alone, made, &|_, _| false)
                            .map(|what| format!("creates the index another way than its templates do: it {what}"))
                            .or_else(|| taken_over(p, n, made).into_iter().find_map(|from| takes_over_another_way(from, made_alone(from).as_deref(), &alone, made)))
                    }
                    None => Some("creates an index its templates alone don't make".into()),
                },
            };
            // An index made under the name of another (a restore over a closed index) deletes
            // the one that was there: by a delete's rule, below. Closing is anyone's, so
            // without this a caller refused the delete closes the index and restores a bare
            // one over it (review 5 of #2796, H1).
            let what = what.or_else(|| {
                was.filter(|w| w.uuid != made.uuid && made_alone(w).is_none_or(|alone| index_moved(&alone, w, &|_, _| false).is_some()))
                    .map(|_| "replaces an index its templates alone don't make again as it was".to_string())
            });
            // Which data stream an index is in decides which role entries reach it.
            let what = what.or_else(|| (!streams_same && parent(p, name) != parent(n, name) && p.indices.contains_key(name)).then(|| "moves the index into or out of a data stream".to_string()));
            if let Some(what) = what {
                moves.indices.push((reached, what));
            }
        }
        // An index this update deletes. The next index under its name is made from the
        // templates, and its first documents map it again: a caller under a restriction on
        // the index deletes it only when the templates alone make it the way it was. That
        // holds for an index that goes with its data stream too (the next stream of the name
        // is its template's, and a mapping put on the stream's indices isn't in it). A
        // stream's index that goes while the stream stays is made again by nobody.
        for (name, was) in &p.indices {
            if n.indices.contains_key(name) || parent(p, name).is_some_and(|ds| n.data_streams.contains_key(&ds)) {
                continue;
            }
            let reached = names(name);
            if asked(&reached) && made_alone(was).is_none_or(|alone| index_moved(&alone, was, &|_, _| false).is_some()) {
                moves.indices.push((reached, "deletes an index its templates alone don't make again as it was".into()));
            }
        }
        if !streams_same {
            for (name, ds) in &n.data_streams {
                // A stream this update makes is compared with the one its template alone makes
                // (its lifecycle is the template's): its first index is the template's too.
                let empty = DataStream::default();
                let alone = match p.data_streams.contains_key(name) {
                    true => None,
                    false => {
                        let mut probe = prev.clone();
                        crate::api::data_streams::create_data_stream(&mut probe, name, crate::time::now_millis()).ok().and_then(|_| probe.metadata.data_streams.get(name).cloned())
                    }
                };
                let was = p.data_streams.get(name).map(|w| &**w).or(alone.as_deref()).unwrap_or(&empty);
                if let Some(what) = stream_moved(was, ds) {
                    let mut reached: Vec<String> = ds.indices.iter().chain(&ds.failure_indices).cloned().collect();
                    reached.push(name.clone());
                    reached.extend(n.data_stream_aliases.iter().filter(|(_, a)| a.data_streams.contains(name)).map(|(a, _)| a.clone()));
                    moves.indices.push((reached, what));
                }
            }
        }
        // Where an index's lifecycle stands, when a caller's request moved it.
        for (family, keys) in LIFECYCLE_STEPS {
            let (was, now) = (p.xpack.family_shared(family), n.xpack.family_shared(family));
            if matches!((&was, &now), (Some(a), Some(b)) if Arc::ptr_eq(a, b)) || (was.is_none() && now.is_none()) {
                continue;
            }
            let at = |f: &Option<Arc<crate::xpack::store::Family>>, index: &str| f.as_ref().and_then(|f| f.get(index)).map(|r| keys.iter().map(|k| r.get(k).cloned()).collect::<Vec<_>>());
            for name in n.indices.keys().filter(|i| p.indices.contains_key(*i)) {
                // ILM's first step of an index it starts to manage is the cluster's own;
                // attaching an ISM policy is a request's.
                let (was, now) = (at(&was, name), at(&now, name));
                if was != now && (was.is_some() || *family == ISM_MANAGED) {
                    let reached = names(name);
                    if asked(&reached) {
                        moves.indices.push((reached, "moves where the index's lifecycle policy stands".into()));
                    }
                }
            }
        }
        if p.data_stream_aliases != n.data_stream_aliases {
            let all: std::collections::BTreeSet<&String> = p.data_stream_aliases.keys().chain(n.data_stream_aliases.keys()).collect();
            for alias in all {
                let (was, now) = (p.data_stream_aliases.get(alias), n.data_stream_aliases.get(alias));
                if was.map(stream_alias_read) != now.map(stream_alias_read) {
                    let mut reached = vec![alias.clone()];
                    for a in [was, now].into_iter().flatten() {
                        reached.extend(a.data_streams.iter().cloned());
                    }
                    reached.sort();
                    reached.dedup();
                    moves.indices.push((reached, format!("changes data stream alias [{alias}]")));
                }
            }
        }
        moves
    }
}

/// What of a data stream alias a restriction can read: which streams it reaches and the
/// filter on each.
fn stream_alias_read(a: &DataStreamAlias) -> (&Vec<String>, &BTreeMap<String, crate::json::Value>) {
    (&a.data_streams, &a.filters)
}

/// What moved of the part of the fingerprint every index shares.
fn everywhere_moved(a: &Metadata, b: &Metadata) -> Option<String> {
    // Every field, on one side or the other: a new one doesn't compile until it is placed.
    let Metadata {
        cluster_uuid: _,
        version: _,
        // Each index's own ([`index_moved`]).
        indices: _,
        index_templates,
        component_templates,
        templates,
        persistent,
        transient,
        scripts,
        pipelines,
        // A search pipeline rewrites a request and its answer, never what its reader may see.
        search_pipelines: _,
        voting_exclusions: _,
        // Each stream's own ([`stream_moved`]).
        data_streams: _,
        data_stream_aliases: _,
        synonyms,
        synonyms_version: _,
        desired_nodes: _,
        // A snapshot's content reaches an index only by a restore, which makes the index.
        repositories: _,
        repository_data: _,
        dialect: _,
        xpack,
    } = a;
    // The next index is made from the templates: all three kinds, whatever their patterns (a
    // component template has none, and a pattern is matched against names not made yet).
    if !same_arcs(index_templates, &b.index_templates) {
        return Some("changes an index template".into());
    }
    if !same_arcs(component_templates, &b.component_templates) {
        return Some("changes a component template".into());
    }
    if !same_arcs(templates, &b.templates) {
        return Some("changes a legacy index template".into());
    }
    // A pipeline rewrites the documents of every index that names it, now or by a template.
    if *pipelines != b.pipelines {
        return Some("changes an ingest pipeline".into());
    }
    // A stored script is a restriction's `script` query, or a pipeline's processor.
    if *scripts != b.scripts {
        return Some("changes a stored script".into());
    }
    // A synonym set is part of the search analyzers that name it.
    if !Arc::ptr_eq(synonyms, &b.synonyms) && **synonyms != *b.synonyms {
        return Some("changes a synonym set".into());
    }
    // Cluster settings decide what a query may do (`search.allow_expensive_queries`), how new
    // indices are made and what scripts run.
    if *persistent != b.persistent || *transient != b.transient {
        return Some("changes a cluster setting".into());
    }
    // Every x-pack family but the ones named as read by no query and no document's indexing.
    let families: std::collections::BTreeSet<&String> = xpack.family_names().chain(b.xpack.family_names()).collect();
    families
        .into_iter()
        .filter(|f| !inert_family(f))
        .find(|f| match (xpack.family_shared(f), b.xpack.family_shared(f)) {
            (Some(x), Some(y)) => !Arc::ptr_eq(&x, &y) && *x != *y,
            (None, None) => false,
            (x, y) => x.is_some_and(|f| !f.is_empty()) || y.is_some_and(|f| !f.is_empty()),
        })
        .map(|f| format!("changes [{f}]"))
}

fn same_arcs<T: PartialEq>(a: &BTreeMap<String, Arc<T>>, b: &BTreeMap<String, Arc<T>>) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|((ka, va), (kb, vb))| ka == kb && (Arc::ptr_eq(va, vb) || **va == **vb))
}

/// What `made`, an index this update makes, takes over from: the indices that held an alias
/// it has (a rollover's), and its data stream's write index before.
fn taken_over<'a>(p: &'a Metadata, n: &Metadata, made: &IndexMeta) -> Vec<&'a Arc<IndexMeta>> {
    let mut out: Vec<&Arc<IndexMeta>> = p.indices.values().filter(|i| i.name != made.name && made.aliases.keys().any(|a| i.aliases.contains_key(a))).collect();
    let stream = n.data_streams.values().find(|d| d.indices.contains(&made.name));
    out.extend(stream.and_then(|d| p.data_streams.get(&d.name)).and_then(|d| d.write_index()).and_then(|w| p.indices.get(w)).filter(|w| w.name != made.name));
    out
}

/// Why `made` takes over the writes of `from` another way than `from` read (`None`: it
/// doesn't). `from_alone` is `from` as the templates alone make it now, `alone` the same for
/// `made`.
///
/// - **Its name.** A rollover's caller may name the new index, and the name picks the
///   templates: the templates must make both names alike, or the alias would write to an
///   index without the operator's mapping, settings or pipeline.
/// - **What `from` has beyond its templates**: a field put on it by hand or mapped by a
///   document, a setting set on it. The next index is the templates' alone, so it would be
///   left out, and what was left out would be mapped again by whoever writes first. What
///   the templates gained since `from` was made is the operator's, and goes through.
fn takes_over_another_way(from: &IndexMeta, from_alone: Option<&IndexMeta>, alone: &IndexMeta, made: &IndexMeta) -> Option<String> {
    use crate::mapping::{MapperRef, ObjectMapper};
    if let Some(from_alone) = from_alone {
        let mut was = from_alone.clone();
        // The aliases were compared already.
        was.aliases = alone.aliases.clone();
        if let Some(what) = index_moved(&was, alone, &|_, _| false) {
            return Some(format!("takes over from [{}] under a name the templates make another way: it {what}", from.name));
        }
    }
    let same = |a: &MapperRef, b: Option<MapperRef>| match (a, b) {
        (MapperRef::Field(f), Some(MapperRef::Field(g))) => *f == g,
        (MapperRef::Alias(x), Some(MapperRef::Alias(y))) => *x == y,
        (MapperRef::Object(o), Some(MapperRef::Object(o2))) => {
            let own = |o: &ObjectMapper| {
                let mut o = o.clone();
                o.children.clear();
                o
            };
            own(o) == own(o2)
        }
        _ => false,
    };
    let left_out = |what: String| Some(format!("takes over from [{}] and leaves out {what}, which that index has beyond its templates", from.name));
    for (path, m) in from.mapping.field_paths() {
        if !from_alone.is_some_and(|a| same(&m, a.mapping.lookup(&path))) && !same(&m, made.mapping.lookup(&path)) {
            return left_out(format!("field [{path}]"));
        }
    }
    for (name, rf) in &from.mapping.runtime {
        if from_alone.and_then(|a| a.mapping.runtime.get(name)) != Some(rf) && made.mapping.runtime.get(name) != Some(rf) {
            return left_out(format!("runtime field [{name}]"));
        }
    }
    let (of_from, of_made) = (read_settings(&from.settings), read_settings(&made.settings));
    let of_alone = from_alone.map(|a| read_settings(&a.settings)).unwrap_or_default();
    of_from.iter().find(|(k, v)| of_alone.get(*k) != Some(v) && of_made.get(*k) != Some(v)).and_then(|(k, _)| left_out(format!("[{k}]")))
}

/// The index `made` as the state before the update alone makes it: from its templates (or,
/// for a data stream's index, from the stream's template and the stream), with nothing a
/// request said. `None` when the state before doesn't make it at all.
fn made_alone(prev: &ClusterState, next: &ClusterState, made: &IndexMeta) -> Option<Arc<IndexMeta>> {
    use crate::api::indices::{BackingOf, CreateRequest, create_backing_index, create_failure_index, create_index};
    let now = crate::time::now_millis();
    let name = &made.name;
    let mut probe = prev.clone();
    // Made again under a name the state before had: as a new index is.
    probe.metadata.indices.remove(name);
    // Its data stream: the one it is in after the update, or (an index the update deletes
    // with its stream) the one it was in.
    match next.metadata.data_streams.values().find(|d| d.contains(name)).or_else(|| prev.metadata.data_streams.values().find(|d| d.contains(name))) {
        Some(ds) => {
            let empty = Settings::default();
            // The stream's own mappings and settings are fingerprinted by themselves.
            let was = prev.metadata.data_streams.get(&ds.name);
            let (settings, mappings) = was.map_or((&empty, None), |w| (&w.settings, w.mappings.as_ref()));
            let template = crate::meta::templates::find_composable(&prev.metadata, &ds.name, ds.hidden).filter(|(_, t)| t.data_stream.is_some())?.1.clone();
            match ds.failure_indices.contains(name) {
                true => create_failure_index(&mut probe, name, &template, settings, now).ok()?,
                false => drop(create_backing_index(&mut probe, name, BackingOf { data_stream: &ds.name, template: &template, settings, mappings, past: None }, now).ok()?),
            }
        }
        None => drop(create_index(&mut probe, name, name, CreateRequest::default(), now).ok()?),
    }
    probe.metadata.indices.get(name).cloned()
}

/// Whether `now`'s mapping is `was`'s with fields added and nothing else a restriction could
/// tell: what a document's dynamic mapping may do for a writer under a restriction.
///
/// - Everything that was mapped is mapped the same: each field (its parameters, multi-fields
///   and `copy_to`), each field alias, each object's own parameters (`dynamic`, a
///   pass-through priority, `enabled`), each runtime field, and everything of the mapping
///   that isn't a field (dynamic templates, `dynamic`, `_source`, `_routing`). So a
///   `constant_keyword` takes no value from such a document.
/// - No new field copies into one that was mapped.
/// - Every name that read a field reads the same field: a pass-through leaf's bare name
///   doesn't go to a new leaf of a higher priority, no new runtime field takes a name an
///   indexed field answered to, and no indexed field appears under a runtime field's name.
///   Asked of the field tables the two mappings make, as a query resolves names.
/// - **No field a restriction reaching the index names gets its type from the document**
///   ([`super::named`]): what each such name reaches (the field it reads, by its own path, a
///   field alias, a pass-through leaf's bare name or a `flattened` key; the leaves, aliases
///   and runtime fields under it or that its pattern matches) is the same before and after.
///   The first value of a field picks its type, and the type decides what the restriction
///   compares: `text` where it says a number, a runtime `long` where it says a word, another
///   pass-through object's leaf under a bare name. One case passes: a name every restriction
///   uses only as a string of a `term` or `terms`, mapped as the index's own dynamic rules
///   map that string ([`literal_mapper`]), at its own path, where no pass-through object's
///   leaf could answer the name. The document's value decides nothing there. A restriction
///   this can't list the names of (`query_string`, a script) names every field.
///
/// `None` when it is; else what it does, in words for the refusal.
fn only_adds(cluster: &Cluster, st: &ClusterState, was: &IndexMeta, now: &IndexMeta, callers: &[ReadSecurity]) -> EsResult<Option<String>> {
    use crate::mapping::{Mapper, MapperRef, Mapping, ObjectMapper};
    const CHANGES: &str = "changes the mapping (a document may add fields, where the mapping is dynamic; it changes no field that is mapped and no field a name reads)";
    let (before, after) = (&was.mapping, &now.mapping);
    let bare = |m: &Mapping| {
        let mut m = m.clone();
        m.root.children.clear();
        m.runtime.clear();
        m
    };
    if bare(before) != bare(after) {
        return Ok(Some(CHANGES.into()));
    }
    fn kept(before: &ObjectMapper, after: &ObjectMapper) -> bool {
        before.children.iter().all(|(k, was)| match (was, after.children.get(k)) {
            (Mapper::Object(o), Some(Mapper::Object(o2))) => {
                let own = |o: &ObjectMapper| {
                    let mut o = o.clone();
                    o.children.clear();
                    o
                };
                own(o) == own(o2) && crate::stack::maybe_grow(|| kept(o, o2))
            }
            (Mapper::Field(f), Some(Mapper::Field(g))) => f == g,
            (Mapper::Alias(a), Some(Mapper::Alias(b))) => a == b,
            _ => false,
        })
    }
    if !kept(&before.root, &after.root) || !before.runtime.iter().all(|(k, rf)| after.runtime.get(k) == Some(rf)) {
        return Ok(Some(CHANGES.into()));
    }
    let copies_into_mapped = after.field_paths().into_iter().any(|(path, m)| match m {
        MapperRef::Field(f) if before.lookup(&path).is_none() => f.copy_to.iter().any(|t| matches!(before.lookup(t), Some(MapperRef::Field(_)))),
        _ => false,
    });
    if copies_into_mapped {
        return Ok(Some(CHANGES.into()));
    }
    let table = |idx: &IndexMeta| -> EsResult<crate::engine::fields::FieldTable> {
        let analysis = Arc::new(cluster.index_analysis(st, idx)?);
        crate::engine::fields::FieldTable::build(idx.mapping.clone(), analysis, &idx.mapping_ctx(), &crate::engine::fields::Numbers::default(), &crate::engine::similarities(idx))
    };
    let (t0, t1) = (table(was)?, table(now)?);
    let reads = |t: &crate::engine::fields::FieldTable, n: &str| t.get(n).map(|f| f.name.clone()).or_else(|| t.keyed(n).map(|f| f.name.clone()));
    // Every name a field answered to.
    if t0.fields.keys().chain(t0.aliases.keys()).any(|n| reads(&t0, n) != reads(&t1, n)) {
        return Ok(Some(CHANGES.into()));
    }
    // A runtime field's name, old or new (a composite's sub-fields too): the same indexed
    // field under it as before, or none.
    let runtime_names = |m: &Mapping| -> Vec<String> {
        m.runtime
            .iter()
            .flat_map(|(key, rf)| {
                let subs = rf.params.get("fields").and_then(crate::json::Value::as_object).filter(|_| rf.ty == "composite");
                std::iter::once(key.clone()).chain(subs.into_iter().flat_map(|s| s.keys()).map(move |sub| format!("{key}.{sub}"))).collect::<Vec<_>>()
            })
            .collect()
    };
    let (runtime0, runtime1) = (runtime_names(before), runtime_names(after));
    if !runtime1.iter().all(|n| reads(&t0, n) == reads(&t1, n) && (before.runtime_answers(n) || reads(&t0, n).is_none())) {
        return Ok(Some(CHANGES.into()));
    }
    // What the restrictions reaching the index name.
    let named = super::named::reaching(cluster, st, was, callers);
    if let Some(what) = &named.every {
        return Ok(Some(format!(
            "adds fields to the mapping, and a document restriction that reaches the index holds {what}, whose fields can't be listed: under it a document maps a field only for a writer that reads every document of the index"
        )));
    }
    // What a name reaches in a mapping: the field it reads, and every field, alias, object
    // and runtime field under it or that it matches as a pattern.
    let reached = |t: &crate::engine::fields::FieldTable, runtime: &[String], name: &str| -> std::collections::BTreeSet<String> {
        let under = format!("{name}.");
        let pattern = name.contains('*');
        let hit = |k: &str| k == name || k.starts_with(&under) || (pattern && crate::xcontent::filter::glob_match(name, k));
        let mut out: std::collections::BTreeSet<String> = t.fields.keys().chain(t.aliases.keys()).chain(t.objects.keys()).filter(|k| hit(k)).cloned().collect();
        out.extend(runtime.iter().filter(|k| hit(k)).map(|k| format!("runtime {k}")));
        out.extend(reads(t, name).map(|f| format!("reads {f}")));
        out
    };
    for (name, literals) in &named.names {
        let (r0, r1) = (reached(&t0, &runtime0, name), reached(&t1, &runtime1, name));
        if r0 == r1 {
            continue;
        }
        // The one mapping that passes: nothing answered to the name, and now the field the
        // index makes of the restriction's own literal does, with its multi-fields and
        // nothing else, where it takes no pass-through leaf's bare name.
        let under = format!("{name}.");
        let as_its_literals_say = literals.as_ref().is_some_and(|l| {
            r0.is_empty()
                && matches!((after.lookup(name), literal_mapper(was, name, l)), (Some(MapperRef::Field(f)), Some(want)) if *f == want)
                && r1.iter().all(|k| k == name || k.starts_with(&under) || *k == format!("reads {name}"))
                && !shadows_a_bare_name(after, name)
                && parents_as_the_index_makes(was, before, after, name, l)
        });
        if !as_its_literals_say {
            let new = r1.difference(&r0).next().cloned().unwrap_or_else(|| name.clone());
            return Ok(Some(format!(
                "maps [{}], and a document restriction that reaches the index names [{name}]: a field a restriction names gets its type from a caller that reads every document of the index (or from the restriction itself: a name used only as a string of a term or terms query is mapped as the index maps that string)",
                new.strip_prefix("runtime ").or(new.strip_prefix("reads ")).unwrap_or(&new)
            )));
        }
    }
    Ok(None)
}

/// What the index's own dynamic rules (its dynamic templates, date and numeric detection)
/// make of `path` for the string `literal`: the mapper an operator's first document with
/// that value would have added. `None` when they make no field of it (the mapping isn't
/// dynamic there, or the path is under something that takes no such value).
fn as_the_index_maps(idx: &IndexMeta, path: &str, literal: &str) -> Option<crate::mapping::FieldMapper> {
    use crate::json::{Map, Value};
    // `{"a": {"b": literal}}` for `a.b`.
    let doc = path.rsplit('.').fold(Value::from(literal), |v, part| Value::Obj(Map::from_iter([(part.to_string(), v)])));
    let update = crate::document::parse_document(&idx.mapping, &idx.mapping_ctx(), &doc, None, None).ok()?.dynamic_update?;
    match update.lookup(path)? {
        crate::mapping::MapperRef::Field(f) => Some(f.clone()),
        _ => None,
    }
}

/// The one mapper a writer under a restriction may give `path`: the one every literal the
/// restrictions compare it to gets from the index ([`as_the_index_maps`]). `None` (the
/// document is refused) when the literals disagree (`"2026-01-01"` is a date, `"x"` text),
/// or when the mapper copies its values elsewhere.
fn literal_mapper(idx: &IndexMeta, path: &str, literals: &std::collections::BTreeSet<String>) -> Option<crate::mapping::FieldMapper> {
    let mut made = literals.iter().map(|l| as_the_index_maps(idx, path, l));
    let first = made.next()??;
    (first.copy_to.is_empty() && made.all(|m| m.as_ref() == Some(&first))).then_some(first)
}

/// Whether every object the update adds on the way to `name` is the one the index's own
/// rules make for a document that carries `name` (each compared without its children). A
/// write's own named dynamic template (a bulk item's `dynamic_templates`) is taken for any
/// path, an object's too, whatever its `match` says: it would make the parent `nested`, and
/// a `term` outside a `nested` query matches no nested document, so a `must_not` on the
/// field would hide nothing (review 4 of #2796, M2).
fn parents_as_the_index_makes(was: &IndexMeta, before: &crate::mapping::Mapping, after: &crate::mapping::Mapping, name: &str, literals: &std::collections::BTreeSet<String>) -> bool {
    use crate::json::{Map, Value};
    use crate::mapping::{MapperRef, ObjectMapper};
    let above = |p: &str| name.strip_prefix(p).is_some_and(|rest| rest.starts_with('.'));
    let own = |o: &ObjectMapper| {
        let mut o = o.clone();
        o.children.clear();
        o
    };
    let added: Vec<(String, ObjectMapper)> = after.field_paths().into_iter().filter_map(|(p, m)| match m {
        MapperRef::Object(o) if before.lookup(&p).is_none() && above(&p) => Some((p, own(o))),
        _ => None,
    }).collect();
    if added.is_empty() {
        return true;
    }
    let Some(literal) = literals.iter().next() else { return false };
    let doc = name.rsplit('.').fold(Value::from(literal.as_str()), |v, part| Value::Obj(Map::from_iter([(part.to_string(), v)])));
    let Some(update) = crate::document::parse_document(&was.mapping, &was.mapping_ctx(), &doc, None, None).ok().and_then(|p| p.dynamic_update) else { return false };
    added.iter().all(|(p, o)| matches!(update.lookup(p), Some(MapperRef::Object(want)) if own(want) == *o))
}

/// Whether a field at `name` would answer a bare name before a pass-through object's leaf
/// does: the mapping has pass-through objects and `name` is under none of them. A field
/// answers its own path first, so an operator's later `attributes.owner` would never answer
/// `owner` again.
fn shadows_a_bare_name(m: &crate::mapping::Mapping, name: &str) -> bool {
    let passes = m.passthrough_containers();
    !passes.is_empty() && !passes.iter().any(|(_, p)| name.starts_with(&format!("{p}.")))
}

/// A document's dynamic mapping update as its writer may make it
/// ([`crate::write::apply_dynamic_update`]). For a writer under a document restriction on
/// the index, a new field that restrictions reaching the index name **only as a string of a
/// `term` or `terms`** gets the mapper the index's own dynamic rules make of that string
/// ([`literal_mapper`]), whatever the document's value would have made it: what an
/// operator's first document with the restriction's value would have added. So the field is
/// the same whoever writes first, `text` with a `keyword` sub-field by default, the
/// operator's dynamic template where one matches, a `date` where the literal is one and the
/// index detects dates. That is Elasticsearch's shared index (a `set_security_user`
/// pipeline, a role query on the field it sets, the readers' own first documents). Every
/// other field a restriction names is refused by [`only_adds`], which checks this one too.
/// For any other writer the update is returned as it is.
///
/// With it, for a writer under a restriction: the paths mapped this way (`None` for any
/// other writer). Every other field such a writer's document maps is recorded as typed by
/// it ([`typed_now`], [`IndexMeta::typed_by_restricted`]).
pub fn typed_by_its_literals(cluster: &Cluster, st: &Arc<ClusterState>, idx: &IndexMeta, mut update: crate::mapping::Mapping) -> (crate::mapping::Mapping, Option<std::collections::BTreeSet<String>>) {
    use crate::mapping::{FieldMapper, Mapper, ObjectMapper};
    let Some(chain) = CALLERS.try_with(Arc::clone).ok().filter(|c| !c.is_empty()) else { return (update, None) };
    let callers: Vec<ReadSecurity> = chain.iter().filter_map(|l| ReadSecurity::of_principal(cluster, st.clone(), &l.principal, &l.action)).collect();
    let reach = super::named::reach(st, idx);
    if !callers.iter().any(|c| restricted_on(c, &reach)) {
        return (update, None);
    }
    let named = super::named::reaching(cluster, st, idx, &callers);
    if named.every.is_some() {
        return (update, Some(Default::default()));
    }
    let by_literal = std::cell::RefCell::new(std::collections::BTreeSet::new());
    fn walk(o: &mut ObjectMapper, prefix: &str, typed: &dyn Fn(&str) -> Option<FieldMapper>) {
        for (k, child) in o.children.iter_mut() {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            match child {
                Mapper::Object(inner) => crate::stack::maybe_grow(|| walk(inner, &path, typed)),
                Mapper::Field(_) => {
                    if let Some(f) = typed(&path) {
                        *child = Mapper::Field(f);
                    }
                }
                Mapper::Alias(_) => {}
            }
        }
    }
    walk(&mut update.root, "", &|path| {
        let typed = named.names.get(path).and_then(|l| l.as_ref()).filter(|_| idx.mapping.lookup(path).is_none()).and_then(|l| literal_mapper(idx, path, l));
        // Off the record only when the restrictions no caller under one writes (the roles,
        // the alias filters) make this mapper by themselves. A literal that only an API key's
        // descriptor or a caller's own query holds still types the field, one rule for
        // every reader, but its writer may have written it: the field is recorded. Mappers
        // are compared, not sources, so a key that names an operator's field the same way
        // puts nothing on the record.
        let theirs = named.by_operators.get(path).and_then(|l| l.as_ref()).and_then(|l| literal_mapper(idx, path, l));
        if typed.is_some() && theirs == typed {
            by_literal.borrow_mut().insert(path.to_string());
        }
        typed
    });
    (update, Some(by_literal.into_inner()))
}

/// The fields and runtime fields `after` has and `before` hadn't, but the ones mapped as a
/// restriction's literal says (`by_literal`, with their multi-fields): what a restricted
/// writer's document gave a type by its own value ([`IndexMeta::typed_by_restricted`]). No
/// restriction named them when they were mapped, or the document would have been refused;
/// one that names them later (a role made after, an alias added after, a key that isn't in
/// the state) reads nothing of them until a caller that reads every document states their
/// type ([`stated`]).
pub fn typed_now(before: &crate::mapping::Mapping, after: &crate::mapping::Mapping, by_literal: &std::collections::BTreeSet<String>) -> Vec<String> {
    let literal = |p: &str| by_literal.iter().any(|l| p == l || p.strip_prefix(l.as_str()).is_some_and(|rest| rest.starts_with('.')));
    let fields = after.field_paths().into_iter().filter(|(p, m)| matches!(m, crate::mapping::MapperRef::Field(_)) && before.lookup(p).is_none() && !literal(p)).map(|(p, _)| p);
    let runtime = after.runtime.keys().filter(|k| !before.runtime.contains_key(*k)).cloned();
    fields.chain(runtime).collect()
}

/// The field paths a mapping update's body states the type of: each field under
/// `properties` (an object's own are its leaves'), and each runtime field. A path
/// [`IndexMeta::typed_by_restricted`] holds is taken off it when the body states it, or the
/// field it is a multi-field of.
pub fn stated(body: &crate::json::Map) -> std::collections::BTreeSet<String> {
    fn walk(props: &crate::json::Map, prefix: &str, out: &mut std::collections::BTreeSet<String>) {
        for (k, v) in props {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            let ty = v.get("type").and_then(crate::json::Value::as_str);
            if ty.is_some_and(|t| !matches!(t, "object" | "nested" | "passthrough")) {
                out.insert(path.clone());
            }
            if let Some(inner) = v.get("properties").and_then(crate::json::Value::as_object) {
                crate::stack::maybe_grow(|| walk(inner, &path, out));
            }
        }
    }
    let mut out = std::collections::BTreeSet::new();
    if let Some(props) = body.get("properties").and_then(crate::json::Value::as_object) {
        walk(props, "", &mut out);
    }
    out.extend(body.get("runtime").and_then(crate::json::Value::as_object).into_iter().flat_map(|r| r.keys().cloned()));
    out
}

/// Whether `stated` (a mapping update's: [`stated`]) covers `path`: the path itself, or the
/// field it is a multi-field of.
pub fn states(stated: &std::collections::BTreeSet<String>, path: &str) -> bool {
    stated.iter().any(|s| path == s || path.strip_prefix(s.as_str()).is_some_and(|rest| rest.starts_with('.')))
}

/// Runs a change that was asked for before this request and only happens now: a data
/// stream's lazy rollover, which the next write performs. Only a caller the check lets
/// through sets the flag ([`stream_moved`]), and the index it makes is its templates', so the
/// request's callers are not who it is made for.
pub async fn asked_before<F: std::future::Future>(f: F) -> F::Output {
    CALLERS.scope(Arc::new(Vec::new()), f).await
}

/// Where the one-time seed of [`IndexMeta::typed_by_restricted`] says it ran.
pub const SEED: (&str, &str) = ("roll.dls", "keyword_seed");

/// Marks, once for a cluster, the fields that #2838's keyword exception may have typed while
/// it was live (roll.sh: 00:46 to 03:44 UTC on 2026-12-16): a writer under a restriction
/// that sent the first document made such a field a plain `keyword`, where an operator's
/// first document makes it what the index's dynamic rules say, and the restriction then read
/// values it hides otherwise (review 3 of #2796, H1). Nothing records who mapped a field,
/// so this goes by what such a field must look like. A field is marked when
///
/// - a restriction reaching the index names it only as a string of a `term` or `terms`;
/// - it is a plain `keyword` (no parameter, no multi-field);
/// - the index's own dynamic rules map the restriction's string another way
///   ([`as_the_index_maps`]), on an index with no `ignore_above` of its own;
/// - the index's mapping changed after it was made (`mapping_version > 1`), and its
///   templates alone don't make the field;
/// - a writer under a restriction on the index is known: a role that reaches it with a
///   query and lets its holder map fields by writing, or a native user or API key that does.
///
/// A restriction naming a marked field matches nothing until a caller that reads every
/// document puts the field's mapping again. It answers the fields it marked, each as its
/// index's uuid and its path, for the node's log.
pub async fn seed_typed_by_restricted(cluster: &Cluster) -> EsResult<Vec<(String, String)>> {
    let st = cluster.state();
    if st.metadata.xpack.get(SEED.0, SEED.1).is_some() {
        return Ok(Vec::new());
    }
    let marked = keyword_typed(cluster, &st, None);
    cluster
        .update(move |st| {
            if st.metadata.xpack.get(SEED.0, SEED.1).is_some() {
                return Ok(Vec::new());
            }
            let mut done = Vec::new();
            for (name, uuid, path) in &marked {
                let Some(idx) = st.metadata.indices.get(name).filter(|i| i.uuid == *uuid && matches!(i.mapping.lookup(path), Some(crate::mapping::MapperRef::Field(_)))).cloned() else { continue };
                let mut ni = (*idx).clone();
                if ni.typed_by_restricted.insert(path.clone()) {
                    // With the mapping's version: a follower copies the record when it moves.
                    ni.mapping_version += 1;
                    ni.version += 1;
                    st.metadata.indices.insert(name.clone(), Arc::new(ni));
                    done.push((uuid.clone(), path.clone()));
                }
            }
            let at = crate::time::now_millis();
            crate::xpack::store::family_mut(st, SEED.0).insert(SEED.1.to_string(), crate::obj! { "at" => at, "marked" => done.len() as i64 });
            Ok(done)
        })
        .await
}

/// The seed for indices a restore brings back from a snapshot taken before the cluster's
/// seed ran (`snapshot_ms` before the marker's time): they come back as the snapshot has
/// them, with the keyword exception's fields and no mark, and the cluster's seed runs once.
/// Called in the restore's own update, on the state with the restored indices in it; marks
/// by the same conditions and answers what it marked (index uuid, field path). Nothing when
/// the cluster's seed hasn't run: it will, on the next load, over these too.
///
/// `restored`: each index's name now and its name in the snapshot. A restore under another
/// name is asked whether a writer under a restriction is known under either: the writers'
/// role names the old one.
pub fn seed_restored(cluster: &Cluster, st: &mut ClusterState, restored: &[(String, String)], snapshot_ms: i64) -> Vec<(String, String)> {
    let seeded_at = st.metadata.xpack.get(SEED.0, SEED.1).and_then(|m| m.get("at")).and_then(crate::json::Value::as_i64);
    if restored.is_empty() || seeded_at.is_none_or(|at| snapshot_ms >= at) {
        return Vec::new();
    }
    let only: BTreeMap<&str, &str> = restored.iter().map(|(now, was)| (now.as_str(), was.as_str())).collect();
    let marked = keyword_typed(cluster, &Arc::new(st.clone()), Some(&only));
    let mut done = Vec::new();
    for (name, uuid, path) in marked {
        let Some(idx) = st.metadata.indices.get(&name).cloned() else { continue };
        let mut ni = (*idx).clone();
        if ni.typed_by_restricted.insert(path.clone()) {
            ni.mapping_version += 1;
            ni.version += 1;
            st.metadata.indices.insert(name, Arc::new(ni));
            done.push((uuid, path));
        }
    }
    done
}

/// The fields [`seed_typed_by_restricted`] marks in `st` (of the indices `only` names, or
/// all): index name, uuid, path.
///
/// `only` maps each such index to the name its restricted writers knew it by (a restore
/// under another name: its name in the snapshot).
fn keyword_typed(cluster: &Cluster, st: &Arc<ClusterState>, only: Option<&BTreeMap<&str, &str>>) -> Vec<(String, String, String)> {
    use crate::mapping::{Mapper, MapperRef, Mapping, ObjectMapper};
    /// `m` without the mapper at `path` (objects' keys may hold dots).
    fn without(m: &Mapping, path: &str) -> Mapping {
        fn remove(o: &mut ObjectMapper, rest: &str) -> bool {
            if o.children.remove(rest).is_some() {
                return true;
            }
            o.children.iter_mut().any(|(k, c)| match (c, rest.strip_prefix(k.as_str()).and_then(|r| r.strip_prefix('.'))) {
                (Mapper::Object(inner), Some(r)) => crate::stack::maybe_grow(|| remove(inner, r)),
                _ => false,
            })
        }
        let mut m = m.clone();
        remove(&mut m.root, path);
        m
    }
    const AUTO_PUT: &str = "indices:admin/mapping/auto_put";
    let file = super::file_roles(cluster);
    // Everyone the state can list, with what restricts them, worked out for the first index
    // that asks.
    let known = std::cell::OnceCell::new();
    let principals = || -> &Vec<(ReadSecurity, super::Effective)> {
        known.get_or_init(|| {
            let users = st.metadata.xpack.iter(super::users::USERS).map(|(_, u)| super::users::principal_of(u, "default_native", "native"));
            let now = crate::time::now_millis();
            let live = |k: &crate::json::Value| k.get("invalidated").and_then(crate::json::Value::as_bool) != Some(true) && k.get("expiration").and_then(crate::json::Value::as_i64).is_none_or(|t| t > now);
            let keys = st.metadata.xpack.iter(super::api_keys::KEYS).filter(|(_, k)| live(k)).map(|(id, k)| super::api_keys::principal_of(id, k));
            users.chain(keys).filter_map(|p| ReadSecurity::of_principal(cluster, st.clone(), &p, super::dls::READ).map(|r| (r, super::effective(&file, st, &p)))).collect()
        })
    };
    let restricted_writer = |idx: &IndexMeta| -> bool {
        // OpenSearch's roles are read for a user (their names and `dls` take its attributes):
        // not narrowed there.
        if st.metadata.dialect == crate::cluster::Dialect::OpenSearch {
            return true;
        }
        let reach = super::named::reach(st, idx);
        let by_one_role = st.metadata.xpack.iter(super::users::ROLES).map(|(_, d)| d).chain(file.values()).any(|d| {
            let p = super::privileges::Permission::of_descriptor(d);
            let restricts = p.indices.iter().any(|g| g.query.is_some() && g.names.iter().any(|n| reach.iter().any(|r| super::privileges::index_pattern_matches(n, r, g.raw))));
            restricts && reach.iter().any(|r| p.allows_index(AUTO_PUT, r, false))
        });
        by_one_role || principals().iter().any(|(reads, eff)| restricted_on(reads, &reach) && eff.allows_index(AUTO_PUT, &idx.name))
    };
    let mut out = Vec::new();
    for idx in st.metadata.indices.values().filter(|i| only.is_none_or(|o| o.contains_key(i.name.as_str()))) {
        let ctx = idx.mapping_ctx();
        if idx.mapping_version <= 1 || ctx.ignore_above != i32::MAX as i64 {
            continue;
        }
        let named = super::named::reaching(cluster, st, idx, &[]);
        let mut alone = None;
        let mut writer = None;
        for (name, literals) in named.names.iter().filter_map(|(n, l)| l.as_ref().map(|l| (n, l))) {
            let Some(MapperRef::Field(f)) = idx.mapping.lookup(name) else { continue };
            if f.ty != "keyword" || f.to_value(&ctx, false) != crate::obj! { "type" => "keyword" } {
                continue;
            }
            // As the index would map the restriction's strings, were the field not there.
            let mut bare = (**idx).clone();
            bare.mapping = Arc::new(without(&idx.mapping, name));
            let made: Vec<Option<crate::mapping::FieldMapper>> = literals.iter().map(|l| as_the_index_maps(&bare, name, l)).collect();
            if made.iter().all(|m| m.is_none() || m.as_ref() == Some(f)) {
                continue;
            }
            let alone = alone.get_or_insert_with(|| made_alone(st, st, idx));
            if alone.as_ref().is_some_and(|a| a.mapping.lookup(name).is_some()) {
                continue;
            }
            // Under its name, or the one it had where its writers wrote to it.
            let known = || {
                restricted_writer(idx)
                    || only.and_then(|o| o.get(idx.name.as_str())).filter(|was| **was != idx.name).is_some_and(|was| {
                        let mut as_it_was = (**idx).clone();
                        as_it_was.name = was.to_string();
                        restricted_writer(&as_it_was)
                    })
            };
            if !*writer.get_or_insert_with(known) {
                continue;
            }
            out.push((idx.name.clone(), idx.uuid.clone(), name.clone()));
        }
    }
    out
}

/// Whether `caller` reads an index reached by one of `names` under a document restriction:
/// by any of the reads one is asked for.
fn restricted_on(caller: &ReadSecurity, names: &[String]) -> bool {
    names.iter().any(|n| super::RESTRICTED_READS.iter().any(|a| caller.hides_documents(a, n)))
}

/// The check of [`crate::Cluster::update`], on the state it is about to commit: refused when
/// it moves what restrictions on an index can read and a caller in the request's chain reads
/// that index under one. What moved for every index at once (a template, a pipeline) is
/// refused for a caller with a role query on any index.
pub fn check(cluster: &Cluster, prev: &Arc<ClusterState>, next: &ClusterState) -> EsResult<()> {
    let Some(chain) = CALLERS.try_with(Arc::clone).ok().filter(|c| !c.is_empty()) else { return Ok(()) };
    // Each caller's read restrictions, worked out when the first thing that changed asks.
    let known = std::cell::OnceCell::new();
    let callers = || -> &Vec<ReadSecurity> { known.get_or_init(|| chain.iter().filter_map(|l| ReadSecurity::of_principal(cluster, prev.clone(), &l.principal, &l.action)).collect()) };
    let document = DOCUMENT.try_with(|_| ()).is_ok();
    // Why a document's added fields were refused, for the refusal's words.
    let why = std::cell::RefCell::new(None::<String>);
    let moves = Moves::between(
        prev,
        next,
        &|names| callers().iter().any(|c| restricted_on(c, names)),
        &|made| made_alone(prev, next, made),
        // A failure to tell is a refusal.
        &|was, now| {
            document
                && match only_adds(cluster, prev, was, now, callers()) {
                    Ok(None) => true,
                    Ok(Some(what)) => {
                        *why.borrow_mut() = Some(what);
                        false
                    }
                    Err(_) => false,
                }
        },
    );
    if moves.is_empty() {
        return Ok(());
    }
    let callers = callers();
    // Under a restriction somewhere: by a role query, or bounded by the filtered aliases of
    // an index there is.
    let somewhere = |c: &ReadSecurity| {
        c.restricts_documents_somewhere()
            || prev.metadata.indices.values().any(|i| {
                let names: Vec<String> = std::iter::once(i.name.clone()).chain(i.aliases.keys().cloned()).collect();
                restricted_on(c, &names)
            })
    };
    if let Some(what) = &moves.everywhere
        && callers.iter().any(somewhere)
    {
        return Err(EsError::security(
            403,
            format!("this request {what}, and a caller it is made for reads documents under a document restriction (a role's query): {RULE}"),
        ));
    }
    match moves.indices.iter().find(|(names, _)| callers.iter().any(|c| restricted_on(c, names))) {
        Some((names, what)) => Err(EsError::security(
            403,
            format!("this request {} on [{}], whose documents a caller it is made for reads under a document restriction (a role's query, a filtered alias): {RULE}", why.borrow().as_deref().filter(|_| what.starts_with(MAPPING)).unwrap_or(what), names.first().map(String::as_str).unwrap_or_default()),
        )),
        None => Ok(()),
    }
}

/// How the refusal of a mapping change starts ([`index_moved`]).
const MAPPING: &str = "changes the mapping";

const RULE: &str = "what a restriction can read (a mapping, a setting its queries or its documents' indexing read, an alias, a template, a pipeline) is changed only by a caller that reads every document of the index";

/// A fingerprint of everything restrictions on `index` can read in `st` (a digest, hex): the
/// same parts [`Moves::between`] compares. For tests, and for whoever wants to see whether
/// what an index's restrictions rest on changed.
pub fn fingerprint(st: &ClusterState, index: &str) -> String {
    use roll_crypto::sha2::Digest as _;
    let md = &st.metadata;
    let mut text = String::new();
    if let Some(i) = md.indices.get(index) {
        text.push_str(&format!("{:?}|{:?}|{:?}|{}|{:?}", i.mapping, read_settings(&i.settings), i.aliases.iter().map(|(n, a)| (n, alias_read(a))).collect::<Vec<_>>(), i.system, i.typed_by_restricted));
    }
    if let Some(ds) = md.data_streams.values().find(|d| d.contains(index)) {
        text.push_str(&format!("|{}|{:?}|{:?}|{:?}", ds.name, ds.mappings, read_settings(&ds.settings), ds.lifecycle));
        text.push_str(&format!("|{:?}", md.data_stream_aliases.iter().filter(|(_, a)| a.data_streams.contains(&ds.name)).map(|(n, a)| (n, stream_alias_read(a))).collect::<Vec<_>>()));
    }
    for (family, keys) in LIFECYCLE_STEPS {
        text.push_str(&format!("|{:?}", md.xpack.get(family, index).map(|r| keys.iter().map(|k| r.get(k)).collect::<Vec<_>>())));
    }
    text.push_str(&format!("|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}", md.index_templates, md.component_templates, md.templates, md.pipelines, md.scripts, md.synonyms, md.persistent, md.transient));
    for f in md.xpack.family_names().filter(|f| !inert_family(f)) {
        text.push_str(&format!("|{f}={:?}", md.xpack.family(f).filter(|f| !f.is_empty())));
    }
    roll_crypto::sha2::Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An x-pack family is in the fingerprint unless it is named inert, one nobody listed too.
    #[test]
    fn a_family_is_read_unless_listed() {
        for read in ["enrich.policy", "enrich.built_from", "ml.trained_model", "ml.model_alias", "os_ml.model", "os_ml.connector", "os_ml.model_group", "inference", "inference_secret", "query_rules", "ingest.geoip_database", "ism.policy", "ilm.policy", "streams", "a.family_added_next_year"] {
            assert!(!inert_family(read), "{read}");
        }
        for inert in ["security.api_key", "security.role", "watcher.watch", "transform", "connector", "connector.sync_job", "ml.job", "ilm.step", "ilm.state", "ism.managed", "os_ml.task", "esql.view"] {
            assert!(inert_family(inert), "{inert}");
        }
    }

    /// The table of decisions says what the check does: a family listed inert is outside the
    /// fingerprint, one listed read or denied is in it. And it is sorted, each name once.
    #[test]
    fn the_families_table_says_what_the_check_does() {
        for (family, class) in FAMILIES {
            assert_eq!(inert_family(family), *class == FamilyClass::Inert, "[{family}] is listed {class:?} in FAMILIES, and INERT_FAMILIES says otherwise: make the two agree");
        }
        assert!(FAMILIES.windows(2).all(|w| w[0].0 < w[1].0), "FAMILIES is sorted by name, each name once");
        assert_eq!(family_class("made.up"), None);
    }

    /// The inert settings are operational ones: nothing a query or a document's indexing reads
    /// is among them, and a setting nobody listed is read.
    #[test]
    fn a_setting_is_read_unless_listed() {
        for read in [
            "index.query.default_field",
            "index.query_string.lenient",
            "index.analysis.analyzer.default_search.type",
            "index.default_pipeline",
            "index.final_pipeline",
            "index.mode",
            "index.sort.field",
            "index.mapping.total_fields.limit",
            "index.mapping.ignore_malformed",
            "index.max_terms_count",
            "index.max_regex_length",
            "index.max_result_window",
            "index.routing_path",
            "index.similarity.default.type",
            "index.search.default_pipeline",
            "index.lifecycle.name",
            "index.a_setting_added_next_year",
        ] {
            assert!(reads_setting(read), "{read}");
        }
        for inert in ["index.number_of_replicas", "index.refresh_interval", "index.blocks.write", "index.routing.allocation.include._tier_preference", "index.creation_date", "index.uuid", "index.version.created"] {
            assert!(!reads_setting(inert), "{inert}");
        }
    }
}
