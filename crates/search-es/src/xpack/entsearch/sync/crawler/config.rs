//! What a crawl is told to do: the connector's simple fields and the JSON subset of Open
//! Crawler's config in `filtering.advanced_snippet` (domains, seed and sitemap URLs, crawl rules,
//! `exclude_tags`, limits), validated against the node's ceilings. A value over a ceiling fails
//! validation; nothing is lowered silently.

use super::url::Link;
use crate::json::Value;

/// Open Crawler's limits, with its names and defaults (roll's own default where crawler.md
/// says so), and roll's ceiling for each.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum L {
    UniqueUrls,
    Depth,
    Duration,
    ResponseSize,
    UrlLength,
    UrlSegments,
    UrlParams,
    Redirects,
    ExtractedLinks,
    QueueSize,
    TitleSize,
    BodySize,
    KeywordsSize,
    DescriptionSize,
    IndexedLinks,
    Headings,
    ElasticTagSize,
}

pub struct Limit {
    pub which: L,
    pub key: &'static str,
    pub default: u64,
    pub ceiling: u64,
}

const fn lim(which: L, key: &'static str, default: u64, ceiling: u64) -> Limit {
    Limit { which, key, default, ceiling }
}

/// `max_duration`'s ceiling is the node's `roll.connectors.max_sync_duration` instead.
pub const LIMITS: &[Limit] = &[
    lim(L::UniqueUrls, "max_unique_url_count", 10_000, 1_000_000),
    lim(L::Depth, "max_crawl_depth", 10, 50),
    lim(L::Duration, "max_duration", 6 * 3600, 6 * 3600),
    lim(L::ResponseSize, "max_response_size", 10 << 20, 10 << 20),
    lim(L::UrlLength, "max_url_length", 2048, 2048),
    lim(L::UrlSegments, "max_url_segments", 16, 16),
    lim(L::UrlParams, "max_url_params", 32, 32),
    lim(L::Redirects, "max_redirects", 10, 10),
    lim(L::ExtractedLinks, "max_extracted_links_count", 1000, 1000),
    lim(L::QueueSize, "url_queue_size_limit", 10_000, 100_000),
    lim(L::TitleSize, "max_title_size", 1 << 10, 1 << 10),
    lim(L::BodySize, "max_body_size", 5 << 20, 5 << 20),
    lim(L::KeywordsSize, "max_keywords_size", 512, 512),
    lim(L::DescriptionSize, "max_description_size", 1 << 10, 1 << 10),
    lim(L::IndexedLinks, "max_indexed_links_count", 25, 100),
    lim(L::Headings, "max_headings_count", 25, 100),
    lim(L::ElasticTagSize, "max_elastic_tag_size", 512, 512),
];

/// A node setting raising (or lowering) one ceiling: `roll.crawler.limits.<key>`.
pub const CEILING_PREFIX: &str = "roll.crawler.limits.";

/// The node's ceilings, in [`LIMITS`]' order.
#[derive(Clone)]
pub struct Ceilings(Vec<u64>);

impl Ceilings {
    /// `setting` reads a node setting; `max_sync_ms` is `roll.connectors.max_sync_duration`.
    pub fn new(setting: impl Fn(&str) -> Option<String>, max_sync_ms: i64) -> Ceilings {
        Ceilings(
            LIMITS
                .iter()
                .map(|l| match l.which {
                    L::Duration => (max_sync_ms.max(1000) / 1000) as u64,
                    _ => setting(&format!("{CEILING_PREFIX}{}", l.key)).and_then(|v| v.parse::<u64>().ok()).filter(|n| *n > 0).unwrap_or(l.ceiling),
                })
                .collect(),
        )
    }

    pub fn of(&self, which: L) -> u64 {
        self.0[LIMITS.iter().position(|l| l.which == which).unwrap_or(0)]
    }
}

/// A crawl's limits, in [`LIMITS`]' order.
#[derive(Clone, Debug)]
pub struct Limits(Vec<u64>);

impl Limits {
    pub fn get(&self, which: L) -> u64 {
        self.0[LIMITS.iter().position(|l| l.which == which).unwrap_or(0)]
    }

    pub fn usize(&self, which: L) -> usize {
        usize::try_from(self.get(which)).unwrap_or(usize::MAX)
    }

    pub fn set(&mut self, which: L, v: u64) {
        if let Some(i) = LIMITS.iter().position(|l| l.which == which) {
            self.0[i] = v;
        }
    }
}

/// One of Open Crawler's crawl rules, compiled as Open Crawler builds it
/// (`Crawler::Utils.url_pattern`): `\A<domain>` then the pattern, matched against the whole URL.
/// It is a fully built DFA (no lazy cache that can give up, no NFA simulation), so matching costs
/// one step per URL byte; a rule whose DFA doesn't fit its share of [`RULES_BYTES`] is refused.
pub struct CrawlRule {
    pub allow: bool,
    dfa: regex_automata::dfa::dense::DFA<Vec<u32>>,
    pub describe: String,
}

impl CrawlRule {
    pub fn matches(&self, url: &str) -> bool {
        use regex_automata::dfa::Automaton;
        let input = regex_automata::Input::new(url.as_bytes()).anchored(regex_automata::Anchored::Yes);
        match self.dfa.try_search_fwd(&input) {
            Ok(m) => m.is_some(),
            // A search that gives up proves nothing: a deny rule then denies (fails closed).
            Err(_) => !self.allow,
        }
    }
}

/// A domain of the crawl: its origin, rules, the tags its pages leave out, and its extraction
/// rulesets.
pub struct Domain {
    pub origin: String,
    pub rules: Vec<CrawlRule>,
    pub exclude_tags: Vec<String>,
    pub extraction: std::sync::Arc<Vec<Ruleset>>,
    /// What a page of this domain's document depends on besides the page ([`fingerprint`]):
    /// kept in each document, so a page is asked for conditionally only while it matches.
    pub fingerprint: String,
}

