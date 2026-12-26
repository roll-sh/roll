//! FULLTEXT indexes: `MATCH (…) AGAINST (…)`. After the reference manual ("Full-Text Search
//! Functions") and what 8.4.13 answers.
//!
//! ```text
//!   entry   prefix · the word's sort key · clustered parts  →  0 · where those begin · the word · its places
//! ```
//!
//! A row's rank is the sum, over the words found in it, of how often each is there times
//! `log10(rows / rows with the word)²`. A place is a word's number in its text, counted with the
//! words no index has, so that a phrase can be told from the places alone; each column's begin far
//! after those of the one before.

use crate::error::from_store;
use crate::exec::work::Charge;
use crate::exec::{Block, Cx};
use crate::plan::Expr;
use crate::rows::Rows;
use crate::walk::{Deep, nested};
use bytes::Bytes;
use kv_store::{ScanOptions, Span};
use mysql_parser::ast::MatchMode;
use mysql_types::{Collation, Error, Result, Row, Value, value};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// `innodb_ft_min_token_size` and `innodb_ft_max_token_size`, in characters.
const SHORTEST: usize = 3;
const LONGEST: usize = 84;
/// `ngram_token_size`
const NGRAM: usize = 2;
/// Places of the next column begin so far on: no text has as many words.
const COLUMN: u64 = 1 << 32;
/// Rows whose words WITH QUERY EXPANSION adds.
const EXPANDED: usize = 200;
/// Groups in groups of a boolean query.
const DEEPEST: usize = 32;

/// The words the manual lists for InnoDB: in no index, and nothing a query finds rows by.
pub const STOPWORDS: [&str; 36] = [
    "a", "about", "an", "are", "as", "at", "be", "by", "com", "de", "en", "for", "from", "how", "i", "in", "is", "it", "la", "of", "on", "or", "that",
    "the", "this", "to", "was", "what", "when", "where", "who", "will", "with", "und", "the", "www",
];

/// A piece of a text.
#[derive(Clone, Debug, PartialEq)]
struct Token<'a> {
    place: u64,
    word: &'a str,
    /// An index has it: it's no stopword, and neither too short nor too long.
    indexed: bool,
}

fn tokens(text: &str, ngram: bool) -> Vec<Token<'_>> {
    let words = text.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty());
    if !ngram {
        return words.enumerate().map(|(n, word)| {
            let length = word.chars().take(LONGEST + 1).count();
            let indexed = (SHORTEST..=LONGEST).contains(&length) && !STOPWORDS.contains(&&*word.to_lowercase());
            Token { place: n as u64, word, indexed }
        }).collect();
    }
    // Every two characters that stand together, but those with a stopword in them.
    let mut out = Vec::new();
    let mut place = 0;
    for w in words {
        let ends: Vec<usize> = w.char_indices().map(|(at, _)| at).chain([w.len()]).collect();
        for n in 0..ends.len().saturating_sub(NGRAM) {
            let word = &w[ends[n]..ends[n + NGRAM]];
            let lower = word.to_lowercase();
            out.push(Token { place, word, indexed: !STOPWORDS.iter().any(|s| lower.contains(s)) });
            place += 1;
        }
        // What follows doesn't stand together with it.
        place += 1;
    }
    out
}

/// The texts of a row that the index is of, in its columns' order.
fn texts(rows: &Rows, index: usize, row: &[Value]) -> Vec<String> {
    rows.indexes[index].parts.iter().map(|(at, p)| match &row[*at] {
        Value::Bytes(b) => p.ty.charset().decode_lossy(b).into_owned(),
        _ => String::new(),
    }).collect()
}

/// A word as entries begin with it.
fn word_key(word: &str, c: Collation, out: &mut Vec<u8>) {
    let mut key = Vec::new();
    c.sort_key(&c.charset().encode(word), &mut key);
    escaped(&key, out);
    out.extend_from_slice(&[0, 0]);
}

/// So that no key is the beginning of another.
fn escaped(key: &[u8], out: &mut Vec<u8>) {
    for b in key {
        out.push(*b);
        if *b == 0 {
            out.push(0xff);
        }
    }
}

