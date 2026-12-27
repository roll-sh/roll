//! Analyzers and normalizers: named, shareable analysis chains.
//!
//! An [`Analyzer`] is an `Arc` around its components (char filters, tokenizer, token filters)
//! and a pool of chain instances. `analyze` borrows an instance from the pool, so concurrent
//! callers never contend on a chain and a chain's buffers are reused across documents: after
//! warm-up, analysis allocates nothing per token or per document. Built-in Lucene analyzers
//! (`standard`, `english` …) are composed from the same components but report as non-custom in
//! `_analyze` explain, as Elasticsearch does.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};

use crate::component::{AnalysisMode, NamedCharFilter, NamedFilter, NamedTokenizer};
use crate::error::AnalysisError;
use crate::stream::{Chain, End};
use crate::token::{Tok, Token, attr};

pub(crate) struct AnalyzerInner {
    pub name: String,
    pub char_filters: Vec<NamedCharFilter>,
    pub tokenizer: NamedTokenizer,
    pub filters: Vec<NamedFilter>,
    /// The components `normalize` applies (Lucene's `Analyzer.normalize` chain): the char
    /// filters and token filters that are normalizing, over the whole text as one token.
    pub norm_char_filters: Vec<NamedCharFilter>,
    pub norm_filters: Vec<NamedFilter>,
    /// Whether `_analyze` explain breaks it into stages (`custom_analyzer: true`).
    pub custom: bool,
    pub pos_gap: i32,
    pub offset_gap: u32,
    /// The gap `_analyze` explain uses between values: Elasticsearch reads it from the
    /// unwrapped analyzer, which for inline `_analyze` chains and normalizers is 0.
    pub explain_pos_gap: i32,
    pub mode: AnalysisMode,
    /// The name `_analyze` explain reports (Elasticsearch reports null for analyzers it built
    /// on the fly without naming them).
    pub explain_name: Option<String>,
    pool: ChainPool,
    norm_pool: ChainPool,
}

impl AnalyzerInner {
    fn new_chain(&self) -> Chain {
        Chain::new(
            self.char_filters
                .iter()
                .map(|c| c.factory.create())
                .collect(),
            self.tokenizer.factory.create(),
            self.filters.iter().map(|f| f.factory.create()).collect(),
        )
    }

    fn new_norm_chain(&self) -> Chain {
        Chain::new(
            self.norm_char_filters
                .iter()
                .map(|c| c.factory.create())
                .collect(),
            Box::new(crate::tokenizer::KeywordTokenizer::new(256)),
            self.norm_filters
                .iter()
                .map(|f| f.factory.create_normalizer())
                .collect(),
        )
    }

    /// Attributes present after the tokenizer and the first `n` filters.
    fn attrs_upto(&self, n: usize) -> u32 {
        self.filters[..n]
            .iter()
            .fold(self.tokenizer.factory.attrs(), |a, f| a | f.factory.attrs())
    }
}

/// Builder for [`Analyzer`].
pub(crate) struct AnalyzerSpec {
    pub name: String,
    pub char_filters: Vec<NamedCharFilter>,
    pub tokenizer: NamedTokenizer,
    pub filters: Vec<NamedFilter>,
    pub custom: bool,
    pub pos_gap: i32,
    pub offset_gap: u32,
    /// For built-in analyzers: the filters `normalize` applies (custom analyzers derive them).
    pub norm_filters: Option<Vec<NamedFilter>>,
}

impl AnalyzerSpec {
    pub fn build(self) -> std::result::Result<Analyzer, AnalysisError> {
        let gap = self.pos_gap;
        self.build_with_explain_gap(gap)
    }

    pub fn build_with_explain_gap(
        self,
        explain_pos_gap: i32,
    ) -> std::result::Result<Analyzer, AnalysisError> {
        self.tokenizer.factory.check()?;
        for f in &self.filters {
            f.factory.check()?;
        }
        let mut mode = AnalysisMode::All;
        for f in &self.filters {
            mode = mode.merge(f.factory.mode()).map_err(|_| {
                AnalysisError::other(
                    "illegal_state_exception",
                    500,
                    "Cannot merge SEARCH_TIME and INDEX_TIME analysis mode.",
                )
            })?;
        }
        let norm_filters = match self.norm_filters {
            Some(f) => f,
            None => self
                .filters
                .iter()
                .filter(|f| f.factory.normalizing())
                .cloned()
                .collect(),
        };
        let norm_char_filters = self
            .char_filters
            .iter()
            .filter(|c| c.factory.normalizing())
            .cloned()
            .collect();
        Ok(Analyzer {
            inner: Arc::new(AnalyzerInner {
                explain_name: Some(self.name.clone()),
                name: self.name,
                char_filters: self.char_filters,
                tokenizer: self.tokenizer,
                filters: self.filters,
                norm_char_filters,
                norm_filters,
                custom: self.custom,
                pos_gap: self.pos_gap,
                offset_gap: self.offset_gap,
                explain_pos_gap,
                mode,
                pool: ChainPool::new(),
                norm_pool: ChainPool::new(),
            }),
        })
    }
}

/// A named analysis chain. Cheap to clone; `Send + Sync`.
#[derive(Clone)]
pub struct Analyzer {
    pub(crate) inner: Arc<AnalyzerInner>,
}

impl std::fmt::Debug for Analyzer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Analyzer({})", self.inner.name)
    }
}

/// `FixedShingleFilter`'s size check.
fn check_shingle_size(size: usize) -> Result<(), AnalysisError> {
    let max = crate::filter::fixed_shingle::MAX_SHINGLE_SIZE;
    if size <= 1 || size > max {
        return Err(AnalysisError::illegal(format!(
            "Shingle size must be between 2 and {max}, got {size}"
        )));
    }
    Ok(())
}

