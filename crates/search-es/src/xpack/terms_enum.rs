//! `_terms_enum`: the indexed terms of a keyword-family field that start with a prefix, for
//! autocompletion.
//!
//! `keyword`, `version` and `flattened` subfields read every segment's term dictionary, and
//! `ip` its sorted-set doc values dictionary (as Elasticsearch's `getTerms` do): each segment
//! seeks past `search_after` (and to the prefix when it is a byte range), yields at most
//! `size` matching terms, and the per-segment lists merge in term-byte order — so paging
//! reaches any term and costs O(size) per segment, whatever the dictionary size. Version
//! prefixes apply to the decoded text and IP prefixes to the address text, so those scan
//! from `search_after`. Other enumerable fields (`constant_keyword`, `wildcard`) run a `terms`
//! aggregation in key order through the core search API, on just those indices. Like
//! Elasticsearch 9.5.5, `boolean` fields, `flattened` roots and non-keyword fields (text,
//! numbers) answer an empty list.
//!
//! Under document and field level security an index takes part only when the reader sees the
//! field and every document of it (`TransportTermsEnumAction.canAccess`): enumerating a
//! dictionary can't tell which documents a term came from.
//!
//! `timeout` (1s) holds during the walk, as Elasticsearch's shards check it between terms (the
//! clock read every 1,024 terms across all segments), and for the aggregation path: past it the
//! terms found so far come back with `complete: false`. A browser key's `size` is at most its
//! `max_result_window` and its `timeout` at most 5s (Elasticsearch caps no one).

use crate::error::{EsError, EsResult};
use crate::json::Value;
use crate::obj;
use crate::rest::{Ctx, Reply};
use crate::xpack::{enc, internal};

const FIELDS: [&str; 7] = ["field", "string", "size", "timeout", "case_insensitive", "index_filter", "search_after"];
const ENUMERABLE: [&str; 5] = ["keyword", "constant_keyword", "wildcard", "version", "ip"];

/// How a field's terms are stored and printed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum TermKind {
    /// UTF-8 bytes (`keyword`, flattened values).
    Raw,
    /// `VersionEncoder` bytes, printed decoded.
    Version,
    /// 16-byte IPv6 (IPv4-mapped for IPv4), printed as the address.
    Ip,
}

/// One index's dictionary for the requested field.
#[derive(Clone)]
struct Dict {
    number: u32,
    doc_values: bool,
    kind: TermKind,
    /// Flattened subfields: `key\0` before every value.
    key_prefix: Vec<u8>,
}

/// The dictionary of `field` in an index (`Err(())`: enumerated by an aggregation; `Ok(None)`:
/// nothing to enumerate, as Elasticsearch answers for booleans, flattened roots and fields
/// that aren't keywords).
fn dict_of(table: &crate::engine::fields::FieldTable, field: &str) -> Result<Option<Dict>, ()> {
    let fi = match table.get(field) {
        Some(f) => f.clone(),
        None => match table.keyed(field) {
            Some(f) => f,
            None => return Ok(None),
        },
    };
    if let Some(k) = &fi.flattened_key {
        let mut key_prefix = k.as_bytes().to_vec();
        key_prefix.push(0);
        return Ok(Some(Dict { number: fi.number, doc_values: false, kind: TermKind::Raw, key_prefix }));
    }
    let terms = |kind| Ok(Some(Dict { number: fi.number, doc_values: !fi.index, kind, key_prefix: Vec::new() }));
    match fi.ty.as_str() {
        "keyword" if fi.index || fi.doc_values => terms(TermKind::Raw),
        "version" => terms(TermKind::Version),
        // `terms_enum` for ip only works with doc values.
        "ip" if fi.doc_values => Ok(Some(Dict { number: fi.number, doc_values: true, kind: TermKind::Ip, key_prefix: Vec::new() })),
        "constant_keyword" | "wildcard" => Err(()),
        _ => Ok(None),
    }
}

/// Whether `text` starts with `prefix` (case-insensitively: per character, either case).
fn has_prefix(text: &str, prefix: &str, ci: bool) -> bool {
    if !ci {
        return text.starts_with(prefix);
    }
    let mut t = text.chars();
    prefix.chars().all(|p| t.next().is_some_and(|c| c == p || c.to_lowercase().eq(p.to_lowercase())))
}