/// A row's entries in a FULLTEXT index, one for each of its words. `key` is its clustered key.
pub fn entries(rows: &Rows, index: usize, row: &[Value], key: &[u8]) -> Result<BTreeMap<Vec<u8>, Vec<u8>>> {
    let e = &rows.indexes[index];
    let suffix = &key[rows.indexes[0].span.start.len()..];
    let collation = e.parts[0].1.ty.collation;
    let mut words: BTreeMap<Vec<u8>, (String, Vec<u64>)> = BTreeMap::new();
    for (n, text) in texts(rows, index, row).iter().enumerate() {
        for t in tokens(text, rows.table.indexes[index].ngram).into_iter().filter(|t| t.indexed) {
            let mut k = e.span.start.to_vec();
            word_key(t.word, collation, &mut k);
            words.entry(k).or_insert_with(|| (t.word.to_string(), vec![])).1.push(n as u64 * COLUMN + t.place);
        }
    }
    words.into_iter().map(|(mut k, (word, places))| {
        let mut v = vec![0];
        v.extend_from_slice(&crate::rows::length(k.len())?);
        v.extend_from_slice(&(word.len() as u16).to_be_bytes());
        v.extend_from_slice(word.as_bytes());
        let mut before = 0;
        for p in places {
            number(p - before, &mut v);
            before = p;
        }
        k.extend_from_slice(suffix);
        Ok((k, v))
    }).collect()
}

