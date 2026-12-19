//! Document and field level security: what a principal's roles let it see of the documents of
//! an index it may read (`IndicesAccessControl`, `DocumentPermissions`, `FieldPermissions`).
//!
//! For one action on one index, the role entries (`indices` groups) that grant the action on
//! the index (by its name, or its data stream's) decide:
//!
//! - **documents**: the entries' `query`s, any of which a document must match; an entry without
//!   a query lifts the restriction. An API key's own descriptors and its owner's (`limited_by`)
//!   each restrict on their own, so a document must pass both.
//! - **fields**: the fields an entry's `field_security` grants (`grant` patterns minus `except`
//!   patterns), the union over the entries; an entry without one grants every field. Again an
//!   API key passes both sets. Metadata fields are always visible.
//!
//! Searches take the document restriction as a filter of each target, as an alias filter; gets
//! answer "not found" for a document outside it. Hidden fields are left out of `_source`, and
//! queries and aggregations see them as unmapped.
//!
//! **A filtered alias bounds a reader that reaches the index only through it** (roll's own rule:
//! Elasticsearch applies an alias's filter to searches alone, so a get by id, a suggester or a
//! request's runtime field reads past it). Where a set of role entries grants the action on no
//! name of the index itself (its name, its data stream's) but on aliases of it that are all
//! filtered, the set's documents are the ones those filters show, a restriction like a role
//! query's ([`ReadSecurity::documents`]). That is what a grant on a filtered alias promises: an
//! index-scoped request ([`super::INDEX_SCOPE_HEADER`]), an API key or a role naming only the
//! alias. A reader that may read the index by name, or through an alias without a filter, reads
//! as on Elasticsearch.
//!
//! **Restrictions are asked per action**, the one the read was authorized as (a get's entries
//! for a get, a search's for a search): a role may grant gets alone, on an alias or with a
//! query of their own. Where no entry of a set grants the action asked about, the entries
//! granting the request's own action decide (a search made inside another API, which only that
//! API's action was authorized for), so a read never runs under no entry at all.

use super::privileges::{self, IndexGrant, Permission};
use super::{Effective, Principal};
use crate::cluster::Cluster;
use crate::error::{EsError, EsResult};
use crate::json::{Map, Value};
use crate::obj;
use crate::rest::Ctx;
use std::sync::Arc;

/// The action document and field level security are computed for (every read privilege that
/// grants searches grants gets too).
pub const READ: &str = "indices:data/read/search";

/// Whose reads a request makes, and their restrictions: `None` from [`ReadSecurity::of`] only
/// for a principal nothing restricts (a superuser, the cluster's own calls). Anything else reads
/// as itself: the documents and indices its queries look up ([`ReadSecurity::authorize`]),
/// besides what its document and field level security hides.
#[derive(Clone)]
pub struct ReadSecurity(Arc<Inner>);

struct Inner {
    principal: Principal,
    eff: Effective,
    /// Some role entry restricts documents or fields, or a browser key's policy applies.
    restricted: bool,
    /// The cluster state the restrictions are read in: each index's aliases and their filters.
    st: Arc<crate::meta::ClusterState>,
    /// The action the request was authorized as ([`privileges::action_of`]).
    action: String,
    /// `_user` of templated role queries.
    user: Value,
    /// The salt of masked fields' hashes (OpenSearch Security).
    salt: [u8; 16],
    /// A browser key's policy ([`super::browser`]): what its queries, scripts and fetches may do.
    browser: Option<super::browser::Policy>,
    /// What the request may still fetch (hits, `top_hits`, inner hits) under the policy.
    fetch_left: std::sync::atomic::AtomicI64,
    /// The distinct texts the request may still embed under the policy.
    inference_left: std::sync::atomic::AtomicI64,
    /// The searches collapse's `inner_hits` may still expand under the policy.
    sub_searches_left: std::sync::atomic::AtomicI64,
    /// The highlighting work the request may still do under the policy.
    highlight_left: std::sync::atomic::AtomicI64,
    /// Why the search's highlights were dropped (past the policy's highlighting limits).
    highlights_skipped: parking_lot::Mutex<Option<String>>,
    /// The lookups ([`ReadSecurity::authorize`]) the request's reader passed, by action and
    /// name: one check each per request (a `lookup` runtime field asks for every hit).
    authorized: parking_lot::Mutex<std::collections::HashSet<(String, String)>>,
}

impl std::fmt::Debug for ReadSecurity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadSecurity")
    }
}

/// The fields one set of role entries lets a principal see (`None`: all of them).
#[derive(Clone, Debug, PartialEq)]
pub struct FieldFilter {
    /// Each set's entries: a field is visible when every set has an entry that shows it.
    sets: Vec<Vec<FieldEntry>>,
    /// OpenSearch Security's masked fields: the granting entries' rules. A field is masked when
    /// any entry masks it (the plugin combines the roles' masks), by the first such rule; masked
    /// values are shown hashed and the field is unmapped for queries and aggregations.
    masks: Vec<Vec<String>>,
    salt: [u8; 16],
}

/// One role entry's field security: its `grant` and `except` patterns, read as its role's
/// dialect reads them ([`FieldEntry::shows`]).
#[derive(Clone, Debug, PartialEq)]
struct FieldEntry {
    grant: Vec<String>,
    except: Vec<String>,
    raw: privileges::Raw,
}

/// Metadata fields every role sees (`FieldPermissions` adds them to every grant).
const METADATA: &[&str] = &[
    "_id", "_index", "_routing", "_source", "_seq_no", "_primary_term", "_version", "_ignored", "_ignored_source", "_nested_path", "_field_names",
    "_doc_count", "_tier", "_tsid", "_ts_routing_hash", "_data_stream_timestamp", "_feature", "_score", "_doc", "_shard_doc", "_inference_fields",
];

impl FieldFilter {
    /// Whether the field at `path` is visible.
    pub fn allows(&self, path: &str) -> bool {
        METADATA.contains(&path) || self.sets.iter().all(|set| set.iter().any(|e| e.shows(path)))
    }

