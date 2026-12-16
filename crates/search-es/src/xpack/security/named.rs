//! The fields the document restrictions reaching an index name
//! (docs/search/dls-invariant.md, "A field a restriction names").
//!
//! The invariant's one exception lets a writer under a restriction add fields with its
//! documents ([`super::invariant::document_adds_fields`]). A field a restriction names is not
//! among them: its first value would pick the type the restriction then compares against
//! (`text` where it says a number, a runtime `long` where it says a word, a leaf that takes a
//! bare name), for every reader of the index. So such a field is mapped by a caller that reads
//! every document, or, where a restriction's own literals say the type, as that type.
//!
//! The list is made here, by the query's structure, and it is closed: a query kind this
//! module doesn't know how to read names **every** field ([`Named::every`]), so a kind added
//! later, a script, `query_string` and everything else that reaches fields its text doesn't
//! spell stop a restricted writer from adding any field, never let one through.
//!
//! What reaches an index: every role's query, every API key's (its own descriptors and its
//! owner's), OpenSearch Security's `dls`, whose index names match the index (or its data
//! stream, or an alias of either), the filters of its aliases, and whatever restricts the
//! callers of the request. Not here: a restriction that isn't in the cluster's state and isn't
//! a caller's (a derived key's narrowing, the roles a linked cluster sends with a request).

use super::dls::ReadSecurity;
use super::privileges::{self, Raw};
use crate::cluster::Cluster;
use crate::json::Value;
use crate::meta::{ClusterState, IndexMeta};
use crate::query::Query;
use std::collections::BTreeMap;

/// What the restrictions reaching one index name.
#[derive(Debug, Default)]
pub struct Named {
    /// Why some restriction's fields can't be listed: it names every field of the index.
    pub every: Option<String>,
    /// Each name (a field's, an object's path, a pattern) with whether every restriction that
    /// names it does so only as a string of a `term` or `terms`: the one use whose literal
    /// says the field's type. Nothing reads it now: the exception it decided is withdrawn
    /// ([`super::invariant`], review 3 of #2796).
    pub names: BTreeMap<String, bool>,
}

impl Named {
    fn name(&mut self, field: &str, string_term: bool) {
        // A name a template or a substitution makes isn't known here.
        if field.is_empty() || field.contains("{{") || field.contains("${") {
            self.every.get_or_insert_with(|| "a field name that is made when the query is rendered".into());
            return;
        }
        let only = self.names.entry(field.to_string()).or_insert(string_term);
        *only &= string_term;
    }

    /// Adds what `q` names.
    pub fn add(&mut self, q: &Query) {
        let strings = |values: &[Value]| !values.is_empty() && values.iter().all(|v| matches!(v, Value::Str(_)));
        match q {
            // `_id` only, and nothing.
            Query::MatchAll(_) | Query::MatchNone(_) | Query::Ids(_) => {}
            Query::Bool(b) => b.must.iter().chain(&b.filter).chain(&b.must_not).chain(&b.should).for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::Boosting(b) => [&b.positive, &b.negative].into_iter().for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::ConstantScore(c) => crate::stack::maybe_grow(|| self.add(&c.filter)),
            Query::DisMax(d) => d.queries.iter().for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::Nested(n) => {
                self.name(&n.path, false);
                crate::stack::maybe_grow(|| self.add(&n.query));
            }
            Query::Term(t) => self.name(&t.field, !t.case_insensitive && strings(std::slice::from_ref(&t.value))),
            Query::Terms(t) => self.name(&t.field, t.lookup.is_none() && !t.bitmap && t.values.as_deref().is_some_and(strings)),
            Query::Range(r) => self.name(&r.field, false),
            Query::Exists(e) => self.name(&e.field, false),
            Query::Prefix(p) => self.name(&p.field, false),
            Query::Wildcard(w) => self.name(&w.field, false),
            Query::Regexp(r) => self.name(&r.field, false),
            Query::Fuzzy(f) => self.name(&f.field, false),
            Query::Match(m) => self.name(&m.field, false),
            Query::MatchPhrase(m) => self.name(&m.field, false),
            Query::MatchPhrasePrefix(m) => self.name(&m.field, false),
            Query::MatchBoolPrefix(m) => self.name(&m.field, false),
            // Every other kind, by name: a script, `query_string`, a list of patterns, a join.
            // No `_` arm: a kind added to the parser doesn't compile until it is placed.
            other @ (Query::FunctionScore(_)
            | Query::ScriptScore(_)
            | Query::TermsSet(_)
            | Query::MultiMatch(_)
            | Query::CombinedFields(_)
            | Query::QueryString(_)
            | Query::SimpleQueryString(_)
            | Query::Intervals(_)
            | Query::Kql(_)
            | Query::HasChild(_)
            | Query::HasParent(_)
            | Query::ParentId(_)
            | Query::GeoBoundingBox(_)
            | Query::GeoDistance(_)
            | Query::GeoPolygon(_)
            | Query::GeoShape(_)
            | Query::Shape(_)
            | Query::GeoGrid(_)
            | Query::SpanTerm(_)
            | Query::SpanMulti(_)
            | Query::SpanFirst(_)
            | Query::SpanNear(_)
            | Query::SpanOr(_)
            | Query::SpanNot(_)
            | Query::SpanContaining(_)
            | Query::SpanWithin(_)
            | Query::SpanFieldMasking(_)
            | Query::SpanGap(_)
            | Query::MoreLikeThis(_)
            | Query::Script(_)
            | Query::Wrapper(_)
            | Query::DistanceFeature(_)
            | Query::RankFeature(_)
            | Query::Percolate(_)
            | Query::Pinned(_)
            | Query::Knn(_)
            | Query::OsKnn(_)
            | Query::OsHybrid(_)
            | Query::OsNeural(_)
            | Query::SparseVector(_)
            | Query::TextExpansion(_)
            | Query::WeightedTokens(_)
            | Query::Semantic(_)
            | Query::Rule(_)) => {
                self.every.get_or_insert_with(|| format!("a [{}] query", other.name()));
            }
        }
    }