/// Seven bits a byte, the last without the eighth.
fn number(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn numbers(mut b: &[u8]) -> Option<Vec<u64>> {
    let (mut out, mut before) = (Vec::new(), 0u64);
    while !b.is_empty() {
        let (mut n, mut shift) = (0u64, 0);
        loop {
            let (first, rest) = b.split_first()?;
            b = rest;
            n |= ((*first & 0x7f) as u64).checked_shl(shift)?;
            shift += 7;
            if *first < 0x80 {
                break;
            }
        }
        before = before.checked_add(n)?;
        out.push(before);
    }
    Some(out)
}

// -- what is searched for

/// `MATCH (…) AGAINST (…)`
#[derive(Clone, Debug)]
pub struct Search {
    pub table: Arc<crate::catalog::Table>,
    /// The table's first slot: the same table twice in a query is searched for each.
    pub first_slot: usize,
    pub index: usize,
    pub against: Expr,
    pub mode: MatchMode,
}

impl PartialEq for Search {
    fn eq(&self, o: &Search) -> bool {
        (self.table.id, self.first_slot, self.index, self.mode) == (o.table.id, o.first_slot, o.index, o.mode) && self.against == o.against
    }
}

/// The rows a search found, by clustered key, and their ranks. The others have rank 0.
pub struct Found {
    pub ranks: HashMap<Box<[u8]>, f32>,
    /// The highest rank first.
    pub order: Vec<Box<[u8]>>,
    _charge: Charge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sign {
    None,
    Must,
    Not,
    More,
    Less,
    /// `~`: it finds no row and counts for nothing.
    Aside,
}

#[derive(Clone, Debug, PartialEq)]
enum Term {
    Word { word: String, prefix: bool },
    /// Words with their places among each other, and whether an index has them.
    Phrase { words: Vec<(u64, String, bool)>, within: Option<u64> },
    Group(Vec<(Sign, Term)>),
    /// A stopword or a short one. It finds nothing, not even where another word would do.
    Nothing,
}

impl Term {
    fn of(text: &str, ngram: bool, prefix: bool, within: Option<u64>) -> Term {
        let all = tokens(text, ngram);
        if prefix {
            return match &all[..] {
                [one] if !ngram => Term::Word { word: one.word.into(), prefix },
                _ if ngram && text.chars().count() < NGRAM => Term::Word { word: text.into(), prefix },
                _ => Term::Phrase { words: all.iter().map(|t| (t.place, t.word.into(), t.indexed)).collect(), within },
            };
        }
        match &all[..] {
            [one] if one.indexed => Term::Word { word: one.word.into(), prefix },
            all if all.iter().all(|t| !t.indexed) => Term::Nothing,
            all => Term::Phrase { words: all.iter().map(|t| (t.place, t.word.into(), t.indexed)).collect(), within },
        }
    }

    /// The words it needs entries of.
    fn words(&self, out: &mut BTreeSet<(String, bool)>) {
        match self {
            Term::Word { word, prefix } => drop(out.insert((word.clone(), *prefix))),
            Term::Phrase { words, .. } => out.extend(words.iter().filter(|w| w.2).map(|w| (w.1.clone(), false))),
            Term::Group(list) => list.iter().filter(|(s, _)| *s != Sign::Aside).for_each(|(_, t)| t.words(out)),
            Term::Nothing => {}
        }
    }
}

/// Words and quoted phrases; any of them will do.
fn natural(text: &str, ngram: bool) -> Term {
    let mut out: Vec<(Sign, Term)> = Vec::new();
    let mut add = |t: Term| if t != Term::Nothing && !out.iter().any(|(_, o)| *o == t) { out.push((Sign::None, t)) };
    let parts: Vec<&str> = text.split('"').collect();
    for (n, part) in parts.iter().enumerate() {
        // A quote that nothing closes begins no phrase.
        if n % 2 == 1 && n + 1 < parts.len() {
            add(Term::of(part, ngram, false, None));
        } else {
            tokens(part, ngram).into_iter().filter(|t| t.indexed).for_each(|t| add(Term::Word { word: t.word.into(), prefix: false }));
        }
    }
    Term::Group(out)
}

/// `+must -not >more <less ~aside (group) word* "a phrase" @3`
struct Boolean<'a> {
    rest: &'a str,
    ngram: bool,
}

impl Boolean<'_> {
    fn unexpected(&self) -> Error {
        let what = self.rest.chars().next().map_or("$end".into(), |c| format!("'{c}'"));
        Error::new(1064, format!("syntax error, unexpected {what}"))
    }

    fn eat(&mut self, c: char) -> bool {
        let found = self.rest.strip_prefix(c);
        self.rest = found.unwrap_or(self.rest);
        found.is_some()
    }

    fn group(&mut self, depth: usize) -> Result<Term> {
        let mut out = Vec::new();
        loop {
            self.rest = self.rest.trim_start_matches(|c: char| !(c.is_alphanumeric() || "_+-><~()\"@".contains(c)));
            let sign = match self.rest.chars().next() {
                None if depth == 0 => return Ok(Term::Group(out)),
                None => return Err(self.unexpected()),
                Some(')') if depth > 0 => {
                    self.rest = &self.rest[1..];
                    return Ok(Term::Group(out));
                }
                Some('+') => Sign::Must,
                Some('-') => Sign::Not,
                Some('>') => Sign::More,
                Some('<') => Sign::Less,
                Some('~') => Sign::Aside,
                Some('@') => return Err(Error::new(1064, "syntax error, unexpected '@', expecting $end")),
                Some(_) => Sign::None,
            };
            if sign != Sign::None {
                self.rest = &self.rest[1..];
            }
            let term = self.term(depth)?;
            // A word no index has asks for nothing, unless it must be there.
            if term != Term::Nothing || sign == Sign::Must {
                out.push((sign, term));
            }
        }
    }

    fn term(&mut self, depth: usize) -> Result<Term> {
        if self.eat('(') {
            if depth == DEEPEST {
                return Err(Error::new(1064, "syntax error, too many groups in groups"));
            }
            return self.group(depth + 1);
        }
        if self.eat('"') {
            let Some((phrase, rest)) = self.rest.split_once('"') else {
                self.rest = "";
                return Err(self.unexpected());
            };
            self.rest = rest;
            let mut within = None;
            if let Some(n) = rest.trim_start().strip_prefix('@') {
                let digits = n.len() - n.trim_start_matches(|c: char| c.is_ascii_digit()).len();
                within = Some(n[..digits].parse().map_err(|_| Error::new(1064, "syntax error, unexpected '@', expecting $end"))?);
                self.rest = &n[digits..];
            }
            return Ok(Term::of(phrase, self.ngram, false, within));
        }
        let end = self.rest.find(|c: char| c.is_whitespace() || "+-><~()\"@*,".contains(c)).unwrap_or(self.rest.len());
        if end == 0 {
            return Err(self.unexpected());
        }
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        let prefix = self.eat('*');
        Ok(Term::of(word, self.ngram, prefix, None))
    }
}