    /// Whether the index's field at `path` is visible to what reads the index itself (queries,
    /// aggregations, sorts, doc values, field caps), where [`FieldFilter::allows`] is what
    /// `_source` prints. They differ on an OpenSearch role's include list: a field under an
    /// object the list names is read there though `_source` prints the object empty
    /// ([`FieldEntry::shows_field`]).
    pub fn allows_field(&self, path: &str) -> bool {
        METADATA.contains(&path) || self.sets.iter().all(|set| set.iter().any(|e| e.shows_field(path)))
    }

    /// Whether queries and aggregations see the field: visible and not masked. A field an
    /// include list shows only through a field above it that is masked isn't: `fls: ["email"]`
    /// with `masked_fields: ["email"]` never hands out `email.keyword` in clear.
    pub fn searchable(&self, path: &str) -> bool {
        let above_masked = || !self.allows(path) && std::iter::successors(path.rfind('.').map(|i| &path[..i]), |p| p.rfind('.').map(|i| &p[..i])).any(|a| self.mask_of(a).is_some());
        self.allows_field(path) && self.mask_of(path).is_none() && !above_masked()
    }

    /// Whether the field at `path` is visible and masked (OpenSearch Security).
    pub fn masked(&self, path: &str) -> bool {
        self.allows_field(path) && self.mask_of(path).is_some()
    }

    /// Whether any field is masked.
    pub fn has_masks(&self) -> bool {
        self.masks.iter().any(|m| !m.is_empty())
    }

    /// The masking rule that names the field at `path`, whether or not field security shows
    /// the field: what a multi-field inherits from the field it copies.
    pub fn mask_rule(&self, path: &str) -> Option<&str> {
        self.mask_of(path)
    }

    /// `value` as `_source` prints a string under masking rule `rule`: the one place a
    /// masked value is made, whoever reads it.
    pub fn mask(&self, rule: &str, value: &str) -> String {
        super::opensearch::mask(rule, &self.salt, value)
    }

    /// The masking rule of the field at `path`, when it is masked.
    fn mask_of<'a>(&'a self, path: &str) -> Option<&'a str> {
        if self.masks.is_empty() || METADATA.contains(&path) {
            return None;
        }
        self.masks.iter().flatten().find(|r| privileges::glob(super::opensearch::mask_field(r), path)).map(String::as_str)
    }

    /// Whether an object left with nothing under it stays in `_source`. OpenSearch Security
    /// keeps one its role doesn't exclude by its own name: `~flat.*` answers `"flat": {}`
    /// (checked on OpenSearch 3.9.0). Elasticsearch drops it.
    fn keeps_emptied(&self, path: &str) -> bool {
        self.sets.iter().flatten().all(|e| e.raw != privileges::Raw::Prefix) && self.allows(path)
    }

    /// Whether the root of the OpenSearch `flat_object` field at `path` is searchable: it is
    /// searched through its sub-fields `._value` and `._valueAndPath`, so an exclusion of what
    /// is under the field (`~flat.*`) hides the root from queries too (OpenSearch 3.9.0
    /// finds nothing).
    pub fn searchable_flat_object(&self, path: &str) -> bool {
        self.searchable(path) && self.searchable(&format!("{path}._value"))
    }

    /// Whether some path under `root` may be hidden from the reader or masked for it: an
    /// exclusion or a mask that could name a path there, or a set of entries none of which
    /// shows everything there. Asked of a `flattened` or `flat_object` field, whose root holds
    /// every key's values: a reader a key is hidden from doesn't read the root
    /// ([`crate::engine::fields::FieldTable::restricted`]). In doubt, yes.
    pub fn hides_under(&self, root: &str) -> bool {
        let probe = format!("{root}.");
        self.masks.iter().flatten().any(|r| prefix_may_match(super::opensearch::mask_field(r), &probe, privileges::Raw::Whole))
            || !self.sets.iter().all(|set| set.iter().any(|e| e.shows_field(root) && !e.except.iter().any(|p| prefix_may_match(p, &probe, e.raw))))
    }

    /// Whether some field under the object at `path` may be visible.
    fn may_allow_under(&self, path: &str) -> bool {
        let probe = format!("{path}.");
        self.sets.iter().all(|set| set.iter().any(|e| e.grant.iter().any(|g| prefix_may_match(g, &probe, e.raw))))
    }

    /// `_source` with the hidden fields left out (`FieldSubsetReader.filter`): objects and arrays
    /// are walked by path, a value is kept when its full path is visible, and objects or arrays
    /// left empty are dropped.
    pub fn filter_source(&self, v: Value) -> Value {
        match v {
            Value::Obj(m) => Value::Obj(self.filter_map(m, "", true)),
            other => other,
        }
    }

    /// A mapping (`{"properties": …}`, as `GET _mapping` prints it) without the hidden fields
    /// (`FieldPermissions` filtering `MappingMetadata`): a field goes when its full path is
    /// hidden, a multi-field when its own path is, an object when nothing under it is left.
    pub fn filter_mapping(&self, mapping: Value) -> Value {
        match mapping {
            Value::Obj(mut m) => {
                if let Some(Value::Obj(props)) = m.shift_remove("properties") {
                    m.insert("properties".into(), Value::Obj(self.filter_properties(props, "")));
                }
                if let Some(Value::Obj(rt)) = m.shift_remove("runtime") {
                    m.insert("runtime".into(), Value::Obj(rt.into_iter().filter(|(k, _)| self.allows(k)).collect()));
                }
                Value::Obj(m)
            }
            other => other,
        }
    }

    fn filter_properties(&self, props: Map, prefix: &str) -> Map {
        let mut out = Map::new();
        for (k, v) in props {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            let Value::Obj(mut m) = v else { continue };
            if let Some(Value::Obj(inner)) = m.shift_remove("properties") {
                let kept = self.filter_properties(inner, &path);
                if kept.is_empty() && !self.allows(&path) {
                    continue;
                }
                m.insert("properties".into(), Value::Obj(kept));
                out.insert(k, Value::Obj(m));
                continue;
            }
            if !self.allows(&path) {
                continue;
            }
            if let Some(Value::Obj(multi)) = m.shift_remove("fields") {
                let kept: Map = multi.into_iter().filter(|(s, _)| self.allows(&format!("{path}.{s}"))).collect();
                if !kept.is_empty() {
                    m.insert("fields".into(), Value::Obj(kept));
                }
            }
            out.insert(k, Value::Obj(m));
        }
        out
    }

    /// A `fields` (or stored fields) response map, keyed by full field paths, without the
    /// hidden fields.
    pub fn filter_fields(&self, m: Map) -> Map {
        self.filter_map(m, "", true)
    }

    /// [`FieldFilter::filter_fields`] for values read from a `_source` this filter filtered
    /// already (a hit's `fields`, its unmapped values included): the hidden fields are left
    /// out and nothing is masked a second time. A mask of a mask is a second hash of one
    /// value, where a masked field answers the one `_source` prints.
    pub fn hide_fields(&self, m: Map) -> Map {
        self.filter_map(m, "", false)
    }

    /// A hit's doc value fields, keyed by full field paths, without the fields hidden from what
    /// reads the index ([`FieldFilter::allows_field`]).
    pub fn filter_doc_values(&self, m: Map) -> Map {
        m.into_iter().filter(|(k, _)| self.allows_field(k)).collect()
    }

    fn filter_map(&self, m: Map, prefix: &str, mask: bool) -> Map {
        let mut out = Map::new();
        for (k, v) in m {
            let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
            if let Some(v) = self.filter_value(v, &path, mask) {
                out.insert(k, v);
            }
        }
        out
    }

    fn filter_value(&self, v: Value, path: &str, mask: bool) -> Option<Value> {
        match v {
            Value::Obj(m) => {
                if !self.may_allow_under(path) {
                    // An object an OpenSearch include list names without anything under it
                    // prints empty: `fls: ["addr"]` answers `"addr": {}`, and a nested
                    // `items` `[{}]` (checked on OpenSearch 3.9.0).
                    return self.keeps_emptied(path).then(|| Value::Obj(Map::new()));
                }
                let inner = self.filter_map(m, path, mask);
                (!inner.is_empty() || self.keeps_emptied(path)).then_some(Value::Obj(inner))
            }
            Value::Arr(a) => {
                let kept: Vec<Value> = a.into_iter().filter_map(|x| self.filter_value(x, path, mask)).collect();
                (!kept.is_empty()).then_some(Value::Arr(kept))
            }
            _ if !self.allows(path) => None,
            leaf => Some(match (self.mask_of(path).filter(|_| mask), leaf) {
                (Some(rule), Value::Str(s)) => Value::Str(self.mask(rule, &s)),
                (_, leaf) => leaf,
            }),
        }
    }
}

