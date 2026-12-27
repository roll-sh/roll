//! The Query DSL against an index (`QueryBuilder.toQuery`): each parsed [`Query`] becomes an
//! engine query over the shard's field numbers, with the field type's rules (`MappedFieldType`
//! `termQuery` / `rangeQuery` / `prefixQuery` …), Elasticsearch's boosts (`BoostQuery` around
//! anything but match-none), named queries, unmapped-field handling and error texts.
//!
//! Full-text analysis (match family, multi_match, query_string) lives in [`super::text`].

use super::text;
use crate::breaker::SharedReservation;
use crate::cluster::Cluster;
use crate::engine::fields::{FieldInfo, FieldTable, IGNORED_FIELD, Kind, NESTED_PATH_FIELD, ROUTING_FIELD};
use crate::error::{EsError, EsResult};
use crate::json::{Number, Value};
use crate::meta::{ClusterState, IndexMeta};
use crate::query::Query;
use crate::query::term_level::Fuzziness;
use search_codec::points::encode;
use search_index::query::{
    BooleanQuery, BoostQuery, ConstantScoreQuery, DisMaxQuery, DocValuesRangeQuery, DocValuesTermsQuery, DvRange, FieldExistsQuery,
    MatchAllQuery, MatchNoneQuery, MultiTermQuery, Occur, PointInSetQuery, PointType, RewriteMethod,
    TermQuery, ToParentQuery, patterns,
};
use search_index::schema::ID_FIELD;
use search_index::{QueryRef, Searcher};
use std::cell::RefCell;
use std::sync::Arc;

/// The filters a shard's documents pass before a request's query sees them.
#[derive(Clone, Debug, Default)]
pub struct DocFilter {
    /// The filters of the filtered aliases the index was reached through. A request's runtime
    /// fields apply to them, as in Elasticsearch.
    pub alias: Option<Query>,
    /// The reader's document level security, built with [`QueryCtx::restricted_to`].
    pub security: Option<Restrictions>,
}

impl DocFilter {
    /// Both filters as one (`None`: neither applies). Both are the owner's: a browser key's
    /// policy doesn't hold them ([`QueryCtx::owner_filter`]).
    pub fn build(&self, ctx: &QueryCtx) -> EsResult<Option<QueryRef>> {
        let alias = self.alias.as_ref().map(|q| ctx.owner_filter(q)).transpose()?;
        let security = match &self.security {
            Some(r) => Some(ctx.restricted_to(r)?),
            None => None,
        };
        Ok(match (alias, security) {
            // The two as one clause that merges with nothing: a plain `bool` of them would be
            // dropped beside a reader's `bool` of the same text.
            (Some(a), Some(s)) => Some(Restriction::all([a, s])),
            (a, s) => a.or(s),
        })
    }
}

/// A reader's document restriction on one index: the filters a document must match, every
/// one of them. There is one per permission set that restricts the reader (an API key's own
/// descriptors, its owner's roles, each a set), and one for the aliases that bound a set.
/// They are kept apart, never joined into one query: each is built as a [`Restriction`] of
/// its own ([`QueryCtx::restricted_to`]).
#[derive(Clone, Debug)]
pub struct Restrictions(pub Vec<Query>);

impl Restrictions {
    /// The restriction built in `own`, a security filter's context ([`QueryCtx::for_security`]).
    pub fn build_in(&self, own: &QueryCtx) -> EsResult<QueryRef> {
        let mut built = Vec::with_capacity(self.0.len());
        for q in &self.0 {
            built.push(Restriction::of(own.restriction_filter(q)?));
        }
        Ok(match built.len() {
            1 => built.remove(0),
            _ => Restriction::all(built),
        })
    }
}

/// One filter of a reader's document restriction, as a clause of the query it restricts.
///
/// A `bool` query's rewrite merges clauses of one type and text, as Lucene's merges equal
/// ones: a filter a `must` clause repeats is dropped, and equal filters become one. Text
/// doesn't say what a clause matches for whoever built it. A script prints its params untyped
/// and reads its context's fields (the request's `runtime_mappings`, the reader's field level
/// security), and a term prints `field:value`, which a field name with a colon repeats. A
/// reader's own query with the restriction's text, an alias's filter, or an API key's own
/// descriptor beside its owner's role query would otherwise stand in for the restriction.
///
/// So a restriction is a clause of its own type that merges with nothing
/// ([`search_index::search::Query::merges_by_text`]): it is one clause only with itself. It
/// searches, explains and prints as the query it holds.
#[derive(Debug)]
pub struct Restriction(QueryRef);

impl Restriction {
    /// `q` as a restriction. A query that matches every document or none is the same query
    /// whoever built it, and callers ask for those by type.
    pub(crate) fn of(q: QueryRef) -> QueryRef {
        if q.as_any().is::<MatchNoneQuery>() || q.as_any().is::<MatchAllQuery>() { q } else { arc(Restriction(q)) }
    }

    /// Filters a document must match, every one, as one clause that merges with nothing: the
    /// sets of a reader's restriction, or the filter of the alias an index is read through
    /// beside the reader's restriction. A `bool` of them is a `bool` like any a request
    /// builds, and a request's `bool` that prints alike would stand in for it; held in a
    /// restriction it is no request's clause. The filters inside stay what they were (each
    /// set its own restriction, which never merge with one another).
    pub(crate) fn all(filters: impl IntoIterator<Item = QueryRef>) -> QueryRef {
        arc(Restriction(arc(filters.into_iter().fold(BooleanQuery::new(), |b, q| b.add(Occur::Filter, q)))))
    }

    /// The query it holds, for what looks at a built query's shape (which fields it reads).
    pub fn inner(&self) -> &QueryRef {
        &self.0
    }
}

impl search_index::search::Query for Restriction {
    fn weight(&self, s: &Searcher, mode: search_index::ScoreMode, boost: f32) -> search_index::Result<Box<dyn search_index::Weight>> {
        self.0.weight(s, mode, boost)
    }
    fn rewrite(&self, s: &Searcher) -> search_index::Result<Option<QueryRef>> {
        Ok(self.0.rewrite(s)?.map(Restriction::of))
    }
    fn lucene_string(&self, schema: &search_index::Schema) -> String {
        self.0.lucene_string(schema)
    }
    /// Nothing: what visits a query marks its terms in the reader's hits (a highlight with
    /// `require_field_match: false`), and a restriction's terms aren't the reader's query.
    fn visit(&self, _v: &mut dyn search_index::search::QueryVisitor) {}
    fn cache_identity(&self, h: &mut dyn std::hash::Hasher) -> bool {
        self.0.cache_identity(h)
    }
    fn merges_by_text(&self) -> bool {
        false
    }
    fn profile_name(&self) -> String {
        self.0.profile_name()
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// What converting a query needs: the index's fields, its shard's searcher, the cluster.
pub struct QueryCtx<'a> {
    pub cluster: &'a Cluster,
    pub st: &'a ClusterState,
    pub idx: &'a IndexMeta,
    /// The fields the context's reader sees. A query expands a pattern over it through
    /// [`QueryCtx::matching`] only, never `table.matching`: a security filter's expansions
    /// are checked there.
    pub table: &'a Arc<FieldTable>,
    pub searcher: &'a Searcher,
    pub now_ms: i64,
    /// The nested scope a query runs in (`nested` queries set it for their inner query).
    pub nested: RefCell<Option<String>>,
    /// Named queries (`_name`), for `matched_queries`.
    pub named: RefCell<Vec<(String, QueryRef)>>,
    /// `search.allow_expensive_queries` (a browser key's policy aside: [`Self::allows_expensive`]).
    pub allow_expensive: bool,
    /// Converting the owner's own filter (an alias filter, a role's document query, a browser
    /// key's `filter`): a browser key's policy doesn't hold it ([`Self::owner_filter`]).
    pub owner: std::cell::Cell<bool>,
    /// Inner hits definitions met while converting (`nested`, `has_child`, `has_parent`).
    pub inner_hits: RefCell<Vec<InnerHitsDef>>,
    /// The shard id within the index (random_score salting).
    pub shard: u32,
    /// Deprecation warnings raised while converting.
    pub warnings: RefCell<Vec<String>>,
    /// The request's `runtime_mappings` (the mapping's `runtime` section applies too).
    pub runtime_mappings: Option<crate::json::Map>,
    /// Where runtime fields resolve: the search's scope, or a fixed one (a security filter's,
    /// [`QueryCtx::for_security`]).
    pub runtime_source: super::runtime::RuntimeSource,
    /// Constant-scoring join queries built so far (see [`super::join`]).
    pub constant_joins: std::cell::Cell<u32>,
    /// What the queries built here hold beyond their size in the request. Whatever keeps one
    /// longer than this context keeps a clone ([`super::ShardResult`], [`super::aggs::Lookup`]).
    pub held: SharedReservation,
    /// The searched shard's document filters: `knn` queries take them as more pre-filters.
    pub filter: DocFilter,
    /// Converting the query of nested inner hits: `knn` queries become exact searches over
    /// every vector (`InnerHitsRewriteContext` → `ExactKnnQueryBuilder`).
    pub exact_knn: std::cell::Cell<bool>,
    /// Unmapped fields are errors (percolator queries, `allow_unmapped_fields: false`): the
    /// first one met is recorded in `unmapped`.
    pub strict_unmapped: std::cell::Cell<bool>,
    pub unmapped: RefCell<Option<String>>,
    /// In a security filter's context: why the filter being built reads its field another
    /// way than its text says (a numeric range on a string field), so it matches nothing
    /// ([`QueryCtx::restriction_filter`]).
    pub ill_typed: RefCell<Option<String>>,
    /// A security filter's context ([`QueryCtx::for_security`]): a runtime field never stands
    /// in for an indexed one, and one it reaches is evaluated or the filter doesn't build.
    pub restriction: bool,
    /// The first field such a context was asked for that is only a runtime field of the
    /// mapping and that the query asking didn't evaluate ([`QueryCtx::note_runtime_only`]).
    /// It isn't a field that is merely unmapped (a negated clause on an unmapped field
    /// matches every document): the filter doesn't build ([`QueryCtx::to_query`]).
    pub runtime_only: RefCell<Option<String>>,
    /// `percolate` queries met (matched slots, the percolated documents' index).
    pub percolate: RefCell<Vec<Arc<super::percolate::Percolated>>>,
    /// Whose reads the query's lookups of other documents make (inner hits fetch through it).
    pub security: Reader,
    /// The loopback remote the shard is searched through ([`super::Target::cluster`]): the
    /// request's queries, sorts and aggregations see `_index` as `alias:index`, as a remote's
    /// shard does (`SearchIndexNameMatcher`, `IndexFieldMapper`). A security filter's context
    /// never has one ([`QueryCtx::for_security`]): a role's `_index` is the real index.
    pub remote: Option<Arc<str>>,
}

/// The reader a query reads other documents for (a `percolate` or `indexed_shape` document):
/// given to every [`QueryCtx`], so none can read around a reader's document and field level
/// security by not saying whose query it is.
#[derive(Clone, Debug)]
pub enum Reader {
    /// Not a reader's query (stored percolator queries, ES|QL's plans): lookups are refused.
    Unset,
    /// A reader no document or field level security restricts (a superuser, the cluster's own).
    Unrestricted,
    Restricted(crate::xpack::security::dls::ReadSecurity),
}

impl Reader {
    pub fn of(security: Option<crate::xpack::security::dls::ReadSecurity>) -> Reader {
        match security {
            Some(s) => Reader::Restricted(s),
            None => Reader::Unrestricted,
        }
    }

    /// A lookup in `index` (the name it was asked by) as the reader ([`ReadSecurity::authorize`]),
    /// then the restrictions to read it under; an error for [`Reader::Unset`].
    ///
    /// [`ReadSecurity::authorize`]: crate::xpack::security::dls::ReadSecurity::authorize
    pub fn read_lookup(&self, st: &crate::meta::ClusterState, now_ms: i64, action: &str, index: &str) -> EsResult<Option<&crate::xpack::security::dls::ReadSecurity>> {
        let sec = self.read_as()?;
        if let Some(s) = sec {
            s.authorize(st, now_ms, action, index)?;
        }
        Ok(sec)
    }

    /// The restrictions to read under; an error for [`Reader::Unset`].
    pub fn read_as(&self) -> EsResult<Option<&crate::xpack::security::dls::ReadSecurity>> {
        match self {
            Reader::Unset => Err(EsError::illegal_argument("this query can't read other documents")),
            Reader::Unrestricted => Ok(None),
            Reader::Restricted(s) => Ok(Some(s)),
        }
    }