// -- finding it

/// A word's rows: how often it's there, and where if a phrase asks.
struct Postings {
    /// How many entries, which for `word*` are those of several words.
    entries: usize,
    rows: HashMap<Box<[u8]>, (usize, Vec<u64>)>,
}

/// What makes a row's rank, in the order the server adds it up: the last digit of a sum depends on it.
type Ranks = HashMap<Box<[u8]>, Vec<f32>>;

/// Run a search: once for a statement.
pub fn find<'s>(s: &'s Search, cx: &'s mut Cx<'_>, block: &'s mut Block, row: &'s [Value]) -> Deep<'s, Result<Found>> {
    nested(async move {
        let against = block.value(cx, &s.against, row).await?;
        let rows = Rows::new(s.table.clone())?;
        let ngram = s.table.indexes[s.index].ngram;
        let text = value::text(&against, &s.against.ty, &cx.env.zone).map(|t| s.against.ty.charset().decode_lossy(&t).into_owned()).unwrap_or_default();
        let mut term = match s.mode {
            MatchMode::Boolean => Boolean { rest: &text, ngram }.group(0)?,
            _ => natural(&text, ngram),
        };
        let total = s.table.stats.as_ref().map_or(1, |s| s.rows).max(1);
        let mut charge = cx.charge();
        let mut ranks = ranked(&term, &rows, s.index, total, cx, &mut charge).await?;
        if s.mode == MatchMode::NaturalLanguageWithExpansion && !ranks.is_empty() {
            // Once more, with every word of the rows found.
            let best = ordered(&ranks);
            let Term::Group(list) = &mut term else { unreachable!("a natural query is a group") };
            for texts in read_texts(&rows, s.index, &best[..best.len().min(EXPANDED)], cx).await?.into_iter().flatten() {
                for text in texts {
                    for t in tokens(&text, ngram).into_iter().filter(|t| t.indexed) {
                        let collation = rows.indexes[s.index].parts[0].1.ty.collation;
                        let same = |w: &str| collation.eq(&collation.charset().encode(w), &collation.charset().encode(t.word));
                        if !list.iter().any(|(_, o)| matches!(o, Term::Word { word, .. } if same(word))) {
                            list.push((Sign::None, Term::Word { word: t.word.into(), prefix: false }));
                        }
                    }
                }
            }
            // Added up in the words' order, as the server does: the last digit of a sum depends on it.
            list.sort_by_cached_key(|(_, t)| match t {
                Term::Word { word, .. } => word.to_lowercase(),
                _ => String::new(),
            });
            ranks = ranked(&term, &rows, s.index, total, cx, &mut charge).await?;
        }
        let order = ordered(&ranks);
        let ranks = ranks.into_iter().map(|(k, r)| (k, r.iter().sum())).collect();
        Ok(Found { ranks, order, _charge: charge })
    })
}

fn ordered(ranks: &Ranks) -> Vec<Box<[u8]>> {
    let mut all: Vec<(&Box<[u8]>, f32)> = ranks.iter().map(|(k, r)| (k, r.iter().sum())).collect();
    all.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    all.into_iter().map(|(k, _)| k.clone()).collect()
}

async fn ranked(term: &Term, rows: &Rows, index: usize, total: u64, cx: &mut Cx<'_>, charge: &mut Charge) -> Result<Ranks> {
    let mut words = BTreeSet::new();
    term.words(&mut words);
    let mut known = HashMap::new();
    for (word, prefix) in words {
        let found = postings(&word, prefix, rows, index, cx, charge).await?;
        known.insert((word, prefix), found);
    }
    // A phrase with words no index has is looked for in the texts themselves.
    let mut unsure = HashSet::new();
    phrases(term, &known, &mut unsure);
    let mut known_texts = HashMap::new();
    let unsure: Vec<Box<[u8]>> = unsure.into_iter().collect();
    for some in unsure.chunks(256) {
        for (key, texts) in some.iter().zip(read_texts(rows, index, some, cx).await?) {
            let texts = texts.unwrap_or_default();
            charge.add(texts.iter().map(|t| t.len() + 48).sum())?;
            known_texts.insert(key.clone(), texts);
        }
    }
    let collation = rows.indexes[index].parts[0].1.ty.collation;
    Ok(Ranker { known, texts: known_texts, total: total as f64, ngram: rows.table.indexes[index].ngram, collation }.of(term))
}