/// The address an `ip` term stands for.
fn ip_text(b: &[u8]) -> String {
    let Ok(a) = <[u8; 16]>::try_from(b) else { return String::from_utf8_lossy(b).into_owned() };
    let v6 = std::net::Ipv6Addr::from(a);
    match v6.to_ipv4_mapped() {
        Some(v4) => v4.to_string(),
        None => v6.to_string(),
    }
}

fn ip_bytes(s: &str) -> Option<Vec<u8>> {
    Some(match s.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(a) => a.to_ipv6_mapped().octets().to_vec(),
        std::net::IpAddr::V6(a) => a.octets().to_vec(),
    })
}

/// A term found: its bytes (the merge order) and its text.
type Found = (Vec<u8>, String);

/// A request's matching rules over one dictionary.
struct Matcher<'a> {
    prefix: &'a str,
    ci: bool,
    /// `search_after` as given.
    after_text: Option<&'a str>,
    /// The encoded `search_after` (exclusive), without the key prefix.
    after: Option<Vec<u8>>,
    size: usize,
    /// The request's `timeout`, shared by every segment and shard the walk reads.
    clock: &'a Clock,
}

/// How many terms a walk reads between looks at the clock.
const CLOCK_EVERY: u32 = 1024;

/// A browser key's longest `timeout` (its walks and aggregations end there).
const BROWSER_MAX_TIMEOUT_MS: i64 = 5_000;

/// The request's `timeout`: terms read over the whole walk (every segment and shard), the clock
/// looked at every [`CLOCK_EVERY`] of them, and whether it ran out.
struct Clock {
    deadline: std::time::Instant,
    reads: std::sync::atomic::AtomicU32,
    timed_out: std::sync::atomic::AtomicBool,
}

impl Clock {
    fn new(deadline: std::time::Instant) -> Clock {
        Clock { deadline, reads: Default::default(), timed_out: Default::default() }
    }

    /// Looks at the clock now: whether the `timeout` is up.
    fn up(&self) -> bool {
        if std::time::Instant::now() >= self.deadline {
            self.timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        self.timed_out()
    }

    fn timed_out(&self) -> bool {
        self.timed_out.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// One more term read: whether the `timeout` is up (the clock looked at every
    /// [`CLOCK_EVERY`] terms, counted across segments).
    fn tick(&self) -> bool {
        let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1);
        if n.is_multiple_of(CLOCK_EVERY) { self.up() } else { self.timed_out() }
    }
}

impl Matcher<'_> {
    /// Whether the request's `timeout` is up, one more term read.
    fn expired(&self) -> bool {
        self.clock.tick()
    }

    /// The term's text if it matches (the bytes after the key prefix).
    fn text(&self, kind: TermKind, rest: &[u8]) -> Option<String> {
        let text = match kind {
            TermKind::Raw => String::from_utf8_lossy(rest).into_owned(),
            TermKind::Version => search_aggs::version_string::decode(rest),
            TermKind::Ip => ip_text(rest),
        };
        let ok = match kind {
            // `VersionEncoder.prefixAutomaton` lowercases only the prefix when case-insensitive.
            TermKind::Version if self.ci => text.starts_with(&self.prefix.to_lowercase()),
            _ => has_prefix(&text, self.prefix, self.ci),
        };
        ok.then_some(text)
    }

    /// Whether a raw term past `rest` can no longer match: byte-ordered prefixes end.
    fn past(&self, kind: TermKind, rest: &[u8]) -> bool {
        kind == TermKind::Raw && !self.ci && !self.prefix.is_empty() && rest > self.prefix.as_bytes() && !rest.starts_with(self.prefix.as_bytes())
    }