/// Chain instances kept for reuse, in shards picked by thread: indexing threads analyze
/// every text value of every document through the same few analyzers, and one shared list
/// made them queue on its lock (a quarter of the indexing threads' context switches under an
/// 8-client bulk load). A thread keeps to its shard, so it mostly gets back its own chain;
/// shards fill only when used.
struct ChainPool {
    shards: Box<[Mutex<Vec<Chain>>]>,
}

const POOL_SHARDS: usize = 16;

impl ChainPool {
    fn new() -> ChainPool {
        ChainPool { shards: (0..POOL_SHARDS).map(|_| Mutex::new(Vec::new())).collect() }
    }

    fn shard(&self) -> &Mutex<Vec<Chain>> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        thread_local! {
            static SHARD: usize = NEXT.fetch_add(1, Ordering::Relaxed);
        }
        &self.shards[SHARD.with(|s| *s) % self.shards.len()]
    }
}

/// Runs `f` with a pooled chain.
fn with_pool<R>(
    pool: &ChainPool,
    make: impl FnOnce() -> Chain,
    f: impl FnOnce(&mut Chain) -> R,
) -> R {
    let shard = pool.shard();
    let pooled = shard.lock().unwrap_or_else(|e| e.into_inner()).pop();
    let mut chain = pooled.unwrap_or_else(make);
    let r = f(&mut chain);
    shard.lock().unwrap_or_else(|e| e.into_inner()).push(chain);
    r
}

/// The most tokens `_analyze` with `explain` lists over the tokenizer and every filter, a text
/// counting as one more in each.
const MAX_EXPLAINED: usize = 1_000_000;

/// Accumulates positions and offsets across stages and values, as `_analyze` and the indexing
/// chain do.
#[derive(Clone, Copy)]
struct Cursor {
    last_position: i64,
    last_offset: i64,
}

impl Cursor {
    fn new() -> Cursor {
        Cursor {
            last_position: -1,
            last_offset: 0,
        }
    }

    #[inline]
    fn token(&mut self, t: &Tok) -> (i64, i64, i64) {
        if t.pos_inc > 0 {
            self.last_position += t.pos_inc as i64;
        }
        (
            self.last_position,
            self.last_offset + t.start as i64,
            self.last_offset + t.end as i64,
        )
    }

    fn end(&mut self, end: End, pos_gap: i32, offset_gap: u32) {
        self.last_offset += end.final_offset as i64;
        self.last_position += end.pos_inc as i64;
        self.last_position += pos_gap as i64;
        self.last_offset += offset_gap as i64;
    }
}

/// Lucene's `FieldInvertState` positions: Java int arithmetic, checked per token as
/// `IndexingChain.invert` checks them.
struct Invert {
    position: i32,
    last_position: i32,
    offset: i64,
}

/// `IndexWriter.MAX_POSITION`.
const MAX_POSITION: i32 = i32::MAX - 128;

impl Invert {
    fn new() -> Invert {
        Invert {
            position: -1,
            last_position: 0,
            offset: 0,
        }
    }

    /// Before every value but the first.
    fn gap(&mut self, pos_gap: i32, offset_gap: u32) {
        self.position = self.position.wrapping_add(pos_gap);
        self.offset += offset_gap as i64;
    }

    /// The position of the next token, or Lucene's error for it.
    #[inline]
    fn token(&mut self, pos_inc: u32, field: &str) -> Result<u32, AnalysisError> {
        let inc = pos_inc as i32;
        self.position = self.position.wrapping_add(inc);
        if self.position < self.last_position {
            return Err(AnalysisError::illegal(if inc == 0 {
                format!("first position increment must be > 0 (got 0) for field '{field}'")
            } else if inc < 0 {
                format!("position increment must be >= 0 (got {inc}) for field '{field}'")
            } else {
                format!(
                    "position overflowed Integer.MAX_VALUE (got posIncr={inc} lastPosition={} position={}) for field '{field}'",
                    self.last_position, self.position
                )
            }));
        }
        if self.position > MAX_POSITION {
            return Err(AnalysisError::illegal(format!(
                "position {} is too large for field '{field}': max allowed position is {MAX_POSITION}",
                self.position
            )));
        }
        self.last_position = self.position;
        Ok(self.position as u32)
    }

    /// After a value: the stream's final position increment and offset.
    fn end(&mut self, end: End) {
        self.position = self.position.wrapping_add(end.pos_inc as i32);
        self.offset += end.final_offset as i64;
    }
}

fn clamp(v: i64) -> u32 {
    v.clamp(0, u32::MAX as i64) as u32
}

/// The sizes of an analyzer's `shingle` token filter ([`Analyzer::shingle`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShingleInfo {
    pub min_shingle_size: usize,
    pub max_shingle_size: usize,
    pub output_unigrams: bool,
}

impl Analyzer {
    /// The first `shingle` token filter of the chain (`PhraseSuggestionBuilder`'s
    /// `getShingleFilterFactory`), if any.
    pub fn shingle(&self) -> Option<ShingleInfo> {
        self.inner.filters.iter().find_map(|f| f.factory.shingle())
    }