    /// A browser key's policy, when the reader is one.
    pub fn browser(&self) -> Option<&crate::xpack::security::browser::Policy> {
        match self {
            Reader::Restricted(s) => s.browser(),
            _ => None,
        }
    }

    /// The restrictions a fetch (inner hits) applies: [`Reader::Unset`] fetches as no one.
    pub fn restricted(&self) -> Option<crate::xpack::security::dls::ReadSecurity> {
        match self {
            Reader::Restricted(s) => Some(s.clone()),
            _ => None,
        }
    }
}

/// An `inner_hits` request found in the query tree.
#[derive(Clone)]
pub struct InnerHitsDef {
    pub name: String,
    pub spec: crate::query::joining::InnerHits,
    /// The nested path (nested inner hits).
    pub nested_path: Option<String>,
    /// The child query (filter of docs eligible as inner hits, scored).
    pub query: QueryRef,
    /// Parent/child inner hits (`has_child`, `has_parent`).
    pub join: Option<super::join::JoinInner>,
    /// Inner hits of `nested` queries inside this one's query: rendered under each of this
    /// definition's hits (`InnerHitsContext` tree).
    pub children: Vec<InnerHitsDef>,
    /// `query`'s weight, built on the first hit and shared by the rest: a definition belongs
    /// to the shard whose query built it, and its hits are fetched from that shard's searcher.
    pub weight: Arc<std::sync::OnceLock<Box<dyn search_index::Weight>>>,
}

pub fn arc<Q: search_index::Query + 'static>(q: Q) -> QueryRef {
    Arc::new(q)
}

/// What the shard-independent part of `QueryBuilder.rewrite` turns a query into, when that is
/// `match_all` (`Some(true)`) or `match_none` (`Some(false)`).
pub(crate) fn rewrites_to(q: &crate::query::Query) -> Option<bool> {
    use crate::query::Query;
    match q {
        Query::MatchAll(_) => Some(true),
        Query::MatchNone(_) => Some(false),
        Query::Bool(b) => bool_rewrite(b),
        // `ConstantScoreQueryBuilder.doRewrite`: a filter that matches nothing.
        Query::ConstantScore(c) => (rewrites_to(&c.filter) == Some(false)).then_some(false),
        // `IdsQueryBuilder.doRewrite`.
        Query::Ids(i) if i.ids.is_empty() => Some(false),
        // `BoostingQueryBuilder.doRewrite` / `FunctionScoreQueryBuilder.doRewrite`: a positive
        // (inner) query that rewrites to any `MatchNoneQueryBuilder`, a user's one included.
        Query::Boosting(b) => (rewrites_to(&b.positive) == Some(false)).then_some(false),
        Query::FunctionScore(f) => (rewrites_to(&f.query) == Some(false)).then_some(false),
        _ => None,
    }
}

/// `BoolQueryBuilder.doRewrite`: no clause is `match_all`; a required clause that matches
/// nothing, a prohibited one that matches everything, or only optional clauses that all match
/// nothing make `match_none`.
fn bool_rewrite(b: &crate::query::compound::Bool) -> Option<bool> {
    if b.must.is_empty() && b.filter.is_empty() && b.must_not.is_empty() && b.should.is_empty() {
        return Some(true);
    }
    if b.must.is_empty() && b.filter.is_empty() && b.must_not.is_empty() && b.should.iter().all(|q| rewrites_to(q) == Some(false)) {
        return Some(false);
    }
    let none = |qs: &[crate::query::Query]| qs.iter().any(|q| rewrites_to(q) == Some(false));
    if none(&b.must) || none(&b.filter) || b.must_not.iter().any(|q| rewrites_to(q) == Some(true)) {
        return Some(false);
    }
    None
}

pub fn match_none(reason: &str) -> QueryRef {
    arc(MatchNoneQuery::new(reason))
}

/// `QueryShardException` ("failed to create query: …") wrapping a conversion error
/// (`SearchExecutionContext.toQuery` rethrows `QueryShardException`s and `ParsingException`s).
pub fn shard_exception(idx: &IndexMeta, e: EsError) -> EsError {
    // No memory for the query now (429): nothing is wrong with it, and a client tries again.
    if e.kind == "query_shard_exception" || e.kind == "parsing_exception" || e.status == 429 {
        return e;
    }
    let reason = format!("failed to create query: {}", e.reason());
    EsError::new(400, "query_shard_exception", reason).with_meta("index_uuid", idx.uuid.as_str()).with_meta("index", idx.name.as_str()).caused_by(e)
}

/// `ICUCollationKeywordFieldMapper`'s refusal of term-pattern queries (collation keys keep no
/// characters to match).
fn collation_refuses(f: &FieldInfo, query: &str) -> EsResult<()> {
    if f.ty == "icu_collation_keyword" {
        return Err(EsError::java(500, "unsupported_operation_exception", format!("[{query}] queries are not supported on [icu_collation_keyword] fields.")));
    }
    Ok(())
}

/// A `query_shard_exception` of its own (no cause).
pub fn qse(ctx: &QueryCtx, reason: impl Into<String>) -> EsError {
    EsError::new(400, "query_shard_exception", reason).with_meta("index_uuid", ctx.idx.uuid.as_str()).with_meta("index", ctx.idx.name.as_str())
}

impl<'a> QueryCtx<'a> {
    pub fn new(cluster: &'a Cluster, st: &'a ClusterState, idx: &'a IndexMeta, table: &'a Arc<FieldTable>, searcher: &'a Searcher, now_ms: i64, security: Reader) -> QueryCtx<'a> {
        let allow = st.metadata.cluster_setting("search.allow_expensive_queries").is_none_or(|v| v != "false");
        QueryCtx {
            cluster,
            st,
            idx,
            table,
            searcher,
            now_ms,
            nested: RefCell::new(None),
            named: RefCell::new(Vec::new()),
            allow_expensive: allow,
            owner: std::cell::Cell::new(false),
            inner_hits: RefCell::new(Vec::new()),
            shard: 0,
            warnings: RefCell::new(Vec::new()),
            runtime_mappings: None,
            runtime_source: super::runtime::RuntimeSource::Ambient,
            constant_joins: std::cell::Cell::new(0),
            held: SharedReservation::default(),
            filter: DocFilter::default(),
            exact_knn: std::cell::Cell::new(false),
            strict_unmapped: std::cell::Cell::new(false),
            unmapped: RefCell::new(None),
            ill_typed: RefCell::new(None),
            restriction: false,
            runtime_only: RefCell::new(None),
            percolate: RefCell::new(Vec::new()),
            security,
            remote: None,
        }
    }

    /// This context on a loopback remote's shard ([`QueryCtx::remote`]).
    pub fn in_remote(mut self, remote: Option<Arc<str>>) -> QueryCtx<'a> {
        self.remote = remote;
        self
    }

    /// `_index` as the request's queries, sorts and aggregations see it.
    pub fn shown_index(&self) -> String {
        match &self.remote {
            Some(alias) => format!("{alias}:{}", self.idx.name),
            None => self.idx.name.clone(),
        }
    }