async fn postings(word: &str, prefix: bool, rows: &Rows, index: usize, cx: &mut Cx<'_>, charge: &mut Charge) -> Result<Postings> {
    let e = &rows.indexes[index];
    let collation = e.parts[0].1.ty.collation;
    let encoded = collation.charset().encode(word);
    let mut from = e.span.start.to_vec();
    if prefix {
        // Only what every longer word begins with: a collation's further levels come after its first.
        let key = collation.weight_string(&encoded);
        let level = key.chunks(2).position(|c| c == [0, 0]).map_or(key.len(), |n| n * 2);
        escaped(&key[..level], &mut from);
    } else {
        word_key(word, collation, &mut from);
    }
    let characters = word.chars().count();
    let own = cx.tx.has_writes();
    let clustered = &rows.indexes[0].span.start;
    let mut out = Postings { entries: 0, rows: HashMap::new() };
    let mut scan = cx.tx.scan(Span::prefix(from).into(), ScanOptions::default()).map_err(from_store)?;
    loop {
        cx.killer.check()?;
        let batch = cx.killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
        if batch.is_empty() {
            return Ok(out);
        }
        let mut found: Vec<(Box<[u8]>, Bytes, Vec<u64>)> = Vec::with_capacity(batch.len());
        for (k, v) in batch.iter() {
            let (suffix, rest) = crate::rows::split(k, v)?;
            let damaged = || Error::new(1712, format!("Index {} is corrupted", rows.table.indexes[index].name));
            let (length, rest) = rest.split_at_checked(2).ok_or_else(damaged)?;
            let (its, places) = rest.split_at_checked(u16::from_be_bytes([length[0], length[1]]) as usize).ok_or_else(damaged)?;
            if prefix {
                let its = std::str::from_utf8(its).map_err(|_| damaged())?;
                let first: String = its.chars().take(characters).collect();
                if !collation.eq(&collation.charset().encode(&first), &encoded) {
                    continue;
                }
            }
            found.push(([clustered, suffix].concat().into(), Bytes::copy_from_slice(k), numbers(places).ok_or_else(damaged)?));
        }
        if own {
            // Entries of rows this transaction changed itself are still there: they count no more.
            let keys: Vec<Bytes> = found.iter().map(|(key, ..)| Bytes::copy_from_slice(key)).collect();
            let stored = cx.killer.guard(std::pin::pin!(cx.tx.multi_get(&keys))).await?.map_err(from_store)?;
            let mut kept = Vec::with_capacity(found.len());
            for (f, row) in found.into_iter().zip(stored) {
                if let Some(row) = row {
                    if entries(rows, index, &decoded(rows, index, &row)?, &f.0)?.contains_key(&f.1[..]) {
                        kept.push(f);
                    }
                }
            }
            found = kept;
        }
        for (key, _, places) in found {
            charge.add(key.len() + places.len() * 8 + 80)?;
            out.entries += 1;
            // Of several words that begin so, a row's first counts.
            out.rows.entry(key).or_insert((places.len(), places));
        }
    }
}

/// A stored row with the index's columns filled.
fn decoded(rows: &Rows, index: usize, stored: &Bytes) -> Result<Row> {
    let mut columns: Vec<usize> = rows.indexes[index].parts.iter().map(|(at, _)| *at).collect();
    columns.sort_unstable();
    let mut row = vec![Value::Null; rows.types.len()];
    rows.decode(stored, &columns, &mut row)?;
    Ok(row)
}

/// The indexed texts of rows; `None` of one that isn't there.
async fn read_texts(rows: &Rows, index: usize, keys: &[Box<[u8]>], cx: &mut Cx<'_>) -> Result<Vec<Option<Vec<String>>>> {
    let keys: Vec<Bytes> = keys.iter().map(|k| Bytes::copy_from_slice(k)).collect();
    let stored = cx.killer.guard(std::pin::pin!(cx.tx.multi_get(&keys))).await?.map_err(from_store)?;
    stored.into_iter().map(|s| s.map(|s| Ok(texts(rows, index, &decoded(rows, index, &s)?))).transpose()).collect()
}