    /// Adds what a restriction kept as JSON names (an alias's filter, a role's query as
    /// rendered). One that doesn't parse names every field: its reader reads nothing, and
    /// what it would read once it parses isn't known.
    pub fn add_json(&mut self, v: &Value) {
        match crate::query::parse_stored(v) {
            Ok(q) => self.add(&q),
            Err(_) => {
                self.every.get_or_insert_with(|| "a query that doesn't parse".into());
            }
        }
    }

    /// Adds what a role's query names, as the role keeps it: JSON, JSON as text, or a template
    /// (`{"template": {"source": …}}`), which is rendered for nobody: its values come out
    /// empty, its names as written. A template whose names or structure depend on the user
    /// (a section, a name between braces) names every field.
    fn add_role_query(&mut self, cluster: &Cluster, q: &Value) {
        let text = match q {
            Value::Str(s) => s.clone(),
            other => other.to_json(),
        };
        let Ok(v) = crate::json::parse(text.as_bytes()).map(|v| v.unwrap_or_else(Value::object)) else {
            // OpenSearch's `dls` with a substitution outside a string.
            self.every.get_or_insert_with(|| "a query that doesn't parse".into());
            return;
        };
        let Some(t) = v.get("template") else { return self.add_json(&v) };
        let source = match t.get("source") {
            Some(Value::Str(s)) => s.clone(),
            Some(other) => other.to_json(),
            None => String::new(),
        };
        // `{{#toJson}}path{{/toJson}}` is a value (a list of the user's): a number stands in,
        // so nothing is taken for a string it may not be. Any other section decides what the
        // query holds.
        let mut plain = String::new();
        let mut rest = source.as_str();
        while let Some(at) = rest.find("{{#toJson}}") {
            let Some(end) = rest[at..].find("{{/toJson}}") else { break };
            plain.push_str(&rest[..at]);
            plain.push_str("[0]");
            rest = &rest[at + end + "{{/toJson}}".len()..];
        }
        plain.push_str(rest);
        if ["{{#", "{{^", "{{>", "{{="].iter().any(|s| plain.contains(s)) {
            self.every.get_or_insert_with(|| "a template with a section".into());
            return;
        }
        let nobody = crate::obj! { "username" => "", "full_name" => Value::Null, "email" => Value::Null, "roles" => Value::Arr(Vec::new()), "metadata" => Value::object() };
        let mut template = crate::json::Map::new();
        template.insert("source".into(), Value::from(plain.clone()));
        if let Some(p) = t.get("params") {
            template.insert("params".into(), p.clone());
        }
        let mut of = Named::default();
        match super::dls::render_role_query(cluster, &crate::obj! { "template" => Value::Obj(template) }, &nobody) {
            Ok(rendered) => of.add_json(&rendered),
            Err(_) => {
                of.every.get_or_insert_with(|| "a template that renders no query without its user".into());
            }
        }
        // A name the template wrote is in its text, between quotes; one it made isn't.
        if of.every.is_none() && of.names.keys().any(|n| !plain.contains(&format!("\"{n}\""))) {
            of.every = Some("a template that makes a field's name".into());
        }
        self.merge(of);
    }

    fn merge(&mut self, other: Named) {
        if self.every.is_none() {
            self.every = other.every;
        }
        for (n, string_term) in other.names {
            let only = self.names.entry(n).or_insert(string_term);
            *only &= string_term;
        }
    }