    /// This context for queries kept as long as those `held` is charged for.
    pub fn holding(mut self, held: &SharedReservation) -> QueryCtx<'a> {
        self.held = held.clone();
        self
    }

    /// This context for a security filter (document level security: a role's, an API key's role
    /// descriptors', OpenSearch Security's `dls`, the filters of the aliases that bound a
    /// reader). The request's runtime fields don't exist there (Elasticsearch applies the
    /// filter to the shard's reader, before the request). Of the mapping's it sees the ones
    /// no indexed field sits under ([`super::runtime::RuntimeScope::of_restriction`]), as
    /// Elasticsearch's role queries do: a role's query on a runtime field runs its script.
    /// One mapped over an indexed field never stands in for it, where Elasticsearch's does:
    /// whoever may change a mapping could give an indexed field the filter reads a script
    /// that answers what the filter wants, for every document.
    ///
    /// A runtime field the filter reaches is evaluated or the filter doesn't build
    /// (`runtime_only`), and its documents are hidden, whatever the clause: a `lookup` field,
    /// a composite's own name, a field reached by an `exists` on an object path or a pattern,
    /// and any query that has no runtime form would otherwise take the field for unmapped,
    /// and a negated clause on an unmapped field excludes nothing.
    ///
    /// It is built on the index's whole field table, never the reader's: field level security
    /// hides fields from what the reader sees and queries, not from its own restriction
    /// (Elasticsearch runs a role query on the shard's reader, below field level security). A
    /// role's query on a field the same role hides would otherwise find it unmapped, and a
    /// negated clause on an unmapped field excludes nothing.
    pub fn for_security(&self) -> EsResult<QueryCtx<'a>> {
        let table: &'a Arc<FieldTable> = self.table.base.as_ref().unwrap_or(self.table);
        // A role query reads no other document (`Reader::Unset`): Elasticsearch's can't fetch.
        let mut c = QueryCtx::new(self.cluster, self.st, self.idx, table, self.searcher, self.now_ms, Reader::Unset);
        c.shard = self.shard;
        // The owner's filter: a browser key's policy doesn't hold it (its `filter` is in it).
        c.owner.set(true);
        c.nested.replace(self.nested.borrow().clone());
        c.held = self.held.clone();
        let scope = super::runtime::RuntimeScope::of_restriction(&self.cluster.scripts, self.cluster.state(), self.idx, table, self.shard as i32)?;
        c.runtime_source = super::runtime::RuntimeSource::Fixed(scope);
        c.restriction = true;
        // A field a restriction names and the index doesn't map is recorded
        // ([`Self::restriction_filter`]).
        c.strict_unmapped.set(true);
        Ok(c)
    }

    /// One filter of a restriction, built in this context (a security filter's:
    /// [`Self::for_security`]). **It fails closed**: the filter matches nothing, whatever
    /// clause the field is under (a `must_not` too), when
    ///
    /// - it names a field the index doesn't map, by a name or by a pattern that reaches no
    ///   field. What an unmapped field means is whoever maps it next to say: the first
    ///   document that carries it picks its type, and a document can keep it from ever being
    ///   mapped (a field limit that ignores what is past it). On Elasticsearch a negated
    ///   clause on an unmapped field matches every document;
    /// - a `range` reads a string field with a bound that is a number or date math: the
    ///   field would compare as text (`"10" <= "5"`), which isn't what the range says;
    /// - it reads a field a document of a writer under a restriction gave its type
    ///   ([`Self::note_typed_by_restricted`]).
    ///
    /// Not unmapped: a metadata field by its exact name, a runtime field of the mapping, and
    /// (for `exists`) an object's path that has a mapped leaf. A query that fails to build (a
    /// value its field can't parse) is an error as before, and the reader reads nothing.
    ///
    /// These are a second line. The first is that a field a restriction names never gets
    /// its type from a writer under a restriction
    /// ([`crate::xpack::security::named`]): what is mapped under a restriction's name was
    /// mapped by someone who reads every document of the index.
    pub fn restriction_filter(&self, q: &Query) -> EsResult<QueryRef> {
        self.unmapped.borrow_mut().take();
        self.ill_typed.borrow_mut().take();
        let filter = self.owner_filter(q)?;
        if let Some(field) = self.unmapped.borrow_mut().take() {
            return Ok(match_none(&format!("a document restriction names [{field}], which the index doesn't map")));
        }
        if let Some(why) = self.ill_typed.borrow_mut().take() {
            return Ok(match_none(&why));
        }
        Ok(filter)
    }

    /// Whether `name`, which no indexed field answers to, still names something of the index
    /// a restriction may ask for: a metadata field, by its exact name (`_flag` is a field
    /// like any other), or a runtime field of the mapping (evaluated, or noted:
    /// [`Self::note_runtime_only`]). Not an object's path: `exists` expands one to its
    /// leaves ([`Self::exists_query`]), and no other query reads one. Not a name with a `*`
    /// in a query that takes no pattern.
    fn named_otherwise(&self, name: &str) -> bool {
        crate::mapping::METADATA_FIELDS.contains(&name) || self.idx.mapping.runtime.contains_key(name) || self.idx.mapping.runtime_answers(name)
    }

    /// Records `name` as something the restriction being built names and the index doesn't
    /// map ([`Self::restriction_filter`]), for a query that would otherwise let it pass
    /// (`ignore_unmapped`). Nothing outside a security filter's context.
    pub(crate) fn unmapped_for_restriction(&self, name: &str) {
        if self.restriction && self.strict_unmapped.get() && self.unmapped.borrow().is_none() {
            *self.unmapped.borrow_mut() = Some(name.to_string());
        }
    }

    /// In a security filter's context, notes a field (or runtime field) the restriction reads
    /// whose type a document of a writer under a restriction gave it
    /// ([`crate::meta::IndexMeta::typed_by_restricted`]): the restriction matches nothing
    /// ([`Self::restriction_filter`]) until a caller that reads every document states the
    /// field's type. No restriction named the field when it was mapped (the document would
    /// have been refused), so this is a restriction that came after: a role made later, an
    /// alias added later, a key that isn't in the cluster's state.
    fn note_typed_by_restricted(&self, field: &str) {
        if self.restriction && !self.idx.typed_by_restricted.is_empty() && self.idx.typed_by_restricted.contains(field) {
            self.ill_typed.borrow_mut().get_or_insert_with(|| format!("a document restriction names [{field}], which a document of a writer under a restriction mapped: put the field's mapping to state its type"));
        }
    }

    /// In a security filter's context, records a name or pattern that reaches no field of
    /// the index, indexed or runtime, as unmapped ([`Self::restriction_filter`]): an object
    /// with no mapped leaf under it too (`obj.*`, what `exists` expands), since which leaf
    /// it gets first is its next writer's to say.
    fn note_unreached(&self, pattern: &str) {
        if !self.restriction || !self.strict_unmapped.get() || self.unmapped.borrow().is_some() {
            return;
        }
        let unreached = match pattern.contains('*') {
            false => !self.named_otherwise(pattern),
            true => {
                let below = pattern.strip_suffix(".*").is_some_and(|o| !o.contains('*') && self.named_otherwise(o));
                let runtime = self.idx.mapping.runtime.iter().any(|(key, rf)| {
                    let subs = rf.params.get("fields").and_then(Value::as_object).filter(|_| rf.ty == "composite");
                    crate::xcontent::filter::glob_match(pattern, key) || subs.is_some_and(|s| s.keys().any(|sub| crate::xcontent::filter::glob_match(pattern, &format!("{key}.{sub}"))))
                });
                !below && !runtime
            }
        };
        if unreached {
            *self.unmapped.borrow_mut() = Some(pattern.to_string());
        }
    }

    /// A reader's document restriction as a filter of this context's queries: each of its
    /// filters built in a security filter's context ([`Self::for_security`]) and kept a clause
    /// of its own ([`Restriction`]). Every place a restriction meets a request's query, an
    /// alias's filter or another restriction builds it here (or with
    /// [`Restrictions::build_in`], for a read by id).
    pub fn restricted_to(&self, r: &Restrictions) -> EsResult<QueryRef> {
        r.build_in(&self.for_security()?)
    }

    /// Records the first runtime field a security filter asks for without evaluating it, by
    /// `name` or by a pattern (`*`) that reaches it, when no indexed field is under its name.
    /// The names are the ones a search sees: each key of the mapping's `runtime` section (a
    /// `lookup` field too), and a composite's sub-fields as `{key}.{sub}`.
    ///
    /// `read`: the caller takes the runtime fields of the filter's scope that it reaches
    /// ([`Self::runtime_field`], [`Self::runtime_matching`]), so only what the scope doesn't
    /// hold is noted (a `lookup` field, a composite's own name, a name over a `flattened`
    /// key). Every other caller looks for an indexed field (`field`, `matching`): there the
    /// field would pass for unmapped.
    fn note_runtime_only(&self, name: &str, read: bool) {
        let runtime = &self.idx.mapping.runtime;
        if !self.restriction || runtime.is_empty() || self.runtime_only.borrow().is_some() {
            return;
        }
        let scope = match &self.runtime_source {
            super::runtime::RuntimeSource::Fixed(Some(s)) if read => Some(s),
            _ => None,
        };
        let pattern = name.contains('*');
        let asked = |n: &str| if pattern { crate::xcontent::filter::glob_match(name, n) } else { n == name };
        for (key, rf) in runtime {
            let subs = if rf.ty == "composite" { rf.params.get("fields").and_then(Value::as_object) } else { None };
            // A pattern such a caller expands leaves out what Elasticsearch's expansion leaves
            // out: a composite's own name (no field) and a `lookup` field (not searchable).
            let own = if read && pattern && (rf.ty == "composite" || rf.ty == "lookup") { None } else { Some(key.clone()) };
            let mut names = own.into_iter().chain(subs.into_iter().flat_map(|m| m.keys()).map(|sub| format!("{key}.{sub}")));
            if let Some(n) = names.find(|n| asked(n) && self.table.get(n).is_none() && scope.is_none_or(|s| s.field(n).is_none())) {
                *self.runtime_only.borrow_mut() = Some(n);
                return;
            }
        }
    }

    /// The indexed fields a pattern (or a name) reaches (the field table's `matching`), as every
    /// query that expands one asks: a security filter's pattern that reaches a runtime-only
    /// field is noted ([`Self::note_runtime_only`]), since leaving the field out would let a
    /// negated clause through.
    pub fn matching(&self, pattern: &str) -> Vec<String> {
        self.note_runtime_only(pattern, false);
        let found = self.table.matching(pattern);
        if found.is_empty() {
            self.note_unreached(pattern);
        }
        found.iter().for_each(|f| self.note_typed_by_restricted(f));
        found
    }

    /// The indexed fields a pattern reaches, for a caller that takes the runtime fields it
    /// reaches from [`Self::runtime_matching`] as well and builds each one's query by its
    /// name (which evaluates it, or notes it: [`Self::runtime_field`], [`Self::field`]).
    pub fn matching_beside_runtime(&self, pattern: &str) -> Vec<String> {
        let found = self.table.matching(pattern);
        if found.is_empty() {
            self.note_unreached(pattern);
        }
        found.iter().for_each(|f| self.note_typed_by_restricted(f));
        found
    }

    /// The reader's document restriction on this index as a filter (`None`: it sees every
    /// document, or this is a security filter's own context): what a query that reaches
    /// documents other than the one it scores (a join's other side) keeps to, as
    /// Elasticsearch's document level security hides them from the shard's reader.
    pub fn visible(&self) -> EsResult<Option<QueryRef>> {
        let Reader::Restricted(sec) = &self.security else { return Ok(None) };
        match sec.documents(self.cluster, crate::xpack::security::dls::READ, &self.idx.name)? {
            Some(r) => Ok(Some(self.restricted_to(&r)?)),
            None => Ok(None),
        }
    }

    /// The runtime field `name`: the mapping's `runtime` section shadows concrete fields of
    /// the same name, a request's `runtime_mappings` shadow both.
    pub fn runtime_field(&self, name: &str) -> Option<Arc<super::runtime::RtField>> {
        if self.idx.mapping.runtime.is_empty() && self.runtime_mappings.as_ref().is_none_or(|r| r.is_empty()) {
            return None;
        }
        if let super::runtime::RuntimeSource::Fixed(scope) = &self.runtime_source {
            self.note_runtime_only(name, true);
            self.note_typed_by_restricted(name);
            return scope.as_ref().and_then(|s| s.field(name).cloned());
        }
        // The shard's scope has them parsed already. (It holds the reader's masked fields
        // too: no query reads those, [`Self::masked_field`].)
        if let Some(scope) = super::runtime::RuntimeScope::ambient()
            && scope.index_name() == self.idx.name
        {
            return scope.field(name).filter(|_| self.table.mask_spec(name).is_none()).cloned();
        }
        super::runtime::RuntimeFields::of_index(&self.idx.mapping, self.runtime_mappings.as_ref()).ok()?.get(name).cloned()
    }

    /// The reader's masked keyword field `name` (OpenSearch Security), for what reads its
    /// values: a sort. Its values are the hashes `_source` prints. A query never gets it
    /// ([`Self::runtime_field`]): no term, prefix, range or `exists` matches a masked field,
    /// by its clear value or by its hash, as on OpenSearch 3.9.0.
    pub fn masked_field(&self, name: &str) -> Option<Arc<super::runtime::RtField>> {
        self.table.mask_spec(name).filter(|m| m.keyword).map(|_| super::runtime::masked_field(name.to_string()))
    }

    /// Runtime fields matching a field pattern, but `geo_point` ones (no text search), sorted.
    pub fn runtime_matching(&self, pattern: &str) -> Vec<String> {
        if self.idx.mapping.runtime.is_empty() && self.runtime_mappings.as_ref().is_none_or(|r| r.is_empty()) {
            return Vec::new();
        }
        let keep = |rt: &super::runtime::RuntimeFields| rt.matching(pattern).into_iter().filter(|n| rt.get(n).is_some_and(|f| f.ty != super::runtime::RtType::GeoPoint) && self.table.mask_spec(n).is_none()).collect();
        if let super::runtime::RuntimeSource::Fixed(scope) = &self.runtime_source {
            self.note_runtime_only(pattern, true);
            return scope.as_ref().map(|s| keep(s.fields())).unwrap_or_default();
        }
        if let Some(scope) = super::runtime::RuntimeScope::ambient()
            && scope.index_name() == self.idx.name
        {
            return keep(scope.fields());
        }
        super::runtime::RuntimeFields::of_index(&self.idx.mapping, self.runtime_mappings.as_ref()).map(|rt| keep(&rt)).unwrap_or_default()
    }

    /// A query over runtime field values (`AbstractScriptFieldQuery`, constant scoring).
    pub(crate) fn runtime_query(&self, f: Arc<super::runtime::RtField>, pred: super::runtime::Predicate) -> EsResult<QueryRef> {
        if !self.allows_expensive() {
            return Err(EsError::new(400, "exception", "queries cannot be executed against runtime fields while [search.allow_expensive_queries] is set to [false]."));
        }
        self.no_scripts()?;
        let ev = super::runtime::Evaluator::new(&self.cluster.scripts, self.st, self.table, self.shard as i32, &self.idx.name, f)?.with_runtime(self.runtime_source.clone());
        // `AbstractScriptFieldQuery`: constant scoring, its own description and explanation.
        let q = search_index::query::ScriptQuery { script: Arc::new(super::runtime::RuntimeQuery { ev, pred: Arc::new(pred) }) };
        Ok(arc(q))
    }

    pub fn cluster_warn(&self, msg: &str) {
        self.warnings.borrow_mut().push(msg.to_string());
    }

    pub fn field(&self, name: &str) -> Option<Arc<FieldInfo>> {
        let f = self.table.get(name).cloned().or_else(|| self.table.keyed(name));
        // In a security filter's context only what names nothing of the index is unmapped.
        if f.is_none() && self.strict_unmapped.get() && self.unmapped.borrow().is_none() && !(self.restriction && self.named_otherwise(name)) {
            *self.unmapped.borrow_mut() = Some(name.to_string());
        }
        if f.is_none() {
            self.note_runtime_only(name, false);
        }
        if let Some(f) = &f {
            self.note_typed_by_restricted(&f.name);
        }
        f
    }

    /// The indexed field under `name`, for a caller that only looks at it (a term's
    /// normalizer, whether it is a `constant_keyword`) and concludes nothing from its absence:
    /// the query is still built by the name, through [`Self::to_query`],
    /// [`Self::prefix_query`] or [`Self::wildcard_query`], which evaluate a runtime field of
    /// the name or note it ([`Self::note_runtime_only`]). A lookup here notes nothing, so a
    /// caller that takes a missing field for unmapped asks [`Self::field`].
    pub fn indexed_field(&self, name: &str) -> Option<Arc<FieldInfo>> {
        let f = self.table.get(name).cloned().or_else(|| self.table.keyed(name));
        if let Some(f) = &f {
            self.note_typed_by_restricted(&f.name);
        }
        f
    }

    /// `KeyedFlattenedFieldType` refuses automaton queries.
    /// OpenSearch's `flat_object` sub-fields take them (`opensearch::flat_object`).
    fn check_keyed(f: &FieldInfo, query: &str) -> EsResult<()> {
        if f.flattened_key.is_some() && !crate::opensearch::flat_object::is_keyed(f) {
            return Err(EsError::java(400, "unsupported_operation_exception", format!("[{query}] queries are not currently supported on keyed [flattened] fields.")));
        }
        Ok(())
    }

    /// `SeqNoFieldMapper`: indices without sequence numbers refuse `_seq_no` queries and sorts.
    pub fn check_seq_no_queryable(&self) -> EsResult<()> {
        if crate::write::seq_no_disabled(self.idx) {
            return Err(EsError::illegal_argument("Cannot query field [_seq_no]: _seq_no cannot be queried when [index.disable_sequence_numbers] is [true]"));
        }
        Ok(())
    }

    /// Converts a query (boost and `_name` applied). The automata of all it's made of are
    /// charged to the `request` breaker for as long as the query is kept, and what compiling
    /// them takes counts for the whole search ([`patterns`]): once that is used up it fails,
    /// though a lenient query goes on without a field whose pattern is too complex by itself.
    pub fn to_query(&self, q: &Query) -> EsResult<QueryRef> {
        let _patterns = patterns::Scope::enter();
        let out = crate::breaker::charging_automata(|| self.cluster.breakers.request(self.cluster, self.st), || self.convert(q))?;
        patterns::check().map_err(index_err)?;
        out
    }

    fn convert(&self, q: &Query) -> EsResult<QueryRef> {
        // OpenSearch's shard rewrite of a date range its shard's values all fall in: a new
        // `RangeQueryBuilder` without bounds (keeping boost and name, as
        // `AbstractQueryBuilder.rewrite` carries them over), which builds an `exists` query
        // (`RangeQueryBuilder.doRewrite`, `WITHIN`).
        let within = match q {
            Query::Range(r) if crate::opensearch::active() => self.os_date_range_relation(r)?,
            _ => None,
        };
        let inner = match within {
            Some(exists) => exists,
            None => crate::stack::maybe_grow(|| self.do_to_query(q))?,
        };
        if let Some(name) = self.runtime_only.borrow().as_ref() {
            return Err(qse(self, format!("[{name}] is a runtime field this query doesn't evaluate: a document restriction (a role's query, the filter of an alias that bounds the caller) reads a runtime field by a term-level or match query on its name, never a lookup field")));
        }
        let c = q.common();
        let out = if c.boost != 1.0 && !inner.as_any().is::<MatchNoneQuery>() { arc(BoostQuery::new(inner, c.boost)) } else { inner };
        if let Some(n) = &c.name {
            self.named.borrow_mut().push((n.clone(), out.clone()));
        }
        Ok(out)
    }

    /// OpenSearch's `DateFieldType.isFieldWithinQuery` (the only field type whose ranges
    /// know the shard's bounds): when every indexed value of the shard lies in the range — what
    /// Lucene's point range rewrite also finds (it becomes `exists` or `match_all`) — the
    /// range's `exists` query; when none can (no points, or all outside) `match_none`.
    fn os_date_range_relation(&self, r: &crate::query::term_level::Range) -> EsResult<Option<QueryRef>> {
        if self.runtime_mappings.as_ref().is_some_and(|m| m.contains_key(&r.field)) || self.idx.mapping.runtime.contains_key(&r.field) {
            return Ok(None);
        }
        let Some(f) = self.field(&r.field) else { return Ok(None) };
        if !f.kind.is_date() || !f.index {
            return Ok(None);
        }
        let Ok(lq) = super::range::range_query(self, r) else { return Ok(None) };
        let Ok(rw) = self.searcher.rewrite(&lq) else { return Ok(None) };
        // The points side decides (a date range is a point range, alone or paired with its
        // doc-values twin).
        let points = match rw.as_any().downcast_ref::<search_index::query::range::IndexOrDocValuesQuery>() {
            Some(iodv) => iodv.index.clone(),
            None => rw,
        };
        let any = points.as_any();
        if any.is::<FieldExistsQuery>() || any.is::<MatchAllQuery>() {
            self.exists_query(&r.field).map(Some)
        } else if any.is::<MatchNoneQuery>() {
            // `DISJOINT`: a `MatchNoneQueryBuilder`.
            Ok(Some(match_none("User requested \"match_none\" query.")))
        } else {
            Ok(None)
        }
    }

    /// Converts a query used as a filter (no scores needed; same structure).
    pub fn to_filter(&self, q: &Query) -> EsResult<QueryRef> {
        self.to_query(q)
    }

    /// Refuses `what` (an expensive query family) under `search.allow_expensive_queries: false`
    /// or a browser key that doesn't allow them.
    pub fn check_expensive(&self, what: &str) -> EsResult<()> {
        self.expensive(what)
    }

    /// The browser key policy the query being converted is held to: the reader's, except in
    /// the owner's own filters.
    pub fn browser(&self) -> Option<&crate::xpack::security::browser::Policy> {
        self.security.browser().filter(|_| !self.owner.get())
    }

    /// Whether expensive queries may run: `search.allow_expensive_queries`, and a browser key's
    /// queries only when the key allows them ([`crate::xpack::security::browser`]).
    pub fn allows_expensive(&self) -> bool {
        self.allow_expensive && self.browser().is_none_or(|p| p.allow_expensive_queries)
    }

    /// Converts the owner's own filter (an alias filter, with the reader's document level
    /// security query in it) as a filter: the cluster's settings hold it, a browser key's policy
    /// doesn't (the filter is the owner's, as an Algolia secured key's filters are).
    pub fn owner_filter(&self, q: &Query) -> EsResult<QueryRef> {
        let was = self.owner.replace(true);
        let r = self.to_filter(q);
        self.owner.set(was);
        r
    }

    /// Refuses painless for a browser key that doesn't allow scripts: called wherever a query,
    /// sort, highlighter or runtime field compiles one.
    pub fn no_scripts(&self) -> EsResult<()> {
        // In a security filter's context a script reads fields only its text says. With a
        // field on the index's record (one a restricted writer's document typed), the
        // restriction can't be read as written: it matches nothing
        // ([`Self::restriction_filter`]) until the recorded fields' types are stated.
        if self.restriction
            && let Some(field) = self.idx.typed_by_restricted.iter().next()
        {
            self.ill_typed.borrow_mut().get_or_insert_with(|| {
                format!("a document restriction runs a script, and a document of a writer under a restriction mapped [{field}]: put the mapping of the fields such documents mapped to state their types")
            });
        }
        match self.browser() {
            Some(p) if !p.allows(crate::xpack::security::browser::Banned::Scripts) => Err(crate::xpack::security::browser::refused(crate::xpack::security::browser::Banned::Scripts.describe())),
            _ => Ok(()),
        }
    }

    fn expensive(&self, what: &str) -> EsResult<()> {
        if !self.allows_expensive() {
            return Err(EsError::new(
                400,
                "exception",
                format!("[{what}] queries cannot be executed when 'search.allow_expensive_queries' is set to false."),
            ));
        }
        Ok(())
    }

    fn do_to_query(&self, q: &Query) -> EsResult<QueryRef> {
        use Query as Q;
        if (self.runtime_mappings.is_some() || !self.idx.mapping.runtime.is_empty())
            && let Some(rq) = self.runtime_dispatch(q)?
        {
            return Ok(rq);
        }
        match q {
            // OpenSearch builds `match_all` and numeric / date ranges as approximations.
            Q::MatchAll(_) if crate::opensearch::active() => Ok(crate::opensearch::approximate::ApproximateScoreQuery::match_all()),
            Q::MatchAll(_) => Ok(match_all(self)),
            Q::MatchNone(_) => Ok(match_none("User requested \"match_none\" query.")),
            Q::Bool(b) => self.bool_query(b),
            Q::Boosting(b) => {
                let pos = self.to_query(&b.positive)?;
                // `BoostingQueryBuilder.doRewrite`: a positive query that rewrites to
                // `match_none` replaces the whole query; the negative one is never built.
                if rewrites_to(&b.positive) == Some(false) || rewritten_to_none(&pos) {
                    return Ok(pos);
                }
                let neg = self.to_query(&b.negative)?;
                Ok(arc(search_index::query::BoostingQuery::new(pos, neg, b.negative_boost).map_err(index_err)?))
            }
            Q::ConstantScore(c) => {
                let inner = self.to_filter(&c.filter)?;
                Ok(arc(ConstantScoreQuery::new(inner)))
            }
            Q::DisMax(d) => {
                let mut subs = Vec::with_capacity(d.queries.len());
                for x in &d.queries {
                    subs.push(self.to_query(x)?);
                }
                if subs.is_empty() {
                    return Ok(match_none("No query left after rewrite."));
                }
                Ok(arc(DisMaxQuery::new(subs, d.tie_breaker)))
            }
            Q::Term(t) => {
                let Some(f) = self.field(&t.field) else { return self.unmapped_or_meta_term(&t.field, std::slice::from_ref(&t.value), t.case_insensitive, "term") };
                let q = self.term_query(&f, &t.value, t.case_insensitive)?;
                Ok(constant_rewritten(&f, q))
            }
            Q::Terms(t) => self.terms_query(t),
            Q::Range(r) if crate::opensearch::active() && self.field(&r.field).is_some_and(|f| f.kind.is_numeric() || f.kind.is_date()) => {
                super::range::range_query(self, r).map(crate::opensearch::approximate::ApproximateScoreQuery::range)
            }
            Q::Range(r) => super::range::range_query(self, r),
            Q::Exists(e) => self.exists_query(&e.field),
            Q::Prefix(p) => {
                self.check_regex_length(&p.value, "Prefix")?;
                self.prefix_query(&p.field, &p.value, p.case_insensitive, p.rewrite.as_deref())
            }
            Q::Wildcard(w) => self.wildcard_query(&w.field, &w.value, w.case_insensitive, w.rewrite.as_deref()),
            Q::Regexp(r) => self.regexp_query(r),
            Q::Fuzzy(fz) => self.fuzzy_query(fz),
            Q::Ids(ids) => {
                // `IdsQueryBuilder.doToQuery`: at most `index.max_result_window` ids.
                let max = self.idx.settings.get("index.max_result_window").and_then(|v| v.parse::<usize>().ok()).unwrap_or(10_000);
                if ids.ids.len() > max {
                    return Err(EsError::illegal_argument(format!("Too many ids specified, allowed max result window is [{max}]")));
                }
                // `IdsQueryBuilder.doRewrite` runs before any shard sees the query.
                if ids.ids.is_empty() {
                    return Ok(match_none("The \"ids\" query was rewritten to a \"match_none\" query."));
                }
                Ok(ids_query(&ids.ids))
            }
            Q::Match(m) => text::match_query(self, m),
            Q::MatchPhrase(m) => text::match_phrase(self, m),
            Q::MatchPhrasePrefix(m) => text::match_phrase_prefix(self, m),
            Q::MatchBoolPrefix(m) => text::match_bool_prefix(self, m),
            Q::MultiMatch(m) => text::multi_match(self, m),
            Q::CombinedFields(c) => text::combined_fields(self, c),
            Q::QueryString(qs) => {
                // Its syntax reaches wildcards, regexps and fuzziness (`?q=` builds one).
                if self.browser().is_some_and(|p| !p.allow_expensive_queries) {
                    return Err(crate::xpack::security::browser::refused("a [query_string] query (`q` too)"));
                }
                super::query_string::query_string(self, qs)
            }
            Q::SimpleQueryString(qs) => super::query_string::simple_query_string(self, qs),
            Q::Nested(n) => self.nested_query(n),
            Q::Kql(k) => self.to_query(&super::kql::rewrite(self, k)?),
            Q::Wrapper(w) => {
                let v = crate::json::parse(&w.source)?.unwrap_or(Value::Null);
                let (inner, _) = crate::query::parse_query_at(w.depth, &v, None, &[])?;
                self.to_query(&inner)
            }
            other => super::extra::to_query(self, other),
        }
    }

    fn bool_query(&self, b: &crate::query::compound::Bool) -> EsResult<QueryRef> {
        if b.must.is_empty() && b.filter.is_empty() && b.must_not.is_empty() && b.should.is_empty() {
            return Ok(match_all(self));
        }
        // The rewrite runs before any clause becomes a Lucene query, so a clause that would
        // fail to build (a bad analyzer, mixed analyzers…) never does.
        if bool_rewrite(b) == Some(false) || crate::opensearch::can_match::bool_matches_none(self, b) {
            return Ok(match_none("The \"bool\" query was rewritten to a \"match_none\" query."));
        }
        let mut q = BooleanQuery::new();
        // Elasticsearch adds clauses in this order: must, must_not, should, filter.
        for x in &b.must {
            q = q.add(Occur::Must, self.to_query(x)?);
        }
        // `BoolQueryBuilder.extractInnerHitBuilders` skips `must_not`: no hits come from it.
        let mark = self.inner_hits.borrow().len();
        for x in &b.must_not {
            q = q.add(Occur::MustNot, self.to_filter(x)?);
        }
        self.inner_hits.borrow_mut().truncate(mark);
        for x in &b.should {
            q = q.add(Occur::Should, self.to_query(x)?);
        }
        for x in &b.filter {
            q = q.add(Occur::Filter, self.to_filter(x)?);
        }
        let required = b.must.len() + b.filter.len();
        let msm = match &b.minimum_should_match {
            Some(m) => calculate_msm(b.should.len() as i32, m)?,
            None => 0,
        };
        let msm = if b.minimum_should_match.is_none() && required == 0 && !b.should.is_empty() { 0 } else { msm };
        if msm > 0 {
            q = q.with_msm(msm as usize);
        }
        // A pure negative query matches everything else (`adjust_pure_negative`).
        if b.must.is_empty() && b.should.is_empty() && b.filter.is_empty() && !b.must_not.is_empty() && b.adjust_pure_negative {
            q = q.add(Occur::Filter, match_all(self));
        }
        Ok(arc(q))
    }

    /// A multi-term query on `f`: over postings when the field is indexed, over its doc values
    /// otherwise (`MultiTermQuery.DOC_VALUES_REWRITE`).
    pub fn multi_term(&self, f: &FieldInfo, q: MultiTermQuery) -> QueryRef {
        if !f.index && f.doc_values { super::dv_terms::DocValuesMultiTermQuery::query(q) } else { arc(q) }
    }

    /// The term query of a field type (`MappedFieldType.termQuery`).
    pub fn term_query(&self, f: &FieldInfo, value: &Value, case_insensitive: bool) -> EsResult<QueryRef> {
        if f.kind == Kind::AggregateMetric {
            return super::aggregate_metric::terms(self, f, std::slice::from_ref(value), true);
        }
        let n = f.number;
        if f.kind == Kind::Version {
            // `indexedValueForSearch`: the encoded value; case-insensitively, the value's
            // letters in any case among the decoded terms.
            let s = value_text(value);
            if case_insensitive {
                let aut = patterns::wildcard(&escape_wildcard(&s), true).map_err(index_err)?;
                let aut = Arc::new(super::version_field::Decoded::new(aut));
                return Ok(arc(MultiTermQuery::automaton(n, aut, escape_wildcard(&s))));
            }
            return Ok(arc(TermQuery::new(n, super::version_field::encode(&s)?)));
        }
        match f.kind {
            Kind::Keyword | Kind::CountedKeyword | Kind::Flattened => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(f));
                }
                let s = value_text(value);
                // An empty value has no case: Elasticsearch builds a plain term query.
                if case_insensitive && !s.is_empty() {
                    return Ok(match &f.flattened_key {
                        Some(k) => self.multi_term(f, ci_term(n, &format!("{k}\0{s}"))?),
                        None => ci_described(f, &s, self.multi_term(f, ci_term(n, &s)?)),
                    });
                }
                let t = normalize(f, &s);
                if f.index {
                    Ok(crate::opensearch::keyword_term(f, arc(TermQuery::new(n, t.into_bytes()))))
                } else {
                    Ok(arc(ConstantScoreQuery::new(arc(DocValuesTermsQuery::new(n, [t.into_bytes()])))))
                }
            }
            Kind::Text | Kind::MatchOnlyText | Kind::SearchAsYouType => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(f));
                }
                let s = value_text(value);
                if !f.index {
                    // Doc values hold the whole value: an exact (slow) match on it.
                    if case_insensitive && !s.is_empty() {
                        return Ok(ci_described(f, &s, self.multi_term(f, ci_term(n, &s)?)));
                    }
                    return Ok(arc(ConstantScoreQuery::new(arc(DocValuesTermsQuery::new(n, [s.into_bytes()])))));
                }
                if case_insensitive && !s.is_empty() {
                    return Ok(ci_described(f, &s, arc(ci_term(n, &s)?)));
                }
                let q = arc(TermQuery::new(n, s.into_bytes()));
                Ok(if f.kind == Kind::MatchOnlyText { arc(ConstantScoreQuery::new(q)) } else { q })
            }
            Kind::Wildcard => {
                let s = wildcard_normalized(f, &value_text(value));
                if !case_insensitive && !crate::opensearch::active() {
                    return Ok(super::extra::wildcard_terms(f, vec![s]));
                }
                super::extra::wildcard_field_query(self, f, &escape_wildcard(&s), case_insensitive)
            }
            Kind::ConstantKeyword => {
                let s = value_text(value);
                let matches = match &f.constant_value {
                    Some(c) => {
                        if case_insensitive {
                            c.to_lowercase() == s.to_lowercase()
                        } else {
                            *c == s
                        }
                    }
                    None => false,
                };
                // `Queries.NO_DOCS_INSTANCE`; the `term` builder's own rewrite names itself
                // (see `constant_rewritten`).
                Ok(if matches { arc(MatchAllQuery) } else { match_none("") })
            }
            Kind::Boolean => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(f));
                }
                let b = match value {
                    Value::Bool(b) => *b,
                    Value::Str(s) => match s.as_str() {
                        "true" => true,
                        "false" | "" => false,
                        _ => return Err(EsError::illegal_argument(format!("Can't parse boolean value [{s}], expected [true] or [false]"))),
                    },
                    other => return Err(EsError::illegal_argument(format!("Can't parse boolean value [{}], expected [true] or [false]", other.to_es_string()))),
                };
                if f.index {
                    Ok(arc(TermQuery::new(n, if b { b"T".to_vec() } else { b"F".to_vec() })))
                } else {
                    Ok(arc(ConstantScoreQuery::new(arc(DocValuesRangeQuery { field: n, range: DvRange::Long { lower: b as i64, upper: b as i64 } }))))
                }
            }
            k if k.is_numeric() => {
                let q = super::range::numeric_term(self, f, value)?;
                Ok(q)
            }
            Kind::Date | Kind::DateNanos => {
                let q = super::range::date_term(self, f, value)?;
                Ok(q)
            }
            Kind::Ip => super::range::ip_term(self, f, value),
            Kind::GeoPoint | Kind::GeoShape | Kind::Point | Kind::Shape => Err(EsError::illegal_argument(format!(
                "Geometry fields do not support exact searching, use dedicated geometry queries instead: [{}]",
                f.name
            ))),
            k if k.is_range() => super::range::range_field_term(self, f, value),
            Kind::Binary => Err(EsError::illegal_argument("Binary fields do not support searching".to_string())),
            Kind::DenseVector => Err(EsError::illegal_argument("[dense_vector] fields do not support term queries".to_string())),
            // `HistogramFieldType`, `ExponentialHistogramFieldType`, `TDigestFieldType`.
            Kind::Histogram => {
                Err(EsError::illegal_argument(format!("[{}] field do not support searching, use dedicated aggregations instead: [{}]", f.ty, f.name)))
            }
            // `FeatureField.newLinearQuery`: the score is the feature's stored value (the
            // inverse for `positive_score_impact: false`), times the boost.
            Kind::SparseVector | Kind::RankFeatures => {
                search_index::query::FeatureQuery::linear(n, value_text(value).into_bytes(), 1.0).map_err(index_err)
            }
            Kind::RankFeature => Err(EsError::illegal_argument("[rank_feature] fields do not support [term] queries".to_string())),
            Kind::Completion => {
                let s = value_text(value);
                Ok(arc(TermQuery::new(n, s.into_bytes())))
            }
            Kind::Join => {
                let s = value_text(value);
                Ok(arc(TermQuery::new(n, s.into_bytes())))
            }
            _ => Err(EsError::illegal_argument(format!("Field [{}] of type [{}] does not support term queries", f.name, f.ty))),
        }
    }

    /// A `term`-like query (`query_name`) on a metadata or unmapped field.
    pub(crate) fn unmapped_or_meta_term(&self, field: &str, values: &[Value], case_insensitive: bool, query_name: &str) -> EsResult<QueryRef> {
        match field {
            "_id" => {
                let ids: Vec<String> = values.iter().map(value_text).collect();
                Ok(ids_query(&ids))
            }
            "_index" => {
                // Index names are lower case: a case-insensitive match lower-cases the pattern.
                let any = values.iter().any(|v| {
                    let s = value_text(v);
                    self.index_matches(&if case_insensitive { s.to_lowercase() } else { s })
                });
                Ok(if any { arc(MatchAllQuery) } else { match_none(&format!("The index [{}] doesn't match", self.shown_index())) })
            }
            "_tsid" if crate::engine::tsdb::is_time_series(self.idx) => Err(EsError::illegal_argument("[_tsid] is not searchable")),
            "_routing" => Ok(terms_on(ROUTING_FIELD, values.iter().map(value_text).collect())),
            "_ignored" => Ok(terms_on(IGNORED_FIELD, values.iter().map(value_text).collect())),
            "_nested_path" => Ok(terms_on(NESTED_PATH_FIELD, values.iter().map(value_text).collect())),
            "_tier" => {
                let tier = self.idx.settings.get("index.routing.allocation.include._tier_preference").unwrap_or("data_content");
                let first = tier.split(',').next().unwrap_or("");
                let any = values.iter().any(|v| crate::xcontent::filter::glob_match(&value_text(v), first));
                Ok(if any { arc(MatchAllQuery) } else { match_none("tier doesn't match") })
            }
            "_seq_no" => {
                self.check_seq_no_queryable()?;
                let mut pts = Vec::new();
                for v in values {
                    pts.push(encode::i64_bytes(super::range::parse_long_value(v)?).to_vec());
                }
                Ok(arc(ConstantScoreQuery::new(arc(PointInSetQuery::new(search_index::schema::SEQ_NO_FIELD, pts, PointType::Long)))))
            }
            // `TermQueryBuilder.doRewrite` and its kin.
            _ => Ok(match_none(&format!("The \"{query_name}\" query is against a field that does not exist"))),
        }
    }

    fn terms_query(&self, t: &crate::query::term_level::Terms) -> EsResult<QueryRef> {
        // Borrowed when the request lists the values (a 45,000-term list is not copied per
        // shard).
        let values: std::borrow::Cow<'_, [Value]> = match (&t.values, &t.lookup) {
            (Some(v), _) => std::borrow::Cow::Borrowed(v.as_slice()),
            (None, Some(l)) => std::borrow::Cow::Owned(super::extra::terms_lookup(self, l)?),
            (None, None) => std::borrow::Cow::Owned(Vec::new()),
        };
        if values.is_empty() {
            return Ok(match_none("No terms supplied for \"terms\" query."));
        }
        let max = self.idx.settings.get("index.max_terms_count").and_then(|v| v.parse::<usize>().ok()).unwrap_or(65536);
        if t.bitmap {
            return crate::opensearch::bitmap::query(self, &t.field, &values, max, |values| self.terms_of(t, values));
        }
        if values.len() > max {
            return Err(EsError::illegal_argument(format!(
                "The number of terms [{}] used in the Terms Query request has exceeded the allowed maximum of [{max}]. This maximum can be set by changing the [index.max_terms_count] index level setting.",
                values.len()
            )));
        }
        if t.lookup.is_some() { self.looked_up_terms(t, &values) } else { self.terms_of(t, &values) }
    }

    /// `t` for a stored document's values. They aren't in the request: they're charged
    /// ([`Self::held`]) while they're listed here, and so is what the query keeps of them.
    fn looked_up_terms(&self, t: &crate::query::term_level::Terms, values: &[Value]) -> EsResult<QueryRef> {
        let text = values.iter().filter_map(Value::as_str).map(str::len).sum::<usize>() as u64;
        let listed = std::mem::size_of_val(values) as u64 + text;
        let kept = values.len() as u64 * kept_per_value(self.indexed_field(&t.field).as_deref()) + 2 * text;
        self.held.add(self.cluster, self.st, listed + kept, "<terms_lookup>")?;
        let q = self.terms_of(t, values)?;
        let none = q.as_any().is::<search_index::query::MatchNoneQuery>();
        self.held.release(if none { listed + kept } else { listed });
        Ok(q)
    }

    /// `t` for the values it was given, looked up or decoded.
    fn terms_of(&self, t: &crate::query::term_level::Terms, values: &[Value]) -> EsResult<QueryRef> {
        let Some(f) = self.field(&t.field) else { return self.unmapped_or_meta_term(&t.field, values, false, "terms") };
        if f.kind == Kind::AggregateMetric {
            return super::aggregate_metric::terms(self, &f, values, false);
        }
        match f.kind {
            Kind::Keyword | Kind::Version | Kind::Text | Kind::MatchOnlyText | Kind::SearchAsYouType | Kind::Flattened | Kind::CountedKeyword => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(&f));
                }
                let terms = self.held_terms(values, |s| {
                    Ok(if f.kind.is_text() {
                        s.into_bytes()
                    } else if f.kind == Kind::Version {
                        super::version_field::encode(&s)?
                    } else {
                        normalize(&f, &s).into_bytes()
                    })
                })?;
                if f.index {
                    // Lucene's `TermInSetQuery` scores constantly by itself (its explanation is
                    // the query, not a `ConstantScore(…)` around it).
                    Ok(arc(MultiTermQuery::set(f.number, terms)))
                } else {
                    Ok(arc(ConstantScoreQuery::new(arc(DocValuesTermsQuery::new(f.number, terms)))))
                }
            }
            // `TermsQueryBuilder.doCoordinatorRewrite` on a constant field: `match_all` when
            // any value is the constant, a `match_none` naming the query otherwise.
            Kind::ConstantKeyword => {
                for v in values.iter() {
                    let q = self.term_query(&f, v, false)?;
                    if q.as_any().is::<MatchAllQuery>() {
                        return Ok(q);
                    }
                }
                Ok(match_none("The \"terms\" query was rewritten to a \"match_none\" query."))
            }
            // Values that aren't in the request are one set too, not a pattern each.
            Kind::Wildcard if t.bitmap || t.lookup.is_some() || !crate::opensearch::active() => Ok(super::extra::wildcard_terms(&f, self.held_terms(values, |s| Ok(wildcard_normalized(&f, &s)))?)),
            Kind::Boolean | Kind::Ip | Kind::Wildcard => {
                let mut b = BooleanQuery::new();
                for v in values.iter() {
                    b = b.add(Occur::Should, self.term_query(&f, v, false)?);
                }
                Ok(arc(ConstantScoreQuery::new(arc(b))))
            }
            k if k.is_numeric() || k.is_date() => super::range::numeric_terms(self, &f, values),
            _ => {
                let mut b = BooleanQuery::new();
                for v in values.iter() {
                    b = b.add(Occur::Should, self.term_query(&f, v, false)?);
                }
                Ok(arc(ConstantScoreQuery::new(arc(b))))
            }
        }
    }

    /// The term `make` builds of each value's text. What the terms take beyond those texts (a
    /// flattened field's key before each of them, what a normalizer adds) isn't in the request:
    /// it's charged as they're built, twice (the filter cache's key holds them too), for as long
    /// as [`Self::held`] is.
    fn held_terms<T: AsRef<[u8]>>(&self, values: &[Value], make: impl Fn(String) -> EsResult<T>) -> EsResult<Vec<T>> {
        let mut terms = Vec::with_capacity(values.len());
        let mut more = 0;
        for v in values {
            let text = value_text(v);
            let len = text.len();
            let term = make(text)?;
            more += 2 * term.as_ref().len().saturating_sub(len);
            terms.push(term);
            if more >= 4096 {
                self.held.add(self.cluster, self.st, std::mem::take(&mut more) as u64, "<terms_query>")?;
            }
        }
        Ok(terms)
    }

    /// `SearchIndexNameMatcher`: whether an `_index` pattern resolves (leniently, wildcards
    /// expanded over indices, aliases and data streams) to the searched index — so the name of
    /// an alias or data stream that holds the index matches it too.
    pub fn index_matches(&self, pattern: &str) -> bool {
        use crate::xcontent::filter::glob_match;
        // `cluster:index` matches a remote's shard by its alias; a bare pattern a local shard only.
        let pattern = match (pattern.split_once(':'), self.remote.as_deref()) {
            (None, None) => pattern,
            (Some((c, i)), Some(alias)) if glob_match(c, alias) => i,
            _ => return false,
        };
        // `expand_wildcards=open`: a wildcard skips hidden names, except dot-prefixed ones
        // when the pattern starts with a dot too.
        let wild = pattern.contains('*');
        let hit = |name: &str, hidden: bool| -> bool {
            if !wild {
                return pattern == name;
            }
            (!hidden || (pattern.starts_with('.') && name.starts_with('.'))) && glob_match(pattern, name)
        };
        let name = &self.idx.name;
        if hit(name, self.idx.is_hidden()) {
            return true;
        }
        if self.idx.aliases.iter().any(|(a, m)| hit(a, m.is_hidden == Some(true))) {
            return true;
        }
        let md = &self.st.metadata;
        let Some(ds) = md.data_stream_of(name) else { return false };
        hit(&ds.name, ds.hidden) || md.data_stream_aliases.iter().any(|(a, da)| da.data_streams.iter().any(|d| d == &ds.name) && hit(a, false))
    }

    /// `exists` (`ExistsQueryBuilder.newFilter`): one field, or every field under an object path.
    pub fn exists_query(&self, field: &str) -> EsResult<QueryRef> {
        let mut fields: Vec<Arc<FieldInfo>> = Vec::new();
        if field == "_seq_no" && crate::write::seq_no_disabled(self.idx) {
            return Ok(match_none("sequence numbers disabled"));
        }
        let shard_error = |msg: String| EsError::new(400, "query_shard_exception", msg).with_meta("index_uuid", self.idx.uuid.as_str()).with_meta("index", self.idx.name.as_str());
        match field {
            "_id" | "_index" | "_seq_no" | "_version" | "_tier" => return Ok(arc(ConstantScoreQuery::new(match_all(self)))),
            "_primary_term" | "_ignored_source" => return Ok(match_none("no such field")),
            "_source" => return Err(shard_error("The _source field is not searchable".into())),
            "_doc_count" => return Err(shard_error("Field [_doc_count] of type [_doc_count] does not support exists queries".into())),
            "_field_names" => return Err(EsError::java(500, "unsupported_operation_exception", "Cannot run exists query on _field_names")),
            "_nested_path" => return Err(EsError::java(500, "unsupported_operation_exception", "Cannot run exists() query against the nested field path")),
            _ => {}
        }
        if field == "_routing" {
            return Ok(arc(ConstantScoreQuery::new(arc(FieldExistsQuery { field: ROUTING_FIELD }))));
        }
        if field == "_ignored" {
            return Ok(arc(ConstantScoreQuery::new(arc(FieldExistsQuery { field: IGNORED_FIELD }))));
        }
        if field == "_tsid" && crate::engine::tsdb::is_time_series(self.idx) {
            return Ok(arc(ConstantScoreQuery::new(arc(FieldExistsQuery { field: crate::engine::fields::TSID_FIELD }))));
        }
        // Looked at only: an object's path is no unmapped field, and one with no leaf is
        // noted by the expansion below ([`Self::note_unreached`]).
        if let Some(f) = self.indexed_field(field) {
            fields.push(f);
        } else {
            self.note_runtime_only(field, false);
            // An object path or pattern: every leaf below it.
            let pattern = if field.contains('*') { field.to_string() } else { format!("{field}.*") };
            // `getMatchingFieldNames`: multi-fields and search_as_you_type's subfields are field
            // types of their own; a text field's `_index_prefix` / `_index_phrase` aren't.
            for name in self.matching(&pattern) {
                if let Some(f) = self.field(&name) {
                    let internal_of_text = f.internal && f.parent.as_deref().and_then(|p| self.table.get(p)).is_some_and(|p| {
                        matches!(p.kind, Kind::Text | Kind::MatchOnlyText) && (name.ends_with("._index_prefix") || name.ends_with("._index_phrase"))
                    });
                    if !internal_of_text {
                        fields.push(f);
                    }
                }
            }
            if field.contains('*') {
                for name in self.matching(field) {
                    if let Some(f) = self.field(&name)
                        && !fields.iter().any(|x| x.number == f.number)
                    {
                        fields.push(f);
                    }
                }
            }
        }
        if fields.is_empty() {
            // `ExistsQueryBuilder.doRewrite`.
            return Ok(match_none("The \"exists\" query was rewritten to a \"match_none\" query."));
        }
        let one = |f: &FieldInfo| -> QueryRef {
            match f.kind {
                Kind::ConstantKeyword => {
                    if f.constant_value.is_some() {
                        arc(MatchAllQuery)
                    } else {
                        match_none("constant_keyword without value")
                    }
                }
                Kind::RankFeature => arc(TermQuery::new(crate::engine::fields::FEATURE_FIELD, f.name.as_bytes().to_vec())),
                // `_field_names` (see `engine::fields::FEATURE_FIELD`).
                Kind::Binary if !f.doc_values => super::ids::field_names_term(&f.name),
                Kind::Completion => super::ids::field_names_term(&f.name),
                // `MappedFieldType.existsQuery`: neither doc values nor norms (`engine::convert`
                // indexes the `_field_names` entry).
                Kind::Text | Kind::MatchOnlyText | Kind::SearchAsYouType | Kind::Keyword if f.index && !f.doc_values && !f.norms => {
                    super::ids::field_names_term(&f.name)
                }
                Kind::AggregateMetric => match super::aggregate_metric::exists_field(f) {
                    Some(n) => arc(FieldExistsQuery { field: n }),
                    None => match_none("aggregate_metric_double without metrics"),
                },
                // Weights, or the marker of an empty vector object (`engine::convert`).
                Kind::SparseVector => arc(
                    BooleanQuery::new()
                        .add(Occur::Should, arc(FieldExistsQuery { field: f.number }))
                        .add(Occur::Should, arc(TermQuery::new(crate::engine::fields::FEATURE_FIELD, f.name.as_bytes().to_vec()))),
                ),
                // A keyed flattened field exists where some term starts with its key.
                Kind::Flattened if f.flattened_key.is_some() => arc(MultiTermQuery::prefix(f.number, normalize(f, "").into_bytes())),
                // `RootFlattenedFieldType.existsQuery`: the doc values of the keyed subfield,
                // which has no skipper, so the query never rewrites to `match_all`.
                Kind::Flattened if f.ty == "flattened" => super::ids::described(arc(FieldExistsQuery { field: f.number }), "FieldExistsQuery", format!("FieldExistsQuery [field={}._keyed]", f.name)),
                _ => arc(FieldExistsQuery { field: f.number }),
            }
        };
        // An object's search_as_you_type fields bring their shingle and prefix subfields.
        let mut extra: Vec<QueryRef> = Vec::new();
        if self.indexed_field(field).is_none() {
            for f in fields.iter().filter(|f| f.kind == Kind::SearchAsYouType) {
                if f.prefix_field.is_some() {
                    extra.push(super::ids::field_names_term(&format!("{}._index_prefix", f.name)));
                }
                for &(_, n) in &f.shingle_fields {
                    extra.push(arc(FieldExistsQuery { field: n }));
                }
            }
        }
        // For a restriction a value the mapping dropped still exists (malformed, longer than
        // `ignore_above`): its field's name is in `_ignored`. A negated `exists` hides the
        // document whose value a field's type refused, whoever picked the type.
        // Under an object's path, so does a leaf the mapping never took: one past the index's
        // field limit is recorded there by its path (`ignore_dynamic_beyond_limit`), and a
        // writer can fill the limit before the document that carries it arrives.
        if self.restriction {
            extra.extend(fields.iter().map(|f| arc(TermQuery::new(IGNORED_FIELD, f.name.as_bytes().to_vec())) as QueryRef));
            if self.table.objects.contains_key(field) {
                extra.push(arc(MultiTermQuery::prefix(IGNORED_FIELD, format!("{field}.").into_bytes())));
            }
        }
        if fields.len() == 1 && extra.is_empty() {
            return Ok(arc(ConstantScoreQuery::new(one(&fields[0]))));
        }
        let mut b = BooleanQuery::new();
        for f in &fields {
            b = b.add(Occur::Should, one(f));
        }
        for q in extra {
            b = b.add(Occur::Should, q);
        }
        Ok(arc(ConstantScoreQuery::new(arc(b))))
    }

    fn rewrite_of(&self, r: Option<&str>) -> EsResult<Option<RewriteMethod>> {
        match r {
            None => Ok(None),
            Some(s) => RewriteMethod::parse(s).map(Some).ok_or_else(|| EsError::illegal_argument(format!("[rewrite] unknown rewrite method [{s}]"))),
        }
    }

    /// `index.max_regex_length` for regexp patterns and prefix values (UTF-16 length, like
    /// Java's `String.length()`).
    pub fn check_regex_length(&self, value: &str, what: &str) -> EsResult<()> {
        let max_len = self.idx.settings.get("index.max_regex_length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(1000);
        let len = value.encode_utf16().count();
        if len > max_len {
            let noun = if what == "Prefix" { "prefix" } else { "regex" };
            return Err(EsError::illegal_argument(format!(
                "The length of {noun} [{len}] used in the {what} Query request has exceeded the allowed maximum of [{max_len}]. This maximum can be set by changing the [index.max_regex_length] index level setting."
            )));
        }
        Ok(())
    }

    pub fn prefix_query(&self, field: &str, value: &str, case_insensitive: bool, rewrite: Option<&str>) -> EsResult<QueryRef> {
        if let Some(rf) = self.runtime_target(field, "prefix")? {
            return self.runtime_prefix(rf, value, case_insensitive);
        }
        let Some(f) = self.field(field) else {
            if field == "_id" {
                self.expensive("prefix")?;
                return Ok(arc(MultiTermQuery::prefix(ID_FIELD, value.as_bytes().to_vec())));
            }
            if field == "_index" {
                let pattern = format!("{}*", if case_insensitive { value.to_lowercase() } else { value.to_string() });
                let ok = self.index_matches(&pattern);
                return Ok(if ok { arc(MatchAllQuery) } else { match_none("prefix doesn't match index") });
            }
            return Ok(match_none("The \"prefix\" query is against a field that does not exist"));
        };
        collation_refuses(&f, "prefix")?;
        let rw = self.rewrite_of(rewrite)?;
        let wrap = |q: MultiTermQuery| -> QueryRef { self.multi_term(&f, match rw { Some(r) => q.with_rewrite(r), None => q }) };
        if f.kind == Kind::Version {
            // `VersionStringFieldType.prefixQuery` is `wildcardQuery(value + "*")`.
            self.expensive("wildcard")?;
            return Ok(wrap(super::version_field::prefix(&f, value, case_insensitive)?));
        }
        match f.kind {
            Kind::Keyword | Kind::Version | Kind::Text | Kind::SearchAsYouType | Kind::MatchOnlyText | Kind::Flattened | Kind::CountedKeyword => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(&f));
                }
                let walks_terms = || {
                    if self.allows_expensive() {
                        return Ok(());
                    }
                    Err(EsError::new(
                        400,
                        "exception",
                        "[prefix] queries cannot be executed when 'search.allow_expensive_queries' is set to false. For optimised prefix queries on text fields please enable [index_prefixes].",
                    ))
                };
                if case_insensitive {
                    walks_terms()?;
                    let pattern = format!("{}*", escape_wildcard(value));
                    return Ok(wrap(MultiTermQuery::wildcard(f.number, &pattern, true).map_err(index_err)?));
                }
                // `index_prefixes`: a term query on the prefix field when the prefix fits.
                if let Some((pf, min, max)) = f.prefix_field.filter(|_| f.index) {
                    let len = value.chars().count();
                    if len >= min && len <= max && rw.is_none() {
                        return Ok(arc(ConstantScoreQuery::new(arc(TermQuery::new(pf, value.as_bytes().to_vec())))));
                    }
                }
                // `StringFieldType.prefixQuery`: a term-dictionary walk.
                walks_terms()?;
                let v = if f.kind.is_text() { value.to_string() } else { normalize(&f, value) };
                Ok(wrap(MultiTermQuery::prefix(f.number, v.into_bytes())))
            }
            Kind::Wildcard => super::extra::wildcard_field_query(self, &f, &format!("{}*", escape_wildcard(&wildcard_normalized(&f, value))), case_insensitive),
            Kind::ConstantKeyword => {
                let ok = f.constant_value.as_deref().is_some_and(|c| if case_insensitive { c.to_lowercase().starts_with(&value.to_lowercase()) } else { c.starts_with(value) });
                Ok(if ok { arc(MatchAllQuery) } else { match_none("constant value doesn't match") })
            }
            _ => Err(EsError::new(
                400,
                "query_shard_exception",
                format!("Can only use prefix queries on keyword, text and wildcard fields - not on [{}] which is of type [{}]", f.name, f.ty),
            )
            .with_meta("index_uuid", self.idx.uuid.as_str())
            .with_meta("index", self.idx.name.as_str())),
        }
    }

    pub fn wildcard_query(&self, field: &str, value: &str, case_insensitive: bool, rewrite: Option<&str>) -> EsResult<QueryRef> {
        if let Some(rf) = self.runtime_target(field, "wildcard")? {
            return self.runtime_wildcard(rf, value, case_insensitive);
        }
        let Some(f) = self.field(field) else {
            if field == "_id" {
                return Ok(arc(MultiTermQuery::wildcard(ID_FIELD, value, case_insensitive).map_err(index_err)?));
            }
            if field == "_index" {
                let ok = self.index_matches(&if case_insensitive { value.to_lowercase() } else { value.to_string() });
                return Ok(if ok { arc(MatchAllQuery) } else { match_none("wildcard doesn't match index") });
            }
            return Ok(match_none("The \"wildcard\" query is against a field that does not exist"));
        };
        collation_refuses(&f, "wildcard")?;
        self.expensive("wildcard")?;
        Self::check_keyed(&f, "wildcard")?;
        let rw = self.rewrite_of(rewrite)?;
        if f.kind == Kind::Version {
            let q = super::version_field::wildcard(&f, value, case_insensitive)?;
            return Ok(self.multi_term(&f, match rw {
                Some(r) => q.with_rewrite(r),
                None => q,
            }));
        }
        match f.kind {
            Kind::Keyword | Kind::Version | Kind::Text | Kind::SearchAsYouType | Kind::MatchOnlyText | Kind::Flattened | Kind::CountedKeyword => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(&f));
                }
                let pattern = if f.kind.is_text() || f.normalizer.is_none() { value.to_string() } else { normalize_wildcard(&f, value) };
                let mut q = MultiTermQuery::wildcard(f.number, &pattern, case_insensitive).map_err(index_err)?;
                if crate::opensearch::flat_object::is_keyed(&f) {
                    q = crate::opensearch::flat_object::keyed_query(&f, q);
                }
                Ok(self.multi_term(&f, match rw {
                    Some(r) => q.with_rewrite(r),
                    None => q,
                }))
            }
            Kind::Wildcard => super::extra::wildcard_field_query(self, &f, &wildcard_normalized(&f, value), case_insensitive),
            Kind::ConstantKeyword => {
                let ok = f.constant_value.as_deref().is_some_and(|c| {
                    if case_insensitive { crate::xcontent::filter::glob_match(&value.to_lowercase(), &c.to_lowercase()) } else { crate::xcontent::filter::glob_match(value, c) }
                });
                Ok(if ok { arc(MatchAllQuery) } else { match_none("constant value doesn't match") })
            }
            _ => Err(qse(self, format!("Can only use wildcard queries on keyword, text and wildcard fields - not on [{}] which is of type [{}]", f.name, f.ty))),
        }
    }

    fn regexp_query(&self, r: &crate::query::term_level::Regexp) -> EsResult<QueryRef> {
        let Some(f) = self.field(&r.field) else {
            if r.field == "_id" {
                return Ok(arc(MultiTermQuery::regexp(ID_FIELD, &r.value, crate::query::term_level::regexp_flags::to_codec(r.flags), r.case_insensitive, r.max_determinized_states as u32).map_err(index_err)?));
            }
            return Ok(match_none("The \"regexp\" query is against a field that does not exist"));
        };
        collation_refuses(&f, "regexp")?;
        self.expensive("regexp")?;
        Self::check_keyed(&f, "regexp")?;
        self.check_regex_length(&r.value, "Regexp")?;
        let rw = self.rewrite_of(r.rewrite.as_deref())?;
        match f.kind {
            Kind::Keyword | Kind::Version | Kind::Text | Kind::SearchAsYouType | Kind::MatchOnlyText | Kind::Flattened | Kind::CountedKeyword => {
                if !f.index && !f.doc_values {
                    return Err(not_searchable(&f));
                }
                let mut q = MultiTermQuery::regexp(f.number, &r.value, crate::query::term_level::regexp_flags::to_codec(r.flags), r.case_insensitive, r.max_determinized_states as u32).map_err(index_err)?;
                if crate::opensearch::flat_object::is_keyed(&f) {
                    q = crate::opensearch::flat_object::keyed_query(&f, q);
                }
                if f.kind == Kind::Version {
                    q = super::version_field::regexp(q);
                }
                Ok(self.multi_term(&f, match rw {
                    Some(x) => q.with_rewrite(x),
                    None => q,
                }))
            }
            Kind::Wildcard => super::extra::wildcard_regexp(self, &f, r),
            // `ConstantFieldType.regexpQuery`: every document or none, as the value matches.
            Kind::ConstantKeyword => {
                let Some(c) = f.constant_value.as_deref() else { return Ok(match_none("constant_keyword without value")) };
                let q = MultiTermQuery::regexp(f.number, &r.value, crate::query::term_level::regexp_flags::to_codec(r.flags), r.case_insensitive, r.max_determinized_states as u32).map_err(index_err)?;
                Ok(if q.matches_term(c.as_bytes()) { arc(MatchAllQuery) } else { match_none("constant value doesn't match") })
            }
            _ => Err(qse(self, format!("Can only use regexp queries on keyword and text fields - not on [{}] which is of type [{}]", f.name, f.ty))),
        }
    }

    fn fuzzy_query(&self, fz: &crate::query::term_level::Fuzzy) -> EsResult<QueryRef> {
        let Some(f) = self.field(&fz.field) else { return Ok(match_none("The \"fuzzy\" query was rewritten to a \"match_none\" query.")) };
        collation_refuses(&f, "fuzzy")?;
        self.expensive("fuzzy")?;
        Self::check_keyed(&f, "fuzzy")?;
        let value = value_text(&fz.value);
        if f.kind == Kind::Version {
            let edits = fuzzy_edits(&fz.fuzziness, &value);
            let mut q = super::version_field::fuzzy(&f, &value, edits, fz.prefix_length.max(0) as usize, fz.max_expansions.max(1) as usize, fz.transpositions);
            if let Some(r) = self.rewrite_of(fz.rewrite.as_deref())? {
                q = q.with_rewrite(r);
            }
            return Ok(self.multi_term(&f, q));
        }
        match f.kind {
            Kind::Keyword | Kind::Text | Kind::SearchAsYouType | Kind::MatchOnlyText | Kind::Flattened | Kind::CountedKeyword => {
                let v = if f.kind.is_text() { value.clone() } else { normalize(&f, &value) };
                // A `flat_object` sub-field fuzzes `<path>=<value>` (and so may edit the path,
                // as `key\0value` here); AUTO measures that whole string.
                let edits = if crate::opensearch::flat_object::is_keyed(&f) {
                    fuzzy_edits(&fz.fuzziness, &crate::opensearch::flat_object::fuzzy_subject(&f, &value))
                } else {
                    fuzzy_edits(&fz.fuzziness, &v)
                };
                let mut q = MultiTermQuery::fuzzy(f.number, &v, edits, fz.prefix_length.max(0) as usize, fz.max_expansions.max(1) as usize, fz.transpositions);
                if let Some(r) = self.rewrite_of(fz.rewrite.as_deref())? {
                    q = q.with_rewrite(r);
                }
                if !f.index && !f.doc_values {
                    return Err(not_searchable(&f));
                }
                let q = self.multi_term(&f, q);
                // `match_only_text` keeps no frequencies: its queries score constantly.
                Ok(if f.kind == Kind::MatchOnlyText { arc(ConstantScoreQuery::new(q)) } else { q })
            }
            Kind::Wildcard if !crate::opensearch::active() => {
                let v = wildcard_normalized(&f, &value);
                let edits = fuzzy_edits(&fz.fuzziness, &v);
                Ok(super::extra::wildcard_fuzzy(&f, &v, edits, fz.prefix_length.max(0) as usize, fz.max_expansions.max(1) as usize, fz.transpositions))
            }
            // `MappedFieldType.fuzzyQuery` (numbers and dates included).
            _ => Err(EsError::illegal_argument(format!("Can only use fuzzy queries on keyword and text fields - not on [{}] which is of type [{}]", f.name, f.ty))),
        }
    }

    fn nested_query(&self, n: &crate::query::joining::Nested) -> EsResult<QueryRef> {
        // `NestedQueryBuilder.doToQuery`: block joins are expensive. A `semantic_text` field's own
        // chunks (what a `semantic` query, or a match on the field, rewrites to) join nothing
        // between documents and are bounded by the field's chunks, so a browser key's policy lets
        // them through; the cluster's own setting still holds.
        let own_chunks = n.path.strip_suffix(".inference.chunks").and_then(|f| self.table.get(f)).is_some_and(|f| f.ty == "semantic_text");
        if !self.allows_expensive() && !(own_chunks && self.allow_expensive) {
            return Err(EsError::new(400, "exception", "[joining] queries cannot be executed when 'search.allow_expensive_queries' is set to false."));
        }
        let Some(o) = self.table.objects.get(&n.path).cloned() else {
            if n.ignore_unmapped {
                // A restriction on a path the index doesn't map reads nothing, forgiven or not.
                self.unmapped_for_restriction(&n.path);
                return Ok(match_none(&format!("[nested] unmapped path [{}]", n.path)));
            }
            return Err(qse(self, format!("[nested] failed to find nested object under path [{}]", n.path)));
        };
        if !o.nested {
            return Err(qse(self, format!("[nested] nested object under path [{}] is not of nested type", n.path)));
        }
        let parent_filter: QueryRef = match &*self.nested.borrow() {
            None => search_index::query::nested::root_filter(),
            Some(p) => arc(TermQuery::new(NESTED_PATH_FIELD, p.as_bytes().to_vec())),
        };
        let prev = self.nested.replace(Some(n.path.clone()));
        let mark = self.inner_hits.borrow().len();
        let inner = self.to_query(&n.query);
        self.nested.replace(prev);
        let inner = inner?;
        let child_filter: QueryRef = arc(TermQuery::new(NESTED_PATH_FIELD, n.path.as_bytes().to_vec()));
        let filtered = arc(BooleanQuery::new().add(Occur::Must, inner.clone()).add(Occur::Filter, child_filter));
        // The block join filters its child query only when that may match other documents
        // (`NestedHelper.mightMatchNonNestedDocs`), which shows in explanations and profiles.
        // Inner hits always run the filtered form.
        let child = if super::might_match_non_nested_docs(self.table, &inner, &n.path) { filtered.clone() } else { inner.clone() };
        let mode = match n.score_mode {
            crate::query::joining::JoinScoreMode::None => search_index::query::JoinScoreMode::None,
            crate::query::joining::JoinScoreMode::Avg => search_index::query::JoinScoreMode::Avg,
            crate::query::joining::JoinScoreMode::Max => search_index::query::JoinScoreMode::Max,
            crate::query::joining::JoinScoreMode::Min => search_index::query::JoinScoreMode::Min,
            crate::query::joining::JoinScoreMode::Total => search_index::query::JoinScoreMode::Total,
        };
        if let Some(ih) = &n.inner_hits {
            super::inner::check_sort(self, ih.sort.as_ref(), Some(&n.path))?;
            let name = ih.name.clone().unwrap_or_else(|| n.path.clone());
            // Inner hits rewrite `knn` queries to exact ones: every matching child counts.
            let ih_child = if crate::query::contains_query(&n.query, "knn") {
                let prev = self.nested.replace(Some(n.path.clone()));
                let was = self.exact_knn.replace(true);
                let named = self.named.borrow().len();
                let defs = self.inner_hits.borrow().len();
                let inner = self.to_query(&n.query);
                self.named.borrow_mut().truncate(named);
                self.inner_hits.borrow_mut().truncate(defs);
                self.exact_knn.set(was);
                self.nested.replace(prev);
                let filter: QueryRef = arc(TermQuery::new(NESTED_PATH_FIELD, n.path.as_bytes().to_vec()));
                arc(BooleanQuery::new().add(Occur::Must, inner?).add(Occur::Filter, filter))
            } else {
                filtered
            };
            // Nested inner hits defined inside this query belong to this one's hits.
            let children: Vec<InnerHitsDef> = {
                let mut all = self.inner_hits.borrow_mut();
                let (keep, nested): (Vec<_>, Vec<_>) = all.drain(mark..).partition(|d| d.join.is_some());
                all.extend(keep);
                nested
            };
            self.inner_hits.borrow_mut().push(InnerHitsDef { name, spec: ih.clone(), nested_path: Some(n.path.clone()), query: ih_child, join: None, children, weight: Default::default() });
        } else {
            // `NestedQueryBuilder.extractInnerHitBuilders` only looks inside a query that has
            // inner hits of its own: those of deeper queries are dropped.
            self.inner_hits.borrow_mut().truncate(mark);
        }
        Ok(arc(ToParentQuery { child, parent_filter, score_mode: mode }))
    }
}