    /// The same analyzer reported without a name in `_analyze` explain.
    pub(crate) fn anonymous(mut self) -> Analyzer {
        match Arc::get_mut(&mut self.inner) {
            Some(inner) => inner.explain_name = None,
            None => {
                let i = &*self.inner;
                self.inner = Arc::new(AnalyzerInner {
                    name: i.name.clone(),
                    char_filters: i.char_filters.clone(),
                    tokenizer: i.tokenizer.clone(),
                    filters: i.filters.clone(),
                    norm_char_filters: i.norm_char_filters.clone(),
                    norm_filters: i.norm_filters.clone(),
                    custom: i.custom,
                    pos_gap: i.pos_gap,
                    offset_gap: i.offset_gap,
                    explain_pos_gap: i.explain_pos_gap,
                    mode: i.mode,
                    explain_name: None,
                    pool: ChainPool::new(),
                    norm_pool: ChainPool::new(),
                });
            }
        }
        self
    }

    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// This analyzer with another position increment gap between a field's values (a text
    /// field's own `position_increment_gap`, as Elasticsearch's field mappers wrap it).
    pub fn with_position_increment_gap(&self, position_increment_gap: i32) -> Analyzer {
        if position_increment_gap == self.inner.pos_gap {
            return self.clone();
        }
        self.wrapped(Vec::new(), position_increment_gap)
    }

    /// This analyzer with more filters after its own (Elasticsearch's `AnalyzerWrapper`s that
    /// field mappers build), with its own position increment gap.
    fn wrapped(&self, extra: Vec<NamedFilter>, pos_gap: i32) -> Analyzer {
        let i = &*self.inner;
        let mut filters = i.filters.clone();
        filters.extend(extra);
        Analyzer {
            inner: Arc::new(AnalyzerInner {
                name: i.name.clone(),
                char_filters: i.char_filters.clone(),
                tokenizer: i.tokenizer.clone(),
                filters,
                norm_char_filters: i.norm_char_filters.clone(),
                norm_filters: i.norm_filters.clone(),
                custom: i.custom,
                pos_gap,
                offset_gap: i.offset_gap,
                explain_pos_gap: pos_gap,
                mode: i.mode,
                explain_name: i.explain_name.clone(),
                pool: ChainPool::new(),
                norm_pool: ChainPool::new(),
            }),
        }
    }

    /// The gap of the Lucene analyzer itself, which `search_as_you_type` subfields use (their
    /// wrapper delegates to it rather than to the named analyzer): a custom analyzer's
    /// `position_increment_gap`, 0 for Lucene's built-in analyzers.
    fn raw_position_increment_gap(&self) -> i32 {
        if self.inner.custom {
            self.inner.pos_gap
        } else {
            0
        }
    }

    /// The analyzer of a text field's `._index_prefix` subfield (`index_prefixes`, Elasticsearch's
    /// `PrefixWrappedAnalyzer`): every token's edge n-grams of `min_chars..=max_chars` code
    /// points (the token itself only when it is that short). `position_increment_gap` is the
    /// field's.
    pub fn with_index_prefixes(
        &self,
        min_chars: usize,
        max_chars: usize,
        position_increment_gap: i32,
    ) -> Analyzer {
        let f = crate::component::filter_fn(move || {
            Box::new(crate::filter::ngram::NGram::new(
                min_chars, max_chars, true, false,
            ))
        });
        self.wrapped(
            vec![NamedFilter {
                name: "index_prefixes".into(),
                factory: f,
            }],
            position_increment_gap,
        )
    }

    /// The analyzer of a text field's `._index_phrase` subfield (`index_phrases`,
    /// `PhraseWrappedAnalyzer`): two-token shingles (`FixedShingleFilter`, `_` for gaps).
    /// `position_increment_gap` is the field's.
    pub fn with_index_phrases(&self, position_increment_gap: i32) -> Analyzer {
        let f = crate::component::filter_fn(|| {
            Box::new(crate::filter::fixed_shingle::FixedShingle::new(2, " ", "_"))
        });
        self.wrapped(
            vec![NamedFilter {
                name: "index_phrases".into(),
                factory: f,
            }],
            position_increment_gap,
        )
    }

    /// The analyzer of a `search_as_you_type` field's `._<n>gram` subfield
    /// (`SearchAsYouTypeAnalyzer.withShingle`): shingles of exactly `shingle_size` tokens, empty
    /// fillers for gaps. Sizes are 2 to 4.
    pub fn with_shingles(&self, shingle_size: usize) -> Result<Analyzer, AnalysisError> {
        check_shingle_size(shingle_size)?;
        let f = crate::component::filter_fn(move || {
            Box::new(crate::filter::fixed_shingle::FixedShingle::new(
                shingle_size,
                " ",
                "",
            ))
        });
        Ok(self.wrapped(
            vec![NamedFilter {
                name: "shingle".into(),
                factory: f,
            }],
            self.raw_position_increment_gap(),
        ))
    }

    /// The analyzer of a `search_as_you_type` field's `._index_prefix` subfield
    /// (`SearchAsYouTypeAnalyzer.withShingleAndPrefix`): `shingle_size` shingles including the
    /// shorter ones at the end of the text (trailing positions padded with empty fillers), then
    /// their edge n-grams of 1 to 20 code points plus the shingle itself.
    pub fn with_shingles_and_prefixes(
        &self,
        shingle_size: usize,
    ) -> Result<Analyzer, AnalysisError> {
        check_shingle_size(shingle_size)?;
        let extra = (shingle_size - 1) as u32;
        let trailing = crate::component::filter_fn(move || {
            Box::new(crate::filter::fixed_shingle::TrailingShingle { extra })
        });
        let shingles = crate::component::filter_fn(move || {
            Box::new(crate::filter::fixed_shingle::FixedShingle::new(
                shingle_size,
                " ",
                "",
            ))
        });
        let grams = crate::component::filter_fn(|| {
            Box::new(crate::filter::ngram::NGram::new(1, 20, true, true))
        });
        Ok(self.wrapped(
            vec![
                NamedFilter {
                    name: "trailing_shingle".into(),
                    factory: trailing,
                },
                NamedFilter {
                    name: "shingle".into(),
                    factory: shingles,
                },
                NamedFilter {
                    name: "edge_ngram".into(),
                    factory: grams,
                },
            ],
            self.raw_position_increment_gap(),
        ))
    }