    /// Up to `size` matching terms of one segment, as (term bytes, text).
    fn segment(&self, reader: &search_codec::reader::SegmentReader, d: &Dict, out: &mut Vec<Found>) {
        use std::ops::Bound;
        let mut found = 0;
        if d.doc_values {
            let Some(dv) = reader.sorted_set(d.number) else { return };
            let start = match &self.after {
                Some(a) => match dv.lookup_term(a) {
                    Ok(o) => o + 1,
                    Err(o) => o,
                },
                None => 0,
            };
            let mut buf = Vec::new();
            for ord in start..dv.value_count() {
                if self.expired() {
                    break;
                }
                buf.clear();
                dv.lookup_ord(ord, &mut buf);
                if self.past(d.kind, &buf) {
                    break;
                }
                if let Some(t) = self.text(d.kind, &buf) {
                    out.push((buf.clone(), t));
                    found += 1;
                    if found >= self.size {
                        break;
                    }
                }
            }
            return;
        }
        let Some(terms) = reader.terms(d.number) else { return };
        let mut lower = d.key_prefix.clone();
        let mut inclusive = true;
        if d.kind == TermKind::Raw && !self.ci && !self.prefix.is_empty() {
            lower.extend_from_slice(self.prefix.as_bytes());
        }
        if let Some(a) = &self.after {
            let mut after = d.key_prefix.clone();
            after.extend_from_slice(a);
            if after >= lower {
                lower = after;
                inclusive = false;
            }
        }
        let mut it = terms.range(if inclusive { Bound::Included(&lower[..]) } else { Bound::Excluded(&lower[..]) }, Bound::Unbounded);
        while let Some(t) = it.next() {
            if self.expired() {
                break;
            }
            let Some(rest) = t.strip_prefix(&d.key_prefix[..]) else { break };
            if self.past(d.kind, rest) {
                break;
            }
            if let Some(text) = self.text(d.kind, rest) {
                out.push((rest.to_vec(), text));
                found += 1;
                if found >= self.size {
                    break;
                }
            }
        }
    }
}

/// The terms of `field` over the shards of `targets` the reader may enumerate, as (term bytes,
/// text), unsorted; the indices whose field an aggregation enumerates instead; and how many
/// shards the reader may not enumerate (a role query hides documents of theirs, or field
/// security the field), which Elasticsearch never asks and leaves out of `_shards`.
fn enumerate(
    cluster: &crate::cluster::Cluster,
    security: Option<&crate::xpack::security::dls::ReadSecurity>,
    targets: &str,
    field: &str,
    m: &Matcher<'_>,
) -> EsResult<(Vec<Found>, Vec<String>, i64)> {
    use crate::xpack::security::dls::READ;
    let st = cluster.state();
    let req = crate::search::SearchRequest {
        slowlog: Default::default(),
        partial_aggs: false,
        reached_as: None,
        indices: crate::meta::resolve::split_expressions(targets),
        opts: crate::meta::resolve::IndicesOptions { ignore_unavailable: true, ..crate::meta::resolve::IndicesOptions::STRICT_EXPAND_OPEN_FORBID_CLOSED },
        source: crate::search_source::SearchSource::default(),
        routing: None,
        preference: None,
        dfs: false,
        request_cache: None,
        total_as_int: false,
        typed_keys: false,
        allow_partial: true,
        scroll: None,
        include_named_queries_score: false,
        force_synthetic_source: false,
        now_ms: 0,
        fused: None,
        rank_only: false,
        security: None,
    };
    let shards = crate::search::shard_targets(cluster, &st, &req)?;
    drop(st);
    let mut out: Vec<Found> = Vec::new();
    let mut by_aggregation: Vec<String> = Vec::new();
    let mut readable: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut unread = 0;
    for t in shards {
        if let Some(sec) = security {
            let ok = match readable.get(&t.idx.name) {
                Some(ok) => *ok,
                None => {
                    // A role query keeps the shard out of the request, and out of `_shards`. A
                    // field hidden from the reader doesn't: its shard is asked and counted, and
                    // has no term of it (the reader's table below; 9.5.5, both observed).
                    let ok = sec.reads_every_document(cluster, READ, &t.idx)?;
                    readable.insert(t.idx.name.clone(), ok);
                    ok
                }
            };
            if !ok {
                unread += 1;
                continue;
            }
        }
        // On the reader's fields: an alias of a hidden field is hidden with it, whatever its
        // own name.
        let table = match security.and_then(|s| s.fields(READ, &t.idx.name)) {
            Some(f) => std::sync::Arc::new(t.table().restricted(&f)),
            None => t.table(),
        };
        let dict = match dict_of(&table, field) {
            Ok(Some(d)) => d,
            Ok(None) => continue,
            Err(()) => {
                if !by_aggregation.contains(&t.idx.name) {
                    by_aggregation.push(t.idx.name.clone());
                }
                continue;
            }
        };
        let after = m.after_text.map(|a| match dict.kind {
            TermKind::Raw => a.as_bytes().to_vec(),
            TermKind::Version => search_aggs::version_string::encode(a).unwrap_or_else(|_| a.as_bytes().to_vec()),
            // An unparseable address fails the shard in Elasticsearch; nothing follows it here.
            TermKind::Ip => ip_bytes(a).unwrap_or_else(|| vec![0xff; 17]),
        });
        let m = Matcher { after, ..*m };
        let searcher = t.searcher()?;
        for seg in searcher.segments() {
            if m.clock.up() {
                break;
            }
            m.segment(&seg.reader, &dict, &mut out);
        }
    }
    Ok((out, by_aggregation, unread))
}