impl FieldEntry {
    /// Whether the entry shows the field at `path`. An Elasticsearch role's patterns are
    /// `FieldPermissions`' ([`super::patterns::field`]: `?` is one character, `\` takes the
    /// next as written, `/…/` is a Lucene regular expression), so `except: ["secret?"]` and
    /// `except: ["/secret.*/"]` hide what they name. An exception that can't be read (a role
    /// stored before its put was checked) hides every field of its entry: never shown by a
    /// guess. An OpenSearch role's patterns are `*` alone.
    fn shows(&self, path: &str) -> bool {
        if self.raw != privileges::Raw::Prefix {
            // OpenSearch Security: an exclusion that matches an object hides everything under
            // it (`~addr` hides `addr.street`), and so the parts of a value that is an object
            // in the source (`~loc` hides `loc.lat`). Checked on OpenSearch 3.9.0.
            let above = || std::iter::successors(Some(path), |p| p.rfind('.').map(|i| &p[..i]));
            return self.grant.iter().any(|p| privileges::glob(p, path)) && !self.except.iter().any(|p| above().any(|a| privileges::glob(p, a)));
        }
        self.grant.iter().any(|p| super::patterns::field(p, path)) && !self.except.iter().any(|p| super::patterns::field(p, path) || !super::patterns::field_is_valid(p))
    }

    /// Whether the entry shows the index's field at `path` to what reads the index itself
    /// ([`FieldFilter::allows_field`]). OpenSearch Security decides a field of the index by
    /// its path and every object above it: an include that names an object (`addr`, a nested
    /// `items`, a field with multi-fields `title`) shows everything under it (`addr.city`,
    /// `items.name`, `title.kw`) to queries, aggregations, sorts, doc value fields and field
    /// caps, while `_source` keeps only the paths the list names. Checked on OpenSearch 3.9.0;
    /// an include of `addr.city` alone doesn't show `addr.zip`. An Elasticsearch role's
    /// patterns decide both alike.
    fn shows_field(&self, path: &str) -> bool {
        if self.raw == privileges::Raw::Prefix {
            return self.shows(path);
        }
        let above = || std::iter::successors(Some(path), |p| p.rfind('.').map(|i| &p[..i]));
        above().any(|a| self.grant.iter().any(|p| privileges::glob(p, a))) && !self.except.iter().any(|p| above().any(|a| privileges::glob(p, a)))
    }
}

/// Whether a field pattern could match some path starting with `prefix` (`*` spans dots).
fn prefix_may_match(pattern: &str, prefix: &str, raw: privileges::Raw) -> bool {
    if raw == privileges::Raw::Prefix {
        return super::patterns::field_may_match_under(pattern, prefix);
    }
    // Compare the literal start of the pattern with the prefix: a `*` matches the rest.
    let lit = pattern.split('*').next().unwrap_or_default();
    if pattern.contains('*') {
        lit.starts_with(prefix) || prefix.starts_with(lit)
    } else {
        pattern.starts_with(prefix)
    }
}