    /// The position gap between values of a multi-valued field (100 unless configured).
    pub fn position_increment_gap(&self) -> i32 {
        self.inner.pos_gap
    }

    /// The offset gap between values (1 unless configured).
    pub fn offset_gap(&self) -> u32 {
        self.inner.offset_gap
    }

    pub fn analysis_mode(&self) -> AnalysisMode {
        self.inner.mode
    }

    /// Whether `_analyze` explain reports it stage by stage.
    pub fn is_custom(&self) -> bool {
        self.inner.custom
    }

    /// `NamedAnalyzer.checkAllowedInMode`: Elasticsearch's mapper error when a search-time-only
    /// analyzer (e.g. with updateable synonyms) is used to index.
    pub fn check_allowed_in_mode(&self, mode: AnalysisMode) -> Result<(), AnalysisError> {
        let own = self.inner.mode;
        if own == AnalysisMode::All || own == mode {
            return Ok(());
        }
        let offending: Vec<&str> = self
            .inner
            .filters
            .iter()
            .filter(|f| {
                let m = f.factory.mode();
                m != AnalysisMode::All && m != mode
            })
            .map(|f| &*f.name)
            .collect();
        Err(AnalysisError::other(
            "mapper_exception",
            500,
            format!(
                "analyzer [{}] contains filters [{}] that are not allowed to run in {} mode.",
                self.inner.name,
                offending.join(", "),
                mode.readable_name()
            ),
        ))
    }

    /// Analyzes one value. Positions start at 0; offsets are UTF-16 units of `text`.
    pub fn analyze(&self, text: &str, sink: &mut dyn FnMut(&Token)) {
        self.analyze_values(&[text], sink);
    }

    /// Analyzes the values of a multi-valued field: positions continue across values with
    /// [`Analyzer::position_increment_gap`] between them, offsets with the end offset of the
    /// previous value plus [`Analyzer::offset_gap`] (Lucene's indexing chain and `_analyze`).
    /// A filter failing at analysis time (see [`Analyzer::try_analyze_values`]) ends the output.
    pub fn analyze_values(&self, values: &[&str], sink: &mut dyn FnMut(&Token)) {
        let _ = self.try_analyze_values(values, sink);
    }

    /// [`Analyzer::analyze`], reporting analysis-time failures (an unparsable `delimited_payload`,
    /// a failing `condition` script) as Elasticsearch would when indexing the document.
    pub fn try_analyze(
        &self,
        text: &str,
        sink: &mut dyn FnMut(&Token),
    ) -> Result<(), AnalysisError> {
        self.try_analyze_values(&[text], sink)
    }

    /// [`Analyzer::analyze_values`], reporting analysis-time failures.
    ///
    /// Positions follow Lucene's indexing chain (`IndexingChain.invert`): they are Java ints, so
    /// a negative `position_increment_gap` can move them backwards and a huge one can overflow,
    /// and either fails the document with Lucene's `illegal_argument_exception` instead of
    /// producing non-monotonic positions. The errors name field `''`; use
    /// [`Analyzer::try_analyze_field`] to name the field.
    pub fn try_analyze_values(
        &self,
        values: &[&str],
        sink: &mut dyn FnMut(&Token),
    ) -> Result<(), AnalysisError> {
        self.try_analyze_field("", values, sink)
    }

    /// [`Analyzer::try_analyze_values`] for the values of field `field`, whose name appears in
    /// Lucene's position errors.
    pub fn try_analyze_field(
        &self,
        field: &str,
        values: &[&str],
        sink: &mut dyn FnMut(&Token),
    ) -> Result<(), AnalysisError> {
        self.try_analyze_field_until(field, values, &mut |t| {
            sink(t);
            std::ops::ControlFlow::Continue(())
        })
        .map(|_| ())
    }

    /// [`Analyzer::try_analyze_field`] with a sink that may stop the analysis
    /// (`ControlFlow::Break`): no further token is produced, of this value or the next, and the
    /// result says it stopped. Indexing stops a document past its budget this way, before an
    /// `ngram` chain produces the rest of its terms.
    pub fn try_analyze_field_until(
        &self,
        field: &str,
        values: &[&str],
        sink: &mut dyn FnMut(&Token) -> std::ops::ControlFlow<()>,
    ) -> Result<std::ops::ControlFlow<()>, AnalysisError> {
        let inner = &*self.inner;
        with_pool(
            &inner.pool,
            || inner.new_chain(),
            |chain| {
                let mut inv = Invert::new();
                let n = chain.filters.len();
                for (i, text) in values.iter().enumerate() {
                    if i > 0 {
                        inv.gap(inner.pos_gap, inner.offset_gap);
                    }
                    let mut failed: Option<AnalysisError> = None;
                    let mut stopped = false;
                    let end = chain.run_until(text, n, &mut |_, _| {}, &mut |t| {
                        match inv.token(t.pos_inc, field) {
                            Ok(position) => {
                                let flow = sink(&Token {
                                    term: &t.term,
                                    start_offset: clamp(inv.offset + t.start as i64),
                                    end_offset: clamp(inv.offset + t.end as i64),
                                    position,
                                    position_increment: t.pos_inc,
                                    position_length: t.pos_len,
                                    kind: t.kind,
                                    keyword: t.keyword,
                                    payload: t.payload(),
                                });
                                stopped = flow.is_break();
                                !stopped
                            }
                            Err(e) => {
                                failed = Some(e);
                                false
                            }
                        }
                    })?;
                    if let Some(e) = failed {
                        return Err(e);
                    }
                    let Some(end) = end.filter(|_| !stopped) else { return Ok(std::ops::ControlFlow::Break(())) };
                    inv.end(end);
                }
                Ok(std::ops::ControlFlow::Continue(()))
            },
        )
    }

