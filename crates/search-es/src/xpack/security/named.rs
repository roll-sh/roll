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
//! What reaches an index: every role's query and OpenSearch Security's `dls`, whose index
//! names match the index (or its data stream, or an alias of either); an API key's
//! descriptors where the key reads at all (it is live, and its owner's roles read the index:
//! a key's descriptors are cut down to its owner's rights, so one that names `*` and reads
//! nothing restricts nobody); the filters of the index's aliases; and whatever restricts the
//! callers of the request. Not here: a restriction that isn't in the cluster's state and isn't
//! a caller's (a derived key's narrowing, the roles a linked cluster sends with a request).
//!
//! The records are read once for each state of the roles and keys ([`Sources`]), not once a
//! write: a cluster has thousands of API keys.

use super::dls::ReadSecurity;
use super::privileges::{self, Permission, Raw};
use crate::cluster::Cluster;
use crate::json::Value;
use crate::meta::{ClusterState, IndexMeta};
use crate::query::Query;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// Stands where a role template's variable was ([`Named::add_role_query`]): a private-use
/// character, so no field's name and no written literal holds it.
const MARK: &str = "\u{e000}var";

/// What the restrictions reaching one index name.
#[derive(Clone, Debug, Default)]
pub struct Named {
    /// Why some restriction's fields can't be listed: it names every field of the index.
    pub every: Option<String>,
    /// Each name (a field's, an object's path, a pattern) with the strings every restriction
    /// that names it compares it to in a `term` or `terms`, the one use whose literal says
    /// how the index would map the field ([`super::invariant::typed_by_its_literals`]).
    /// `None`: some restriction names it another way.
    pub names: BTreeMap<String, Option<BTreeSet<String>>>,
    /// `names` as the restrictions no caller under one writes say it: the roles (native,
    /// file, OpenSearch's) and the filters of the index's aliases. Not an API key's
    /// descriptors (its owner writes them) and not a caller's own queries (a derived key's,
    /// a linked cluster's): a field typed by a literal only those hold is on the record
    /// like any other ([`super::invariant::typed_by_its_literals`]).
    pub by_operators: BTreeMap<String, Option<BTreeSet<String>>>,
}

impl Named {
    fn name(&mut self, field: &str, literals: Option<BTreeSet<String>>) {
        // A name a template or a substitution makes isn't known here.
        if field.is_empty() || field.contains("{{") || field.contains("${") || field.contains(MARK) {
            self.every.get_or_insert_with(|| "a field name that is made when the query is rendered".into());
            return;
        }
        match self.names.entry(field.to_string()) {
            std::collections::btree_map::Entry::Vacant(e) => {
                e.insert(literals);
            }
            std::collections::btree_map::Entry::Occupied(mut e) => match (e.get_mut(), literals) {
                (Some(known), Some(more)) => known.extend(more),
                (known, _) => *known = None,
            },
        }
    }