/// Whether `q` is a `match_none` a query builder's rewrite produced (before the query is
/// built: `doRewrite` / `doIndexMetadataRewrite` returning a `MatchNoneQueryBuilder`), which
/// the enclosing builders' rewrites see.
pub(crate) fn rewritten_to_none(q: &QueryRef) -> bool {
    q.as_any()
        .downcast_ref::<search_index::query::MatchNoneQuery>()
        .is_some_and(|m| m.reason.ends_with("query was rewritten to a \"match_none\" query.") || m.reason.ends_with("query is against a field that does not exist"))
}

/// `TermQueryBuilder.maybeRewriteBasedOnConstantFields`: a `term` query on a constant field
/// rewrites (before it is built) to `match_all` or to a `match_none` naming the query.
pub(crate) fn constant_rewritten(f: &FieldInfo, q: QueryRef) -> QueryRef {
    if f.kind == Kind::ConstantKeyword && q.as_any().is::<search_index::query::MatchNoneQuery>() {
        match_none("The \"term\" query was rewritten to a \"match_none\" query.")
    } else {
        q
    }
}

/// `match_all` in the current scope: inside a nested query it is all docs of the scope.
pub fn match_all(_ctx: &QueryCtx) -> QueryRef {
    arc(MatchAllQuery)
}