impl ReadSecurity {
    /// The read restrictions of the request's principal, as its roles are now: every search
    /// (a point in time's too) reads under these. The one place a principal's roles become
    /// read restrictions: a later kind of identity plugs in here.
    pub fn of(ctx: &Ctx) -> Option<ReadSecurity> {
        // Not yet authenticated: nothing to keep.
        ctx.principal.get()?;
        ctx.read_security.get_or_init(|| ReadSecurity::compute(ctx)).clone()
    }

    fn compute(ctx: &Ctx) -> Option<ReadSecurity> {
        let p = ctx.principal.get().filter(|p| !p.is_superuser())?;
        let st = ctx.state();
        let eff = super::effective(&super::file_roles(ctx.cluster), &st, p);
        let restricts = eff.own.iter().chain(eff.limited_by.iter().flatten()).chain(eff.also.iter().flatten()).flat_map(|r| r.indices.iter()).any(|g| g.query.is_some() || g.field_security.is_some() || !g.masked.is_empty());
        // A browser key is restricted whatever its roles: its policy rides with its reads. A key
        // derived from one is a browser key (its parent's policy), its narrowing in `eff.also`.
        let browser = super::browser::policy(ctx);
        let restricted = restricts || browser.is_some();
        let action = privileges::action_of(ctx.api.name()).1;
        let left = |n: fn(&super::browser::Policy) -> i64| std::sync::atomic::AtomicI64::new(browser.as_ref().map_or(i64::MAX, n));
        let fetch_left = left(|b| b.max_result_window);
        let inference_left = left(|b| b.max_inference);
        let sub_searches_left = left(|_| super::browser::MAX_SUB_SEARCHES);
        let highlight_left = left(|b| b.max_highlight_work);
        Some(ReadSecurity(Arc::new(Inner {
            principal: p.clone(),
            eff,
            restricted,
            st,
            action,
            user: user_params(p),
            salt: super::opensearch::masking_salt(ctx.cluster),
            browser,
            fetch_left,
            inference_left,
            sub_searches_left,
            highlight_left,
            highlights_skipped: Default::default(),
            authorized: Default::default(),
        })))
    }

    /// The read restrictions of `p` in `st`, outside its request: what the invariant's check
    /// asks of each caller a change is made for ([`super::invariant`]). `action` is the one
    /// its request was authorized as. No browser key policy: such a key changes nothing.
    pub fn of_principal(cluster: &Cluster, st: Arc<crate::meta::ClusterState>, p: &Principal, action: &str) -> Option<ReadSecurity> {
        if p.is_superuser() {
            return None;
        }
        let eff = super::effective(&super::file_roles(cluster), &st, p);
        let restricted = eff.own.iter().chain(eff.limited_by.iter().flatten()).chain(eff.also.iter().flatten()).flat_map(|r| r.indices.iter()).any(|g| g.query.is_some() || g.field_security.is_some() || !g.masked.is_empty());
        let unlimited = || std::sync::atomic::AtomicI64::new(i64::MAX);
        Some(ReadSecurity(Arc::new(Inner {
            principal: p.clone(),
            eff,
            restricted,
            st,
            action: action.to_string(),
            user: user_params(p),
            salt: super::opensearch::masking_salt(cluster),
            browser: None,
            fetch_left: unlimited(),
            inference_left: unlimited(),
            sub_searches_left: unlimited(),
            highlight_left: unlimited(),
            highlights_skipped: Default::default(),
            authorized: Default::default(),
        })))
    }

    /// The browser key policy its reads run under (`None`: not a browser key).
    pub fn browser(&self) -> Option<&super::browser::Policy> {
        self.0.browser.as_ref()
    }

    /// Who the reader is and what its roles grant, as a request cache key part (the SHA-256 of
    /// them, hex): an answer whose lookups were authorized for one reader is never another's,
    /// nor this one's once its roles change.
    pub fn cache_identity(&self) -> String {
        use roll_crypto::sha2::Digest as _;
        let e = &self.0.eff;
        let digest = roll_crypto::sha2::Sha256::digest(format!("{:?}|{:?}|{:?}|{:?}", self.0.principal, e.own, e.limited_by, e.also).as_bytes());
        digest.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Whether document or field level security, or a browser key's policy, restricts any of
    /// the reader's reads (what an answer that may be shared, the request cache's, depends on).
    pub fn restricts_anything(&self) -> bool {
        self.0.restricted
    }

    /// Whether a role query restricts the reader's documents on some index, whichever: what
    /// a change that reaches indices the caller doesn't name is asked (a template it writes).
    pub fn restricts_documents_somewhere(&self) -> bool {
        self.sets().any(|set| set.iter().flat_map(|r| r.indices.iter()).any(|g| g.query.is_some()))
    }

    /// A lookup a query makes in `index` as it runs (a terms lookup's, `percolate`'s,
    /// `more_like_this`'s or `indexed_shape`'s document: `indices:data/read/get`; a `lookup`
    /// runtime field's search: `indices:data/read/search`), authorized as the reader, as
    /// Elasticsearch sends those requests as the user. `index` is the name it was asked by,
    /// checked as resolved against `st` at `now_ms` (the request's: [`super::denied_lookup`]).
    pub fn authorize(&self, st: &crate::meta::ClusterState, now_ms: i64, action: &str, index: &str) -> EsResult<()> {
        let key = (action.to_string(), index.to_string());
        if self.0.authorized.lock().contains(&key) {
            return Ok(());
        }
        let denied = super::denied_lookup(&self.0.eff, st, now_ms, action, index)?;
        if !denied.is_empty() {
            return Err(super::denied(&self.0.principal, action, Some(&denied)));
        }
        self.0.authorized.lock().insert(key);
        Ok(())
    }

    /// Takes one document from the request's fetch budget (a browser key's `max_result_window`,
    /// shared by its hits, `top_hits` and inner hits, however many buckets ask): past it, 400.
    pub fn spend_fetch(&self) -> EsResult<()> {
        let Some(b) = &self.0.browser else { return Ok(()) };
        if self.0.fetch_left.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) <= 0 {
            return Err(super::browser::refused(format!(
                "fetching more than [{}] documents in one request (hits, top_hits and inner hits together; the key's max_result_window)",
                b.max_result_window
            )));
        }
        Ok(())
    }