    /// Adds what `q` names.
    pub fn add(&mut self, q: &Query) {
        // The strings of a `term` or `terms`, when every value is one.
        let strings = |values: &[Value]| -> Option<BTreeSet<String>> {
            let all: Option<BTreeSet<String>> = values.iter().map(|v| v.as_str().map(str::to_string)).collect();
            all.filter(|s| !s.is_empty())
        };
        match q {
            // `_id` only, and nothing.
            Query::MatchAll(_) | Query::MatchNone(_) | Query::Ids(_) => {}
            Query::Bool(b) => b.must.iter().chain(&b.filter).chain(&b.must_not).chain(&b.should).for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::Boosting(b) => [&b.positive, &b.negative].into_iter().for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::ConstantScore(c) => crate::stack::maybe_grow(|| self.add(&c.filter)),
            Query::DisMax(d) => d.queries.iter().for_each(|c| crate::stack::maybe_grow(|| self.add(c))),
            Query::Nested(n) => {
                self.name(&n.path, None);
                crate::stack::maybe_grow(|| self.add(&n.query));
            }
            Query::Term(t) => self.name(&t.field, strings(std::slice::from_ref(&t.value)).filter(|_| !t.case_insensitive)),
            Query::Terms(t) => self.name(&t.field, t.values.as_deref().and_then(strings).filter(|_| t.lookup.is_none() && !t.bitmap)),
            Query::Range(r) => self.name(&r.field, None),
            Query::Exists(e) => self.name(&e.field, None),
            Query::Prefix(p) => self.name(&p.field, None),
            Query::Wildcard(w) => self.name(&w.field, None),
            Query::Regexp(r) => self.name(&r.field, None),
            Query::Fuzzy(f) => self.name(&f.field, None),
            Query::Match(m) => self.name(&m.field, None),
            Query::MatchPhrase(m) => self.name(&m.field, None),
            Query::MatchPhrasePrefix(m) => self.name(&m.field, None),
            Query::MatchBoolPrefix(m) => self.name(&m.field, None),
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
    /// (`{"template": {"source": …}}`), read as text with its variables marked, never
    /// rendered. A template whose names or structure depend on the user (a section, a
    /// variable outside a string, one in a field's name) names every field.
    fn add_role_query(&mut self, q: &Value) {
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
        // Where a variable sits is in the text: no user is needed to see it, and nothing is
        // rendered. Each one is replaced by a mark. One outside a string breaks the JSON
        // (a clause of the user's: `{{{_user.metadata.f}}}`), and one in a field's name is a
        // name that holds the mark: either way the template says more than a value with it,
        // and names every field. A mark left in a value is a string nobody knows yet.
        let mut marked = String::new();
        let mut rest = plain.as_str();
        while let Some(at) = rest.find("{{") {
            let close = if rest[at..].starts_with("{{{") { "}}}" } else { "}}" };
            let Some(end) = rest[at..].find(close) else { break };
            marked.push_str(&rest[..at]);
            marked.push_str(MARK);
            rest = &rest[at + end + close.len()..];
        }
        marked.push_str(rest);
        let mut of = Named::default();
        match crate::json::parse(marked.as_bytes()) {
            Ok(Some(v)) if !marked.contains("{{") => of.add_json(&v),
            _ => {
                of.every.get_or_insert_with(|| "a template whose variable is more than a value".into());
            }
        }
        self.merge(&of);
    }

    fn merge(&mut self, other: &Named) {
        if self.every.is_none() {
            self.every = other.every.clone();
        }
        for (n, literals) in &other.names {
            self.name(n, literals.clone());
        }
    }
}

/// One index entry with a query, as a record keeps it: a role descriptor's (`names`,
/// `query`) or an OpenSearch role's (`index_patterns`, `dls`).
struct Source {
    /// Its names, as an index of [`Sources::patterns`]: many entries hold the same ones.
    pattern: usize,
    query: Value,
    /// What the query names, read once ([`Named::add_role_query`]).
    named: std::sync::OnceLock<Named>,
    /// The API key whose record holds it (`None`: a role's).
    key: Option<Arc<Key>>,
}

/// What decides where an API key's descriptors count, read from its record when an index
/// its names reach first asks (a cluster has thousands of keys, most reaching few indices).
struct Key {
    id: String,
    /// Its owner's roles when it was made: a key reads no index these don't.
    limited: std::sync::OnceLock<Vec<Permission>>,
    /// A key an API key made: what limited its makers ([`super::api_keys::MAKERS`]), each one
    /// more set it reads no index without.
    makers: std::sync::OnceLock<Vec<Vec<Permission>>>,
    /// A cross-cluster key has no owner's roles: its `access` is all it has.
    cross: bool,
    expiration: Option<i64>,
}

/// The sources one record holds: a role's, an OpenSearch role's or an API key's.
#[derive(Default)]
struct Group {
    sources: Vec<Source>,
    /// The record couldn't be read through: every index's restrictions name every field.
    unread: Option<String>,
}

/// One family's records' groups, by id.
type Groups = Arc<BTreeMap<String, Arc<Group>>>;

/// Each distinct list of names the sources hold, with how it is matched, and its number.
#[derive(Clone, Default)]
struct Patterns {
    list: Vec<(Vec<String>, Raw)>,
    numbers: std::collections::HashMap<(Vec<String>, bool), usize>,
    /// Numbers whose list no source holds any more: emptied, and given to the next new list.
    free: Vec<usize>,
}

/// Every [`Source`] of the cluster's roles and API keys, read once for each state of them:
/// the families are held, and compared by identity (a family that changes is a new one).
///
/// A record's sources are read once for as long as the record stays the same. A cluster has
/// thousands of API keys and one changes at a time: a family that is the one the last
/// sources were read from keeps all its groups, and in a family that changed each record
/// equal to the one read before keeps its own (with what its key's limits were worked out
/// to). So a role put or a key made costs its own record, not every record's again.
pub struct Sources {
    families: [Option<Arc<crate::xpack::store::Family>>; 3],
    /// The groups of the roles, the API keys and the OpenSearch roles, as [`Self::families`].
    groups: [Groups; 3],
    /// The file roles': read again with every new state of a family.
    files: Arc<Group>,
    /// An index is asked once of each list of names, not once of each source. A list keeps
    /// its number for as long as a source holds it ([`Source::pattern`]): carried groups name
    /// it by that. One no source holds any more is emptied when the sources are read, and
    /// its number goes to the next new list, so there are never more lists than the records
    /// hold now, whatever was put and deleted before.
    patterns: Arc<Patterns>,
    /// A record that couldn't be read through: every index's restrictions name every field.
    unread: Option<String>,
}

/// Drops `v` on another thread when there is a runtime to lend one, here otherwise. It
/// changes no state and reads none.
fn free_later<T: Send + 'static>(v: T) {
    match tokio::runtime::Handle::try_current() {
        Ok(runtime) => drop(runtime.spawn_blocking(move || drop(v))),
        Err(_) => drop(v),
    }
}

/// Whether a record is the one its sources were read from, compared in order: a record a
/// state carries over is a copy, with its keys where they were. One whose keys come in
/// another order reads as changed and is read again, never the other way round.
fn unchanged(was: &Value, is: &Value) -> bool {
    match (was, is) {
        (Value::Obj(a), Value::Obj(b)) => a.len() == b.len() && a.iter().zip(b.iter()).all(|((k, v), (l, w))| k == l && unchanged(v, w)),
        (Value::Arr(a), Value::Arr(b)) => a.len() == b.len() && a.iter().zip(b).all(|(v, w)| unchanged(v, w)),
        _ => was == is,
    }
}

impl Sources {
    /// The sources of `st`, from the cluster's cache when the roles and keys are the ones it
    /// was read from.
    fn of(cluster: &Cluster, st: &ClusterState) -> Arc<Sources> {
        let os_roles = super::opensearch::Kind::Roles.family();
        let families = [super::users::ROLES, super::api_keys::KEYS, os_roles].map(|f| st.metadata.xpack.family_shared(f));
        let same = |a: &Option<Arc<crate::xpack::store::Family>>, b: &Option<Arc<crate::xpack::store::Family>>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let mut kept = cluster.xpack.restriction_sources.lock();
        if let Some(s) = kept.as_ref().filter(|s| s.families.iter().zip(&families).all(|(a, b)| same(a, b))) {
            return s.clone();
        }
        // What the last sources read is carried over.
        let before = kept.clone();
        let mut patterns = before.as_ref().map(|s| s.patterns.clone()).unwrap_or_default();
        // A family's groups: the last ones when the family is the same; else each record's
        // own again when the record is equal to the one they were read from.
        #[allow(clippy::type_complexity)]
        let mut family = |n: usize, read: &mut dyn FnMut(&mut Arc<Patterns>, &mut BTreeMap<String, Arc<Group>>, &dyn Fn(&str, &Value) -> Option<Arc<Group>>)| -> Groups {
            if let Some(b) = before.as_ref().filter(|b| same(&b.families[n], &families[n])) {
                return b.groups[n].clone();
            }
            let again = |id: &str, record: &Value| -> Option<Arc<Group>> {
                let b = before.as_ref()?;
                unchanged(b.families[n].as_ref()?.get(id)?, record).then(|| b.groups[n].get(id).cloned()).flatten()
            };
            let mut out = BTreeMap::new();
            read(&mut patterns, &mut out, &again);
            Arc::new(out)
        };
        let roles = family(0, &mut |patterns, out, again| {
            for (id, role) in st.metadata.xpack.iter(super::users::ROLES) {
                out.insert(id.clone(), again(id, role).unwrap_or_else(|| Arc::new(Group::of(role, &None, patterns))));
            }
        });
        let keys = family(1, &mut |patterns, out, again| {
            for (id, key) in st.metadata.xpack.iter(super::api_keys::KEYS) {
                // An invalidated key reads nothing; its record stays until it is removed.
                if key.get("invalidated").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                let group = again(id, key).unwrap_or_else(|| {
                    let reads = Key {
                        id: id.clone(),
                        limited: Default::default(),
                        makers: Default::default(),
                        cross: key.get("type").and_then(Value::as_str) == Some("cross_cluster"),
                        expiration: key.get("expiration").and_then(Value::as_i64),
                    };
                    Arc::new(Group::of(key, &Some(Arc::new(reads)), patterns))
                });
                out.insert(id.clone(), group);
            }
        });
        // The OpenSearch roles come with the plugin's own: all of them again when the family changed.
        let os = family(2, &mut |patterns, out, _| {
            for (name, role) in super::opensearch::entries(st, super::opensearch::Kind::Roles) {
                out.insert(name, Arc::new(Group::of(&role, &None, patterns)));
            }
        });
        let mut files = Group::default();
        for role in super::file_roles(cluster).values() {
            files.collect(role, &None, &mut patterns, 0);
        }
        let mut out = Sources { families, groups: [roles, keys, os], files: Arc::new(files), patterns, unread: None };
        // The lists no source of these groups holds: emptied (an empty list reaches no index
        // and costs nothing), and their numbers given to the next new lists. A carried group
        // never names one: it is a group of these sources. Without this a list outlived its
        // record: matched at every check and kept in memory, a role's or a key's every update
        // leaving one more.
        let mut held = vec![false; out.patterns.list.len()];
        out.all().for_each(|s| held[s.pattern] = true);
        if held.iter().zip(&out.patterns.list).any(|(held, (names, _))| !held && !names.is_empty()) {
            let Patterns { list, numbers, free } = Arc::make_mut(&mut out.patterns);
            for n in (0..list.len()).filter(|n| !held[*n]) {
                let names = std::mem::take(&mut list[n].0);
                if !names.is_empty() {
                    numbers.remove(&(names, list[n].1 == Raw::Prefix));
                    free.push(n);
                }
            }
        }
        let unread = out.groups().find_map(|g| g.unread.clone());
        out.unread = unread;
        let out = Arc::new(out);
        *kept = Some(out.clone());
        // The sources read before are freed off this path. Once the state has moved on they
        // are the last holder of the families they were read from (every record of every
        // key), and freeing those here was most of what the first check after a key's
        // change cost, under this lock and inside the cluster's update.
        drop(kept);
        free_later(before);
        out
    }

