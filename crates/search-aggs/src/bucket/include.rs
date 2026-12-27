//! `include` / `exclude` of terms-like aggregations (Elasticsearch's `IncludeExclude`): Lucene
//! regular expressions, exact value lists and hash partitions.
//!
//! Reading a request checks the regexes' length and syntax. The first shard that filters by them
//! compiles them, once for the search, to one byte DFA (`search-codec`'s Lucene `RegExp` port,
//! `ALL` flags): `include - exclude` is one expression, `include` and (`&`) not (`~`) `exclude`.
//! For ordinal fields the accepted terms are resolved per segment dictionary (an intersection
//! walk that skips dead prefixes) into a bit set, so collection tests one bit per value.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use search_codec::automaton::dfa::DEFAULT_WORK_LIMIT;
use search_codec::automaton::regexp::{self, Node};
use search_codec::automaton::{Automaton, Budget, Dfa, TooComplex, room, steps};
use search_codec::points::encode;

use crate::error::{AggError, Result};
use crate::format::DocValueFormat;
use crate::json::Json;
use crate::util::{floor_mod, mix64, murmur3_x86_32};
use crate::xparser::{Token, XParser};

const HASH_PARTITIONING_SEED: u32 = 31;

/// The steps all regexes of one request may take to compile together, about a second, however
/// often one is tried.
const STEPS: u64 = 200_000_000;

/// The steps it takes to read a byte of a regex again.
const READ: u64 = 16;

/// The most a byte of a regex takes once it's read: a node in a list, whose old place is still
/// held while it moves to one twice as large.
const NODE_BYTES: usize = 3 * std::mem::size_of::<Node>();

/// What the shards of a search share of one [`IncludeExclude`]'s regexes.
#[derive(Debug, Default)]
struct Compiled {
    /// `include` minus `exclude` as one DFA, once a shard has asked for it.
    automaton: Option<Result<Arc<Dfa>>>,
    /// The steps left to compile them, once a shard has tried.
    steps: Option<u64>,
}

/// A parsed `include` / `exclude`.
#[derive(Clone, Debug)]
pub struct IncludeExclude {
    pub include: Option<String>,
    pub exclude: Option<String>,
    pub include_values: Option<BTreeSet<Vec<u8>>>,
    pub exclude_values: Option<BTreeSet<Vec<u8>>>,
    /// `(partition, num_partitions)`.
    pub partition: Option<(i32, i32)>,
    /// How many regex-based ones the request holds ([`XParser::patterns`]).
    patterns: Arc<AtomicUsize>,
    /// The regexes compiled (regex-based only).
    compiled: Arc<Mutex<Compiled>>,
}

fn regexp_error(e: regexp::RegexpError) -> AggError {
    match e {
        regexp::RegexpError::Syntax(s) => AggError::illegal_argument(s),
        regexp::RegexpError::TooComplex(t) => AggError::new(400, "too_complex_to_determinize_exception", t.to_string()),
    }
}

fn too_long(n: usize) -> AggError {
    regexp_error(TooComplex { states: n, transitions: n, limit: DEFAULT_WORK_LIMIT }.into())
}

fn parse_regexp(pattern: &str) -> Result<Node> {
    // At most as long as the states it may have.
    if pattern.len() > regexp::MAX_STATES {
        return Err(too_long(pattern.len()));
    }
    regexp::parse(pattern, regexp::ALL, false).map_err(regexp_error)
}

/// A regex as the request gives it: only its length and its syntax are checked here.
fn parse_pattern(p: &mut XParser<'_>) -> Result<String> {
    let pattern = p.text()?;
    parse_regexp(&pattern)?;
    p.patterns.fetch_add(1, Ordering::Relaxed);
    Ok(pattern)
}

impl IncludeExclude {
    fn new(p: &XParser<'_>) -> IncludeExclude {
        IncludeExclude {
            include: None,
            exclude: None,
            include_values: None,
            exclude_values: None,
            partition: None,
            patterns: p.patterns.clone(),
            compiled: Arc::default(),
        }
    }