fn terms_on(field: u32, values: Vec<String>) -> QueryRef {
    if values.len() == 1 {
        return arc(TermQuery::new(field, values[0].clone().into_bytes()));
    }
    arc(ConstantScoreQuery::new(arc(MultiTermQuery::set(field, values.into_iter().map(String::into_bytes)))))
}

/// The `ids` query (`TermInSetQuery` on `_id`).
pub fn ids_query(ids: &[String]) -> QueryRef {
    if ids.is_empty() {
        return match_none("Missing ids in \"ids\" query.");
    }
    super::ids::ids(ids)
}

pub fn not_searchable(f: &FieldInfo) -> EsError {
    EsError::illegal_argument(format!("Cannot search on field [{}] since it is not indexed.", f.name))
}

pub fn index_err(e: search_index::Error) -> EsError {
    crate::engine::convert::index_error(e)
}

/// A query value as the text a term query looks for (`BytesRefs.toBytesRef`).
pub fn value_text(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        Value::Num(Number::Float(f)) => crate::json::write::java_double(*f),
        other => other.to_es_string(),
    }
}

/// A query value or pattern of a `wildcard` field through its normalizer: OpenSearch's
/// `wildcard` takes one (`WildcardFieldMapper` normalizes term, prefix, wildcard and regexp
/// input whole); Elasticsearch's has none, so this is the identity there.
fn wildcard_normalized(f: &FieldInfo, s: &str) -> String {
    match &f.normalizer {
        Some(n) => n.normalize(s),
        None => s.to_string(),
    }
}