    /// Collects the terms of `text` (convenience for queries and tests).
    pub fn terms(&self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        self.analyze(text, &mut |t| out.push(t.term.to_string()));
        out
    }

    /// `Analyzer.normalize`: the normalizing char filters and token filters applied to the whole
    /// text as a single token (what multi-term queries such as `prefix` and `wildcard` use).
    pub fn normalize(&self, text: &str) -> String {
        let inner = &*self.inner;
        with_pool(
            &inner.norm_pool,
            || inner.new_norm_chain(),
            |chain| {
                let mut out: Option<String> = None;
                let n = chain.filters.len();
                let _ = chain.run(text, n, &mut |_, _| {}, &mut |t| {
                    if out.is_none() {
                        out = Some(t.term.clone());
                    }
                });
                out.unwrap_or_default()
            },
        )
    }

    /// `_analyze` with `explain: true`: the tokens after every stage (for custom analyzers) or of
    /// the whole analyzer, with the token attributes Lucene exposes. `attributes` limits the
    /// extended attributes reported (case-insensitive; empty means all).
    pub fn explain(&self, texts: &[&str], attributes: &[String]) -> Explain {
        self.explain_limited(texts, attributes, usize::MAX)
            .unwrap_or_else(|e| Explain {
                custom_analyzer: self.inner.custom,
                charfilters: Vec::new(),
                tokenizer: None,
                tokenfilters: Vec::new(),
                analyzer: Some(TokenList {
                    name: Some(e.reason),
                    tokens: Vec::new(),
                }),
            })
    }

    /// [`Analyzer::explain`] failing like Elasticsearch once any stage produces more than
    /// `max_tokens` tokens (`index.analyze.max_token_count`).
    pub fn explain_limited(
        &self,
        texts: &[&str],
        attributes: &[String],
        max_tokens: usize,
    ) -> Result<Explain, AnalysisError> {
        let include: Vec<String> = attributes.iter().map(|a| a.to_lowercase()).collect();
        let inner = &*self.inner;
        with_pool(
            &inner.pool,
            || inner.new_chain(),
            |chain| {
                let nf = chain.filters.len();
                if !inner.custom {
                    let attrs = inner.attrs_upto(nf);
                    let mut list = Vec::new();
                    let mut cur = Cursor::new();
                    for text in texts {
                        let mut err = None;
                        let end = chain.run(text, nf, &mut |_, _| {}, &mut |t| {
                            if list.len() >= max_tokens {
                                err.get_or_insert_with(|| too_many_tokens(max_tokens));
                                return;
                            }
                            list.push(explain_token(t, &mut cur, attrs, &include));
                        })?;
                        if let Some(e) = err {
                            return Err(e);
                        }
                        cur.end(end, inner.pos_gap, inner.offset_gap);
                    }
                    return Ok(Explain {
                        custom_analyzer: false,
                        charfilters: Vec::new(),
                        tokenizer: None,
                        tokenfilters: Vec::new(),
                        analyzer: Some(TokenList {
                            name: inner.explain_name.clone(),
                            tokens: list,
                        }),
                    });
                }
                let mut cf_texts: Vec<Vec<String>> = vec![Vec::new(); inner.char_filters.len()];
                // Stage 0 is the tokenizer, stage i + 1 the i-th filter.
                let mut stages: Vec<(Vec<ExplainToken>, Cursor)> =
                    vec![(Vec::new(), Cursor::new()); nf + 1];
                let mut explained = 0;
                for text in texts {
                    for (stage, (list, cur)) in stages.iter_mut().enumerate() {
                        let before = list.len();
                        let attrs = inner.attrs_upto(stage);
                        let mut err = None;
                        let end = chain.run(
                            text,
                            stage,
                            &mut |i, s| {
                                if stage == 0 {
                                    cf_texts[i].push(s.to_string());
                                }
                            },
                            &mut |t| {
                                if list.len() >= max_tokens {
                                    err.get_or_insert_with(|| too_many_tokens(max_tokens));
                                    return;
                                }
                                list.push(explain_token(t, cur, attrs, &include));
                            },
                        )?;
                        if let Some(e) = err {
                            return Err(e);
                        }
                        explained += 1 + list.len() - before;
                        if explained > MAX_EXPLAINED {
                            return Err(AnalysisError::illegal(format!(
                                "explain lists at most [{MAX_EXPLAINED}] tokens over the analyzer's tokenizer and filters: explain less text or fewer filters"
                            )));
                        }
                        cur.end(end, inner.explain_pos_gap, inner.offset_gap);
                    }
                }
                let mut stages = stages.into_iter().map(|(l, _)| l);
                let tokenizer = TokenList {
                    name: Some(inner.tokenizer.name.to_string()),
                    tokens: stages.next().unwrap_or_default(),
                };
                let tokenfilters = inner
                    .filters
                    .iter()
                    .zip(stages)
                    .map(|(f, tokens)| TokenList {
                        name: Some(f.name.to_string()),
                        tokens,
                    })
                    .collect();
                let charfilters = inner
                    .char_filters
                    .iter()
                    .zip(cf_texts)
                    .map(|(c, texts)| CharFilteredText {
                        name: c.name.to_string(),
                        filtered_text: texts,
                    })
                    .collect();
                Ok(Explain {
                    custom_analyzer: true,
                    charfilters,
                    tokenizer: Some(tokenizer),
                    tokenfilters,
                    analyzer: None,
                })
            },
        )
    }