    /// The DFA of the regexes, if there are any.
    fn automaton(&self) -> Result<Option<Arc<Dfa>>> {
        if !self.is_regex_based() {
            return Ok(None);
        }
        let mut kept = self.compiled.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(automaton) = &kept.automaton {
            return automaton.clone().map(Some);
        }
        let automaton = self.compile(&mut kept.steps);
        // Without room for it this shard fails, and the next one tries again with the steps left.
        if !room::refused() {
            kept.automaton = Some(automaton.clone());
        }
        automaton.map(Some)
    }

    /// Compiles the regexes, which are counted in the shard's [`room`]. Those of one request
    /// share the states and the work one of them alone may take, and all tries the same `steps`.
    fn compile(&self, steps: &mut Option<u64>) -> Result<Arc<Dfa>> {
        let read: usize = [&self.include, &self.exclude].into_iter().flatten().map(String::len).sum();
        let sharing = self.patterns.load(Ordering::Relaxed).max(1);
        let steps = steps.get_or_insert(STEPS / sharing as u64);
        if *steps == 0 {
            return Err(too_long(read));
        }
        // What they're read into, held until they're compiled.
        let mut nodes = room::current().map(|r| r.open());
        if nodes.as_mut().is_some_and(|n| !n.hold(read * NODE_BYTES)) {
            return Err(too_long(read));
        }
        let mut expression = self.include.as_deref().map_or(Ok(Node::AnyString), parse_regexp)?;
        if let Some(exclude) = &self.exclude {
            expression = Node::Intersection(vec![expression, Node::Complement(Box::new(parse_regexp(exclude)?))]);
        }
        let Budget { states, transitions, .. } = Budget::QUERY;
        let budget = Budget { states: states / sharing, transitions: transitions / sharing, ..Budget::QUERY };
        // Up to ten have Lucene's limit each.
        let work_limit = DEFAULT_WORK_LIMIT / u32::try_from(sharing.div_ceil(10)).unwrap_or(u32::MAX);
        let compiled = steps::within(steps, || regexp::compile_node(&expression, false, work_limit, &budget));
        if room::refused() {
            *steps = steps.saturating_sub(read as u64 * READ);
        }
        compiled.map(Arc::new).map_err(regexp_error)
    }

    /// `parseInclude` (the parser is on the value).
    pub fn parse_include(p: &mut XParser<'_>) -> Result<IncludeExclude> {
        match p.token() {
            Token::String => Ok(IncludeExclude { include: Some(parse_pattern(p)?), ..IncludeExclude::new(p) }),
            Token::StartArray => Ok(IncludeExclude { include_values: Some(parse_set(p)?), ..IncludeExclude::new(p) }),
            Token::StartObject => {
                let mut partition = None;
                let mut num = None;
                let mut name = String::new();
                loop {
                    match p.next_token() {
                        Some(Token::EndObject) | None => break,
                        Some(Token::FieldName) => name = p.current_name().unwrap_or("").to_string(),
                        Some(_) => match name.as_str() {
                            "num_partitions" => num = Some(p.int_value()?),
                            "partition" => partition = Some(p.int_value()?),
                            other => {
                                return Err(AggError::new(400, "parse_exception", format!("Unknown parameter in Include/Exclude clause: {other}")));
                            }
                        },
                    }
                }
                let partition = partition.ok_or_else(|| AggError::illegal_argument("Missing [partition] parameter for partition-based include"))?;
                let num = num.ok_or_else(|| AggError::illegal_argument("Missing [num_partitions] parameter for partition-based include"))?;
                if partition < 0 || partition >= num {
                    return Err(AggError::illegal_argument(format!("Partition must be >=0 and < numPartition which is {num}")));
                }
                Ok(IncludeExclude { partition: Some((partition, num)), ..IncludeExclude::new(p) })
            }
            t => Err(AggError::illegal_argument(format!("Unrecognized token for an include [{t}]"))),
        }
    }