/// What a `terms` query on `f` holds for each value besides its term's text, by what
/// [`QueryCtx::terms_of`] builds for the field's kind.
pub(crate) fn kept_per_value(f: Option<&FieldInfo>) -> u64 {
    // One set: the point or the term, its text in the query's description, its place in the
    // filter cache's key.
    const IN_A_SET: u64 = 96;
    // A clause each: its query and its weight, whose description names the field.
    const A_CLAUSE: u64 = 1024;
    match f {
        Some(f) if f.kind.is_text() || f.kind.is_keyword_like() || f.kind == Kind::Flattened => IN_A_SET,
        Some(f) if f.index && (f.kind.is_numeric() || f.kind.is_date()) => IN_A_SET,
        Some(f) => A_CLAUSE + f.name.len() as u64,
        // A meta field's set, or nothing.
        None => IN_A_SET,
    }
}

/// A keyword value through the field's normalizer (`normalize` for multi-term queries).
pub fn normalize(f: &FieldInfo, s: &str) -> String {
    let v = match &f.normalizer {
        Some(n) => n.normalize(s),
        None => s.to_string(),
    };
    // Keyed flattened terms carry their key.
    match &f.flattened_key {
        Some(k) => format!("{k}\0{v}"),
        None => v,
    }
}

/// Normalizes the literal parts of a wildcard pattern, keeping `*`, `?` and escapes.
fn normalize_wildcard(f: &FieldInfo, pattern: &str) -> String {
    let mut out = String::new();
    let mut lit = String::new();
    let mut chars = pattern.chars().peekable();
    let flush = |lit: &mut String, out: &mut String| {
        if !lit.is_empty() {
            out.push_str(&escape_wildcard(&normalize(f, lit)));
            lit.clear();
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '*' | '?' => {
                flush(&mut lit, &mut out);
                out.push(c);
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    lit.push(n);
                }
            }
            c => lit.push(c),
        }
    }
    flush(&mut lit, &mut out);
    out
}

