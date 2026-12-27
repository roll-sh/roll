//! `GET|POST [<index>]/_field_caps`: the capabilities of fields across indices, from their
//! mappings (`FieldCapabilitiesFetcher` per index, `FieldCapabilitiesResponse` merging).
//!
//! Per index, every field is reported with the type family Elasticsearch reports
//! (`constant_keyword` and `wildcard` are `keyword`, `match_only_text` is `text`, …), whether it
//! is searchable (indexed, or queryable through doc values) and aggregatable (doc values, or
//! field data), its `meta` and its time series role; objects and the metadata fields are
//! included, and the parent objects of every matched field are added (unless `-parent`). Then
//! the indices merge per field and type: a type found in only some indices lists them, and
//! disagreements are listed as `non_searchable_indices` and the like.
//!
//! `include_empty_fields=false` keeps only fields with values; until the engine reports field
//! presence no field has any.
//!
//! Fields come out in the bucket order of the `HashMap` Elasticsearch collects them in; fields
//! sharing a bucket may come out in a different order than Elasticsearch's, whose tie order
//! follows several intermediate hash collections.

use crate::error::{EsError, EsResult};
use crate::json::locate::{Target, locate};
use crate::json::{Map, Value};
use crate::mapping::{FieldMapper, Mapping, MappingCtx, MapperRef};
use crate::meta::IndexMeta;
use crate::meta::index_mode::IndexMode;
use crate::meta::resolve::IndicesOptions;
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xcontent::filter::glob_match;
use std::collections::{BTreeMap, BTreeSet};

/// One field's capabilities in one index.
#[derive(Clone, Debug, PartialEq)]
struct Cap {
    ty: String,
    metadata: bool,
    searchable: bool,
    aggregatable: bool,
    /// An object or nested parent (removed by `-parent`).
    parent: bool,
    /// Inside a nested object (removed by `-nested`).
    nested: bool,
    /// A multi-field (removed by `-multifield`).
    multi: bool,
    dimension: bool,
    metric: Option<String>,
    meta: BTreeMap<String, String>,
    /// A field whose values an inference endpoint embeds (`semantic_text`).
    inference: bool,
}

impl Cap {
    fn new(ty: &str, searchable: bool, aggregatable: bool) -> Cap {
        Cap {
            ty: ty.to_string(),
            metadata: false,
            searchable,
            aggregatable,
            parent: false,
            nested: false,
            multi: false,
            dimension: false,
            metric: None,
            meta: BTreeMap::new(),
            inference: false,
        }
    }
}

/// Metadata fields every index reports: name, type, searchable, aggregatable.
const METADATA: &[(&str, &str, bool, bool)] = &[
    ("_ignored_source", "_ignored_source", false, false),
    ("_feature", "_feature", false, false),
    ("_ignored", "_ignored", true, true),
    ("_version", "_version", false, true),
    ("_routing", "_routing", true, false),
    ("_doc_count", "integer", false, false),
    ("_inference_fields", "_inference_fields", false, false),
    ("_tier", "keyword", true, true),
    ("_seq_no", "_seq_no", true, true),
    ("_source", "_source", false, false),
    ("_id", "_id", true, false),
    ("_index", "_index", true, true),
    ("_data_stream_timestamp", "_data_stream_timestamp", false, false),
    ("_index_mode", "_index_mode", true, true),
    ("_nested_path", "_nested_path", true, false),
    ("_field_names", "_field_names", true, false),
];

/// OpenSearch's metadata fields (no `_tier`, `_index_mode` or inference fields; `_doc_count`
/// is a `long`, `_ignored` and `_version` don't aggregate, `_id` does).
const OS_METADATA: &[(&str, &str, bool, bool)] = &[
    ("_routing", "_routing", true, false),
    ("_doc_count", "long", false, false),
    ("_index", "_index", true, true),
    ("_feature", "_feature", false, false),
    ("_ignored", "_ignored", true, false),
    ("_seq_no", "_seq_no", true, true),
    ("_nested_path", "_nested_path", true, false),
    ("_field_names", "_field_names", true, false),
    ("_data_stream_timestamp", "_data_stream_timestamp", false, false),
    ("_source", "_source", false, false),
    ("_id", "_id", true, true),
    ("_version", "_version", false, false),
];

/// The family type field caps report for a mapper type.
fn family(ty: &str) -> &str {
    match ty {
        "constant_keyword" | "wildcard" => "keyword",
        "match_only_text" | "pattern_text" | "semantic_text" => "text",
        "token_count" => "integer",
        other => other,
    }
}

/// Searchable and aggregatable for a concrete field.
fn flags(f: &FieldMapper, ctx: &MappingCtx) -> (bool, bool) {
    let index = |d: bool| if f.def().param_index("index").is_some() { f.bool_param("index", ctx) } else { d };
    let dv = |d: bool| if f.def().param_index("doc_values").is_some() { f.bool_param("doc_values", ctx) } else { d };
    match f.ty {
        "text" | "annotated_text" => (index(true), f.bool_param("fielddata", ctx)),
        "match_only_text" | "search_as_you_type" | "completion" | "rank_feature" | "rank_features" | "sparse_vector" => (true, false),
        "pattern_text" => (true, false),
        "dense_vector" => (index(true), false),
        "binary" => (false, dv(false)),
        "percolator" | "rank_vectors" => (false, false),
        "histogram" | "exponential_histogram" | "tdigest" => (false, true),
        "constant_keyword" | "wildcard" | "flattened" | "join" | "aggregate_metric_double" | "counted_keyword" | "shape" | "point" | "geo_shape"
        | "version" => (true, true),
        _ => {
            let (i, d) = (index(true), dv(true));
            // Elasticsearch queries unindexed fields through their doc values; OpenSearch
            // reports only indexed fields as searchable.
            let searchable = if ctx.dialect == crate::cluster::Dialect::OpenSearch { i } else { i || d };
            (searchable, d)
        }
    }
}