/// The rows that have all indexed words of a phrase with others in it.
fn phrases(t: &Term, known: &HashMap<(String, bool), Postings>, out: &mut HashSet<Box<[u8]>>) {
    match t {
        Term::Group(list) => list.iter().for_each(|(_, t)| phrases(t, known, out)),
        Term::Phrase { words, .. } if words.iter().any(|w| !w.2) => out.extend(having_all(words, known)),
        _ => {}
    }
}

fn having_all(words: &[(u64, String, bool)], known: &HashMap<(String, bool), Postings>) -> Vec<Box<[u8]>> {
    let mut lists: Vec<&Postings> = words.iter().filter(|w| w.2).filter_map(|w| known.get(&(w.1.clone(), false))).collect();
    lists.sort_by_key(|p| p.rows.len());
    let Some((first, rest)) = lists.split_first() else { return vec![] };
    first.rows.keys().filter(|k| rest.iter().all(|p| p.rows.contains_key(*k))).cloned().collect()
}

struct Ranker {
    known: HashMap<(String, bool), Postings>,
    texts: HashMap<Box<[u8]>, Vec<String>>,
    total: f64,
    ngram: bool,
    collation: Collation,
}

impl Ranker {
    fn of(&self, t: &Term) -> Ranks {
        match t {
            Term::Nothing => Ranks::new(),
            Term::Word { word, prefix } => self.word(word, *prefix),
            Term::Phrase { words, within } => {
                let mut out = Ranks::new();
                let indexed: Vec<&(u64, String, bool)> = words.iter().filter(|w| w.2).collect();
                for key in having_all(words, &self.known) {
                    if self.is_there(&key, words, *within) {
                        let mut seen = HashSet::new();
                        let rank = indexed.iter().filter(|w| seen.insert(&w.1)).map(|w| self.rank(&w.1, false, &key)).collect();
                        out.insert(key, rank);
                    }
                }
                out
            }
            Term::Group(list) => self.group(list),
        }
    }

    fn word(&self, word: &str, prefix: bool) -> Ranks {
        let Some(p) = self.known.get(&(word.to_string(), prefix)) else { return Ranks::new() };
        p.rows.keys().map(|k| (k.clone(), vec![self.rank(word, prefix, k)])).collect()
    }

    fn rank(&self, word: &str, prefix: bool, key: &[u8]) -> f32 {
        let Some(p) = self.known.get(&(word.to_string(), prefix)) else { return 0.0 };
        let Some((often, _)) = p.rows.get(key) else { return 0.0 };
        // A word that every row has says next to nothing, and still finds them.
        let rare = if p.entries as f64 >= self.total { 1.0001 } else { self.total / p.entries as f64 };
        (*often as f64 * rare.log10().powi(2)) as f32
    }

    fn group(&self, list: &[(Sign, Term)]) -> Ranks {
        let of = |wanted: fn(Sign) -> bool| list.iter().filter(move |(s, _)| wanted(*s)).map(|(s, t)| (*s, self.of(t)));
        let mut must = of(|s| s == Sign::Must);
        let mut out = match must.next() {
            None => {
                let mut out = Ranks::new();
                for (sign, found) in of(|s| matches!(s, Sign::None | Sign::More | Sign::Less)) {
                    for (k, r) in found {
                        add(out.entry(k).or_default(), &r, sign);
                    }
                }
                out
            }
            Some((_, mut out)) => {
                for (_, found) in must {
                    out.retain(|k, r| found.get(k).map(|more| add(r, more, Sign::Must)).is_some());
                }
                for (sign, found) in of(|s| matches!(s, Sign::None | Sign::More | Sign::Less)) {
                    for (k, r) in &mut out {
                        if let Some(more) = found.get(k) {
                            add(r, more, sign);
                        }
                    }
                }
                out
            }
        };
        for (_, found) in of(|s| s == Sign::Not) {
            out.retain(|k, _| !found.contains_key(k));
        }
        out
    }