    /// `parseExclude`.
    pub fn parse_exclude(p: &mut XParser<'_>) -> Result<IncludeExclude> {
        match p.token() {
            Token::String => Ok(IncludeExclude { exclude: Some(parse_pattern(p)?), ..IncludeExclude::new(p) }),
            Token::StartArray => Ok(IncludeExclude { exclude_values: Some(parse_set(p)?), ..IncludeExclude::new(p) }),
            t => Err(AggError::illegal_argument(format!("Unrecognized token for an exclude [{t}]"))),
        }
    }

    /// `IncludeExclude.merge(include, exclude)`.
    pub fn merge(include: Option<IncludeExclude>, exclude: Option<IncludeExclude>) -> Result<Option<IncludeExclude>> {
        match (include, exclude) {
            (None, e) => Ok(e),
            (i, None) => Ok(i),
            (Some(i), Some(e)) => {
                if i.partition.is_some() {
                    return Err(AggError::illegal_argument("Cannot specify any excludes when using a partition-based include"));
                }
                if i.is_regex_based() && e.is_regex_based() {
                    i.patterns.fetch_sub(1, Ordering::Relaxed);
                }
                Ok(Some(IncludeExclude { exclude: e.exclude, exclude_values: e.exclude_values, compiled: Arc::default(), ..i }))
            }
        }
    }

    pub fn is_regex_based(&self) -> bool {
        self.include.is_some() || self.exclude.is_some()
    }

    pub fn is_partition_based(&self) -> bool {
        self.partition.is_some()
    }

    /// The include/exclude fields as `toXContent` prints them.
    pub fn to_json(&self, out: &mut Json) {
        if let Some((p, n)) = self.partition {
            out.push("include", Json::obj().with("partition", p).with("num_partitions", n));
            return;
        }
        if let Some(i) = &self.include {
            out.push("include", i.as_str());
        }
        if let Some(v) = &self.include_values {
            out.push("include", Json::Arr(v.iter().map(|b| Json::Str(String::from_utf8_lossy(b).into_owned())).collect()));
        }
        if let Some(e) = &self.exclude {
            out.push("exclude", e.as_str());
        }
        if let Some(v) = &self.exclude_values {
            out.push("exclude", Json::Arr(v.iter().map(|b| Json::Str(String::from_utf8_lossy(b).into_owned())).collect()));
        }
    }

    /// A filter over byte terms (`convertToStringFilter` / ordinals filters, with values parsed
    /// through the field's format, e.g. IPs).
    pub fn string_filter(&self, format: &DocValueFormat) -> Result<StringFilter> {
        if let Some((p, n)) = self.partition {
            return Ok(StringFilter::Partition(p, n));
        }
        let parse = |set: &Option<BTreeSet<Vec<u8>>>| -> Result<Option<hashbrown::HashSet<Vec<u8>>>> {
            match set {
                None => Ok(None),
                Some(s) => {
                    let mut out = hashbrown::HashSet::with_capacity(s.len());
                    for v in s {
                        out.insert(format.parse_bytes(&Json::Str(String::from_utf8_lossy(v).into_owned()))?);
                    }
                    Ok(Some(out))
                }
            }
        };
        Ok(StringFilter::SetAndRegex { valids: parse(&self.include_values)?, invalids: parse(&self.exclude_values)?, automaton: self.automaton()? })
    }