    /// Takes `n` units of highlighting work from a browser key's `max_highlight_work`, shared by
    /// every hit and field of the request ([`super::browser`], "Highlighting"): past it, 400.
    pub fn spend_highlight(&self, n: i64) -> EsResult<()> {
        let Some(b) = &self.0.browser else { return Ok(()) };
        if self.0.highlight_left.fetch_sub(n, std::sync::atomic::Ordering::Relaxed) < n {
            return Err(crate::error::EsError::illegal_argument(format!(
                "this much highlighting isn't available to a browser key: the request's highlights would take more than [{}] units of work (each highlighted field of each hit costs the query's clauses on it, and its bytes x its prefix and fuzzy terms; the key's max_highlight_work). Highlight fewer fields, or ask for fewer hits",
                b.max_highlight_work
            )));
        }
        Ok(())
    }

    /// Starts one search of the request (an `_msearch` item) with the policy's whole highlighting
    /// budget and its highlights not dropped: nothing carries over from the search before.
    pub fn begin_search(&self) {
        if let Some(b) = &self.0.browser {
            self.0.highlight_left.store(b.max_highlight_work, std::sync::atomic::Ordering::Relaxed);
        }
        *self.0.highlights_skipped.lock() = None;
    }

    /// Drops the search's highlights (a browser key's past its highlighting limits): its hits
    /// answer without them, and the answer says why ([`Self::take_highlights_skipped`]).
    pub fn skip_highlights(&self, why: &str) {
        self.0.highlights_skipped.lock().get_or_insert_with(|| why.to_string());
    }

    /// Whether the search's highlights were dropped.
    pub fn highlights_skipped(&self) -> bool {
        self.0.highlights_skipped.lock().is_some()
    }

    /// Why the search's highlights were dropped, once they were, clearing it for the next.
    pub fn take_highlights_skipped(&self) -> Option<String> {
        self.0.highlights_skipped.lock().take()
    }

    /// Takes `n` distinct texts from what the request may embed (a browser key's
    /// `max_inference`, shared by every query and `_msearch` item): past it, 400.
    pub fn spend_inference(&self, n: usize) -> EsResult<()> {
        let Some(b) = &self.0.browser else { return Ok(()) };
        let n = n as i64;
        if self.0.inference_left.fetch_sub(n, std::sync::atomic::Ordering::Relaxed) < n {
            return Err(super::browser::refused(format!(
                "embedding more than [{}] distinct texts in one request (the key's max_inference)",
                b.max_inference
            )));
        }
        Ok(())
    }