    /// The UTF-16 length of `text` after the char filters (for `index.analyze.max_char_count`).
    pub(crate) fn char_filtered_utf16_len(&self, text: &str) -> Result<usize, AnalysisError> {
        if self.inner.char_filters.is_empty() {
            return Ok(crate::unicode::utf16_len(text));
        }
        let inner = &*self.inner;
        with_pool(
            &inner.pool,
            || inner.new_chain(),
            |chain| chain.filtered_utf16_len(text),
        )
    }

    /// Simple `_analyze` tokens (the `tokens` array), failing past `max_tokens`.
    pub(crate) fn simple_tokens(
        &self,
        texts: &[&str],
        max_tokens: usize,
    ) -> Result<Vec<ExplainToken>, AnalysisError> {
        let inner = &*self.inner;
        with_pool(
            &inner.pool,
            || inner.new_chain(),
            |chain| {
                let nf = chain.filters.len();
                let mut list = Vec::new();
                let mut cur = Cursor::new();
                for text in texts {
                    let mut err = None;
                    let end = chain.run(text, nf, &mut |_, _| {}, &mut |t| {
                        if list.len() >= max_tokens {
                            err.get_or_insert_with(|| too_many_tokens(max_tokens));
                            return;
                        }
                        let (position, start, end) = cur.token(t);
                        list.push(ExplainToken {
                            token: t.term.clone(),
                            start_offset: start,
                            end_offset: end,
                            kind: t.kind.to_string(),
                            position,
                            position_length: t.pos_len,
                            attributes: BTreeMap::new(),
                        });
                    })?;
                    if let Some(e) = err {
                        return Err(e);
                    }
                    cur.end(end, inner.pos_gap, inner.offset_gap);
                }
                Ok(list)
            },
        )
    }
}

fn too_many_tokens(max: usize) -> AnalysisError {
    AnalysisError::other(
        "status_exception",
        400,
        format!(
            "The number of tokens produced by calling _analyze has exceeded the allowed maximum of [{max}]. This limit can be set by changing the [index.analyze.max_token_count] index level setting."
        ),
    )
}

/// `BytesRef.toString()`: `[61 62]`.
pub(crate) fn bytes_ref_string(b: &[u8]) -> String {
    let mut s = String::with_capacity(2 + b.len() * 3);
    s.push('[');
    for (i, x) in b.iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        s.push_str(&format!("{x:x}"));
    }
    s.push(']');
    s
}

fn explain_token(t: &Tok, cur: &mut Cursor, attrs: u32, include: &[String]) -> ExplainToken {
    let (position, start, end) = cur.token(t);
    let mut a = BTreeMap::new();
    let want = |k: &str| include.is_empty() || include.iter().any(|i| i == &k.to_lowercase());
    if want("bytes") {
        a.insert(
            "bytes".to_string(),
            Value::String(bytes_ref_string(t.term.as_bytes())),
        );
    }
    if want("positionLength") {
        a.insert("positionLength".to_string(), json!(t.pos_len));
    }
    if attrs & attr::TERM_FREQ != 0 && want("termFrequency") {
        a.insert("termFrequency".to_string(), json!(t.term_freq));
    }
    if attrs & attr::KEYWORD != 0 && want("keyword") {
        a.insert("keyword".to_string(), Value::Bool(t.keyword));
    }
    if attrs & attr::PAYLOAD != 0 && want("payload") {
        a.insert(
            "payload".to_string(),
            t.payload()
                .map_or(Value::Null, |p| Value::String(bytes_ref_string(p))),
        );
    }
    if attrs & attr::FLAGS != 0 && want("flags") {
        a.insert("flags".to_string(), json!(t.flags));
    }
    crate::morph::explain(t, attrs, &want, &mut a);
    ExplainToken {
        token: t.term.clone(),
        start_offset: start,
        end_offset: end,
        kind: t.kind.to_string(),
        position,
        position_length: t.pos_len,
        attributes: a,
    }
}

/// A normalizer: a keyword-tokenized chain of per-character filters (`keyword` field values).
#[derive(Clone)]
pub struct Normalizer {
    pub(crate) analyzer: Analyzer,
}

impl std::fmt::Debug for Normalizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Normalizer({})", self.analyzer.inner.name)
    }
}

impl Normalizer {
    pub fn name(&self) -> &str {
        self.analyzer.name()
    }

    /// The normalized form of `text` (one token; empty if a filter removed it).
    pub fn normalize(&self, text: &str) -> String {
        let mut out: Option<String> = None;
        self.analyzer.analyze(text, &mut |t| {
            if out.is_none() {
                out = Some(t.term.to_string());
            }
        });
        out.unwrap_or_default()
    }

    /// The normalizer as an analyzer (for `_analyze` with `normalizer`).
    pub fn analyzer(&self) -> &Analyzer {
        &self.analyzer
    }
}