    /// `convertToLongFilter(format)`.
    pub fn long_filter(&self, format: &DocValueFormat) -> Result<LongFilter> {
        if let Some((p, n)) = self.partition {
            return Ok(LongFilter::Partition(p, n));
        }
        let parse = |set: &Option<BTreeSet<Vec<u8>>>| -> Result<Option<hashbrown::HashSet<i64>>> {
            match set {
                None => Ok(None),
                Some(s) => {
                    let mut out = hashbrown::HashSet::with_capacity(s.len());
                    for v in s {
                        out.insert(format.parse_long(&String::from_utf8_lossy(v), false, 0)?);
                    }
                    Ok(Some(out))
                }
            }
        };
        Ok(LongFilter::Set { valids: parse(&self.include_values)?, invalids: parse(&self.exclude_values)? })
    }

    /// `convertToDoubleFilter()`: values as sortable longs of their doubles.
    pub fn double_filter(&self) -> Result<LongFilter> {
        if let Some((p, n)) = self.partition {
            return Ok(LongFilter::Partition(p, n));
        }
        let parse = |set: &Option<BTreeSet<Vec<u8>>>| -> Result<Option<hashbrown::HashSet<i64>>> {
            match set {
                None => Ok(None),
                Some(s) => {
                    let mut out = hashbrown::HashSet::with_capacity(s.len());
                    for v in s {
                        let t = String::from_utf8_lossy(v);
                        let d = crate::xparser::java_parse_double(&t)?;
                        out.insert(encode::f64_sortable(d));
                    }
                    Ok(Some(out))
                }
            }
        };
        Ok(LongFilter::Set { valids: parse(&self.include_values)?, invalids: parse(&self.exclude_values)? })
    }
}

fn parse_set(p: &mut XParser<'_>) -> Result<BTreeSet<Vec<u8>>> {
    let mut set = BTreeSet::new();
    loop {
        match p.next_token() {
            Some(Token::EndArray) | None => break,
            Some(t) if t.is_value() => {
                set.insert(p.text()?.into_bytes());
            }
            Some(_) => return Err(AggError::new(400, "parse_exception", "Array elements in include/exclude clauses should be string values")),
        }
    }
    Ok(set)
}

/// Accepts or rejects byte terms.
#[derive(Clone)]
pub enum StringFilter {
    Partition(i32, i32),
    SetAndRegex {
        valids: Option<hashbrown::HashSet<Vec<u8>>>,
        invalids: Option<hashbrown::HashSet<Vec<u8>>>,
        automaton: Option<Arc<Dfa>>,
    },
}

impl StringFilter {
    #[inline]
    pub fn accept(&self, v: &[u8]) -> bool {
        match self {
            StringFilter::Partition(p, n) => floor_mod(murmur3_x86_32(v, HASH_PARTITIONING_SEED) as i64, *n as i64) == *p as i64,
            StringFilter::SetAndRegex { valids, invalids, automaton } => {
                if let Some(s) = valids
                    && !s.contains(v)
                {
                    return false;
                }
                if let Some(a) = automaton
                    && !a.matches(v)
                {
                    return false;
                }
                invalids.as_ref().is_none_or(|s| !s.contains(v))
            }
        }
    }

    /// The accepted ordinals of a segment dictionary, as a bit set (`acceptedGlobalOrdinals`).
    pub fn accepted_ords(&self, dict: &search_codec::TermDict) -> Vec<u64> {
        let n = dict.len() as usize;
        let mut bits = vec![0u64; n.div_ceil(64)];
        match self {
            StringFilter::SetAndRegex { valids, invalids, automaton } => {
                let set = |bits: &mut Vec<u64>, o: u64| bits[(o / 64) as usize] |= 1 << (o % 64);
                match (valids, automaton) {
                    (Some(vs), None) => {
                        for v in vs {
                            if let Ok(o) = dict.seek(v) {
                                set(&mut bits, o);
                            }
                        }
                    }
                    (None, Some(a)) => {
                        let mut it = dict.intersect(a.as_ref());
                        while let Some(o) = it.next() {
                            set(&mut bits, o);
                        }
                    }
                    (Some(vs), Some(a)) => {
                        for v in vs {
                            if a.matches(v)
                                && let Ok(o) = dict.seek(v)
                            {
                                set(&mut bits, o);
                            }
                        }
                    }
                    (None, None) => {
                        for (i, w) in bits.iter_mut().enumerate() {
                            let rem = n - i * 64;
                            *w = if rem >= 64 { u64::MAX } else { (1u64 << rem) - 1 };
                        }
                    }
                }
                if let Some(inv) = invalids {
                    for v in inv {
                        if let Ok(o) = dict.seek(v) {
                            bits[(o / 64) as usize] &= !(1 << (o % 64));
                        }
                    }
                }
            }
            StringFilter::Partition(..) => {
                let mut it = dict.iter_from(0);
                while let Some(t) = it.next() {
                    if self.accept(t) {
                        let o = it.ord();
                        bits[(o / 64) as usize] |= 1 << (o % 64);
                    }
                }
            }
        }
        bits
    }
}