/// Every field of one index with its capabilities, in mapping path order.
fn index_fields(idx: &IndexMeta, runtime_request: &Map) -> Vec<(String, Cap)> {
    let mode = IndexMode::of(&idx.settings);
    let ctx = idx.mapping_ctx();
    let mapping: &Mapping = &idx.mapping;
    let mut out: Vec<(String, Cap)> = Vec::new();
    let os = ctx.opensearch();
    for (name, ty, s, a) in if os { OS_METADATA } else { METADATA } {
        // `_routing` and `_id` aggregate when kept in doc values.
        let a = match *name {
            _ if os => *a,
            "_routing" => mapping.routing_doc_values.unwrap_or(ctx.columnar.is_some()),
            "_id" => mapping.id_mode.as_deref() == Some("columnar") || (mapping.id_mode.is_none() && ctx.columnar.is_some()),
            _ => *a,
        };
        let mut c = Cap::new(ty, *s, a);
        c.metadata = true;
        out.push((name.to_string(), c));
    }
    if mode == IndexMode::TimeSeries {
        for (name, s, a) in [("_tsid", false, true), ("_ts_routing_hash", true, true)] {
            let mut c = Cap::new(name, s, a);
            c.metadata = true;
            out.push((name.to_string(), c));
        }
    }
    let paths = mapping.field_paths();
    let nested_paths: Vec<&String> = paths.iter().filter(|(_, m)| matches!(m, MapperRef::Object(o) if o.is_nested())).map(|(p, _)| p).collect();
    let in_nested = |p: &str| nested_paths.iter().any(|n| p.starts_with(&format!("{n}.")));
    let disabled: Vec<&String> = paths.iter().filter(|(_, m)| matches!(m, MapperRef::Object(o) if !o.is_enabled())).map(|(p, _)| p).collect();
    for (path, m) in &paths {
        if disabled.iter().any(|d| path == *d || path.starts_with(&format!("{d}."))) {
            continue;
        }
        let multi = path.rsplit_once('.').is_some_and(|(parent, _)| matches!(mapping.lookup(parent), Some(MapperRef::Field(_))));
        let mut cap = match m {
            MapperRef::Object(o) => {
                let mut c = Cap::new(if o.is_nested() { "nested" } else { "object" }, false, false);
                c.parent = true;
                c
            }
            MapperRef::Alias(a) => match mapping.lookup(&a.path) {
                Some(MapperRef::Field(f)) => {
                    let (s, ag) = flags(f, &ctx);
                    Cap::new(family(f.ty), s, ag)
                }
                _ => continue,
            },
            MapperRef::Field(f) => {
                let (s, ag) = if f.ty == "semantic_text" { (true, false) } else { flags(f, &ctx) };
                let mut c = Cap::new(family(f.ty), s, ag);
                c.inference = f.ty == "semantic_text";
                if let Some(Value::Obj(meta)) = f.raw("meta") {
                    for (k, v) in meta {
                        c.meta.insert(k.clone(), v.to_es_string());
                    }
                }
                if mode == IndexMode::TimeSeries {
                    // A flattened field is a dimension when some of its keys are
                    // (`FlattenedFieldMapper.isDimension`).
                    c.dimension = f.bool_param("time_series_dimension", &ctx) || f.raw("time_series_dimensions").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
                    c.metric = f.raw("time_series_metric").and_then(Value::as_str).map(str::to_string);
                }
                c
            }
        };
        // `-nested` drops nested objects and everything inside them.
        cap.nested = in_nested(path) || matches!(m, MapperRef::Object(o) if o.is_nested());
        cap.multi = multi;
        out.push((path.clone(), cap.clone()));
        // Sub-fields some types add.
        if let MapperRef::Field(f) = m {
            let sub = |name: &str, ty: &str, s: bool, a: bool| {
                let mut c = Cap::new(ty, s, a);
                c.nested = cap.nested;
                (format!("{path}{name}"), c)
            };
            match f.ty {
                "search_as_you_type" => {
                    let max = f.raw("max_shingle_size").and_then(Value::as_i64).unwrap_or(3);
                    for n in 2..=max {
                        out.push(sub(&format!("._{n}gram"), "search_as_you_type", true, false));
                    }
                    out.push(sub("._index_prefix", "prefix", true, false));
                }
                "percolator" => {
                    out.push(sub(".extracted_terms", "keyword", true, false));
                    out.push(sub(".extraction_result", "keyword", true, false));
                    out.push(sub(".minimum_should_match_field", "integer", true, true));
                    out.push(sub(".query_builder_field", "binary", true, true));
                    out.push(sub(".range_field", "ip_range", true, false));
                }
                "pattern_text" => out.push(sub(".template_id", "keyword", true, true)),
                "counted_keyword" => out.push((format!("{path}_count"), Cap::new("binary", true, true))),
                "join" => {
                    if let Some(Value::Obj(rel)) = f.raw("relations") {
                        // `ParentJoinFieldMapper` keeps its parent id fields by name.
                        let mut parents: Vec<&String> = rel.keys().collect();
                        parents.sort();
                        for parent in parents {
                            out.push((format!("{path}#{parent}"), Cap::new("parent", true, true)));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    // Runtime fields (the request's win over the mapping's) shadow mapped ones.
    let mut runtime: Vec<(String, String, Option<Map>)> = Vec::new();
    for (name, rf) in &mapping.runtime {
        runtime.push((name.clone(), rf.ty.clone(), rf.params.get("fields").and_then(Value::as_object).cloned()));
    }
    for (name, def) in runtime_request {
        let ty = def.get("type").map(Value::to_es_string).unwrap_or_default();
        runtime.retain(|(n, _, _)| n != name);
        runtime.push((name.clone(), ty, def.get("fields").and_then(Value::as_object).cloned()));
    }
    for (name, ty, fields) in runtime {
        out.retain(|(p, _)| *p != name);
        if ty == "composite" {
            let mut c = Cap::new("object", false, false);
            c.parent = true;
            out.push((name.clone(), c));
            for (sub, def) in fields.unwrap_or_default() {
                let sty = def.get("type").map(Value::to_es_string).unwrap_or_default();
                let path = format!("{name}.{sub}");
                out.retain(|(p, _)| *p != path);
                out.push((path, Cap::new(&sty, true, true)));
            }
        } else {
            out.push((name, Cap::new(&ty, true, true)));
        }
    }
    // OpenSearch meets the mapped fields before the metadata fields, which decides the order
    // of fields sharing a bucket of its `HashMap`s.
    if os {
        out.sort_by_key(|(_, c)| c.metadata);
    }
    out
}

/// The `filters` parameter.
#[derive(Default)]
struct Filters {
    only_metadata: bool,
    no_metadata: bool,
    no_nested: bool,
    no_multifield: bool,
    no_parent: bool,
}

fn parse_filters(raw: Option<&str>) -> EsResult<Filters> {
    let mut f = Filters::default();
    for item in raw.unwrap_or("").split(',').filter(|s| !s.is_empty()) {
        match item {
            "+metadata" => f.only_metadata = true,
            "-metadata" => f.no_metadata = true,
            "-nested" => f.no_nested = true,
            "-multifield" => f.no_multifield = true,
            "-parent" => f.no_parent = true,
            other => return Err(EsError::illegal_argument(format!("Unknown field caps filter [{other}]"))),
        }
    }
    Ok(f)
}

/// The fields of one index the request selects, with their parents.
fn select(fields: Vec<(String, Cap)>, patterns: &[String], filters: &Filters, types: &[String]) -> Vec<(String, Cap)> {
    let matches = |name: &str| patterns.iter().any(|p| p == "*" || glob_match(p, name));
    let kept = |c: &Cap| {
        !(filters.only_metadata && !c.metadata)
            && !(filters.no_metadata && c.metadata)
            && !(filters.no_nested && c.nested)
            && !(filters.no_multifield && c.multi)
            && (types.is_empty() || types.contains(&c.ty))
    };
    let lookup: BTreeMap<&str, &Cap> = fields.iter().map(|(n, c)| (n.as_str(), c)).collect();
    let mut out: Vec<(String, Cap)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (name, cap) in &fields {
        if !matches(name) || !kept(cap) || (filters.no_parent && cap.parent) {
            continue;
        }
        if seen.insert(name.clone()) {
            out.push((name.clone(), cap.clone()));
        }
        if filters.no_parent || cap.metadata {
            continue;
        }
        // Parent objects of a matched field are reported too.
        let mut p = name.as_str();
        while let Some((parent, _)) = p.rsplit_once('.') {
            if let Some(pc) = lookup.get(parent).filter(|c| c.parent && kept(c))
                && seen.insert(parent.to_string())
            {
                out.push((parent.to_string(), (*pc).clone()));
            }
            p = parent;
        }
    }
    out
}

/// Whether an index can match `index_filter` (the coordinating `can_match` check): queries on
/// `_index`, `_index_mode` and `_tier` are decided from metadata, a query on a field the index
/// doesn't map matches nothing, and anything else may match (deciding it needs the data).
pub(crate) fn can_match(q: &Value, idx: &IndexMeta) -> bool {
    let Some((kind, body)) = q.as_object().and_then(|m| m.iter().next()) else { return true };
    let meta_value = |field: &str| -> Option<String> {
        match field {
            "_index" => Some(idx.name.clone()),
            "_index_mode" => Some(IndexMode::of(&idx.settings).name().to_string()),
            "_tier" => Some(
                idx.settings
                    .get("index.routing.allocation.include._tier_preference")
                    .and_then(|t| t.split(',').next())
                    .unwrap_or("data_content")
                    .to_string(),
            ),
            _ => None,
        }
    };
    let field_and_value = || -> Option<(String, Value)> {
        let (f, v) = body.as_object()?.iter().next()?;
        let v = match v {
            Value::Obj(m) => m.get("value").or_else(|| m.get("query")).cloned().unwrap_or(Value::Null),
            other => other.clone(),
        };
        Some((f.clone(), v))
    };
    let mapped = |f: &str| f.starts_with('_') || idx.mapping.lookup(f).is_some() || idx.mapping.runtime.contains_key(f);
    match kind.as_str() {
        "match_all" => true,
        "match_none" => false,
        "bool" => {
            let list = |k: &str| -> Vec<Value> {
                match body.get(k) {
                    Some(Value::Arr(a)) => a.clone(),
                    Some(v @ Value::Obj(_)) => vec![v.clone()],
                    _ => Vec::new(),
                }
            };
            let must = list("must").into_iter().chain(list("filter")).all(|c| can_match(&c, idx));
            let should = list("should");
            let min_should = body.get("minimum_should_match").and_then(Value::as_i64).unwrap_or(if list("must").is_empty() && list("filter").is_empty() { 1 } else { 0 });
            let should_ok = should.is_empty() || min_should == 0 || should.iter().filter(|c| can_match(c, idx)).count() as i64 >= min_should;
            // A must_not clause can only rule an index out when it surely matches everything.
            let must_not_all = list("must_not").iter().any(|c| matches!(c.as_object().and_then(|m| m.keys().next()).map(String::as_str), Some("match_all")));
            must && should_ok && !must_not_all
        }
        "term" | "match" | "match_phrase" => match field_and_value() {
            Some((f, v)) => match meta_value(&f) {
                Some(actual) => actual == v.to_es_string(),
                // Full-text queries don't rewrite to `match_none` on an unmapped field (their
                // builders have no such rewrite); term queries do.
                None => kind != "term" || mapped(&f),
            },
            None => true,
        },
        "terms" => match body.as_object().and_then(|m| m.iter().find(|(k, _)| k.as_str() != "boost")) {
            Some((f, Value::Arr(vals))) => match meta_value(f) {
                Some(actual) => vals.iter().any(|v| v.to_es_string() == actual),
                None => mapped(f),
            },
            _ => true,
        },
        "prefix" | "wildcard" => match field_and_value() {
            Some((f, v)) => match meta_value(&f) {
                Some(actual) => {
                    let pattern = v.to_es_string();
                    if kind == "prefix" { actual.starts_with(&pattern) } else { glob_match(&pattern, &actual) }
                }
                None => mapped(&f),
            },
            None => true,
        },
        "exists" => body.get("field").and_then(Value::as_str).is_none_or(mapped),
        "range" => body.as_object().and_then(|m| m.keys().next()).is_none_or(|f| mapped(f)),
        _ => true,
    }
}

/// The shards' `can_match` (`SearchService.canMatch`): an index whose every shard rewrites
/// the filter to match nothing is left out. Indices whose engine isn't loaded, or a filter
/// that doesn't convert, may match.
///
/// On the Elasticsearch dialect a shard decides as Elasticsearch's does
/// ([`rewrites_to_none`]), for a reader a role query hides documents from too: on the shard's
/// values, whoever may read the documents that hold them. A reader a rule of roll's own hides
/// documents from ([`ReadSecurity::own_rule_hides`]: an alias's filter, a browser or derived
/// key) never has an index left out. On the OpenSearch dialect the shard's own
/// rewrite decides (terms it doesn't hold, ranges outside a field's values), and an index some
/// documents of are hidden from the caller is never left out.
pub(crate) fn shards_can_match(ctx: &Ctx, st: &crate::meta::ClusterState, filter: &Value, idx: &IndexMeta) -> bool {
    use crate::xpack::security::dls::{READ, ReadSecurity};
    // `SearchService.canMatch` rewrites query builders: full-text queries have no rewrite to
    // `match_none`, whatever the shard holds.
    const FULL_TEXT: &[&str] = &["match", "match_phrase", "match_phrase_prefix", "match_bool_prefix", "multi_match", "combined_fields", "query_string", "simple_query_string"];
    if filter.as_object().and_then(|m| m.keys().next()).is_some_and(|k| FULL_TEXT.contains(&k.as_str())) {
        return true;
    }
    // Metadata-only fields (`_index_mode`, `_tier`) are decided by [`can_match`].
    let text = filter.to_json();
    if idx.is_closed() || text.contains("\"_index_mode\"") || text.contains("\"_tier\"") {
        return true;
    }
    let security = ReadSecurity::of(ctx);
    let elasticsearch = ctx.cluster.dialect == crate::cluster::Dialect::Elasticsearch;
    let bound_or_hidden = match elasticsearch {
        true => security.as_ref().is_some_and(|s| s.own_rule_hides(READ, &idx.name)),
        false => security.as_ref().is_some_and(|s| s.hides_documents(READ, &idx.name)),
    };
    if bound_or_hidden {
        return true;
    }
    let Ok((q, _)) = crate::query::parse_query(filter, None, &[]) else { return true };
    let Ok(engine) = ctx.cluster.engine.index(ctx.cluster, st, idx) else { return true };
    // On the fields the reader sees: rewritten on a hidden field's values, a range would say
    // where they end (the index is listed or not by the field's real bounds).
    let table = match security.as_ref().and_then(|s| s.fields(READ, &idx.name)) {
        Some(f) => std::sync::Arc::new(engine.table().restricted(&f)),
        None => engine.table(),
    };
    let hides_documents = security.as_ref().is_some_and(|s| s.role_queries(READ, &idx.name));
    engine.shards.iter().any(|s| {
        let searcher = s.shard.searcher();
        let qctx = crate::search::query::QueryCtx::new(ctx.cluster, st, idx, &table, &searcher, ctx.now_ms, crate::search::query::Reader::of(ReadSecurity::of(ctx)));
        if elasticsearch {
            return !rewrites_to_none(&qctx, &q, hides_documents);
        }
        match qctx.to_filter(&q).and_then(|eq| searcher.rewrite(&eq).map_err(crate::engine::convert::index_error)) {
            Ok(r) => !r.as_any().is::<search_index::query::MatchNoneQuery>(),
            Err(_) => true,
        }
    })
}

/// Whether `q` rewrites to `match_none` on `qctx`'s shard as Elasticsearch's query builders do:
/// what `SearchService.canMatch` asks of an `index_filter` (the rewritten builder, never
/// Lucene's rewrite of the query it would build). Elasticsearch 9.5.5 decides this much on
/// what a shard holds and no more: a `range` on an indexed date field, against the smallest
/// and largest value of the shard (`DateFieldType.isFieldWithinQuery`), whoever may read the
/// documents that hold them. The rest is the mapping's and the query's own: a term-level query
/// on a field the shard doesn't map, an empty `ids` or `terms`, and `bool` (a `must` or
/// `filter` clause that matches nothing, or only `should` clauses that all do),
/// `constant_score` and `boosting` over those. A numeric range past the field's values, a
/// term or a prefix no document holds and `dis_max` leave no shard out.
///
/// Under field level security a hidden field is mapped and no document has a value of it
/// (Elasticsearch's reader over the index holds none of its points): a range on a hidden date
/// matches nothing whatever its bounds, and any other query on a hidden field may match,
/// whatever it asks. Neither says anything of the field's values.
///
/// `hides_documents`: a role query hides some of the index's documents from the reader. Then
/// only the above decides, and by the mapping and the shard's dates alone: roll's own
/// conversion of any other query is never asked what it knows of the shard, so that a shard
/// left out says no more than Elasticsearch's does.
pub(crate) fn rewrites_to_none(qctx: &crate::search::query::QueryCtx, q: &crate::query::Query, hides_documents: bool) -> bool {
    use crate::engine::fields::Kind;
    use crate::query::Query;
    use search_index::query::{BoostQuery, ConstantScoreQuery, MatchNoneQuery};
    fn is_none(q: &search_index::QueryRef) -> bool {
        let any = q.as_any();
        any.is::<MatchNoneQuery>() || any.downcast_ref::<BoostQuery>().is_some_and(|b| is_none(&b.query)) || any.downcast_ref::<ConstantScoreQuery>().is_some_and(|c| is_none(&c.query))
    }
    let none = |q: &Query| rewrites_to_none(qctx, q, hides_documents);
    let built_none = || qctx.to_filter(q).is_ok_and(|r| is_none(&r));
    // A query on one field: `ranged` when it is a range.
    let on_field = |field: &str, ranged: bool| -> bool {
        if let Some(hidden) = qctx.table.hidden(field) {
            return ranged && hidden.kind.is_date() && hidden.index;
        }
        if !hides_documents {
            return built_none();
        }
        match qctx.table.get(field).cloned().or_else(|| qctx.table.keyed(field)) {
            // The shard's values decide a date's range and nothing else; a constant keyword's
            // one value is the mapping's.
            Some(f) => ((ranged && f.kind.is_date()) || f.kind == Kind::ConstantKeyword) && built_none(),
            // A field no mapping has.
            None => !field.starts_with('_') && qctx.idx.mapping.lookup(field).is_none() && !qctx.idx.mapping.runtime.contains_key(field),
        }
    };
    match q {
        Query::MatchNone(_) => true,
        Query::Bool(b) => b.must.iter().chain(&b.filter).any(none) || (b.must.is_empty() && b.filter.is_empty() && !b.should.is_empty() && b.should.iter().all(none)),
        Query::ConstantScore(c) => none(&c.filter),
        Query::Boosting(b) => none(&b.positive),
        // An empty list of ids or values is the query's own, whatever the field.
        Query::Ids(i) => i.ids.is_empty(),
        Query::Terms(t) if t.values.as_ref().is_some_and(Vec::is_empty) => true,
        Query::Range(r) => on_field(&r.field, true),
        Query::Term(t) => on_field(&t.field, false),
        Query::Terms(t) => on_field(&t.field, false),
        Query::Exists(e) => on_field(&e.field, false),
        Query::Prefix(p) => on_field(&p.field, false),
        Query::Wildcard(w) => on_field(&w.field, false),
        Query::Regexp(r) => on_field(&r.field, false),
        Query::Fuzzy(f) => on_field(&f.field, false),
        _ => !hides_documents && built_none(),
    }
}

/// The mapped fields some segment of the index holds data of.
fn fields_with_values(ctx: &Ctx, st: &crate::meta::ClusterState, idx: &IndexMeta) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let Ok(engine) = ctx.cluster.engine.index(ctx.cluster, st, idx) else { return out };
    let table = engine.table();
    let searchers: Vec<search_index::Searcher> = engine.shards.iter().map(|s| s.shard.searcher()).collect();
    for (name, f) in table.fields.iter() {
        let numbers = std::iter::once(f.number).chain(f.subfields.iter().map(|(_, n)| *n)).chain(f.prefix_field.map(|p| p.0)).chain(f.keyed_field);
        let numbers: Vec<u32> = numbers.collect();
        if searchers.iter().any(|s| s.segments().iter().any(|seg| numbers.iter().any(|n| seg.reader.field_info(*n).is_some()))) {
            out.insert(name.clone());
        }
    }
    out
}

/// `Maps.newMapWithExpectedSize(n)`: a `HashMap` whose table fits `n` entries.
fn hash_map_for(m: Map) -> Map {
    let n = m.len();
    crate::json::java_hash_map(m, (n as f64 / 0.75) as usize + 1)
}

/// The `HashMap`s OpenSearch merges field caps in are created with the default capacity.
fn os_hash_map(m: Map) -> Map {
    crate::json::java_hash_map(m, 16)
}

/// OpenSearch reads only `index_filter` from the body (`RestActions.getQueryContent`); fields
/// come from the `fields` parameter alone.
fn os_body(ctx: &Ctx) -> EsResult<Option<Value>> {
    let body = match ctx.body()? {
        None => return Ok(None),
        Some(Value::Obj(m)) => m,
        Some(Value::Arr(_)) => return Err(EsError::parsing(1, 1, "Expected [START_OBJECT] but found [START_ARRAY]")),
        Some(_) => return Err(EsError::parsing(1, 1, "Expected [START_OBJECT] but found [VALUE_STRING]")),
    };
    let mut filter = None;
    for (k, v) in &body {
        let (l, c) = ctx.raw_json().and_then(|src| crate::json::locate::key_location(src, &[], k)).unwrap_or((1, 1));
        match k.as_str() {
            "index_filter" if v.as_object().is_some() => filter = Some(v.clone()),
            "index_filter" => {
                let (l, c) = ctx.raw_json().and_then(|r| locate(r, &[crate::json::locate::Seg::Key("index_filter")], Target::Value)).unwrap_or((l, c));
                return Err(EsError::parsing(l, c, "[_na] query malformed, must start with start_object"));
            }
            other => return Err(EsError::parsing(l, c, format!("request does not support [{other}]"))),
        }
    }
    Ok(filter)
}

/// The header a linked cluster's `_field_caps` sends its remotes: answer each index's
/// capabilities ([`per_index`]) for the asking cluster to merge with its own. Honored only on a
/// linked cluster's request (the remote access header, which only roll's own calls carry).
pub const PER_INDEX_HEADER: &str = "x-roll-field-caps-per-index";

/// What a linked remote contributes to a cross-cluster `_field_caps`: its indices (named
/// `alias:index`) and each one's capabilities.
#[derive(Default)]
struct Remotes {
    indices: Vec<(String, Vec<(String, Cap)>)>,
    /// Only remote clusters were named: no local index.
    no_local: bool,
}

/// `GET/POST [<index>/]_field_caps`. Expressions naming linked remote clusters
/// (`crate::remote::links`) are asked there, each index's capabilities coming back to merge
/// here exactly as local indices merge; a remote that can't be reached is left out when its
/// `skip_unavailable` says so, and fails the request otherwise.
pub async fn field_caps(ctx: &Ctx<'_>) -> EsResult<Reply> {
    use crate::remote::links;
    let exprs = super::index_expressions(ctx);
    let Some(split) = links::split(ctx, &exprs)? else { return field_caps_local(ctx, Remotes::default()) };
    let body = ctx.body()?;
    let qs = links::query_string(ctx, &["index", "pretty", "human", "error_trace", "filter_path"], &[]);
    let mut legs = Vec::new();
    for (r, target, remote_exprs) in &split.legs {
        let uri = format!("/{}/_field_caps{qs}", links::path_segment(remote_exprs));
        let mut rq = links::request(ctx, &r.alias, "POST", &uri, Some(body.clone().unwrap_or_else(Value::object)));
        rq.headers.push((PER_INDEX_HEADER.into(), "true".into()));
        legs.push((r.clone(), links::leg(ctx, r, target.clone(), rq)));
    }
    let mut remotes = Remotes { indices: Vec::new(), no_local: split.local.is_empty() };
    for (r, h) in legs {
        match links::join(&r.alias, h).await {
            links::Answer::Ok(v) => {
                for e in v.get("per_index").and_then(Value::as_array).into_iter().flatten() {
                    let Some(name) = e.get("index").and_then(Value::as_str) else { continue };
                    let caps = e.get("fields").and_then(Value::as_array).into_iter().flatten().filter_map(|f| Some((f.get("name")?.as_str()?.to_string(), cap_of(f)?))).collect();
                    remotes.indices.push((format!("{}:{name}", r.alias), caps));
                }
            }
            links::Answer::Failed(e) | links::Answer::Unavailable(e) => {
                if !r.skip_unavailable {
                    return Err(e);
                }
            }
        }
    }
    field_caps_local(ctx, remotes)
}

fn cap_to_value(name: &str, c: &Cap) -> Value {
    let mut meta = Map::new();
    for (k, v) in &c.meta {
        meta.insert(k.clone(), v.clone().into());
    }
    obj! {
        "name" => name, "type" => c.ty.clone(), "metadata" => c.metadata, "searchable" => c.searchable, "aggregatable" => c.aggregatable,
        "parent" => c.parent, "nested" => c.nested, "multi" => c.multi, "dimension" => c.dimension,
        "metric" => c.metric.clone().map_or(Value::Null, Value::from), "meta" => Value::Obj(meta), "inference" => c.inference,
    }
}

fn cap_of(v: &Value) -> Option<Cap> {
    let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
    Some(Cap {
        ty: v.get("type")?.as_str()?.to_string(),
        metadata: b("metadata"),
        searchable: b("searchable"),
        aggregatable: b("aggregatable"),
        parent: b("parent"),
        nested: b("nested"),
        multi: b("multi"),
        dimension: b("dimension"),
        metric: v.get("metric").and_then(Value::as_str).map(str::to_string),
        meta: v.get("meta").and_then(Value::as_object).map(|m| m.iter().map(|(k, v)| (k.clone(), v.to_es_string())).collect()).unwrap_or_default(),
        inference: b("inference"),
    })
}

fn field_caps_local(ctx: &Ctx, remotes: Remotes) -> EsResult<Reply> {
    let os = ctx.cluster.dialect == crate::cluster::Dialect::OpenSearch;
    if os {
        let patterns: Vec<String> = ctx.query("fields").map(|q| q.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
        if patterns.is_empty() {
            return Err(EsError::illegal_argument("specified fields can't be null or empty"));
        }
        let filter = os_body(ctx)?;
        let include_unmapped = ctx.bool_param("include_unmapped", false)?;
        return respond(ctx, patterns, Map::new(), filter, Filters::default(), Vec::new(), include_unmapped, true, true, remotes);
    }
    let body = ctx.body_map()?;
    let mut patterns: Vec<String> = Vec::new();
    let mut runtime_request = Map::new();
    let mut index_filter: Option<Value> = None;
    if let Some(b) = &body {
        for (k, v) in b {
            match k.as_str() {
                "fields" => match v {
                    Value::Arr(a) => patterns.extend(a.iter().map(Value::to_es_string)),
                    other => patterns.extend(other.to_es_string().split(',').map(str::to_string)),
                },
                "runtime_mappings" => {
                    if let Value::Obj(m) = v {
                        runtime_request = m.clone();
                    }
                }
                "index_filter" => index_filter = Some(v.clone()),
                other => {
                    let (l, c) = ctx.raw_json().and_then(|r| locate(r, &[crate::json::locate::Seg::Key(other)], Target::Name)).unwrap_or((1, 2));
                    return Err(EsError::x_content_parse(l, c, format!("[field_caps_request] unknown field [{other}]")));
                }
            }
        }
    }
    if let Some(q) = ctx.query("fields") {
        if body.as_ref().is_some_and(|b| b.contains_key("fields")) {
            return Err(EsError::illegal_argument(
                "can't specify a request body and [fields] request parameter, either specify a request body or the [fields] request parameter",
            ));
        }
        patterns.extend(q.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
    }
    if patterns.is_empty() {
        return Err(EsError::action_request_validation(&["no fields specified".into()]));
    }
    let filters = parse_filters(ctx.query("filters"))?;
    let types: Vec<String> = ctx.query("types").map(|t| t.split(',').map(str::to_string).filter(|s| !s.is_empty()).collect()).unwrap_or_default();
    let include_unmapped = ctx.bool_param("include_unmapped", false)?;
    let include_empty = ctx.bool_param("include_empty_fields", true)?;
    respond(ctx, patterns, runtime_request, index_filter, filters, types, include_unmapped, include_empty, false, remotes)
}

/// Collects and merges the capabilities of `patterns` over the target indices. OpenSearch
/// (`os`) prints neither `metadata_field` nor `inference` and merges in default-sized maps.
#[allow(clippy::too_many_arguments)]
fn respond(
    ctx: &Ctx,
    patterns: Vec<String>,
    runtime_request: Map,
    index_filter: Option<Value>,
    filters: Filters,
    types: Vec<String>,
    include_unmapped: bool,
    include_empty: bool,
    os: bool,
    remotes: Remotes,
) -> EsResult<Reply> {
    let st = ctx.state();
    // Each target index with the name the answer shows it by: its own, or `alias:index` for a
    // loopback remote's. A loopback's expressions are this cluster's own indices, authorized
    // here as the request's action on the state they resolve on
    // ([`crate::xpack::security::authorize_loopback`]), as a search authorizes them.
    let mut names: Vec<(String, String)> = Vec::new();
    if !remotes.no_local {
        let opts = ctx.indices_options(IndicesOptions::STRICT_EXPAND_OPEN)?;
        let exprs: Vec<String> = super::index_expressions(ctx).into_iter().filter(|e| !crate::remote::links::names_link(ctx, e)).collect();
        match crate::remote::plan(ctx.cluster, &st, &exprs)? {
            None => names.extend(crate::meta::resolve::resolve(&st, &exprs, &opts, ctx.now_ms)?.into_iter().map(|n| (n.clone(), n))),
            Some(plan) => {
                if let Some(local) = &plan.local {
                    names.extend(crate::meta::resolve::resolve(&st, local, &opts, ctx.now_ms)?.into_iter().map(|n| (n.clone(), n)));
                }
                let action = crate::xpack::security::privileges::action_of("field_caps").1;
                for (alias, group) in plan.remote {
                    let group = crate::xpack::security::authorize_loopback(ctx, &st, &alias, &action, group, &opts)?;
                    names.extend(crate::meta::resolve::resolve(&st, &group, &opts, ctx.now_ms)?.into_iter().map(|n| (n.clone(), format!("{alias}:{n}"))));
                }
            }
        }
    }
    let _patterns = search_index::query::patterns::Scope::enter();
    let indices: Vec<(&IndexMeta, &String)> = names
        .iter()
        .filter_map(|(n, shown)| st.metadata.indices.get(n).map(|i| (i.as_ref(), shown)))
        .filter(|(i, _)| index_filter.as_ref().is_none_or(|f| can_match(f, i) && shards_can_match(ctx, &st, f, i)))
        .collect();
    // The request's runtime fields parse and compile on every target index (the shards'
    // `SearchExecutionContext`): a bad script fails the request.
    if !runtime_request.is_empty() && !indices.is_empty() {
        crate::search::runtime::check_request_scripts(&ctx.cluster.scripts, &st, &runtime_request)?;
    }
    // field -> type -> (index, cap)
    let mut merged: BTreeMap<String, BTreeMap<String, Vec<(String, Cap)>>> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    let security = crate::xpack::security::dls::ReadSecurity::of(ctx);
    for (idx, shown) in &indices {
        let mut all = index_fields(idx, &runtime_request);
        // Under field level security the fields the reader may not see have no capabilities.
        if let Some(f) = security.as_ref().and_then(|s| s.fields(crate::xpack::security::dls::READ, &idx.name)) {
            // Nor has an alias of one, whatever its own name.
            let target_hidden = |name: &str| matches!(idx.mapping.lookup(name), Some(crate::mapping::MapperRef::Alias(a)) if !f.allows_field(&a.path));
            all.retain(|(name, _)| f.allows_field(name) && !target_hidden(name));
        }
        let fields = select(all, &patterns, &filters, &types);
        let with_values = if include_empty { None } else { Some(fields_with_values(ctx, &st, idx)) };
        for (name, cap) in fields {
            // `include_empty_fields=false`: fields no segment holds data of are left out.
            // Metadata fields count as present only when every document has them.
            let always = matches!(name.as_str(), "_id" | "_index" | "_index_mode" | "_seq_no" | "_source" | "_tier" | "_version");
            if let Some(w) = &with_values
                && !always
                && !(if cap.parent { w.iter().any(|f| f.starts_with(&format!("{name}."))) } else { w.contains(&name) })
            {
                continue;
            }
            if !merged.contains_key(&name) {
                order.push(name.clone());
            }
            merged.entry(name).or_default().entry(cap.ty.clone()).or_default().push(((*shown).clone(), cap));
        }
    }
    // A linked cluster asking for each index's capabilities (its remote).
    if ctx.request.header(PER_INDEX_HEADER).is_some() && ctx.request.header(crate::remote::links::REMOTE_ACCESS_HEADER).is_some() {
        let mut per: Vec<(String, Vec<Value>)> = indices.iter().map(|(_, shown)| ((*shown).clone(), Vec::new())).collect();
        for (field, by_type) in &merged {
            for entries in by_type.values() {
                for (index, cap) in entries {
                    if let Some((_, list)) = per.iter_mut().find(|(i, _)| i == index) {
                        list.push(cap_to_value(field, cap));
                    }
                }
            }
        }
        let per: Vec<Value> = per.into_iter().map(|(i, f)| obj! { "index" => i, "fields" => Value::Arr(f) }).collect();
        return Reply::ok(obj! { "per_index" => Value::Arr(per) });
    }
    let remote_names: Vec<String> = remotes.indices.iter().map(|(i, _)| i.clone()).collect();
    for (index, caps) in remotes.indices {
        for (name, cap) in caps {
            if !merged.contains_key(&name) {
                order.push(name.clone());
            }
            merged.entry(name).or_default().entry(cap.ty.clone()).or_default().push((index.clone(), cap));
        }
    }
    let mut index_names: Vec<String> = indices.iter().map(|(_, shown)| (*shown).clone()).chain(remote_names).collect();
    index_names.sort();
    let mut fields = Map::new();
    for name in order {
        let by_type = &merged[&name];
        let present: BTreeSet<&String> = by_type.values().flatten().map(|(i, _)| i).collect();
        let unmapped: Vec<String> = if include_unmapped { index_names.iter().filter(|i| !present.contains(i)).cloned().collect() } else { Vec::new() };
        let multiple = by_type.len() > 1 || !unmapped.is_empty();
        let mut types_out = Map::new();
        for (ty, entries) in by_type {
            let mut list: Vec<String> = entries.iter().map(|(i, _)| i.clone()).collect();
            list.sort();
            let all = |f: fn(&Cap) -> bool| entries.iter().all(|(_, c)| f(c));
            let searchable = all(|c| c.searchable);
            let aggregatable = all(|c| c.aggregatable);
            let not = |f: fn(&Cap) -> bool| -> Vec<String> {
                let mut v: Vec<String> = entries.iter().filter(|(_, c)| !f(c)).map(|(i, _)| i.clone()).collect();
                v.sort();
                v
            };
            let mut m = Map::new();
            m.insert("type".into(), Value::from(ty.clone()));
            if !os {
                m.insert("metadata_field".into(), all(|c| c.metadata).into());
            }
            m.insert("searchable".into(), searchable.into());
            m.insert("aggregatable".into(), aggregatable.into());
            if !os {
                m.insert("inference".into(), all(|c| c.inference).into());
            }
            let dims = entries.iter().filter(|(_, c)| c.dimension).count();
            if dims == entries.len() {
                m.insert("time_series_dimension".into(), true.into());
            }
            let metrics: BTreeSet<&Option<String>> = entries.iter().map(|(_, c)| &c.metric).collect();
            if metrics.len() == 1
                && let Some(Some(metric)) = metrics.iter().next()
            {
                m.insert("time_series_metric".into(), Value::from(metric.clone()));
            }
            if multiple {
                m.insert("indices".into(), Value::from(list.clone()));
            }
            if !searchable && entries.iter().any(|(_, c)| c.searchable) {
                m.insert("non_searchable_indices".into(), Value::from(not(|c| c.searchable)));
            }
            if !aggregatable && entries.iter().any(|(_, c)| c.aggregatable) {
                m.insert("non_aggregatable_indices".into(), Value::from(not(|c| c.aggregatable)));
            }
            if dims > 0 && dims < entries.len() {
                m.insert("non_dimension_indices".into(), Value::from(not(|c| c.dimension)));
            }
            if metrics.len() > 1 {
                m.insert("metric_conflicts_indices".into(), Value::from(list.clone()));
            }
            let mut meta: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for (_, c) in entries {
                for (k, v) in &c.meta {
                    meta.entry(k.clone()).or_default().insert(v.clone());
                }
            }
            if !meta.is_empty() {
                let mut mm = Map::new();
                for (k, vs) in meta {
                    mm.insert(k, Value::from(vs.into_iter().collect::<Vec<_>>()));
                }
                m.insert("meta".into(), Value::Obj(mm));
            }
            types_out.insert(ty.clone(), Value::Obj(m));
        }
        if !unmapped.is_empty() {
            let u = if os {
                obj! { "type" => "unmapped", "searchable" => false, "aggregatable" => false, "indices" => unmapped }
            } else {
                obj! {
                    "type" => "unmapped", "metadata_field" => false, "searchable" => false, "aggregatable" => false,
                    "inference" => false, "indices" => unmapped,
                }
            };
            types_out.insert("unmapped".into(), u);
        }
        fields.insert(name, Value::Obj(if os { os_hash_map(types_out) } else { hash_map_for(types_out) }));
    }
    let fields = if os { os_hash_map(fields) } else { hash_map_for(fields) };
    Reply::ok(obj! { "indices" => index_names, "fields" => Value::Obj(fields) })
}