/// Changes when roll's own extraction changes what a page becomes (the fields, the docs
/// preset's defaults or records), so the documents made before are read again.
const EXTRACTION_VERSION: u32 = 1;

/// The limits a page's reading cuts to ([`super::html`]).
const EXTRACTION_LIMITS: &[L] = &[L::TitleSize, L::BodySize, L::KeywordsSize, L::DescriptionSize, L::ElasticTagSize, L::IndexedLinks, L::Headings, L::ExtractedLinks];

/// A digest of everything a page's document depends on besides the page itself: the domain's
/// extraction rulesets and `exclude_tags` as configured, the preset and its `docs` selectors,
/// `full_html_extraction_enabled`, the limits a page is cut to, and [`EXTRACTION_VERSION`].
fn fingerprint(rulesets: &Value, exclude: &Value, docs: Option<&Value>, preset: Option<&str>, full_html: bool, limits: &Limits) -> String {
    use roll_crypto::sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    let cut: Vec<String> = EXTRACTION_LIMITS.iter().map(|l| limits.get(*l).to_string()).collect();
    let docs = docs.map_or_else(|| "null".to_string(), Value::to_json);
    for part in [EXTRACTION_VERSION.to_string(), rulesets.to_json(), exclude.to_json(), docs, preset.unwrap_or("").to_string(), full_html.to_string(), cut.join(",")] {
        // Each part's length first, so no two configurations run together into one text.
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    h.finalize()[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// An extraction ruleset (Open Crawler's `extraction_rulesets[]`): its rules apply to a page whose
/// path one of its URL filters matches, or to every page when it has none.
pub struct Ruleset {
    pub filters: Vec<UrlFilter>,
    pub rules: Vec<Extraction>,
}

/// Where a ruleset applies: a page's path begins with, ends with or contains a literal, or
/// matches a regex (the linear-time engine, as crawl rules use).
pub enum UrlFilter {
    Begins(String),
    Ends(String),
    Contains(String),
    Regex(regex_automata::meta::Regex),
}

/// One extraction rule: the field it fills, from what, and how.
pub struct Extraction {
    pub field: String,
    /// `action: set`: this value when the selector finds anything; `extract` (`None`): what it
    /// finds.
    pub set: Option<String>,
    /// `join_as: array`, else `string` (the values joined with spaces).
    pub array: bool,
    pub from: Source,
}

/// What a rule reads: elements a CSS selector picks (their text), or the URL's matches of a regex
/// (each match's first group, or the whole match).
pub enum Source {
    Html(super::select::Selectors),
    Url(regex_automata::meta::Regex),
}

impl Ruleset {
    pub fn applies(&self, link: &Link) -> bool {
        let path = link.url().path();
        self.filters.is_empty()
            || self.filters.iter().any(|f| match f {
                UrlFilter::Begins(p) => path.starts_with(p.as_str()),
                UrlFilter::Ends(p) => path.ends_with(p.as_str()),
                UrlFilter::Contains(p) => path.contains(p.as_str()),
                UrlFilter::Regex(r) => r.is_match(path.as_bytes()),
            })
    }
}

impl Domain {
    /// The rule that decides `link` (the first that matches), if any: none allows it.
    pub fn rule_for(&self, link: &Link) -> Option<&CrawlRule> {
        self.rules.iter().find(|r| r.matches(link.as_str()))
    }
}

/// Everything a crawl needs from the connector, validated.
pub struct Plan {
    pub domains: Vec<Domain>,
    pub seeds: Vec<Link>,
    pub sitemaps: Vec<Link>,
    pub sitemap_discovery: bool,
    pub limits: Limits,
    pub full_html: bool,
    /// The docs preset, when the connector's `preset` is `docs`.
    pub docs: Option<std::sync::Arc<Docs>>,
}

impl Plan {
    pub fn domain(&self, link: &Link) -> Option<&Domain> {
        let o = link.origin();
        self.domains.iter().find(|d| d.origin == o)
    }
}

const DOMAIN_KEYS: &[&str] = &["url", "seed_urls", "sitemap_urls", "exclude_tags", "crawl_rules", "extraction_rulesets"];
/// Extraction rulesets and rules in one crawl, across its domains, and URL filters in one ruleset.
const MAX_RULESETS: usize = 100;
const MAX_EXTRACTIONS: usize = 100;
const MAX_URL_FILTERS: usize = 20;
/// Regexes the extraction rules of one crawl may hold (`regex` URL filters and `url` rules): they
/// share [`RULES_BYTES`] with the crawl rules, each an equal share.
const MAX_EXTRACTION_REGEXES: usize = 200;
const MAX_DOMAINS: usize = 100;
const MAX_LISTED: usize = 10_000;
/// Crawl rules in one crawl, across its domains, and what their DFAs may hold: each rule gets an
/// equal share of [`RULES_BYTES`] (at most 1 MiB). Rules match a normalised URL's bytes with
/// Unicode off, so `.` is one byte, not a UTF-8 automaton, and an ordinary rule's DFA is a few KiB.
const MAX_RULES: usize = 1000;
const RULES_BYTES: usize = 10 << 20;
const NFA_BYTES: usize = 64 << 10;
const MAX_PATTERN: usize = 2 << 10;

/// A domain's URL as Open Crawler takes it: `scheme://host[:port]`, nothing else. Its origin.
pub fn domain_origin(text: &str) -> Result<String, String> {
    let url = reqwest::Url::parse(text.trim()).map_err(|_| format!("[{text}] isn't a URL"))?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none_or(str::is_empty) {
        return Err(format!("[{text}] isn't an http or https URL"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("[{text}] holds a credential: give it as the connector's auth_* fields, which are sealed"));
    }
    if url.query().is_some() || url.fragment().is_some() || !matches!(url.path(), "" | "/") {
        return Err(format!("a domain is a scheme, host and port only, not [{text}]"));
    }
    // As links are: no trailing dot on the host.
    Link::from_url(url).map(|l| l.origin()).ok_or_else(|| format!("[{text}] isn't an http or https URL"))
}

/// Open Crawler's `pattern_with_wildcard`: the text literal, `*` any run.
fn wildcard(p: &str) -> String {
    p.split('*').map(regex::escape).collect::<Vec<_>>().join(".*")
}

/// Whether a Ruby pattern uses what the linear-time `regex` crate refuses: look-around or a
/// backreference.
fn needs_backtracking(p: &str) -> bool {
    ["(?=", "(?!", "(?<=", "(?<!", "\\k<"].iter().any(|s| p.contains(s)) || p.as_bytes().windows(2).any(|w| w[0] == b'\\' && w[1].is_ascii_digit() && w[1] != b'0')
}

fn compile_rule(origin: &str, r: &Value, at: &str, size_limit: usize) -> Result<CrawlRule, String> {
    let Value::Obj(m) = r else { return Err(format!("{at} is an object with [policy], [type] and [pattern]")) };
    if let Some(k) = m.keys().find(|k| !matches!(k.as_str(), "policy" | "type" | "pattern")) {
        return Err(format!("{at} has an unknown key [{k}]"));
    }
    let text = |k: &str| m.get(k).and_then(Value::as_str).ok_or_else(|| format!("{at} needs a string [{k}]"));
    let allow = match text("policy")? {
        "allow" => true,
        "deny" => false,
        p => return Err(format!("{at} has policy [{p}]: allow or deny")),
    };
    let pattern = text("pattern")?;
    if pattern.len() > MAX_PATTERN {
        return Err(format!("{at}'s pattern is longer than {MAX_PATTERN} bytes"));
    }
    let body = match text("type")? {
        "begins" => wildcard(pattern),
        "ends" => format!(".*{}\\z", wildcard(pattern)),
        "contains" => format!(".*{}", wildcard(pattern)),
        "regex" => {
            if needs_backtracking(pattern) {
                return Err(format!("{at}'s regex [{pattern}] uses look-around or a backreference, which roll's linear-time regex engine doesn't run"));
            }
            pattern.to_string()
        }
        t => return Err(format!("{at} has type [{t}]: begins, ends, contains or regex")),
    };
    use regex_automata::{dfa::dense, nfa::thompson, util::syntax};
    let dfa = dense::Builder::new()
        .configure(dense::Config::new().start_kind(regex_automata::dfa::StartKind::Anchored).dfa_size_limit(Some(size_limit)).determinize_size_limit(Some(size_limit)))
        .syntax(syntax::Config::new().unicode(false).utf8(false))
        // A small NFA keeps each state's closure cheap while the DFA is built.
        .thompson(thompson::Config::new().nfa_size_limit(Some(size_limit.min(NFA_BYTES))))
        .build(&format!("\\A{}(?:{body})", regex::escape(origin)))
        .map_err(|e| {
            if e.is_size_limit_exceeded() {
                format!("{at}'s pattern [{pattern}] needs more than its share of the rules' memory ({} KiB): simplify it", size_limit >> 10)
            } else {
                format!("{at}'s pattern [{pattern}] doesn't compile: {e}")
            }
        })?;
    Ok(CrawlRule { allow, dfa, describe: format!("{} {} {pattern}", if allow { "allow" } else { "deny" }, text("type")?) })
}

/// An extraction regex within its `share` of the rules' memory. Every engine the meta regex may
/// build is held inside it: the NFA and the one-pass table a quarter each (a one-pass table that
/// would be larger isn't built: the PikeVM runs instead), the lazy DFA's cache an eighth (one
/// forward, one reverse), no bounded backtracker (its table) and no full DFA; and what it built
/// is checked against the share. Unicode is off, as for crawl rules: URLs are ASCII, Open
/// Crawler's Ruby `\w` is ASCII, and a Unicode class would take most of a share by itself.
fn regex_of(pattern: &str, at: &str, share: usize) -> Result<regex_automata::meta::Regex, String> {
    use regex_automata::{meta, util::syntax};
    if pattern.len() > MAX_PATTERN {
        return Err(format!("{at}'s pattern is longer than {MAX_PATTERN} bytes"));
    }
    if needs_backtracking(pattern) {
        return Err(format!("{at}'s regex [{pattern}] uses look-around or a backreference, which roll's linear-time regex engine doesn't run"));
    }
    let too_big = || format!("{at}'s regex [{pattern}] needs more than its share of the rules' memory ({} KiB): simplify it", share >> 10);
    let re = meta::Builder::new()
        .configure(meta::Config::new().nfa_size_limit(Some(share / 4)).onepass_size_limit(Some(share / 4)).hybrid_cache_capacity(share / 8).backtrack(false).dfa(false))
        .syntax(syntax::Config::new().unicode(false).utf8(false))
        .build(pattern)
        .map_err(|e| match e.size_limit() {
            Some(_) => too_big(),
            None => format!("{at}'s regex [{pattern}] doesn't compile: {e}"),
        })?;
    if re.memory_usage() > share {
        return Err(too_big());
    }
    Ok(re)
}

/// The regexes `snippet`'s extraction rulesets hold (`regex` URL filters and `url` rules).
fn extraction_regexes(snippet: Option<&Value>) -> usize {
    let list = |v: Option<&Value>| v.and_then(Value::as_array).cloned().unwrap_or_default();
    let mut n = 0;
    for d in list(snippet.and_then(|s| s.get("domains"))) {
        for rs in list(d.get("extraction_rulesets")) {
            n += list(rs.get("url_filters")).iter().filter(|f| f.get("type").and_then(Value::as_str) == Some("regex")).count();
            n += list(rs.get("rules")).iter().filter(|r| r.get("source").and_then(Value::as_str) == Some("url")).count();
        }
    }
    n
}

/// A domain's `extraction_rulesets` (Open Crawler's shape: `url_filters` of `type` and
/// `pattern`, then `rules` of `action`, `field_name`, `selector`, `join_as`, `source` and, for
/// `set`, `value`), validated; `counts` are the crawl's rulesets and rules so far, `share` what
/// each regex may take of the rules' memory.
fn rulesets(v: &Value, at: &str, counts: &mut (usize, usize), share: usize) -> Result<Vec<Ruleset>, String> {
    let Value::Arr(list) = v else { return Err(format!("[{at}] is an array")) };
    let mut out = Vec::with_capacity(list.len());
    for (i, rs) in list.iter().enumerate() {
        let at = format!("{at}[{i}]");
        let Value::Obj(m) = rs else { return Err(format!("[{at}] is an object with [url_filters] and [rules]")) };
        if let Some(k) = m.keys().find(|k| !matches!(k.as_str(), "url_filters" | "rules")) {
            return Err(format!("[{at}] has a key roll's crawler doesn't know: [{k}]"));
        }
        counts.0 += 1;
        if counts.0 > MAX_RULESETS {
            return Err(format!("the crawl has more than {MAX_RULESETS} extraction rulesets"));
        }
        let mut filters = Vec::new();
        if let Some(f) = m.get("url_filters") {
            let Value::Arr(fs) = f else { return Err(format!("[{at}.url_filters] is an array")) };
            if fs.len() > MAX_URL_FILTERS {
                return Err(format!("[{at}.url_filters] has more than {MAX_URL_FILTERS} entries"));
            }
            for (j, f) in fs.iter().enumerate() {
                let at = format!("[{at}.url_filters[{j}]]");
                let Value::Obj(f) = f else { return Err(format!("{at} is an object with [type] and [pattern]")) };
                if let Some(k) = f.keys().find(|k| !matches!(k.as_str(), "type" | "pattern")) {
                    return Err(format!("{at} has an unknown key [{k}]"));
                }
                let pattern = f.get("pattern").and_then(Value::as_str).filter(|p| !p.is_empty()).ok_or_else(|| format!("{at} needs a [pattern]"))?;
                if pattern.len() > MAX_PATTERN {
                    return Err(format!("{at}'s pattern is longer than {MAX_PATTERN} bytes"));
                }
                filters.push(match f.get("type").and_then(Value::as_str) {
                    Some("begins") if pattern.starts_with('/') => UrlFilter::Begins(pattern.to_string()),
                    Some("begins") => return Err(format!("{at}: a [begins] pattern is a path, starting with /")),
                    Some("ends") => UrlFilter::Ends(pattern.to_string()),
                    Some("contains") => UrlFilter::Contains(pattern.to_string()),
                    Some("regex") => UrlFilter::Regex(regex_of(pattern, &at, share)?),
                    Some(t) => return Err(format!("{at} has type [{t}]: begins, ends, contains or regex")),
                    None => return Err(format!("{at} needs a [type]")),
                });
            }
        }
        let Some(Value::Arr(rs)) = m.get("rules") else { return Err(format!("[{at}] needs [rules], an array")) };
        let mut rules = Vec::with_capacity(rs.len());
        for (j, r) in rs.iter().enumerate() {
            let at = format!("[{at}.rules[{j}]]");
            counts.1 += 1;
            if counts.1 > MAX_EXTRACTIONS {
                return Err(format!("the crawl has more than {MAX_EXTRACTIONS} extraction rules"));
            }
            let Value::Obj(r) = r else { return Err(format!("{at} is an object")) };
            if let Some(k) = r.keys().find(|k| !matches!(k.as_str(), "action" | "field_name" | "selector" | "join_as" | "source" | "value")) {
                return Err(format!("{at} has an unknown key [{k}]"));
            }
            let text = |k: &str| r.get(k).and_then(Value::as_str).ok_or_else(|| format!("{at} needs a string [{k}]"));
            let field = text("field_name")?;
            if !super::html::valid_field(field) {
                return Err(format!("{at}: [{field}] can't be a field: lowercase letters, digits and _, up to 64, not starting with _, and not one of the fields every page has"));
            }
            let set = match text("action")? {
                "extract" if r.contains_key("value") => return Err(format!("{at}: [value] is for action set")),
                "extract" => None,
                "set" => Some(match r.get("value") {
                    Some(Value::Str(s)) => s.clone(),
                    Some(v @ (Value::Bool(_) | Value::Num(_))) => v.to_json(),
                    _ => return Err(format!("{at}: action set needs a [value]")),
                }),
                a => return Err(format!("{at} has action [{a}]: extract or set")),
            };
            let array = match text("join_as")? {
                "array" => true,
                "string" => false,
                j => return Err(format!("{at} has join_as [{j}]: array or string")),
            };
            let selector = text("selector")?;
            let from = match text("source")? {
                "html" => Source::Html(super::select::Selectors::parse(selector).map_err(|e| format!("{at}'s selector: {e}"))?),
                "url" => Source::Url(regex_of(selector, &at, share)?),
                s => return Err(format!("{at} has source [{s}]: html or url")),
            };
            rules.push(Extraction { field: field.to_string(), set, array, from });
        }
        out.push(Ruleset { filters, rules });
    }
    Ok(out)
}

fn strings(v: &Value, at: &str, max: usize) -> Result<Vec<String>, String> {
    let Value::Arr(a) = v else { return Err(format!("{at} is an array of strings")) };
    if a.len() > max {
        return Err(format!("{at} has more than {max} entries"));
    }
    a.iter().map(|x| x.as_str().map(str::to_string).ok_or_else(|| format!("{at} is an array of strings"))).collect()
}

fn link_on(text: &str, origin: &str, at: &str) -> Result<Link, String> {
    let l = Link::parse(text, None).ok_or_else(|| format!("{at}: [{text}] isn't an http or https URL"))?;
    if l.origin() != origin {
        return Err(format!("{at}: [{text}] isn't on the domain [{origin}]"));
    }
    Ok(l)
}

/// The simple fields a crawl reads (the connector's `configuration` values).
pub struct Fields {
    pub urls: Vec<String>,
    pub sitemap_urls: Vec<String>,
    pub sitemap_discovery: bool,
    pub max_crawl_depth: Option<i64>,
    pub max_unique_url_count: Option<i64>,
    /// `preset`: `docs` makes section records of documentation pages ([`Docs`]).
    pub preset: Option<String>,
}

/// The docs preset (DocSearch's and Meilisearch's docs-scraper's records): which elements are
/// the hierarchy's levels (`lvl0` to `lvl6`), which hold a section's content, and which are left
/// out (navigation, headers, footers), as CSS selectors on the page ([`super::select`]). Each
/// heading a level picks starts a section; the page becomes one record per section, under its
/// URL plus the heading's `#anchor`.
pub struct Docs {
    /// `lvl0` to `lvl6`. `lvl0` names the page's area (DocSearch's top level): its first match
    /// anywhere on the page, else `lvl0_default`.
    pub levels: Vec<Option<super::select::Selectors>>,
    pub lvl0_default: String,
    pub content: super::select::Selectors,
    pub exclude: Option<super::select::Selectors>,
}

/// The docs preset's selectors when the snippet's `docs` doesn't give them.
pub const DOCS_DEFAULTS: &[(&str, &str)] = &[
    ("lvl0", "[data-docs-lvl0]"),
    ("lvl1", "h1"),
    ("lvl2", "h2"),
    ("lvl3", "h3"),
    ("lvl4", "h4"),
    ("lvl5", "h5"),
    ("lvl6", "h6"),
    ("content", "p, li, td, dd, pre, blockquote"),
    ("exclude", "nav, header, footer, aside, [role=navigation]"),
];
const DOCS_KEYS: &[&str] = &["lvl0", "lvl1", "lvl2", "lvl3", "lvl4", "lvl5", "lvl6", "content", "exclude", "lvl0_default"];

/// The docs preset of a crawl: its defaults with the snippet's `docs` (if any) over them. An
/// empty selector turns a level (or `exclude`) off.
fn docs_of(given: Option<&Value>) -> Result<Docs, String> {
    let given = match given {
        None => None,
        Some(Value::Obj(m)) => Some(m),
        Some(_) => return Err("[docs] is an object of selectors: lvl0 to lvl6, content, exclude and lvl0_default".into()),
    };
    if let Some(k) = given.and_then(|m| m.keys().find(|k| !DOCS_KEYS.contains(&k.as_str()))) {
        return Err(format!("[docs] has a key roll's crawler doesn't know: [{k}]"));
    }
    let text = |k: &str| -> Result<String, String> {
        match given.and_then(|m| m.get(k)) {
            None => Ok(DOCS_DEFAULTS.iter().find(|(d, _)| *d == k).map_or("", |(_, v)| *v).to_string()),
            Some(Value::Str(s)) => Ok(s.trim().to_string()),
            Some(_) => Err(format!("[docs.{k}] is a string")),
        }
    };
    let selectors = |k: &str| -> Result<Option<super::select::Selectors>, String> {
        let t = text(k)?;
        if t.is_empty() {
            return Ok(None);
        }
        super::select::Selectors::parse(&t).map(Some).map_err(|e| format!("[docs.{k}]: {e}"))
    };
    let mut levels = Vec::with_capacity(7);
    for n in 0..7 {
        levels.push(selectors(&format!("lvl{n}"))?);
    }
    let content = selectors("content")?.ok_or("[docs.content] can't be empty: it picks what a section's record holds")?;
    let lvl0_default = match given.and_then(|m| m.get("lvl0_default")) {
        None => "Documentation".to_string(),
        Some(Value::Str(s)) if s.len() <= 256 => s.trim().to_string(),
        Some(_) => return Err("[docs.lvl0_default] is a string of at most 256 bytes".into()),
    };
    Ok(Docs { levels, lvl0_default, content, exclude: selectors("exclude")? })
}

/// The crawl `fields` and the advanced `snippet` (if any) describe, within `ceilings`.
pub fn plan(fields: &Fields, snippet: Option<&Value>, ceilings: &Ceilings) -> Result<Plan, String> {
    let mut limits = Limits(LIMITS.iter().map(|l| l.default).collect());
    let check = |key: &str, v: i64, limits: &mut Limits| -> Result<(), String> {
        let l = LIMITS.iter().find(|l| l.key == key).ok_or_else(|| format!("unknown limit [{key}]"))?;
        let ceiling = ceilings.of(l.which);
        if v < 1 || v as u64 > ceiling {
            return Err(format!("[{key}] is {v}: it must be between 1 and {ceiling} (the node's ceiling)"));
        }
        limits.set(l.which, v as u64);
        Ok(())
    };
    if let Some(v) = fields.max_crawl_depth {
        check("max_crawl_depth", v, &mut limits)?;
    }
    if let Some(v) = fields.max_unique_url_count {
        check("max_unique_url_count", v, &mut limits)?;
    }
    let mut domains: Vec<Domain> = Vec::new();
    let mut seeds = Vec::new();
    let mut sitemaps = Vec::new();
    let mut full_html = false;
    let mut docs_given: Option<&Value> = None;
    // Each domain's extraction configuration as written: its rulesets and its exclude_tags.
    let mut extraction_raw: std::collections::HashMap<String, (Value, Value)> = std::collections::HashMap::new();
    // Every domain's rules share one budget.
    let total_rules: usize = snippet.and_then(|s| s.get("domains")).and_then(Value::as_array).map_or(0, |ds| ds.iter().filter_map(|d| d.get("crawl_rules").and_then(Value::as_array)).map(Vec::len).sum());
    if total_rules > MAX_RULES {
        return Err(format!("the crawl has {total_rules} crawl rules: at most {MAX_RULES} across its domains"));
    }
    // Extraction regexes share the same memory: each regex, a crawl rule's DFA or an extraction
    // regex, gets an equal share.
    let regexes = extraction_regexes(snippet);
    if regexes > MAX_EXTRACTION_REGEXES {
        return Err(format!("the crawl's extraction rules have {regexes} regexes (regex URL filters and url rules): at most {MAX_EXTRACTION_REGEXES}"));
    }
    let size_limit = (RULES_BYTES / (total_rules + regexes).max(1)).min(1 << 20);
    let mut extraction_counts = (0usize, 0usize);
    let add_domain = |domains: &mut Vec<Domain>, origin: String| -> usize {
        match domains.iter().position(|d| d.origin == origin) {
            Some(i) => i,
            None => {
                domains.push(Domain { origin, rules: Vec::new(), exclude_tags: Vec::new(), extraction: Default::default(), fingerprint: String::new() });
                domains.len() - 1
            }
        }
    };
    for u in &fields.urls {
        let l = Link::parse(u, None).ok_or_else(|| format!("[urls]: [{u}] isn't an http or https URL"))?;
        add_domain(&mut domains, l.origin());
        seeds.push(l);
    }
    if let Some(snippet) = snippet {
        let Value::Obj(top) = snippet else { return Err("the advanced snippet is an object: a subset of Open Crawler's config".into()) };
        for (k, v) in top {
            match k.as_str() {
                "domains" => {
                    let Value::Arr(list) = v else { return Err("[domains] is an array".into()) };
                    if list.len() > MAX_DOMAINS {
                        return Err(format!("[domains] has more than {MAX_DOMAINS} entries"));
                    }
                    for (i, d) in list.iter().enumerate() {
                        let at = format!("domains[{i}]");
                        let Value::Obj(d) = d else { return Err(format!("[{at}] is an object")) };
                        if d.contains_key("auth") {
                            return Err(format!("[{at}.auth]: a credential goes in the connector's auth_header, or auth_username and auth_password, which are sealed (roll search crawler import moves it there)"));
                        }
                        if let Some(k) = d.keys().find(|k| !DOMAIN_KEYS.contains(&k.as_str())) {
                            return Err(format!("[{at}] has a key roll's crawler doesn't know: [{k}]"));
                        }
                        let url = d.get("url").and_then(Value::as_str).ok_or_else(|| format!("[{at}] needs a [url]"))?;
                        let origin = domain_origin(url).map_err(|e| format!("[{at}.url]: {e}"))?;
                        let di = add_domain(&mut domains, origin.clone());
                        let raw = extraction_raw.entry(origin.clone()).or_insert((Value::Null, Value::Null));
                        if let Some(r) = d.get("extraction_rulesets") {
                            raw.0 = r.clone();
                        }
                        if let Some(t) = d.get("exclude_tags") {
                            raw.1 = t.clone();
                        }
                        let mut own_seeds = Vec::new();
                        if let Some(s) = d.get("seed_urls") {
                            for u in strings(s, &format!("[{at}.seed_urls]"), MAX_LISTED)? {
                                own_seeds.push(link_on(&u, &origin, &format!("[{at}.seed_urls]"))?);
                            }
                        }
                        // A domain with no seed URLs starts at its root.
                        if own_seeds.is_empty() {
                            own_seeds.push(Link::parse(&format!("{origin}/"), None).ok_or_else(|| format!("[{at}.url] isn't a URL"))?);
                        }
                        seeds.extend(own_seeds);
                        if let Some(s) = d.get("sitemap_urls") {
                            for u in strings(s, &format!("[{at}.sitemap_urls]"), 100)? {
                                sitemaps.push(link_on(&u, &origin, &format!("[{at}.sitemap_urls]"))?);
                            }
                        }
                        if let Some(t) = d.get("exclude_tags") {
                            let tags = strings(t, &format!("[{at}.exclude_tags]"), 100)?;
                            if let Some(bad) = tags.iter().find(|t| t.is_empty() || !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
                                return Err(format!("[{at}.exclude_tags]: [{bad}] isn't a tag name"));
                            }
                            domains[di].exclude_tags = tags.into_iter().map(|t| t.to_ascii_lowercase()).collect();
                        }
                        if let Some(r) = d.get("crawl_rules") {
                            let Value::Arr(rules) = r else { return Err(format!("[{at}.crawl_rules] is an array")) };
                            let mut out = Vec::with_capacity(rules.len());
                            for (j, r) in rules.iter().enumerate() {
                                out.push(compile_rule(&origin, r, &format!("[{at}.crawl_rules[{j}]]"), size_limit)?);
                            }
                            domains[di].rules = out;
                        }
                        if let Some(r) = d.get("extraction_rulesets") {
                            domains[di].extraction = std::sync::Arc::new(rulesets(r, &format!("{at}.extraction_rulesets"), &mut extraction_counts, size_limit)?);
                        }
                    }
                }
                "full_html_extraction_enabled" => full_html = v.as_bool().ok_or("[full_html_extraction_enabled] is true or false")?,
                // The docs preset's selectors (roll's: Open Crawler has no preset).
                "docs" => docs_given = Some(v),
                k if LIMITS.iter().any(|l| l.key == k) => {
                    let n = v.as_i64().ok_or_else(|| format!("[{k}] is a whole number"))?;
                    check(k, n, &mut limits)?;
                }
                "auth" => return Err("[auth]: a credential goes in the connector's sealed auth_* fields".into()),
                other => return Err(format!("the advanced snippet has a key roll's crawler doesn't know: [{other}]")),
            }
        }
    }
    for u in &fields.sitemap_urls {
        let l = Link::parse(u, None).ok_or_else(|| format!("[sitemap_urls]: [{u}] isn't an http or https URL"))?;
        if !domains.iter().any(|d| d.origin == l.origin()) {
            return Err(format!("[sitemap_urls]: [{u}] isn't on a domain of the crawl"));
        }
        sitemaps.push(l);
    }
    if domains.is_empty() {
        return Err("the crawler has nothing to crawl: set [urls], or domains in the advanced snippet".into());
    }
    // Checked whether or not the preset is on, so a draft's mistake shows before it's used.
    let docs = docs_of(docs_given)?;
    let docs = match fields.preset.as_deref() {
        None => None,
        Some("docs") => Some(std::sync::Arc::new(docs)),
        Some(p) => return Err(format!("[preset] is [{p}]: roll's crawler has one preset, [docs] (or none)")),
    };
    for d in &mut domains {
        let (rulesets, exclude) = extraction_raw.get(&d.origin).cloned().unwrap_or((Value::Null, Value::Null));
        d.fingerprint = fingerprint(&rulesets, &exclude, docs_given, fields.preset.as_deref(), full_html, &limits);
    }
    Ok(Plan { domains, seeds, sitemaps, sitemap_discovery: fields.sitemap_discovery, limits, full_html, docs })
}

/// The `validation` problem of a draft's advanced snippet, if any.
pub fn snippet_problem(snippet: &Value, ceilings: &Ceilings) -> Option<String> {
    let fields = Fields { urls: Vec::new(), sitemap_urls: Vec::new(), sitemap_discovery: true, max_crawl_depth: None, max_unique_url_count: None, preset: None };
    match plan(&fields, Some(snippet), ceilings) {
        Ok(_) => None,
        // A snippet alone may have no domains (the configuration's `urls` give them).
        Err(e) if e.starts_with("the crawler has nothing") => None,
        Err(e) => Some(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(text: &str) -> Value {
        crate::json::parse(text.as_bytes()).unwrap().unwrap()
    }

    fn ceilings() -> Ceilings {
        Ceilings::new(|_| None, 6 * 3_600_000)
    }

    fn fields(urls: &[&str]) -> Fields {
        Fields { urls: urls.iter().map(|s| s.to_string()).collect(), sitemap_urls: Vec::new(), sitemap_discovery: true, max_crawl_depth: None, max_unique_url_count: None, preset: None }
    }

    fn decide(p: &Plan, url: &str) -> bool {
        let l = Link::parse(url, None).unwrap();
        p.domain(&l).unwrap().rule_for(&l).is_none_or(|r| r.allow)
    }

    /// Open Crawler's crawl rules: the first match decides, none allows, `*` is a wildcard in
    /// the literal types, and a regex is anchored after the domain.
    #[test]
    fn crawl_rules_match_as_open_crawlers() {
        let s = obj(
            r#"{"domains":[{"url":"https://example.com","crawl_rules":[
                {"policy":"allow","type":"begins","pattern":"/blog/keep"},
                {"policy":"deny","type":"begins","pattern":"/blog"},
                {"policy":"deny","type":"ends","pattern":".pdf"},
                {"policy":"deny","type":"contains","pattern":"session=*&"},
                {"policy":"deny","type":"regex","pattern":"/[0-9]{4}/"}]}]}"#,
        );
        let p = plan(&fields(&[]), Some(&s), &ceilings()).unwrap();
        assert!(decide(&p, "https://example.com/blog/keep-me") && !decide(&p, "https://example.com/blog/post"));
        assert!(!decide(&p, "https://example.com/files/a.pdf") && decide(&p, "https://example.com/files/a.pdf.html"));
        assert!(!decide(&p, "https://example.com/x?session=1&y=2") && decide(&p, "https://example.com/x?session=1"));
        assert!(!decide(&p, "https://example.com/2026/11") && decide(&p, "https://example.com/a/2026/11"), "regex is anchored after the domain");
        assert!(decide(&p, "https://example.com/"), "no rule matches: allowed");
        // The domain with no seed URLs starts at its root.
        assert_eq!(p.seeds[0].as_str(), "https://example.com/");

        // Patterns the linear-time engine can't run fail validation, naming the rule.
        for bad in [r#"(?=x)"#, r#"(a)\\1"#] {
            let s = obj(&format!(r#"{{"domains":[{{"url":"https://example.com","crawl_rules":[{{"policy":"deny","type":"regex","pattern":"{bad}"}}]}}]}}"#));
            let e = snippet_problem(&s, &ceilings()).unwrap();
            assert!(e.contains("crawl_rules[0]") && e.contains("look-around"), "{e}");
        }
        // A limit over the ceiling is refused, never lowered; a credential can't sit in the
        // snippet; unknown keys are refused.
        assert!(snippet_problem(&obj(r#"{"max_crawl_depth":51}"#), &ceilings()).unwrap().contains("between 1 and 50"));
        assert!(snippet_problem(&obj(r#"{"max_crawl_depth":50}"#), &ceilings()).is_none());
        let raised = Ceilings::new(|k| (k == "roll.crawler.limits.max_crawl_depth").then(|| "60".to_string()), 3_600_000);
        assert!(snippet_problem(&obj(r#"{"max_crawl_depth":51}"#), &raised).is_none());
        assert!(snippet_problem(&obj(r#"{"domains":[{"url":"https://e.com","auth":{"type":"basic"}}]}"#), &ceilings()).unwrap().contains("sealed"));
        assert!(snippet_problem(&obj(r#"{"output_sink":"console"}"#), &ceilings()).unwrap().contains("output_sink"));
        assert!(snippet_problem(&obj(r#"{"domains":[{"url":"https://e.com/docs"}]}"#), &ceilings()).is_some());
        // A trailing dot is the same domain.
        assert_eq!(domain_origin("https://Example.com.").unwrap(), "https://example.com");
    }

    /// Crawl rules are DFAs: a rule whose automaton can't fit its share is refused when the
    /// snippet is validated, and matching an accepted one costs one step per URL byte, however
    /// the pattern nests.
    #[test]
    fn crawl_rule_matching_is_linear() {
        let rules = |patterns: &[&str]| {
            let list: Vec<String> = patterns.iter().map(|p| format!(r#"{{"policy":"deny","type":"regex","pattern":{}}}"#, Value::from(*p).to_json())).collect();
            obj(&format!(r#"{{"domains":[{{"url":"https://e.com","crawl_rules":[{}]}}]}}"#, list.join(",")))
        };
        let e = snippet_problem(&rules(&["/[ab]*a[ab]{24}"]), &ceilings()).unwrap();
        assert!(e.contains("crawl_rules[0]") && e.contains("share"), "{e}");
        let p = plan(&fields(&[]), Some(&rules(&["/(?:(?:a?){20}){20}b", "/(?:.*a){20}b", "/(?:a|aa)*c"])), &ceilings()).unwrap();
        let d = &p.domains[0];
        search_test_support::assert_linear("crawl rules against a URL", 2048, |n| Link::parse(&format!("https://e.com/{}", "a".repeat(n)), None).unwrap(), |l| {
            for _ in 0..20 {
                assert!(d.rule_for(&l).is_none());
            }
        });
        // And cheap outright, not only linear: a thousand checks of a 2 KiB URL.
        let long = Link::parse(&format!("https://e.com/{}", "a".repeat(2040)), None).unwrap();
        let ((), cpu) = search_test_support::cpu_time(|| {
            for _ in 0..1000 {
                assert!(d.rule_for(&long).is_none());
            }
        });
        assert!(cpu < std::time::Duration::from_secs(2), "{cpu:?} of CPU for 1,000 URLs");
        // Building the worst rules the limits let through (each splitting every byte class,
        // nesting optional pieces) is bounded too: whatever is accepted or refused, the plan's
        // CPU stays small.
        let worst = "/[\\x00-\\x08\\x10-\\x18\\x20-\\x28\\x30-\\x38\\x40-\\x48\\x50-\\x58\\x60-\\x68\\x70-\\x78\\x80-\\x88\\x90-\\x98](?:[^x]?){1000}";
        let (_, cpu) = search_test_support::cpu_time(|| plan(&fields(&[]), Some(&rules(&[worst; 10])), &ceilings()));
        assert!(cpu < std::time::Duration::from_secs(5), "{cpu:?} of CPU to build the plan");
        assert!(snippet_problem(&obj(r#"{"domains":[{"url":"https://e.com","seed_urls":["https://other.com/"]}]}"#), &ceilings()).unwrap().contains("isn't on the domain"));
    }

    /// Extraction regexes share the crawl rules' memory: past their count a snippet is refused,
    /// and with many of them each gets a share too small for a big pattern.
    #[test]
    fn extraction_regexes_share_the_rules_budget() {
        let snippet = |rulesets: usize, filters: usize, pattern: &str| {
            let fs = vec![format!(r#"{{"type":"regex","pattern":"{pattern}"}}"#); filters].join(",");
            let rs = vec![format!(r#"{{"url_filters":[{fs}],"rules":[]}}"#); rulesets].join(",");
            obj(&format!(r#"{{"domains":[{{"url":"https://example.com","extraction_rulesets":[{rs}]}}]}}"#))
        };
        let plan_of = |s: &Value| plan(&fields(&["https://example.com/"]), Some(s), &ceilings());
        assert!(plan_of(&snippet(10, 20, "^/blog/[0-9]+$")).is_ok(), "200 small regexes fit");
        let e = plan_of(&snippet(11, 19, "^/blog/[0-9]+$")).err().unwrap();
        assert!(e.contains("209 regexes"), "{e}");
        // A pattern that fits alone but not within a share of 200.
        let big = "x[a-z]{1,2000}";
        assert!(plan_of(&snippet(1, 1, big)).is_ok(), "alone, it fits");
        let e = plan_of(&snippet(10, 20, big)).err().unwrap();
        assert!(e.contains("share of the rules' memory"), "{e}");
        // ASCII classes, as Ruby's: a `\w` takes little of a share.
        assert!(plan_of(&snippet(10, 20, "^/\\\\w+/[0-9]+$")).is_ok(), "an ASCII \\w fits 200 times");
        // A capture group around a long literal of many distinct bytes: the one-pass table it
        // would need (states times byte classes) isn't built past its quarter of the share, so
        // every regex stays within its share.
        let lit: String = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_~".chars().cycle().take(500).collect();
        let rules = vec![format!(r#"{{"action":"extract","field_name":"f","selector":"^/({lit})","join_as":"string","source":"url"}}"#); 100].join(",");
        let p = plan_of(&obj(&format!(r#"{{"domains":[{{"url":"https://example.com","extraction_rulesets":[{{"rules":[{rules}]}}]}}]}}"#))).unwrap();
        let share = RULES_BYTES / 100;
        for r in &p.domains[0].extraction[0].rules {
            let Source::Url(re) = &r.from else { panic!("a url rule") };
            assert!(re.memory_usage() <= share, "{} > {share}", re.memory_usage());
        }
    }
}