/// Accepts or rejects numeric terms (longs, or sortable longs of doubles).
#[derive(Clone)]
pub enum LongFilter {
    Partition(i32, i32),
    Set { valids: Option<hashbrown::HashSet<i64>>, invalids: Option<hashbrown::HashSet<i64>> },
}

impl LongFilter {
    #[inline]
    pub fn accept(&self, v: i64) -> bool {
        match self {
            LongFilter::Partition(p, n) => floor_mod(mix64(v as u64) as i64, *n as i64) == *p as i64,
            LongFilter::Set { valids, invalids } => valids.as_ref().is_none_or(|s| s.contains(&v)) && invalids.as_ref().is_none_or(|s| !s.contains(&v)),
        }
    }
}

/// Tests one bit of an accepted-ordinals set.
#[inline]
pub fn bit(bits: &[u64], o: u64) -> bool {
    bits.get((o / 64) as usize).is_some_and(|w| w & (1 << (o % 64)) != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_inc(src: &str) -> Result<IncludeExclude> {
        let j = Json::parse(src).unwrap();
        let mut p = XParser::new(&j, None, Vec::new());
        p.next_token();
        IncludeExclude::parse_include(&mut p)
    }

    #[test]
    fn regex_and_values() {
        let i = parse_inc(r#""ba.*""#).unwrap();
        let f = i.string_filter(&DocValueFormat::Raw).unwrap();
        assert!(f.accept(b"bar"));
        assert!(!f.accept(b"foo"));
        let e = {
            let j = Json::parse(r#""bar""#).unwrap();
            let mut p = XParser::new(&j, None, Vec::new());
            p.next_token();
            IncludeExclude::parse_exclude(&mut p).unwrap()
        };
        let m = IncludeExclude::merge(Some(i), Some(e)).unwrap().unwrap();
        let f = m.string_filter(&DocValueFormat::Raw).unwrap();
        assert!(!f.accept(b"bar"));
        assert!(f.accept(b"baz"));
        let v = parse_inc(r#"["a","c"]"#).unwrap();
        let f = v.string_filter(&DocValueFormat::Raw).unwrap();
        assert!(f.accept(b"a") && !f.accept(b"b"));
        let p = parse_inc(r#"{"partition":1,"num_partitions":3}"#).unwrap();
        assert!(p.is_partition_based());
        assert_eq!(parse_inc(r#"{"partition":3,"num_partitions":3}"#).unwrap_err().reason, "Partition must be >=0 and < numPartition which is 3");
        assert!(parse_inc(r#""[""#).is_err());
        // Too long to be read.
        let long = format!("\"{}\"", "a".repeat(regexp::MAX_STATES + 1));
        assert_eq!(parse_inc(&long).unwrap_err().kind, "too_complex_to_determinize_exception");
        // Read, and refused once it's needed.
        let too_complex = parse_inc(r#""[ac]*a[ac]{50,200}""#).unwrap();
        assert_eq!(too_complex.string_filter(&DocValueFormat::Raw).err().unwrap().kind, "too_complex_to_determinize_exception");
    }
}