    /// Takes one search collapse's `inner_hits` expands: at most
    /// [`super::browser::MAX_SUB_SEARCHES`] a request, each one document of the fetch budget.
    pub fn spend_sub_search(&self) -> EsResult<()> {
        if self.0.browser.is_none() {
            return Ok(());
        }
        if self.0.sub_searches_left.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) <= 0 {
            return Err(super::browser::refused(format!(
                "expanding more than [{}] collapsed groups' inner hits in one request (inner hits definitions times page hits)",
                super::browser::MAX_SUB_SEARCHES
            )));
        }
        self.spend_fetch()
    }

    /// Refuses `what` (painless, `explain`) when a browser key's policy doesn't allow it.
    pub fn refuse_for_browser(&self, what: super::browser::Banned) -> EsResult<()> {
        match &self.0.browser {
            Some(b) if !b.allows(what) => Err(super::browser::refused(what.describe())),
            _ => Ok(()),
        }
    }

    fn sets(&self) -> impl Iterator<Item = &Vec<Permission>> {
        std::iter::once(&self.0.eff.own).chain(self.0.eff.limited_by.iter()).chain(self.0.eff.also.iter())
    }

    /// The aliases of `index` with their filters: its own, and its data stream's (filtered per
    /// data stream).
    fn aliases<'a>(&'a self, index: &str) -> Vec<(&'a str, Option<&'a Value>)> {
        let md = &self.0.st.metadata;
        let mut out: Vec<(&str, Option<&Value>)> = md.indices.get(index).into_iter().flat_map(|i| i.aliases.iter()).map(|(a, m)| (a.as_str(), m.filter.as_ref())).collect();
        if let Some(ds) = self.0.eff.parents.get(index) {
            out.extend(md.data_stream_aliases.iter().filter(|(_, dsa)| dsa.data_streams.iter().any(|d| d == ds)).map(|(a, dsa)| (a.as_str(), dsa.filters.get(ds))));
        }
        out
    }

    /// Whether some alias of `index` has a filter: only then can an alias bound a reader.
    fn filtered(&self, index: &str) -> bool {
        let md = &self.0.st.metadata;
        md.indices.get(index).is_some_and(|i| i.aliases.values().any(|m| m.filter.is_some()))
            || self.0.eff.parents.get(index).is_some_and(|ds| md.data_stream_aliases.values().any(|dsa| dsa.filters.contains_key(ds)))
    }

    /// A set's entries granting `action` on `index` (or on its data stream); without one, the
    /// entries granting it on an alias of the index, which the index was read through, and the
    /// filters of those aliases when every one of them has a filter (the alias bound: empty
    /// when the set reads the index by name or through an alias without a filter). A set with
    /// no entry for `action` answers for the request's own action (the module's action rule).
    fn granting<'a>(&'a self, set: &'a [Permission], action: &str, index: &str) -> (Vec<&'a IndexGrant>, Vec<&'a Value>) {
        let found = self.granting_as(set, action, index);
        if found.0.is_empty() && self.0.action != action {
            return self.granting_as(set, &self.0.action, index);
        }
        found
    }

    fn granting_as<'a>(&'a self, set: &'a [Permission], action: &str, index: &str) -> (Vec<&'a IndexGrant>, Vec<&'a Value>) {
        let parent = self.0.eff.parents.get(index);
        let restricted = self.0.eff.restricted(index);
        // An entry's names are read as its role's dialect reads them.
        let names = |g: &IndexGrant, name: &str| g.names.iter().any(|n| privileges::index_pattern_matches(n, name, g.raw));
        let entries = |named: &dyn Fn(&IndexGrant) -> bool| -> Vec<&'a IndexGrant> {
            set.iter().flat_map(|r| r.indices.iter()).filter(|g| (!restricted || g.allow_restricted) && g.grants(action) && named(g)).collect()
        };
        let direct = entries(&|g| names(g, index) || parent.is_some_and(|ds| names(g, ds)));
        if !direct.is_empty() {
            return (direct, Vec::new());
        }
        let aliases = self.aliases(index);
        if aliases.is_empty() {
            return (direct, Vec::new());
        }
        let through = entries(&|g| aliases.iter().any(|(a, _)| names(g, a)));
        let granted: Vec<Option<&'a Value>> = aliases.iter().filter(|(a, _)| through.iter().any(|g| names(g, a))).map(|(_, filter)| *filter).collect();
        let bound = match granted.iter().all(Option::is_some) {
            true => granted.into_iter().flatten().collect(),
            false => Vec::new(),
        };
        (through, bound)
    }

    /// Whether `entries` (a set's, granting one action on one index) leave every document
    /// readable. Elasticsearch: one entry without a query lifts the others' (its roles are a
    /// union of what each reads). OpenSearch Security, with
    /// `plugins.security.dfm_empty_overrides_all` at its default (false): a role with `dls`
    /// restricts whatever the user's other roles grant, so only entries that all have none
    /// do; the filter is then the `dls` roles' union ([`Self::documents`] takes the entries
    /// that have a query). Checked on OpenSearch 3.9.0 (`os_security_dls.json`): a user with
    /// a `dls` role and a plain read role reads the `dls` role's documents.
    fn lifted(&self, entries: &[&IndexGrant]) -> bool {
        match self.0.eff.dialect {
            crate::cluster::Dialect::OpenSearch => entries.iter().all(|g| g.query.is_none()),
            crate::cluster::Dialect::Elasticsearch => entries.is_empty() || entries.iter().any(|g| g.query.is_none()),
        }
    }

    /// The same for field level security: whether `entries` leave every field readable. On
    /// OpenSearch a role with `fls` restricts beside a role with none, as its `dls` does (the
    /// same setting); the visible fields are then what the `fls` roles show between them.
    /// Masked fields were never lifted: a field is masked when any entry masks it.
    fn fields_lifted(&self, entries: &[&IndexGrant]) -> bool {
        match self.0.eff.dialect {
            crate::cluster::Dialect::OpenSearch => entries.iter().all(|g| g.field_security.is_none()),
            crate::cluster::Dialect::Elasticsearch => entries.is_empty() || entries.iter().any(|g| g.field_security.is_none()),
        }
    }

    /// Whether filtered aliases bound what `action` does on `index`: some set of the reader's
    /// role entries reaches the index only through them (the module's alias rule). What reads
    /// the terms of every document (suggesters, `_terms_enum`) or the shards themselves doesn't
    /// run for such a reader, as under a role query, and neither does a change to the index
    /// itself ([`super::check_index_change`]).
    pub fn alias_bounds(&self, action: &str, index: &str) -> bool {
        self.filtered(index) && self.sets().any(|set| !self.granting(set, action, index).1.is_empty())
    }

    /// Whether a restriction of roll's own hides documents of `index` from `action`: an
    /// alias's filter that bounds the reader ([`ReadSecurity::alias_bounds`]), or a role query
    /// on a browser key or a key derived from another (their narrowing is roll's). Where the
    /// Elasticsearch dialect answers a role query's reader with what the shard holds, as
    /// Elasticsearch does (term vectors' statistics, an `index_filter`), these readers keep
    /// roll's own stricter answer: Elasticsearch has no such reader to answer as.
    pub fn own_rule_hides(&self, action: &str, index: &str) -> bool {
        let own_key = self.0.browser.is_some() || !self.0.eff.also.is_empty();
        self.alias_bounds(action, index) || (own_key && self.role_queries(action, index))
    }

    /// Whether `action` reads every document of `idx` (`TransportTermsEnumAction.canAccess`):
    /// in each set, an entry without a query, or one whose query rewrites to `match_all` on the
    /// index.
    pub fn reads_every_document(&self, cluster: &Cluster, action: &str, idx: &crate::meta::IndexMeta) -> EsResult<bool> {
        if self.alias_bounds(action, &idx.name) {
            return Ok(false);
        }
        if !self.0.restricted {
            return Ok(true);
        }
        for set in self.sets() {
            let (entries, _) = self.granting(set, action, &idx.name);
            if self.lifted(&entries) {
                continue;
            }
            let mut any = false;
            for q in entries.iter().filter_map(|g| g.query.as_ref()) {
                if rewrites_to_match_all(&self.role_query(cluster, q)?, idx) {
                    any = true;
                    break;
                }
            }
            if !any {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// The filters a document of `index` must match to be read by `action`, `None` when every
    /// document may be: each set's role queries, and the filters of the aliases a set reaches
    /// the index only through (the module's alias rule). One filter per set, kept apart: a
    /// set's filter is never one query with another's, where a rewrite could take two of one
    /// text for one (an API key's own descriptor for its owner's role query).
    pub fn documents(&self, cluster: &Cluster, action: &str, index: &str) -> EsResult<Option<crate::search::query::Restrictions>> {
        if !self.0.restricted && !self.filtered(index) {
            return Ok(None);
        }
        let any_of = |should: Vec<Value>| obj! { "bool" => obj! { "should" => Value::Arr(should), "minimum_should_match" => 1 } };
        let mut filters = Vec::new();
        for set in self.sets() {
            let (entries, bound) = self.granting(set, action, index);
            if !bound.is_empty() {
                filters.push(any_of(bound.into_iter().cloned().collect()));
            }
            if self.lifted(&entries) {
                continue;
            }
            let mut should = Vec::new();
            for g in entries {
                if let Some(q) = &g.query {
                    should.push(self.role_query(cluster, q)?);
                }
            }
            filters.push(any_of(should));
        }
        if filters.is_empty() {
            return Ok(None);
        }
        let sets = filters.iter().map(crate::query::parse_stored).collect::<EsResult<Vec<_>>>()?;
        Ok(Some(crate::search::query::Restrictions(sets)))
    }

    /// Whether some documents of `index` are hidden from `action`, by a role query or an alias
    /// bound ([`ReadSecurity::documents`] without building the query).
    pub fn hides_documents(&self, action: &str, index: &str) -> bool {
        self.role_queries(action, index) || self.alias_bounds(action, index)
    }

    /// Whether a role query restricts the documents `action` reads of `index`: document level
    /// security itself, not an alias bound ([`ReadSecurity::alias_bounds`]).
    pub fn role_queries(&self, action: &str, index: &str) -> bool {
        self.0.restricted
            && self.sets().any(|set| {
                let (entries, _) = self.granting(set, action, index);
                !self.lifted(&entries)
            })
    }

    /// Whether document or field level security applies to `action` on `index`.
    pub fn restricts(&self, action: &str, index: &str) -> bool {
        if !self.0.restricted {
            return false;
        }
        self.sets().any(|set| {
            let (entries, _) = self.granting(set, action, index);
            !entries.is_empty() && (!self.lifted(&entries) || !self.fields_lifted(&entries) || entries.iter().any(|g| !g.masked.is_empty()))
        })
    }

    /// What restricts `action` on `index` for this reader, as text: the same while the reader's
    /// document and field level security there is what it was (the role queries, field lists
    /// and masks of the entries granting it, the alias filters that bound it, and the `_user`
    /// a role query's template reads). Empty where nothing restricts it. What keeps rows it
    /// can't filter again (a SQL cursor) compares this with the one it kept.
    pub fn fingerprint(&self, action: &str, index: &str) -> String {
        if !self.0.restricted && !self.filtered(index) {
            return String::new();
        }
        let json = |v: Option<&Value>| v.map(Value::to_json).unwrap_or_default();
        let (mut out, mut restricted) = (String::new(), false);
        for set in self.sets() {
            let (entries, bound) = self.granting(set, action, index);
            out.push('{');
            for g in entries {
                restricted |= g.query.is_some() || g.field_security.is_some() || !g.masked.is_empty();
                out.push_str(&format!("({})({})({:?})", json(g.query.as_ref()), json(g.field_security.as_ref()), g.masked));
            }
            out.push('|');
            for filter in bound {
                restricted = true;
                out.push_str(&format!("({})", filter.to_json()));
            }
            out.push('}');
        }
        if !restricted {
            return String::new();
        }
        out.push_str(&self.0.user.to_json());
        out
    }

    /// The fields of `index` that `action` may read, `None` when every field.
    pub fn fields(&self, action: &str, index: &str) -> Option<FieldFilter> {
        if !self.0.restricted {
            return None;
        }
        let mut sets = Vec::new();
        let mut masks = Vec::new();
        for set in self.sets() {
            let (entries, _) = self.granting(set, action, index);
            if masks.is_empty() {
                masks = entries.iter().filter(|g| !g.masked.is_empty()).map(|g| g.masked.clone()).collect();
            }
            if self.fields_lifted(&entries) {
                continue;
            }
            let strs = |v: Option<&Value>| -> Vec<String> { v.and_then(Value::as_array).map(|a| a.iter().map(Value::to_es_string).collect()).unwrap_or_default() };
            sets.push(entries.iter().filter_map(|g| g.field_security.as_ref().map(|fs| FieldEntry { grant: strs(fs.get("grant")), except: strs(fs.get("except")), raw: g.raw })).collect());
        }
        (!sets.is_empty() || !masks.is_empty()).then_some(FieldFilter { sets, masks, salt: self.0.salt })
    }

    /// A role's query as JSON: a template (`{"template": {"source": …}}`) rendered with `_user`.
    fn role_query(&self, cluster: &Cluster, q: &Value) -> EsResult<Value> {
        render_role_query(cluster, q, &self.0.user)
    }

    /// The queries of this reader's role entries whose names reach one of `names` (an index's
    /// own, its aliases', its data stream's), rendered for it, whatever action an entry
    /// grants: what [`super::named::reaching`] lists the fields of.
    pub fn queries_reaching(&self, cluster: &Cluster, names: &[String]) -> Vec<EsResult<Value>> {
        self.sets()
            .flat_map(|set| set.iter().flat_map(|r| r.indices.iter()))
            .filter(|g| g.names.iter().any(|n| names.iter().any(|name| privileges::index_pattern_matches(n, name, g.raw))))
            .filter_map(|g| g.query.as_ref())
            .map(|q| self.role_query(cluster, q))
            .collect()
    }
}

/// A role's query as JSON, its template rendered with `user` as `_user`.
pub(super) fn render_role_query(cluster: &Cluster, q: &Value, user: &Value) -> EsResult<Value> {
    let text = match q {
        Value::Str(s) => s.clone(),
        other => other.to_json(),
    };
    let v = crate::json::parse(text.as_bytes())?.unwrap_or_else(Value::object);
    let Some(t) = v.get("template") else { return Ok(v) };
    let source = match t.get("source") {
        Some(Value::Str(s)) => s.clone(),
        Some(other) => other.to_json(),
        None => return Err(EsError::illegal_argument("role query templates must have an inline [source]")),
    };
    let mut params = t.get("params").and_then(Value::as_object).cloned().unwrap_or_default();
    params.insert("_user".into(), user.clone());
    let compiled = cluster.scripts.engine.compile_template(&source, search_painless::Context::Template, &[]).map_err(crate::scripting::script_error)?;
    let rendered = compiled.render_json(&crate::scripting::to_serde(&Value::Obj(params))).map_err(crate::scripting::script_error)?;
    let rendered = crate::json::parse(rendered.as_bytes())?.unwrap_or_else(Value::object);
    // `DocumentPermissions.evaluateAndVerifyRoleQuery`: rendered, it must be a query a role
    // may hold (no lookups of other documents), as a plain one is checked when stored.
    super::users::verify_role_query(&rendered)?;
    Ok(rendered)
}

/// Whether a query rewrites to `match_all` on `idx` (`Rewriteable.rewrite` of its builder):
/// `match_all`, an empty `bool`, or a `term`, `terms`, `prefix` or `wildcard` query on a constant field (a
/// `constant_keyword` with a value, `_index`) that its value matches.
fn rewrites_to_match_all(q: &Value, idx: &crate::meta::IndexMeta) -> bool {
    let Some((kind, body)) = q.as_object().and_then(|m| m.iter().next()) else { return false };
    if kind == "match_all" {
        return true;
    }
    let constant = |f: &str| -> Option<String> {
        if f == "_index" {
            return Some(idx.name.clone());
        }
        match idx.mapping.lookup(f)? {
            crate::mapping::MapperRef::Field(fm) if fm.ty == "constant_keyword" => fm.raw("value").filter(|v| !v.is_null()).map(Value::to_es_string),
            _ => None,
        }
    };
    let Some((field, arg)) = body.as_object().and_then(|m| m.iter().find(|(k, _)| !matches!(k.as_str(), "boost" | "_name"))) else {
        return kind == "bool" && body.as_object().is_some_and(|m| m.keys().all(|k| matches!(k.as_str(), "boost" | "_name")));
    };
    let Some(actual) = constant(field) else { return false };
    let value = |v: &Value| match v {
        Value::Obj(m) => m.get("value").map(Value::to_es_string),
        other => Some(other.to_es_string()),
    };
    match kind.as_str() {
        "term" => value(arg).is_some_and(|v| v == actual),
        "terms" => arg.as_array().is_some_and(|a| a.iter().any(|v| v.to_es_string() == actual)),
        "prefix" => value(arg).is_some_and(|v| actual.starts_with(&v)),
        "wildcard" => value(arg).or_else(|| arg.get("wildcard").map(Value::to_es_string)).is_some_and(|v| crate::xcontent::filter::glob_match(&v, &actual)),
        _ => false,
    }
}

/// `_user` of role query templates (`SecurityQueryTemplateEvaluator`).
fn user_params(p: &Principal) -> Value {
    obj! {
        "username" => p.username.clone(),
        "full_name" => p.full_name.clone(),
        "email" => p.email.clone(),
        "roles" => Value::Arr(p.roles.iter().map(Value::from).collect()),
        "metadata" => p.metadata.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(sets: &[&[(&[&str], &[&str])]]) -> FieldFilter {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        FieldFilter { sets: sets.iter().map(|set| set.iter().map(|(g, e)| FieldEntry { grant: s(g), except: s(e), raw: privileges::Raw::Prefix }).collect()).collect(), masks: Vec::new(), salt: [0; 16] }
    }

    #[test]
    fn hidden_fields_leave_the_source() {
        let src = crate::json::parse(br#"{"name":"a","secret":"s","object":{"secret":"m","public":"i"},"list":[{"secret":1,"public":2}]}"#).unwrap().unwrap();
        let f = filter(&[&[(&["*"], &["secret", "object.secret", "list.secret"])]]);
        assert_eq!(f.filter_source(src.clone()).to_json(), r#"{"name":"a","object":{"public":"i"},"list":[{"public":2}]}"#);
        let only = filter(&[&[(&["name"], &[])]]);
        assert_eq!(only.filter_source(src.clone()).to_json(), r#"{"name":"a"}"#);
        let objects = filter(&[&[(&["object.*"], &[])]]);
        assert_eq!(objects.filter_source(src).to_json(), r#"{"object":{"secret":"m","public":"i"}}"#);
        assert!(only.allows("_id") && !only.allows("secret"));
    }

    /// An OpenSearch include list (checked on OpenSearch 3.9.0): what reads the index sees
    /// the fields under an object, a nested object or a field the list names; `_source`
    /// prints only what it names, an object left with nothing as `{}`.
    #[test]
    fn an_opensearch_include_shows_what_is_under_it_to_the_index() {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let os = |grant: &[&str], masks: &[&str]| FieldFilter { sets: vec![vec![FieldEntry { grant: s(grant), except: Vec::new(), raw: privileges::Raw::Whole }]], masks: vec![s(masks)], salt: [0; 16] };
        let f = os(&["name", "addr", "items", "title"], &[]);
        for shown in ["name", "addr.city", "addr.geo.lat", "items.name", "title.kw"] {
            assert!(f.searchable(shown) && f.allows_field(shown), "{shown}");
        }
        assert!(!f.searchable("secret") && !f.searchable("address"));
        assert!(!f.allows("addr.city") && f.allows("addr") && f.allows("name"));
        let src = crate::json::parse(br#"{"name":"a","secret":"s","addr":{"city":"c"},"items":[{"name":"i"}]}"#).unwrap().unwrap();
        assert_eq!(f.filter_source(src).to_json(), r#"{"name":"a","addr":{},"items":[{}]}"#);
        let leaf = os(&["addr.city"], &[]);
        assert!(leaf.searchable("addr.city") && !leaf.searchable("addr.zip"));
        // A masked field's sub-field doesn't come back in clear through the include.
        let masked = os(&["email", "name"], &["email"]);
        assert!(!masked.searchable("email") && masked.masked("email") && !masked.searchable("email.keyword") && masked.searchable("name"));
        // An Elasticsearch role's grant is a field's own path.
        let es = filter(&[&[(&["addr"], &[])]]);
        assert!(!es.searchable("addr.city") && !es.allows_field("addr.city"));
    }

    #[test]
    fn every_set_must_grant() {
        let f = filter(&[&[(&["a", "b"], &[])], &[(&["b", "c"], &[])]]);
        assert!(f.allows("b"));
        assert!(!f.allows("a") && !f.allows("c"));
    }
}