/// `_analyze` explain output.
#[derive(Clone, Debug, PartialEq)]
pub struct Explain {
    pub custom_analyzer: bool,
    pub charfilters: Vec<CharFilteredText>,
    pub tokenizer: Option<TokenList>,
    pub tokenfilters: Vec<TokenList>,
    /// Set instead of the stages for non-custom analyzers.
    pub analyzer: Option<TokenList>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CharFilteredText {
    pub name: String,
    pub filtered_text: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TokenList {
    /// The component's name (None renders as `null`).
    pub name: Option<String>,
    pub tokens: Vec<ExplainToken>,
}

/// One token as `_analyze` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct ExplainToken {
    pub token: String,
    pub start_offset: i64,
    pub end_offset: i64,
    pub kind: String,
    pub position: i64,
    pub position_length: u32,
    /// Extended attributes (`bytes`, `keyword`, `positionLength`, `termFrequency` …), only in
    /// explain output.
    pub attributes: BTreeMap<String, Value>,
}

impl ExplainToken {
    /// Elasticsearch's `AnalyzeToken` JSON.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("token".into(), Value::String(self.token.clone()));
        m.insert("start_offset".into(), json!(self.start_offset));
        m.insert("end_offset".into(), json!(self.end_offset));
        m.insert("type".into(), Value::String(self.kind.clone()));
        m.insert("position".into(), json!(self.position));
        if self.position_length > 1 {
            m.insert("positionLength".into(), json!(self.position_length));
        }
        for (k, v) in &self.attributes {
            m.insert(k.clone(), v.clone());
        }
        Value::Object(m)
    }
}

impl TokenList {
    fn to_json(&self) -> Value {
        json!({"name": self.name, "tokens": self.tokens.iter().map(ExplainToken::to_json).collect::<Vec<_>>()})
    }
}

impl Explain {
    /// The `detail` object of the `_analyze` response.
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("custom_analyzer".into(), Value::Bool(self.custom_analyzer));
        if let Some(a) = &self.analyzer {
            m.insert("analyzer".into(), a.to_json());
        }
        if self.custom_analyzer {
            m.insert(
                "charfilters".into(),
                Value::Array(
                    self.charfilters
                        .iter()
                        .map(|c| json!({"name": c.name, "filtered_text": c.filtered_text}))
                        .collect(),
                ),
            );
        }
        if let Some(t) = &self.tokenizer {
            m.insert("tokenizer".into(), t.to_json());
        }
        if self.custom_analyzer {
            m.insert(
                "tokenfilters".into(),
                Value::Array(self.tokenfilters.iter().map(TokenList::to_json).collect()),
            );
        }
        Value::Object(m)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Analysis, IndexOptions};

    fn with_gap(gap: i64) -> super::Analyzer {
        let settings = serde_json::json!({"analyzer": {"x": {
            "type": "custom", "tokenizer": "standard", "position_increment_gap": gap
        }}});
        Analysis::from_settings(&settings, &IndexOptions::default())
            .unwrap()
            .analyzer("x")
            .unwrap()
    }

    fn index(gap: i64, values: &[&str]) -> Result<Vec<(String, u32)>, String> {
        let mut out = Vec::new();
        with_gap(gap)
            .try_analyze_field("f", values, &mut |t| {
                out.push((t.term.to_string(), t.position))
            })
            .map_err(|e| format!("{}: {}", e.kind, e.reason))?;
        Ok(out)
    }

    /// Elasticsearch 9.5.5 indexing `{"f": values}` with the gap (captured from the reference
    /// cluster): Java int positions, rejected when they go backwards or overflow.
    #[test]
    fn position_errors_follow_the_indexing_chain() {
        let iae = |m: &str| Err(format!("illegal_argument_exception: {m}"));
        assert_eq!(
            index(-5, &["a b c", "d"]),
            iae("position overflowed Integer.MAX_VALUE (got posIncr=1 lastPosition=2 position=-2) for field 'f'")
        );
        assert_eq!(
            index(-5, &["a", "b", "c"]),
            iae("position overflowed Integer.MAX_VALUE (got posIncr=1 lastPosition=0 position=-4) for field 'f'")
        );
        assert_eq!(
            index(2147483647, &["a b c", "d"]),
            iae("position overflowed Integer.MAX_VALUE (got posIncr=1 lastPosition=2 position=-2147483646) for field 'f'")
        );
        assert_eq!(
            index(2147483647, &["a", "b", "c"]),
            iae("position overflowed Integer.MAX_VALUE (got posIncr=1 lastPosition=0 position=-2147483648) for field 'f'")
        );
        assert_eq!(
            index(2147483600, &["a b c", "d"]),
            iae("position 2147483603 is too large for field 'f': max allowed position is 2147483519")
        );
        assert_eq!(
            index(2147483600, &["a", "b", "c"]),
            iae("position 2147483601 is too large for field 'f': max allowed position is 2147483519")
        );
        // Gaps that keep positions monotonic are fine, including negative ones and the gap
        // after the last value.
        assert_eq!(
            index(-1, &["a", "b"]),
            Ok(vec![("a".into(), 0), ("b".into(), 0)])
        );
        // Equal positions are allowed, backwards ones are not.
        assert_eq!(
            index(-2, &["a b c", "d"]),
            iae("position overflowed Integer.MAX_VALUE (got posIncr=1 lastPosition=2 position=1) for field 'f'")
        );
        assert_eq!(
            index(100, &["a b", "", "c"]),
            Ok(vec![("a".into(), 0), ("b".into(), 1), ("c".into(), 202)])
        );
        assert_eq!(
            index(2147483000, &["a"]),
            Ok(vec![("a".into(), 0)])
        );
        // Without a field name.
        let e = with_gap(-5)
            .try_analyze_values(&["a", "b"], &mut |_| {})
            .unwrap_err();
        assert!(e.reason.ends_with("for field ''"), "{}", e.reason);
    }
}