    /// Every group: the roles', the file roles', the OpenSearch roles', then the API keys'.
    fn groups(&self) -> impl Iterator<Item = &Group> {
        let of = |n: usize| self.groups[n].values().map(|g| &**g);
        of(0).chain(std::iter::once(&*self.files)).chain(of(2)).chain(of(1))
    }

    /// Every source, in [`Self::groups`]' order.
    fn all(&self) -> impl Iterator<Item = &Source> {
        self.groups().flat_map(|g| g.sources.iter())
    }
}

impl Group {
    /// The sources of `record`.
    fn of(record: &Value, key: &Option<Arc<Key>>, patterns: &mut Arc<Patterns>) -> Group {
        let mut g = Group::default();
        g.collect(record, key, patterns, 0);
        g
    }

    /// Collects every index entry with a query found anywhere in `v`, at any depth, so a
    /// descriptor is found wherever its record keeps it (a role, an API key's
    /// `role_descriptors`, `limited_by` and its makers' limits). A record that happens to
    /// hold such a pair elsewhere adds names, never removes one.
    fn collect(&mut self, v: &Value, key: &Option<Arc<Key>>, patterns: &mut Arc<Patterns>, depth: usize) {
        if depth > 64 {
            self.unread.get_or_insert_with(|| "a record nested too deep to read".into());
            return;
        }
        match v {
            Value::Obj(m) => {
                for (names, query, raw) in [("names", "query", Raw::Prefix), ("index_patterns", "dls", Raw::Whole)] {
                    let (Some(names), Some(query)) = (m.get(names), m.get(query)) else { continue };
                    if query.is_null() || query.as_str().is_some_and(|q| q.trim().is_empty()) {
                        continue;
                    }
                    let names: Vec<String> = match names {
                        Value::Arr(a) => a.iter().map(Value::to_es_string).collect(),
                        other => vec![other.to_es_string()],
                    };
                    // The lists are shared with the sources read before: copied only for a new one.
                    let named = (names, raw == Raw::Prefix);
                    let pattern = match patterns.numbers.get(&named) {
                        Some(n) => *n,
                        None => {
                            let Patterns { list, numbers, free } = Arc::make_mut(patterns);
                            let n = free.pop().unwrap_or_else(|| {
                                list.push((Vec::new(), raw));
                                list.len() - 1
                            });
                            list[n] = (named.0.clone(), raw);
                            numbers.insert(named, n);
                            n
                        }
                    };
                    self.sources.push(Source { pattern, query: query.clone(), named: Default::default(), key: key.clone() });
                }
                m.values().for_each(|c| self.collect(c, key, patterns, depth + 1));
            }
            Value::Arr(a) => a.iter().for_each(|c| self.collect(c, key, patterns, depth + 1)),
            _ => {}
        }
    }
}

impl Sources {
    /// For each list of names the sources hold, which of `reach` (an index's names) it
    /// reaches. A name with a substitution is the user's to fill in: it reaches them all.
    fn reached<'a>(&self, reach: &'a [String]) -> Vec<Vec<&'a String>> {
        self.patterns.list.iter().map(|(patterns, raw)| reach.iter().filter(|name| patterns.iter().any(|p| p.contains("${") || privileges::index_pattern_matches(p, name, *raw))).collect()).collect()
    }

    /// Whether `source` restricts some reader of an index reached by the names `named` (the
    /// ones its own names reach: [`Self::reached`]): any of them for a role's; for an API
    /// key's, the key is live and reads one of them by its owner's roles and by every set
    /// that limited its makers.
    fn counts(&self, source: &Source, named: &[&String], now_ms: i64) -> bool {
        let Some(key) = &source.key else { return !named.is_empty() };
        if named.is_empty() || key.expiration.is_some_and(|t| t <= now_ms) {
            return false;
        }
        let record = || self.families[1].as_ref().and_then(|keys| keys.get(&key.id));
        // A key whose maker is invalidated or expired reads nothing: its descriptors restrict nobody.
        if record().is_none_or(|k| super::api_keys::maker_problem(self.families[1].as_deref(), k, now_ms).is_some()) {
            return false;
        }
        let limited = key.limited.get_or_init(|| super::permissions_of_descriptors(record().and_then(|k| k.get("limited_by")).unwrap_or(&Value::Null)));
        let makers = key.makers.get_or_init(|| record().and_then(|k| k.get(super::api_keys::MAKERS)).and_then(Value::as_array).into_iter().flatten().map(super::permissions_of_descriptors).collect());
        named.iter().any(|n| {
            let reads = |set: &Vec<Permission>| super::RESTRICTED_READS.iter().any(|a| set.iter().any(|p| p.allows_index(a, n, false)));
            (key.cross || reads(limited)) && makers.iter().all(reads)
        })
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
    let sources = Sources::of(cluster, st);
    named.every = sources.unread.clone();
    let now_ms = crate::time::now_millis();
    let reached = sources.reached(&reach);
    let add = |named: &mut Named, of_keys: bool| {
        for source in sources.all().filter(|s| s.key.is_some() == of_keys && sources.counts(s, &reached[s.pattern], now_ms)) {
            named.merge(source.named.get_or_init(|| {
                let mut of = Named::default();
                of.add_role_query(&source.query);
                of
            }));
        }
    };
    // The roles, then the filters of the aliases the index is read through: the restrictions
    // no caller under one writes.
    add(&mut named, false);
    for filter in idx.aliases.values().filter_map(|a| a.filter.as_ref()) {
        named.add_json(filter);
    }
    if let Some(ds) = md.data_streams.values().find(|d| d.contains(&idx.name)) {
        for filter in md.data_stream_aliases.values().filter_map(|a| a.filters.get(&ds.name)) {
            named.add_json(filter);
        }
    }
    named.by_operators = named.names.clone();
    // The API keys' descriptors.
    add(&mut named, true);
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
    // A runtime field's script reads fields its name doesn't spell (`doc['visibility.keyword']`):
    // a restriction that names one, a field under it or a pattern that reaches it names them all.
    let scripted = |n: &str| {
        idx.mapping.runtime.iter().any(|(k, rf)| {
            rf.params.contains_key("script") && (k == n || k.strip_prefix(n).is_some_and(|r| r.starts_with('.')) || n.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('.')) || (n.contains('*') && crate::xcontent::filter::glob_match(n, k)))
        })
    };
    if let Some(n) = named.names.keys().find(|n| scripted(n)) {
        named.every.get_or_insert_with(|| format!("[{n}], a runtime field whose script reads fields that can't be listed"));
    }
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A record's sources are read once while the record stays the same, and again when it
    /// changes: what restricts an index follows every change of a role or a key, and nothing
    /// else is read again for it.
    #[tokio::test]
    async fn a_records_sources_are_kept_while_the_record_is_the_same() {
        let c = Cluster::in_memory("named-kept").await;
        async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> Value {
            let r = crate::rest::handle(c, crate::rest::EsRequest::json(method, uri, body.to_string())).await;
            assert!(r.status < 300, "{method} {uri}: {} {}", r.status, String::from_utf8_lossy(&r.body));
            crate::json::parse(&r.body).ok().flatten().unwrap_or(Value::Null)
        }
        let role = |field: &str| format!(r#"{{"indices":[{{"names":["i-*"],"privileges":["read"],"query":{{"exists":{{"field":"{field}"}}}}}}]}}"#);
        let key = |name: &str, field: &str| format!(r#"{{"name":"{name}","role_descriptors":{{"d":{}}}}}"#, role(field));
        let id = |v: &Value| v.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        call(&c, "PUT", "/i-1", "{}").await;
        call(&c, "PUT", "/_security/role/r1", &role("a")).await;
        call(&c, "PUT", "/_security/role/r2", &role("b")).await;
        // A role of other names: its list of names keeps its number while its sources are carried over.
        call(&c, "PUT", "/_security/role/rj", &role("jf").replace("i-*", "j-*")).await;
        let k1 = id(&call(&c, "POST", "/_security/api_key", &key("k1", "kf")).await);
        let k2 = id(&call(&c, "POST", "/_security/api_key", &key("k2", "kg")).await);
        let read = |c: &Cluster| {
            let st = c.state();
            let names: Vec<String> = reaching(c, &st, &st.metadata.indices["i-1"], &[]).names.into_keys().collect();
            (Sources::of(c, &st), names.join(","))
        };
        let same = |a: &Arc<Sources>, b: &Arc<Sources>, family: usize, id: &str| Arc::ptr_eq(&a.groups[family][id], &b.groups[family][id]);
        let (s1, names) = read(&c);
        assert_eq!(names, "a,b,kf,kg");
        assert!(Arc::ptr_eq(&s1, &read(&c).0), "the same state: the same sources");

        // A role changes: its own sources are read again, the other role's and every key's are kept.
        call(&c, "PUT", "/_security/role/r1", &role("a2")).await;
        let (s2, names) = read(&c);
        assert_eq!(names, "a2,b,kf,kg");
        assert!(!same(&s1, &s2, 0, "r1") && same(&s1, &s2, 0, "r2") && Arc::ptr_eq(&s1.groups[1], &s2.groups[1]));

        // A key is made: the roles' and the other keys' are kept.
        let k3 = id(&call(&c, "POST", "/_security/api_key", &key("k3", "kh")).await);
        let (s3, names) = read(&c);
        assert_eq!(names, "a2,b,kf,kg,kh");
        assert!(Arc::ptr_eq(&s2.groups[0], &s3.groups[0]) && same(&s2, &s3, 1, &k1) && same(&s2, &s3, 1, &k2) && s3.groups[1].contains_key(&k3));

        // A key's descriptors change: that key's are read again, and the old name is gone.
        call(&c, "PUT", &format!("/_security/api_key/{k1}"), &format!(r#"{{"role_descriptors":{{"d":{}}}}}"#, role("kz"))).await;
        let (s4, names) = read(&c);
        assert_eq!(names, "a2,b,kg,kh,kz");
        assert!(!same(&s3, &s4, 1, &k1) && same(&s3, &s4, 1, &k2) && same(&s3, &s4, 1, &k3));

        // A key is invalidated: it has none; a role is deleted: neither has it.
        call(&c, "DELETE", "/_security/api_key", &format!(r#"{{"ids":["{k2}"]}}"#)).await;
        call(&c, "DELETE", "/_security/role/r2", "").await;
        let (s5, names) = read(&c);
        assert_eq!(names, "a2,kh,kz");
        assert!(!s5.groups[1].contains_key(&k2) && !s5.groups[0].contains_key("r2") && same(&s4, &s5, 1, &k3) && same(&s4, &s5, 0, "r1"));

        // A record that only grows or shrinks: an entry more at the end of a role's `indices`
        // (an array), a descriptor more on a key (an object). Everything that was there
        // compares equal; the record does not.
        let grown = role("a2").replace("}]}", r#"},{"names":["i-1"],"privileges":["read"],"query":{"exists":{"field":"a3"}}}]}"#);
        call(&c, "PUT", "/_security/role/r1", &grown).await;
        assert_eq!(read(&c).1, "a2,a3,kh,kz", "a role with an entry more");
        call(&c, "PUT", "/_security/role/r1", &role("a2")).await;
        assert_eq!(read(&c).1, "a2,kh,kz", "and with it gone again");
        call(&c, "PUT", &format!("/_security/api_key/{k1}"), &format!(r#"{{"role_descriptors":{{"d":{},"d2":{}}}}}"#, role("kz"), role("ky"))).await;
        assert_eq!(read(&c).1, "a2,kh,ky,kz", "a key with a descriptor more");
        call(&c, "PUT", &format!("/_security/api_key/{k1}"), &format!(r#"{{"role_descriptors":{{"d":{}}}}}"#, role("kz"))).await;
        assert_eq!(read(&c).1, "a2,kh,kz", "and with it gone again");

        // Expiry is no change of a record: the clock is asked at every check, of the same sources.
        let k4 = id(&call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"k4","expiration":"1d","role_descriptors":{{"d":{}}}}}"#, role("kx"))).await);
        let (s6, names) = read(&c);
        assert_eq!(names, "a2,kh,kx,kz");
        {
            let st = c.state();
            let names = reach(&st, &st.metadata.indices["i-1"]);
            let reached = s6.reached(&names);
            let source = &s6.groups[1][&k4].sources[0];
            let now = crate::time::now_millis();
            assert!(s6.counts(source, &reached[source.pattern], now), "a live key's descriptor counts");
            assert!(!s6.counts(source, &reached[source.pattern], now + 2 * 86_400_000), "past its expiry it doesn't, with nothing read again");
        }
        // An expiration written on the record is read with the record.
        let expired = k4.clone();
        c.update(move |st| {
            if let Some(m) = crate::xpack::store::family_mut(st, super::super::api_keys::KEYS).get_mut(&expired).and_then(Value::as_object_mut) {
                m.insert("expiration".into(), 1.into());
            }
            Ok(())
        })
        .await
        .unwrap();
        let (s7, names) = read(&c);
        assert_eq!(names, "a2,kh,kz");
        assert!(!same(&s6, &s7, 1, &k4) && same(&s6, &s7, 1, &k3) && Arc::ptr_eq(&s6.groups[0], &s7.groups[0]));

        // A restore of the cluster's state swaps whole families at once: a record that came
        // back different is read again, one that is gone has none, a new one is read, and
        // one that is equal keeps its own.
        let (gone, changed) = (k3.clone(), k1.clone());
        c.update(move |st| {
            let roles = crate::xpack::store::family_mut(st, super::super::users::ROLES);
            let r1 = roles.remove("r1").unwrap_or(Value::Null);
            roles.insert("r9".into(), r1);
            let keys = crate::xpack::store::family_mut(st, super::super::api_keys::KEYS);
            let descriptors = keys.remove(&gone).and_then(|k| k.get("role_descriptors").cloned()).unwrap_or(Value::Null);
            if let Some(m) = keys.get_mut(&changed).and_then(Value::as_object_mut) {
                m.insert("role_descriptors".into(), descriptors);
            }
            Ok(())
        })
        .await
        .unwrap();
        let (s8, names) = read(&c);
        assert_eq!(names, "a2,kh", "the role that came back under another name, and the key with another key's descriptors");
        assert!(!s8.groups[0].contains_key("r1") && s8.groups[0].contains_key("r9") && !s8.groups[1].contains_key(&k3));
        assert!(!same(&s7, &s8, 1, &k1) && same(&s7, &s8, 1, &k4), "the changed key's are read again, the equal key's are kept");

        // The first sources of a cluster with none kept read everything: the same answer.
        *c.xpack.restriction_sources.lock() = None;
        assert_eq!(read(&c).1, "a2,kh");
    }

    fn named(q: &str) -> Named {
        let mut n = Named::default();
        n.add_json(&crate::json::parse(q.as_bytes()).unwrap().unwrap());
        n
    }

    /// The lists of names are as many as the records hold now, whatever was put and deleted
    /// before: what a check matches an index's names against, and what the cache keeps in
    /// memory, don't grow with a role's or a key's updates. (They did: a list outlived its
    /// record, so 60 puts of one role left every later check 20 times slower.)
    #[tokio::test]
    async fn the_lists_of_names_are_as_many_as_the_records_hold() {
        let c = Cluster::in_memory("named-flat").await;
        async fn call(c: &Cluster, method: &str, uri: &str, body: &str) -> Value {
            let r = crate::rest::handle(c, crate::rest::EsRequest::json(method, uri, body.to_string())).await;
            assert!(r.status < 300, "{method} {uri}: {} {}", r.status, String::from_utf8_lossy(&r.body));
            crate::json::parse(&r.body).ok().flatten().unwrap_or(Value::Null)
        }
        // A role or a descriptor of 50 names that no other record has, and that reach `i-1`.
        let entry = |round: usize| {
            let names: Vec<String> = (0..50).map(|n| format!(r#""x{round}-{n}-*""#)).chain([r#""i-*""#.to_string()]).collect();
            format!(r#"{{"indices":[{{"names":[{}],"privileges":["read"],"query":{{"exists":{{"field":"f{round}"}}}}}}]}}"#, names.join(","))
        };
        call(&c, "PUT", "/i-1", "{}").await;
        call(&c, "PUT", "/_security/role/steady", &entry(0)).await;
        // What a check costs beside the sources themselves: the lists it matches the index's
        // names against, and the names in them. And the numbers ever given out.
        let measure = |c: &Cluster| {
            let st = c.state();
            let sources = Sources::of(c, &st);
            let named: Vec<String> = reaching(c, &st, &st.metadata.indices["i-1"], &[]).names.into_keys().collect();
            let lists = sources.patterns.list.iter().filter(|(names, _)| !names.is_empty()).count();
            let names: usize = sources.patterns.list.iter().map(|(names, _)| names.len()).sum();
            assert_eq!(sources.reached(&reach(&st, &st.metadata.indices["i-1"])).len(), sources.patterns.list.len(), "a check matches every numbered list");
            (lists, names, sources.patterns.list.len(), named.join(","))
        };
        let (lists, names, numbers, named) = measure(&c);
        assert_eq!((lists, names, named.as_str()), (1, 51, "f0"));

        // One role put again and again with other names, a check between: one list more while it lives.
        for round in 1..=40 {
            call(&c, "PUT", "/_security/role/churn", &entry(round)).await;
            let now = measure(&c);
            assert_eq!((now.0, now.1, now.3.as_str()), (lists + 1, names + 51, format!("f0,f{round}").as_str()), "round {round}");
            assert!(now.2 <= numbers + 2, "round {round}: numbers are given again, {} of them", now.2);
        }
        // The same through one API key's updates.
        let key = call(&c, "POST", "/_security/api_key", &format!(r#"{{"name":"churn","role_descriptors":{{"d":{}}}}}"#, entry(100))).await;
        let key = key.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        for round in 101..=140 {
            call(&c, "PUT", &format!("/_security/api_key/{key}"), &format!(r#"{{"role_descriptors":{{"d":{}}}}}"#, entry(round))).await;
            let now = measure(&c);
            assert_eq!((now.0, now.1, now.3.as_str()), (lists + 2, names + 102, format!("f0,f{round},f40").as_str()), "round {round}");
            assert!(now.2 <= numbers + 3, "round {round}: numbers are given again, {} of them", now.2);
        }
        // Deleted and invalidated: as before either was made.
        call(&c, "DELETE", "/_security/role/churn", "").await;
        call(&c, "DELETE", "/_security/api_key", &format!(r#"{{"ids":["{key}"]}}"#)).await;
        let after = measure(&c);
        assert_eq!((after.0, after.1, after.3.as_str()), (lists, names, "f0"), "after the role and the key are gone");
        // A list that comes back takes a number again and is matched again.
        call(&c, "PUT", "/_security/role/churn", &entry(7)).await;
        let back = measure(&c);
        assert_eq!((back.0, back.1, back.3.as_str()), (lists + 1, names + 51, "f0,f7"));
        assert!(back.2 <= numbers + 3);
    }

    #[test]
    fn a_string_term_alone_says_its_fields_type() {
        let lits = |l: &[&str]| Some(l.iter().map(|s| s.to_string()).collect::<BTreeSet<String>>());
        let n = named(r#"{"bool":{"filter":[{"term":{"a":"x"}},{"terms":{"b":["x","y"]}},{"term":{"c":5}},{"terms":{"d":["x",1]}}],"must_not":[{"range":{"e":{"lte":"5"}}},{"exists":{"field":"obj"}},{"term":{"a":"z"}}]}}"#);
        assert!(n.every.is_none());
        assert_eq!(n.names, BTreeMap::from([("a".into(), lits(&["x", "z"])), ("b".into(), lits(&["x", "y"])), ("c".into(), None), ("d".into(), None), ("e".into(), None), ("obj".into(), None)]));
        // Named another way as well: no longer a string term alone, whichever comes first.
        for q in [r#"{"bool":{"filter":[{"term":{"a":"x"}},{"prefix":{"a":"x"}}]}}"#, r#"{"bool":{"filter":[{"prefix":{"a":"x"}},{"term":{"a":"x"}}]}}"#] {
            assert_eq!(named(q).names, BTreeMap::from([("a".into(), None)]), "{q}");
        }
        let n = named(r#"{"nested":{"path":"p","query":{"term":{"p.a":{"value":"x","case_insensitive":true}}}}}"#);
        assert_eq!(n.names, BTreeMap::from([("p".into(), None), ("p.a".into(), None)]));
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