/// A Lucene regexp matching strings that start with `prefix` (case-insensitively if asked).
pub fn prefix_regex(prefix: &str, case_insensitive: bool) -> String {
    let mut out = String::with_capacity(prefix.len() * 4 + 2);
    for c in prefix.chars() {
        let lower: Vec<char> = c.to_lowercase().collect();
        let upper: Vec<char> = c.to_uppercase().collect();
        if case_insensitive && (lower.len() == 1 && upper.len() == 1) && lower[0] != upper[0] {
            out.push('[');
            out.push(lower[0]);
            out.push(upper[0]);
            out.push(']');
        } else if c.is_alphanumeric() {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out.push_str(".*");
    out
}

/// The number of shards of the indices `index` resolves to (for `_shards`, of indices the
/// request was authorized for: with the cluster's authority, not the client's settings
/// privilege, which `terms_enum` doesn't need).
async fn shard_count(ctx: &Ctx<'_>, index: &str) -> EsResult<i64> {
    let settings = internal::call_system(ctx.cluster, "GET", &format!("/{}/_settings/index.number_of_shards?flat_settings=true", enc(index)), None).await?;
    Ok(settings
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|i| i.pointer(&["settings", "index.number_of_shards"]))
        .filter_map(|n| n.as_i64().or_else(|| n.to_es_string().parse().ok()))
        .sum())
}

pub async fn terms_enum(ctx: &Ctx<'_>) -> EsResult<Reply> {
    let body = ctx.body_map()?.unwrap_or_default();
    for k in body.keys() {
        if !FIELDS.contains(&k.as_str()) {
            return Err(crate::xpack::unknown_field(ctx, "terms_enum_request", k));
        }
    }
    let field = match body.get("field").or_else(|| ctx.query("field").map(|_| &Value::Null)) {
        Some(Value::Str(f)) => f.clone(),
        _ => match ctx.query("field") {
            Some(f) => f.to_string(),
            None => return Err(EsError::action_request_validation(&["field cannot be null".into()])),
        },
    };
    let timeout_ms = body.get("timeout").and_then(|t| crate::units::TimeValue::parse(&t.to_es_string(), "timeout").ok()).map(|t| t.as_millis()).unwrap_or(1000);
    if timeout_ms > 60_000 {
        return Err(EsError::action_request_validation(&["Timeout cannot be > 1 minute".into()]));
    }
    // A browser key's walk ends within 5 seconds, whatever it asks.
    let timeout_ms = match crate::xpack::security::browser::policy(ctx) {
        Some(_) => timeout_ms.min(BROWSER_MAX_TIMEOUT_MS),
        None => timeout_ms,
    };
    let prefix = body.get("string").map(Value::to_es_string).unwrap_or_default();
    // The shards collect until they hold `size` terms, checked after adding one: a size of 0
    // or less returns the first term.
    let size = body.get("size").and_then(Value::as_i64).unwrap_or(10).max(1);
    if let Some(p) = crate::xpack::security::browser::policy(ctx)
        && size > p.max_result_window
    {
        return Err(crate::xpack::security::browser::refused(format!("a [_terms_enum] [size] over [{}] (the key's max_result_window)", p.max_result_window)));
    }
    let ci = body.get("case_insensitive").and_then(Value::as_bool).unwrap_or(false);
    let after = body.get("search_after").map(Value::to_es_string);
    let index = ctx.path_param("index").unwrap_or("_all").to_string();
    let shards = |total: i64| obj! { "total" => total, "successful" => total, "failed" => 0 };
    // Expressions that name linked remote clusters are enumerated there, each by its own
    // `_terms_enum` with this request's body: the remote authorizes
    // `indices:data/read/xpack/termsenum/list` under the link's ceiling (its key's access and
    // the reader's `remote_indices`, both), narrows the leg's wildcards to that, and applies
    // its own document and field level security (a role query keeps a shard out, a hidden
    // field has no term). The local part runs here meanwhile, and the lists merge in term
    // order. A remote that can't be asked or refuses its leg (unreachable, no `remote_indices`
    // there for the reader, one name of the leg it may not read) is left out and the answer
    // says nothing of it, whatever its `skip_unavailable`: Elasticsearch 9.5.5's answer.
    use crate::remote::{Expr, links, read_expression};
    let exprs = crate::meta::resolve::split_expressions(&index);
    let dialect = ctx.cluster.dialect;
    // A link's own expressions and exclusions (`far:items`, `-far:secret`, `-far:*`).
    let of_link = |e: &String| match read_expression(dialect, e) {
        Expr::Local(_) => false,
        Expr::Remote(pattern, _) | Expr::Exclude(pattern, _) => links::link_pattern(ctx, pattern),
    };
    let split = links::split(ctx, &exprs)?;
    // The local part: a link's exclusions were applied to its leg, and are none of this node's.
    let local: Vec<String> = match &split {
        Some(s) => s.local.iter().filter(|e| !of_link(e)).cloned().collect(),
        None => exprs.iter().filter(|e| !of_link(e)).cloned().collect(),
    };
    let leg_count = split.as_ref().map_or(0, |s| s.legs.len());
    // Elasticsearch refuses (a 403 that names no index, the superuser's too) a request whose
    // exclusions take out a whole linked cluster that nothing before them named, and one
    // they leave nothing of. Decided before anything is sent.
    let configured = crate::remote::remotes_in(dialect, &ctx.state());
    let glob = crate::xcontent::filter::glob_match;
    let mut included: Vec<&str> = Vec::new();
    for e in &exprs {
        match read_expression(dialect, e) {
            Expr::Remote(pattern, _) if links::link_pattern(ctx, pattern) => included.push(pattern),
            Expr::Exclude(pattern, "*") if links::link_pattern(ctx, pattern) && !configured.iter().any(|r| glob(pattern, &r.alias) && included.iter().any(|p| glob(p, &r.alias))) => {
                return Err(excluded_link(ctx));
            }
            _ => {}
        }
    }
    if leg_count == 0 && local.is_empty() && exprs.iter().any(of_link) {
        return Err(excluded_link(ctx));
    }
    let local = local.join(",");
    // The field's type, over every cluster the request names (`_field_caps` crosses the links),
    // before any leg is sent: a request this node refuses reaches no remote. A link that
    // can't answer the lookup doesn't fail the request (it will have no terms either): the
    // type is then the local part's.
    let ty = match field_type(ctx, &index, &field).await {
        Ok(ty) => ty,
        Err(e) if leg_count == 0 => return Err(e),
        Err(_) if local.is_empty() => None,
        Err(_) => field_type(ctx, &local, &field).await?,
    };
    let mut legs = Vec::new();
    if let Some(s) = &split {
        // A browser key's walk ends within its 5 seconds on every cluster it reaches.
        let mut leg_body = body.clone();
        if crate::xpack::security::browser::policy(ctx).is_some() {
            leg_body.insert("timeout".into(), Value::from(format!("{timeout_ms}ms")));
        }
        let qs = links::query_string(ctx, &["index", "pretty", "human", "error_trace", "filter_path"], &[]);
        for (r, target, remote_exprs) in &s.legs {
            let uri = format!("/{}/_terms_enum{qs}", links::path_segment(remote_exprs));
            let rq = links::request(ctx, &r.alias, "POST", &uri, Some(Value::Obj(leg_body.clone())));
            legs.push((r.clone(), links::leg(ctx, r, target.clone(), rq)));
        }
    }
    let started = std::time::Instant::now();
    let clock = Clock::new(started + std::time::Duration::from_millis(timeout_ms.max(0) as u64));
    let m = Matcher { prefix: &prefix, ci, after_text: after.as_deref(), after: None, size: size as usize, clock: &clock };
    let (mut out, mut total_shards) = match leg_count > 0 && local.is_empty() {
        true => (Vec::new(), 0),
        false => local_terms(ctx, &local, &body, &field, ty.as_deref(), &m, size).await?,
    };
    let mut complete = !clock.timed_out() && (started.elapsed().as_millis() as i64) < timeout_ms;
    // A remote's terms come as text: their place in the merge is the field's own term order.
    let key_of = |text: &str| -> Vec<u8> {
        match ty.as_deref() {
            Some("ip") => ip_bytes(text).unwrap_or_else(|| text.as_bytes().to_vec()),
            Some("version") => search_aggs::version_string::encode(text).unwrap_or_else(|_| text.as_bytes().to_vec()),
            _ => text.as_bytes().to_vec(),
        }
    };
    // Remotes' answers are held on the request breaker until the merged list is built.
    let mut held = crate::breaker::Reservation::new(ctx.cluster.breakers.request(ctx.cluster, &ctx.state()));
    // One remote's list alone is in the field's own order already: the order to keep when no
    // cluster this node could ask told the field's type.
    let local_terms = !out.is_empty();
    let mut lists = 0;
    for (r, h) in legs {
        // A leg that failed, whole or for one of its names, has no part in the answer.
        let links::Answer::Ok(v) = links::join(&r.alias, h).await else { continue };
        let terms = v.get("terms").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        held.add(terms.iter().filter_map(Value::as_str).map(|t| 2 * t.len() as u64 + 64).sum(), "<remote_cluster_response>")?;
        lists += usize::from(!terms.is_empty());
        out.extend(terms.iter().filter_map(Value::as_str).map(|t| (key_of(t), t.to_string())));
        total_shards += v.pointer(&["_shards", "total"]).and_then(Value::as_i64).unwrap_or(0);
        complete &= v.get("complete").and_then(Value::as_bool) != Some(false);
    }
    if local_terms || lists > 1 || ty.is_some() {
        out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        out.dedup_by(|a, b| a.0 == b.0);
    }
    out.truncate(size as usize);
    Reply::ok(obj! { "_shards" => shards(total_shards), "terms" => Value::Arr(out.into_iter().map(|(_, t)| Value::from(t)).collect()), "complete" => complete })
}

/// The type `_field_caps` gives `field` over `index` (the first, when indices disagree), asked
/// as the caller.
async fn field_type(ctx: &Ctx<'_>, index: &str, field: &str) -> EsResult<Option<String>> {
    let caps_uri = format!("/{}/_field_caps?fields={}&include_unmapped=false", enc(index), enc(field));
    let caps = internal::call(ctx.cluster, "GET", &caps_uri, None).await?;
    Ok(caps.pointer(&["fields", field]).and_then(Value::as_object).and_then(|m| m.keys().next().cloned()))
}

/// Elasticsearch's answer to an exclusion that takes a whole linked cluster out of a request
/// that named nothing of it (or leaves the request nothing): its security layer's 403 with no
/// index named, whoever asks, the superuser too.
fn excluded_link(ctx: &Ctx<'_>) -> EsError {
    crate::xpack::security::deny_request(ctx, None)
}

/// The terms of `field` over the local expressions `index`, unsorted, and the shards they were
/// asked of (every target index's, mapped or not, less those the reader may not enumerate).
async fn local_terms(ctx: &Ctx<'_>, index: &str, body: &crate::json::Map, field: &str, ty: Option<&str>, m: &Matcher<'_>, size: i64) -> EsResult<(Vec<Found>, i64)> {
    // `_shards` counts the shards of every target index, mapped or not.
    let mut total_shards = shard_count(ctx, index).await?;
    // Flattened subfields (and fields field_caps doesn't list) are resolved per index below.
    if ty.is_some_and(|t| t != "flattened" && !ENUMERABLE.contains(&t)) {
        return Ok((Vec::new(), total_shards));
    }
    let mut targets = index.to_string();
    if let Some(f) = body.get("index_filter") {
        // `canMatchShard`: the shards whose `can_match` rewrites the filter to `match_none`
        // drop out (as field_caps decides it), whether or not any document matches.
        let names: Vec<String> = {
            let st = ctx.state();
            let opts = ctx.indices_options(crate::meta::resolve::IndicesOptions::STRICT_EXPAND_OPEN)?;
            let resolved = crate::meta::resolve::resolve(&st, &crate::meta::resolve::split_expressions(index), &opts, ctx.now_ms)?;
            resolved
                .into_iter()
                .filter(|n| {
                    st.metadata.indices.get(n.as_str()).is_none_or(|idx| crate::api::field_caps::can_match(f, idx) && crate::api::field_caps::shards_can_match(ctx, &st, f, idx))
                })
                .collect()
        };
        if names.is_empty() {
            return Ok((Vec::new(), 0));
        }
        targets = names.join(",");
        total_shards = shard_count(ctx, &targets).await?;
    }
    let security = crate::xpack::security::dls::ReadSecurity::of(ctx);
    let (mut out, by_aggregation, unread) = enumerate(ctx.cluster, security.as_ref(), &targets, field, m)?;
    if !by_aggregation.is_empty() && !m.clock.up() {
        out.extend(aggregated(ctx, &by_aggregation.join(","), field, m.prefix, m.ci, m.after_text, size, m.clock).await?.into_iter().map(|t| (t.clone().into_bytes(), t)));
    }
    Ok((out, total_shards - unread))
}

/// The terms of a `constant_keyword` or `wildcard` field: a terms aggregation in key order (a
/// constant keyword has one term; wildcard values come from doc values) on `indices`, which
/// the reader sees all of. It runs with what is left of the request's `timeout`; a search that
/// ran out of it marks the walk timed out.
#[allow(clippy::too_many_arguments)]
async fn aggregated(ctx: &Ctx<'_>, indices: &str, field: &str, prefix: &str, ci: bool, after: Option<&str>, size: i64, clock: &Clock) -> EsResult<Vec<String>> {
    let fetch = size + i64::from(after.is_some()) * 1000;
    let mut terms_agg = obj! { "field" => field, "size" => fetch, "order" => obj! { "_key" => "asc" }, "min_doc_count" => 1 };
    if !prefix.is_empty()
        && let Value::Obj(m) = &mut terms_agg
    {
        m.insert("include".into(), prefix_regex(prefix, ci).into());
    }
    let left = clock.deadline.saturating_duration_since(std::time::Instant::now()).as_millis().max(1) as i64;
    let q = obj! { "size" => 0, "timeout" => format!("{left}ms"), "aggs" => obj! { "t" => obj! { "terms" => terms_agg } } };
    let uri = format!("/{}/_search?ignore_unavailable=true", enc(indices));
    let r = internal::call(ctx.cluster, "POST", &uri, Some(&q)).await?;
    if r.get("timed_out").and_then(Value::as_bool) == Some(true) {
        clock.timed_out.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(r
        .pointer(&["aggregations", "t", "buckets"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|b| b.get("key_as_string").or_else(|| b.get("key")).map(Value::to_es_string))
        .filter(|t| after.is_none_or(|a| t.as_str() > a))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixes() {
        assert_eq!(prefix_regex("gar", false), "gar.*");
        assert_eq!(prefix_regex("Ga", true), "[gG][aA].*");
        assert_eq!(prefix_regex("a.b", false), "a\\.b.*");
    }

    #[test]
    fn matching_rules() {
        assert!(has_prefix("Kxy", "kX", true));
        assert!(!has_prefix("Kxy", "kX", false));
        assert!(has_prefix("ÉTÉ", "été", true));
        assert!(!has_prefix("k", "kk", true));
        assert_eq!(ip_text(&ip_bytes("10.0.5.1").unwrap()), "10.0.5.1");
        assert_eq!(ip_text(&ip_bytes("2001:db8::1").unwrap()), "2001:db8::1");
        let clock = Clock::new(std::time::Instant::now() + std::time::Duration::from_secs(60));
        let m = Matcher { prefix: "k01", ci: false, after_text: None, after: None, size: 3, clock: &clock };
        assert!(m.past(TermKind::Raw, b"k02"));
        assert!(!m.past(TermKind::Raw, b"k011"));
        assert!(!m.past(TermKind::Raw, b"a"));
        // Version prefixes apply to the decoded text, so they never end a scan.
        assert!(!m.past(TermKind::Version, b"zzz"));
        let enc = search_aggs::version_string::encode("1.11000.0").unwrap();
        let v = Matcher { prefix: "1.1100", ci: false, after_text: None, after: None, size: 3, clock: &clock };
        assert_eq!(v.text(TermKind::Version, &enc).as_deref(), Some("1.11000.0"));
    }
}