#[cfg(test)]
mod how_many_filters {
    use crate::{Analysis, AnalysisError, IndexOptions, MAX_FILTERS};
    use serde_json::{Map, Value, json};

    /// The terms of "Ab" by the analyzer `a` of a new index, or of one that exists.
    fn terms(analysis: &Value, new: bool) -> Result<Vec<String>, AnalysisError> {
        let opts = IndexOptions { new, ..IndexOptions::default() };
        let built = Analysis::from_settings(analysis, &opts)?;
        Ok(built.analyzer("a").unwrap().terms("Ab"))
    }

    fn analyzer(filters: Vec<&str>) -> Value {
        json!({ "tokenizer": "standard", "filter": filters })
    }

    #[test]
    fn a_new_index_has_a_most() {
        let some = |n| json!({ "analyzer": { "a": analyzer(vec!["lowercase"; n]) } });
        assert_eq!(terms(&some(MAX_FILTERS), true).unwrap(), ["ab"]);
        let e = terms(&some(MAX_FILTERS + 1), true).unwrap_err();
        assert_eq!(e.status, 400);
        assert!(e.reason.starts_with("Analyzer [a] has more than [1000] filters"), "{}", e.reason);
        assert_eq!(terms(&some(MAX_FILTERS + 1), false).unwrap(), ["ab"]);
    }

    #[test]
    fn filters_inside_others_count() {
        let some = |n| {
            json!({
                "filter": { "m": { "type": "multiplexer", "filters": vec!["lowercase"; 9] } },
                "analyzer": { "a": analyzer(vec!["m"; n]) }
            })
        };
        assert_eq!(terms(&some(MAX_FILTERS / 10), true).unwrap(), ["Ab", "ab"]);
        let e = terms(&some(MAX_FILTERS / 10 + 1), true).unwrap_err();
        assert!(e.reason.starts_with("Analyzer [a] has more than [1000] filters"), "{}", e.reason);
    }

    #[test]
    fn filters_go_so_deep_into_one_another() {
        let some = |n: usize| {
            let mut filters = Map::new();
            for i in 1..=n {
                let next = if i < n { format!("m{}", i + 1) } else { "lowercase".into() };
                filters.insert(format!("m{i}"), json!({ "type": "multiplexer", "filters": [next] }));
            }
            json!({ "filter": filters, "analyzer": { "a": analyzer(vec!["m1"]) } })
        };
        assert_eq!(terms(&some(100), true).unwrap(), ["Ab", "ab"]);
        let e = terms(&some(101), true).unwrap_err();
        assert!(e.reason.starts_with("Token filter [m101] is inside [100] other"), "{}", e.reason);
        assert_eq!(terms(&some(101), false).unwrap(), ["Ab", "ab"]);
    }
}

#[cfg(test)]
mod hostile_patterns {
    use crate::{Analysis, AnalyzeLimits, AnalyzeRequest, IndexOptions};

    /// `_analyze` with an inline tokenizer, on a 2 MB thread (a tokio worker's stack).
    fn analyze(tokenizer: serde_json::Value) -> Result<serde_json::Value, String> {
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                let req = AnalyzeRequest::from_json(
                    &serde_json::json!({"tokenizer": tokenizer, "text": "aaa b"}),
                )
                .map_err(|e| e.reason.clone())?;
                Analysis::global()
                    .analyze(&req, None, AnalyzeLimits::default())
                    .map_err(|e| format!("{}: {}", e.kind, e.reason))
            })
            .unwrap()
            .join()
            .unwrap()
    }

    /// The reviewer's reproductions: each aborted the process; now each is an error or a
    /// result.
    #[test]
    fn hostile_patterns_fail_cleanly() {
        let nest = |n: usize| format!("{}a{}", "(".repeat(n), ")".repeat(n));
        let e = analyze(serde_json::json!({"type": "pattern", "pattern": nest(2000)})).unwrap_err();
        assert!(e.starts_with("pattern_syntax_exception: Stack overflow during pattern compilation near index 1000"), "{e}");
        let e = analyze(serde_json::json!({"type": "pattern", "pattern": nest(10_000)})).unwrap_err();
        assert!(e.starts_with("pattern_syntax_exception: Stack overflow"), "{e}");
        let e = analyze(serde_json::json!({"type": "simple_pattern", "pattern": nest(1500)})).unwrap_err();
        assert!(e.starts_with("illegal_argument_exception: regular expression is nested too deeply"), "{e}");
        assert!(analyze(serde_json::json!({"type": "simple_pattern", "pattern": format!("{}b", "a|".repeat(7500))})).is_ok());
        assert!(analyze(serde_json::json!({"type": "simple_pattern_split", "pattern": format!("{}b", "a|".repeat(50_000))})).is_ok());
        assert!(analyze(serde_json::json!({"type": "pattern", "pattern": format!("{}b", "a|".repeat(50_000))})).is_ok());
        for p in ["a{100000000}", "a{2000000000}"] {
            let e = analyze(serde_json::json!({"type": "simple_pattern", "pattern": p})).unwrap_err();
            assert!(e.starts_with("illegal_argument_exception: regular expression is too complex"), "{e}");
        }
        // And at index creation.
        let settings = serde_json::json!({"tokenizer": {"t": {"type": "pattern", "pattern": nest(5000)}},
            "analyzer": {"a": {"tokenizer": "t"}}});
        let e = std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || Analysis::from_settings(&settings, &IndexOptions::default()).err().map(|e| e.kind))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(e, Some("pattern_syntax_exception"));
    }
}