/// A case-insensitive `term` query (`AutomatonQueries.caseInsensitiveTermQuery`): unlike a
/// wildcard pattern, the empty term matches the empty value. Prints as the escaped term.
/// A case-insensitive term printed as Elasticsearch's `CaseInsensitiveTermQuery`.
fn ci_described(f: &FieldInfo, s: &str, q: QueryRef) -> QueryRef {
    super::ids::described(q, "CaseInsensitiveTermQuery", format!("CaseInsensitiveTermQuery{{{}:{s}}}", f.name))
}

fn ci_term(field: u32, s: &str) -> EsResult<MultiTermQuery> {
    use search_codec::automaton::{Dfa, dfa::DEFAULT_WORK_LIMIT};
    let aut = if search_index::query::multiterm::past_every_term(s.len(), 0) {
        Dfa::empty()
    } else {
        Dfa::term_case_insensitive(s, DEFAULT_WORK_LIMIT).map_err(|e| EsError::new(400, "too_complex_to_determinize_exception", e.to_string()))?
    };
    Ok(MultiTermQuery::automaton(field, Arc::new(aut), escape_wildcard(s)))
}

pub fn escape_wildcard(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `Fuzziness.asDistance(term)`.
pub fn fuzzy_edits(f: &Fuzziness, term: &str) -> u32 {
    match f {
        Fuzziness::Edits(n) => *n as u32,
        Fuzziness::Auto { low, high } => {
            let len = term.chars().count() as i32;
            if len < *low {
                0
            } else if len < *high {
                1
            } else {
                2
            }
        }
    }
}

/// `Queries.calculateMinShouldMatch`: an integer, a percentage, negative forms and
/// combinations (`3<90%`).
pub fn calculate_msm(optional: i32, spec: &str) -> EsResult<i32> {
    let s = spec.trim();
    if s.is_empty() {
        return Ok(0);
    }
    let bad = || EsError::illegal_argument(format!("failed to parse minimum_should_match [{spec}]"));
    if s.contains('<') {
        // Conditional specifications: "a<b c<d" applies the first whose number exceeds.
        let mut result = optional;
        for part in s.split_whitespace() {
            let (n, rest) = part.split_once('<').ok_or_else(bad)?;
            let n: i32 = n.trim().parse().map_err(|_| bad())?;
            if optional > n {
                // A condition's own value is a number or a percentage: like Elasticsearch, what
                // follows another `<` isn't read.
                result = calculate_msm(optional, rest.split('<').next().unwrap_or_default())?;
            } else {
                break;
            }
        }
        return Ok(result);
    }
    let result = if let Some(p) = s.strip_suffix('%') {
        let pct: i32 = p.trim().parse().map_err(|_| bad())?;
        let calc = (pct as f32 * optional as f32 / 100.0) as i32;
        if pct < 0 { optional + calc } else { calc }
    } else {
        let n: i32 = s.parse().map_err(|_| bad())?;
        if n < 0 { optional + n } else { n }
    };
    // No upper bound: more required clauses than there are matches nothing, as in
    // Elasticsearch 9 (`Math.max(result, 0)`).
    Ok(result.max(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_should_match_like_elasticsearch() {
        assert_eq!(calculate_msm(4, "2").unwrap(), 2);
        assert_eq!(calculate_msm(4, "-1").unwrap(), 3);
        assert_eq!(calculate_msm(4, "75%").unwrap(), 3);
        assert_eq!(calculate_msm(4, "-25%").unwrap(), 3);
        assert_eq!(calculate_msm(3, "2<75%").unwrap(), 2);
        assert_eq!(calculate_msm(2, "2<75%").unwrap(), 2);
        assert_eq!(calculate_msm(10, "3<-25% 9<-3").unwrap(), 7);
        assert_eq!(calculate_msm(2, "5").unwrap(), 5);
        assert_eq!(calculate_msm(2, "200%").unwrap(), 4);
        assert_eq!(calculate_msm(2, "-5").unwrap(), 0);
        assert!(calculate_msm(2, "x").is_err());
        assert_eq!(calculate_msm(5, "2<3<4").unwrap(), 3);
    }

    #[test]
    fn wildcard_escaping() {
        assert_eq!(escape_wildcard("a*b?c\\"), "a\\*b\\?c\\\\");
    }
}