    fn is_there(&self, key: &[u8], words: &[(u64, String, bool)], within: Option<u64>) -> bool {
        if let Some(n) = within {
            return self.is_near(key, words, n);
        }
        if words.iter().all(|w| w.2) {
            let places = |w: &str| self.known.get(&(w.to_string(), false)).and_then(|p| p.rows.get(key)).map_or(&[][..], |(_, p)| p);
            let (first, rest) = words.split_first().expect("a phrase has words");
            return places(&first.1).iter().any(|p| rest.iter().all(|w| places(&w.1).binary_search(&(p + w.0 - first.0)).is_ok()));
        }
        let encode = |w: &str| self.collation.charset().encode(w);
        self.texts.get(key).is_some_and(|texts| texts.iter().any(|t| {
            let all = tokens(t, self.ngram);
            all.windows(words.len()).any(|some| {
                some.iter().zip(words).all(|(a, b)| a.place - some[0].place == b.0 - words[0].0 && self.collation.eq(&encode(a.word), &encode(&b.1)))
            })
        }))
    }

    /// All words of `"a b" @n` in one column, among so many words from the first of them to the last.
    fn is_near(&self, key: &[u8], words: &[(u64, String, bool)], within: u64) -> bool {
        let lists: Vec<&[u64]> = words.iter().filter(|w| w.2)
            .filter_map(|w| self.known.get(&(w.1.clone(), false))?.rows.get(key).map(|(_, p)| &p[..])).collect();
        let mut all: Vec<(u64, usize)> = lists.iter().enumerate().flat_map(|(n, l)| l.iter().map(move |p| (*p, n))).collect();
        all.sort_unstable();
        // From each word on, the nearest of every other.
        let (mut counts, mut missing, mut from) = (vec![0usize; lists.len()], lists.len(), 0);
        for (last, n) in &all {
            missing -= (counts[*n] == 0) as usize;
            counts[*n] += 1;
            while missing == 0 {
                if last - all[from].0 < within {
                    return true;
                }
                let gone = all[from].1;
                counts[gone] -= 1;
                missing += (counts[gone] == 0) as usize;
                from += 1;
            }
        }
        false
    }
}

fn add(to: &mut Vec<f32>, more: &[f32], sign: Sign) {
    match sign {
        Sign::More => to.push(1.0),
        Sign::Less => to.push(-1.0),
        _ => {}
    }
    to.extend(more);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_mean_what_the_manual_says() {
        let word = |w: &str| Term::Word { word: w.into(), prefix: false };
        let of = |q: &str| Boolean { rest: q, ngram: false }.group(0).map_err(|e| e.message);
        assert_eq!(of("+apple -(pie* the) ~x"), Ok(Term::Group(vec![
            (Sign::Must, word("apple")),
            (Sign::Not, Term::Group(vec![(Sign::None, Term::Word { word: "pie".into(), prefix: true })])),
        ])));
        assert_eq!(of("+the dog"), Ok(Term::Group(vec![(Sign::Must, Term::Nothing), (Sign::None, word("dog"))])));
        for (q, e) in [("+", "$end"), ("(one", "$end"), ("+-one", "'-'"), ("\"one", "$end"), ("one)", "')'")] {
            assert_eq!(of(q), Err(format!("syntax error, unexpected {e}")), "{q}");
        }
        assert_eq!(of("\"quick fox\" @8"), Ok(Term::Group(vec![(Sign::None, Term::Phrase { words: vec![(0, "quick".into(), true), (1, "fox".into(), true)], within: Some(8) })])));
        assert!(of(&"(".repeat(100_000)).is_err());
        let places: Vec<u64> = vec![0, 3, 200, COLUMN, COLUMN + 70_000];
        let mut b = Vec::new();
        places.iter().fold(0, |before, p| { number(p - before, &mut b); *p });
        assert_eq!(numbers(&b), Some(places));
        let two: Vec<&str> = tokens("MySQL tx", true).iter().filter(|t| t.indexed).map(|t| t.word).collect();
        assert_eq!(two, ["My", "yS", "SQ", "QL", "tx"]);
    }
}