    /// Adds the queries of every index entry found anywhere in `v` whose names reach one of
    /// `reach`: a role descriptor's `indices` entry (`names`, `query`) or an OpenSearch
    /// role's (`index_patterns`, `dls`), at any depth, so a descriptor is found wherever its
    /// record keeps it (a role, an API key's `role_descriptors` and `limited_by`). A record
    /// that happens to hold such a pair elsewhere adds names, never removes one.
    fn add_entries(&mut self, cluster: &Cluster, v: &Value, reach: &[String], depth: usize) {
        if depth > 64 {
            self.every.get_or_insert_with(|| "a record nested too deep to read".into());
            return;
        }
        match v {
            Value::Obj(m) => {
                for (names, query, raw) in [("names", "query", Raw::Prefix), ("index_patterns", "dls", Raw::Whole)] {
                    let (Some(names), Some(query)) = (m.get(names), m.get(query)) else { continue };
                    if query.is_null() || query.as_str().is_some_and(|q| q.trim().is_empty()) {
                        continue;
                    }
                    let patterns: Vec<String> = match names {
                        Value::Arr(a) => a.iter().map(Value::to_es_string).collect(),
                        other => vec![other.to_es_string()],
                    };
                    // A name with a substitution is the user's to fill in.
                    if patterns.iter().any(|p| p.contains("${") || reach.iter().any(|r| privileges::index_pattern_matches(p, r, raw))) {
                        self.add_role_query(cluster, query);
                    }
                }
                m.values().for_each(|c| self.add_entries(cluster, c, reach, depth + 1));
            }
            Value::Arr(a) => a.iter().for_each(|c| self.add_entries(cluster, c, reach, depth + 1)),
            _ => {}
        }
    }
}

/// The names `idx` is reached by in `st`: its own, its aliases', its data stream's and that
/// stream's aliases'.
pub fn reach(st: &ClusterState, idx: &IndexMeta) -> Vec<String> {
    let md = &st.metadata;
    let mut out: Vec<String> = std::iter::once(idx.name.clone()).chain(idx.aliases.keys().cloned()).collect();
    if let Some(ds) = md.data_streams.values().find(|d| d.contains(&idx.name)) {
        out.extend(md.data_stream_aliases.iter().filter(|(_, a)| a.data_streams.contains(&ds.name)).map(|(a, _)| a.clone()));
        out.push(ds.name.clone());
    }
    out
}

/// What the restrictions reaching `idx` in `st` name (the module's list), with those of
/// `callers` (the request's chain) as each of them reads the index.
pub fn reaching(cluster: &Cluster, st: &ClusterState, idx: &IndexMeta, callers: &[ReadSecurity]) -> Named {
    let md = &st.metadata;
    let reach = reach(st, idx);
    let mut named = Named::default();
    for (_, role) in md.xpack.iter(super::users::ROLES).chain(md.xpack.iter(super::api_keys::KEYS)) {
        named.add_entries(cluster, role, &reach, 0);
    }
    for role in super::file_roles(cluster).values() {
        named.add_entries(cluster, role, &reach, 0);
    }
    for (_, role) in super::opensearch::entries(st, super::opensearch::Kind::Roles) {
        named.add_entries(cluster, &role, &reach, 0);
    }
    // The filters of the aliases the index is read through.
    for filter in idx.aliases.values().filter_map(|a| a.filter.as_ref()) {
        named.add_json(filter);
    }
    if let Some(ds) = md.data_streams.values().find(|d| d.contains(&idx.name)) {
        for filter in md.data_stream_aliases.values().filter_map(|a| a.filters.get(&ds.name)) {
            named.add_json(filter);
        }
    }
    // The callers' own, as rendered for them: what the state doesn't hold is here too.
    for caller in callers {
        for q in caller.queries_reaching(cluster, &reach) {
            match q {
                Ok(q) => named.add_json(&q),
                Err(_) => {
                    named.every.get_or_insert_with(|| "a caller's query that doesn't render".into());
                }
            }
        }
    }
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(q: &str) -> Named {
        let mut n = Named::default();
        n.add_json(&crate::json::parse(q.as_bytes()).unwrap().unwrap());
        n
    }

    #[test]
    fn a_string_term_alone_says_its_fields_type() {
        let n = named(r#"{"bool":{"filter":[{"term":{"a":"x"}},{"terms":{"b":["x","y"]}},{"term":{"c":5}},{"terms":{"d":["x",1]}}],"must_not":[{"range":{"e":{"lte":"5"}}},{"exists":{"field":"obj"}}]}}"#);
        assert!(n.every.is_none());
        assert_eq!(n.names, BTreeMap::from([("a".into(), true), ("b".into(), true), ("c".into(), false), ("d".into(), false), ("e".into(), false), ("obj".into(), false)]));
        // Named another way as well: no longer a string term alone.
        let n = named(r#"{"bool":{"filter":[{"term":{"a":"x"}},{"prefix":{"a":"x"}}]}}"#);
        assert_eq!(n.names, BTreeMap::from([("a".into(), false)]));
        let n = named(r#"{"nested":{"path":"p","query":{"term":{"p.a":{"value":"x","case_insensitive":true}}}}}"#);
        assert_eq!(n.names, BTreeMap::from([("p".into(), false), ("p.a".into(), false)]));
    }

    #[test]
    fn a_query_this_cant_read_names_every_field() {
        for q in [
            r#"{"query_string":{"query":"level:<=5"}}"#,
            r#"{"script":{"script":"doc.containsKey('flag')"}}"#,
            r#"{"multi_match":{"query":"x","fields":["a*"]}}"#,
            r#"{"bool":{"must_not":[{"kql":{"query":"level <= 5"}}]}}"#,
            r#"{"constant_score":{"filter":{"simple_query_string":{"query":"x"}}}}"#,
            r#"{"not_a_query":{}}"#,
        ] {
            assert!(named(q).every.is_some(), "{q}");
        }
    }
}
