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

use crate::api::Killer;
use crate::error::from_store;
use crate::exec::work::{Budget, Charge};
use crate::exec::{Block, Cx};
use crate::plan::Expr;
use crate::rows::Rows;
use crate::walk::{Deep, nested};
use bytes::Bytes;
use kv_store::{ScanOptions, Span, Tx};
use mysql_parser::ast::MatchMode;
use mysql_types::{Collation, Error, Result, Row, Value, value};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::iter::Peekable;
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
/// A row's words that take more are found in several rounds, each a part of them: a text of short words
/// takes twenty times itself when all are kept at once.
const ROUND: usize = 32 << 20;
const MOST_ROUNDS: usize = 256;
/// So many words, and others have their turn.
const TURN: usize = 4096;
/// What a word, a row's key or a place of a query takes beside its bytes, about.
const EACH: usize = 96;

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

fn tokens(text: &str, ngram: bool) -> Tokens<'_> {
    Tokens { rest: text, word: "", place: 0, ngram, lower: String::new() }
}

/// The pieces of a text, one after the other: together they may be many times as large.
struct Tokens<'a> {
    rest: &'a str,
    /// What is left of the word before `rest`, of which ngrams are made.
    word: &'a str,
    place: u64,
    ngram: bool,
    lower: String,
}

impl<'a> Tokens<'a> {
    fn next_word(&mut self) -> Option<&'a str> {
        let is = |c: char| c.is_alphanumeric() || c == '_';
        let from = &self.rest[self.rest.find(is)?..];
        let (word, rest) = from.split_at(from.find(|c| !is(c)).unwrap_or(from.len()));
        self.rest = rest;
        Some(word)
    }

    fn lower(&mut self, word: &str) -> &str {
        self.lower.clear();
        self.lower.extend(word.chars().flat_map(char::to_lowercase));
        &self.lower
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        if !self.ngram {
            let word = self.next_word()?;
            let place = self.place;
            self.place += 1;
            let length = word.chars().take(LONGEST + 1).count();
            // (None of the list is longer than five.)
            let indexed = (SHORTEST..=LONGEST).contains(&length) && (length > 5 || !STOPWORDS.contains(&self.lower(word)));
            return Some(Token { place, word, indexed });
        }
        // Every two characters that stand together, but those with a stopword in them.
        loop {
            if self.word.is_empty() {
                self.word = self.next_word()?;
            }
            let place = self.place;
            self.place += 1;
            let mut ends = self.word.char_indices().map(|(at, c)| at + c.len_utf8());
            let (one, both) = (ends.next(), ends.nth(NGRAM - 2));
            let (Some(one), Some(both)) = (one, both) else {
                // What follows doesn't stand together with it.
                self.word = "";
                continue;
            };
            let word = &self.word[..both];
            self.word = &self.word[one..];
            let lower = self.lower(word);
            return Some(Token { place, word, indexed: !STOPWORDS.iter().any(|s| lower.contains(s)) });
        }
    }
}

/// What a search or a row's words cost: counted, and over when the statement is killed.
pub struct Care<'a> {
    budget: Arc<Budget>,
    killer: &'a Killer,
    since: usize,
}

impl<'a> Care<'a> {
    pub fn new(budget: Arc<Budget>, killer: &'a Killer) -> Care<'a> {
        Care { budget, killer, since: 0 }
    }

    /// One more of many.
    async fn step(&mut self) -> Result<()> {
        self.since += 1;
        if self.since >= TURN {
            self.since = 0;
            self.killer.check()?;
            tokio::task::yield_now().await;
        }
        Ok(())
    }
}

/// The texts of a row that the index is of, in its columns' order.
fn texts<'r>(rows: &'r Rows, index: usize, row: &'r [Value]) -> impl Iterator<Item = Cow<'r, str>> {
    rows.indexes[index].parts.iter().map(|(at, p)| match &row[*at] {
        Value::Bytes(b) => p.ty.charset().decode_lossy(b),
        _ => "".into(),
    })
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

/// A row's entries in a FULLTEXT index, or a part of them.
type Entries = BTreeMap<Vec<u8>, Vec<u8>>;

/// Of `of` parts of a row's words the one with number `part`.
#[derive(Clone, Copy)]
struct Part {
    part: usize,
    of: usize,
}

/// One entry for each word; if they take more than a round may, how much of the row was read. `key` is the row's clustered key.
async fn entries(rows: &Rows, index: usize, row: &[Value], key: &[u8], part: Part, care: &mut Care<'_>, charge: &mut Charge) -> Result<Result<Entries, usize>> {
    let e = &rows.indexes[index];
    let suffix = &key[rows.indexes[0].span.start.len()..];
    let collation = e.parts[0].1.ty.collation;
    let ngram = rows.table.indexes[index].ngram;
    // Its value, and the last place in it.
    let mut words: BTreeMap<Vec<u8>, (Vec<u8>, u64)> = BTreeMap::new();
    let mut k = e.span.start.to_vec();
    let mut read = 0;
    for (n, text) in texts(rows, index, row).enumerate() {
        let mut all = tokens(&text, ngram);
        while let Some(t) = all.next() {
            care.step().await?;
            if !t.indexed {
                continue;
            }
            k.truncate(e.span.start.len());
            word_key(t.word, collation, &mut k);
            if part.of > 1 {
                let mut h = DefaultHasher::new();
                k.hash(&mut h);
                if h.finish() as usize % part.of != part.part {
                    continue;
                }
            }
            let length = k.len();
            k.extend_from_slice(suffix);
            let place = n as u64 * COLUMN + t.place;
            if let Some((v, before)) = words.get_mut(&k) {
                let had = v.capacity();
                number(place - *before, v);
                *before = place;
                charge.add(v.capacity() - had)?;
                continue;
            }
            let mut v = Vec::with_capacity(t.word.len() + 16);
            v.push(0);
            v.extend_from_slice(&crate::rows::length(length)?);
            v.extend_from_slice(&(t.word.len() as u16).to_be_bytes());
            v.extend_from_slice(t.word.as_bytes());
            number(place, &mut v);
            let room = charge.add(k.len() + v.capacity() + EACH);
            if (room.is_err() || charge.bytes() > ROUND) && part.of < MOST_ROUNDS {
                return Ok(Err(read + text.len() - all.rest.len()));
            }
            room?;
            words.insert(k.clone(), (v, place));
        }
        read += text.len();
    }
    Ok(Ok(words.into_iter().map(|(k, (v, _))| (k, v)).collect()))
}

/// A row's words in a FULLTEXT index: those of `old` go, those of `new` come. Its own lock is all they
/// need: no other row has them.
pub async fn change(tx: &Tx, rows: &Rows, index: usize, old: Option<&[Value]>, new: Option<&[Value]>, key: &[u8], care: &mut Care<'_>) -> Result<()> {
    let length = |row: &[Value]| rows.indexes[index].parts.iter().map(|(at, _)| row[*at].as_bytes().map_or(0, |b| b.len())).sum::<usize>();
    let whole: usize = [old, new].into_iter().flatten().map(length).sum();
    let mut round = Part { part: 0, of: 1 };
    while round.part < round.of {
        let mut charge = Charge::new(&care.budget);
        let mut its = [Entries::new(), Entries::new()];
        let (mut read, mut all) = (0, true);
        for (row, its) in [old, new].into_iter().zip(&mut its) {
            let Some(row) = row.filter(|_| all) else { continue };
            match entries(rows, index, row, key, round, care, &mut charge).await? {
                Ok(e) => {
                    *its = e;
                    read += length(row);
                }
                Err(some) => {
                    read += some;
                    all = false;
                }
            }
        }
        if !all {
            // Smaller parts, from the first on: what was written of them already is written once more.
            let more = whole as f64 / read.max(1) as f64 * 1.3;
            round = Part { part: 0, of: ((round.of as f64 * more) as usize).clamp(round.of + 1, MOST_ROUNDS) };
            continue;
        }
        let [mut before, after] = its;
        for (k, v) in after {
            care.step().await?;
            if before.remove(&k).as_ref() != Some(&v) {
                tx.load(k.into(), Some(v.into())).await.map_err(from_store)?;
            }
        }
        for k in before.into_keys() {
            care.step().await?;
            tx.load(k.into(), None).await.map_err(from_store)?;
        }
        round.part += 1;
    }
    Ok(())
}

/// Whether a row has the word of an entry, the one with the key `entry`.
async fn has_word(rows: &Rows, index: usize, row: &[Value], entry: &[u8], care: &mut Care<'_>) -> Result<bool> {
    let e = &rows.indexes[index];
    let mut k = Vec::new();
    for text in texts(rows, index, row) {
        for t in tokens(&text, rows.table.indexes[index].ngram) {
            care.step().await?;
            if t.indexed {
                k.clear();
                word_key(t.word, e.parts[0].1.ty.collation, &mut k);
                if entry[e.span.start.len()..].starts_with(&k) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Seven bits a byte, the last without the eighth.
fn number(mut n: u64, out: &mut Vec<u8>) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

/// What [`number`] wrote, each from the one before: as far as it can be read.
#[derive(Clone)]
struct Places<'a>(&'a [u8], u64);

impl Iterator for Places<'_> {
    type Item = u64;

    fn next(&mut self) -> Option<u64> {
        let (mut n, mut shift) = (0u64, 0);
        loop {
            let (first, rest) = self.0.split_first()?;
            self.0 = rest;
            n |= ((*first & 0x7f) as u64).checked_shl(shift)?;
            shift += 7;
            if *first < 0x80 {
                break;
            }
        }
        self.1 = self.1.checked_add(n)?;
        Some(self.1)
    }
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Sign {
    None,
    Must,
    Not,
    More,
    Less,
    /// `~`: it finds no row and counts for nothing.
    Aside,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Term {
    Word { word: String, prefix: bool },
    /// Words with their places among each other, and whether an index has them.
    Phrase { words: Vec<(u64, String, bool)>, within: Option<u64> },
    Group(Vec<(Sign, Term)>),
    /// A stopword or a short one. It finds nothing, not even where another word would do.
    Nothing,
}

impl Term {
    fn of(text: &str, ngram: bool, prefix: bool, within: Option<u64>, room: &mut Charge) -> Result<Term> {
        let mut all = Vec::new();
        for t in tokens(text, ngram) {
            // (Once as it is asked for, once as it is looked up.)
            room.add(2 * (t.word.len() + EACH))?;
            all.push((t.place, t.word.to_string(), t.indexed));
        }
        Ok(match &mut all[..] {
            [one] if prefix && !ngram || !prefix && one.2 => Term::Word { word: std::mem::take(&mut one.1), prefix },
            _ if prefix && ngram && text.chars().count() < NGRAM => Term::Word { word: text.into(), prefix },
            some if !prefix && some.iter().all(|t| !t.2) => Term::Nothing,
            _ => Term::Phrase { words: all, within },
        })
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
fn natural(text: &str, ngram: bool, room: &mut Charge) -> Result<Term> {
    let mut out: Vec<(Sign, Term)> = Vec::new();
    let mut seen = HashSet::new();
    let parts: Vec<&str> = text.split('"').collect();
    room.add(size_of_val(&parts[..]))?;
    let mut add = |t: Term| if t != Term::Nothing && seen.insert(t.clone()) { out.push((Sign::None, t)) };
    for (n, part) in parts.iter().enumerate() {
        // A quote that nothing closes begins no phrase.
        if n % 2 == 1 && n + 1 < parts.len() {
            add(Term::of(part, ngram, false, None, room)?);
        } else {
            for t in tokens(part, ngram).filter(|t| t.indexed) {
                room.add(3 * (t.word.len() + EACH))?;
                add(Term::Word { word: t.word.into(), prefix: false });
            }
        }
    }
    Ok(Term::Group(out))
}

/// `+must -not >more <less ~aside (group) word* "a phrase" @3`
struct Boolean<'a> {
    rest: &'a str,
    ngram: bool,
    room: &'a mut Charge,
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
            self.room.add(size_of::<(Sign, Term)>())?;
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
            return Term::of(phrase, self.ngram, false, within, self.room);
        }
        let end = self.rest.find(|c: char| c.is_whitespace() || "+-><~()\"@*,".contains(c)).unwrap_or(self.rest.len());
        if end == 0 {
            return Err(self.unexpected());
        }
        let (word, rest) = self.rest.split_at(end);
        self.rest = rest;
        let prefix = self.eat('*');
        Term::of(word, self.ngram, prefix, None, self.room)
    }
}

// -- finding it

/// A clustered key.
type Key = Box<[u8]>;

/// A word's rows: how often it's there, and where, as the index has it.
struct Postings {
    /// How many entries, which for `word*` are those of several words.
    entries: usize,
    rows: HashMap<Key, (usize, Box<[u8]>)>,
}

/// What makes the rank of each row found, in the order the server adds it up: the last digit of a sum
/// depends on it.
struct Ranks {
    rows: HashMap<Key, Vec<f32>>,
    charge: Charge,
}

impl Ranks {
    fn new(budget: &Arc<Budget>) -> Ranks {
        Ranks { rows: HashMap::new(), charge: Charge::new(budget) }
    }

    fn add(&mut self, key: &[u8], more: &[f32], sign: Sign) -> Result<()> {
        self.charge.add(size_of_val(more) + 4)?;
        let to = match self.rows.get_mut(key) {
            Some(to) => to,
            None => {
                self.charge.add(key.len() + EACH)?;
                self.rows.entry(key.into()).or_default()
            }
        };
        match sign {
            Sign::More => to.push(1.0),
            Sign::Less => to.push(-1.0),
            _ => {}
        }
        to.extend(more);
        Ok(())
    }

    /// The highest first.
    fn ordered(&mut self) -> Result<Vec<Key>> {
        self.charge.add(self.rows.keys().map(|k| 2 * k.len() + EACH).sum())?;
        let mut all: Vec<(&Key, f32)> = self.rows.iter().map(|(k, r)| (k, r.iter().sum())).collect();
        all.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        Ok(all.into_iter().map(|(k, _)| k.clone()).collect())
    }
}

/// Run a search: once for a statement.
pub fn find<'s>(s: &'s Search, cx: &'s mut Cx<'_>, block: &'s mut Block, row: &'s [Value]) -> Deep<'s, Result<Found>> {
    nested(async move {
        let against = block.value(cx, &s.against, row).await?;
        let rows = Rows::new(s.table.clone())?;
        let ngram = s.table.indexes[s.index].ngram;
        let text = value::text(&against, &s.against.ty, &cx.env.zone).map(|t| s.against.ty.charset().decode_lossy(&t).into_owned()).unwrap_or_default();
        // The query's own words.
        let mut room = cx.charge();
        let term = match s.mode {
            MatchMode::Boolean => Boolean { rest: &text, ngram, room: &mut room }.group(0)?,
            _ => natural(&text, ngram, &mut room)?,
        };
        let care = Care::new(cx.budget.clone(), cx.killer);
        let mut finder = Finder { rows: &rows, index: s.index, total: s.table.stats.as_ref().map_or(1, |s| s.rows).max(1) as f64, cx, care, known: HashMap::new(), kept: room };
        let mut ranks = finder.ranks(&term).await?;
        if s.mode == MatchMode::NaturalLanguageWithExpansion && !ranks.rows.is_empty() {
            let best = ranks.ordered()?;
            drop(ranks);
            let term = finder.expanded(term, &best[..best.len().min(EXPANDED)]).await?;
            ranks = finder.ranks(&term).await?;
        }
        let order = ranks.ordered()?;
        Ok(Found { ranks: ranks.rows.into_iter().map(|(k, r)| (k, r.iter().sum())).collect(), order, _charge: ranks.charge })
    })
}

struct Finder<'f, 'c> {
    rows: &'f Rows,
    index: usize,
    /// How many rows the table has.
    total: f64,
    cx: &'f mut Cx<'c>,
    care: Care<'f>,
    known: HashMap<(String, bool), Postings>,
    /// For the words and their postings.
    kept: Charge,
}

impl Finder<'_, '_> {
    fn collation(&self) -> Collation {
        self.rows.indexes[self.index].parts[0].1.ty.collation
    }

    fn sort_key(&self, word: &str) -> Vec<u8> {
        let (c, mut key) = (self.collation(), Vec::new());
        c.sort_key(&c.charset().encode(word), &mut key);
        key
    }

    async fn ranks(&mut self, term: &Term) -> Result<Ranks> {
        let mut words = BTreeSet::new();
        term.words(&mut words);
        for (word, prefix) in words {
            if !self.known.contains_key(&(word.clone(), prefix)) {
                let found = self.postings(&word, prefix).await?;
                self.known.insert((word, prefix), found);
            }
        }
        self.of(term).await
    }

    /// The query once more, with every word of the rows it found.
    async fn expanded(&mut self, term: Term, best: &[Key]) -> Result<Term> {
        let Term::Group(mut list) = term else { unreachable!("a natural query is a group") };
        let mut seen: HashSet<Vec<u8>> = list.iter().filter_map(|(_, t)| match t {
            Term::Word { word, .. } => Some(self.sort_key(word)),
            _ => None,
        }).collect();
        let ngram = self.rows.table.indexes[self.index].ngram;
        let mut all = Few::of(best);
        while let Some(some) = all.next(self.rows, self.index, self.cx).await? {
            for (_, row) in some {
                for text in texts(self.rows, self.index, &row) {
                    for t in tokens(&text, ngram).filter(|t| t.indexed) {
                        self.care.step().await?;
                        let key = self.sort_key(t.word);
                        if !seen.contains(&key) {
                            self.kept.add(key.len() + 3 * (t.word.len() + EACH))?;
                            seen.insert(key);
                            list.push((Sign::None, Term::Word { word: t.word.into(), prefix: false }));
                        }
                    }
                }
            }
        }
        // Added up in the words' order, as the server does: the last digit of a sum depends on it.
        list.sort_by_cached_key(|(_, t)| match t {
            Term::Word { word, .. } => word.to_lowercase(),
            _ => String::new(),
        });
        Ok(Term::Group(list))
    }

    async fn postings(&mut self, word: &str, prefix: bool) -> Result<Postings> {
        let (rows, index) = (self.rows, self.index);
        let e = &rows.indexes[index];
        let collation = self.collation();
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
        let (tx, killer) = (self.cx.tx, self.cx.killer);
        let own = tx.has_writes();
        let clustered = &rows.indexes[0].span.start;
        let mut out = Postings { entries: 0, rows: HashMap::new() };
        let mut entries: Vec<Key> = Vec::new();
        let mut scan = tx.scan(Span::prefix(from).into(), ScanOptions::default()).map_err(from_store)?;
        loop {
            killer.check()?;
            let batch = killer.guard(std::pin::pin!(scan.next_batch())).await?.map_err(from_store)?;
            if batch.is_empty() {
                return Ok(out);
            }
            // The row, how often the word is in it, and its places.
            type Found = (Key, (usize, Box<[u8]>));
            let mut found: Vec<Found> = Vec::with_capacity(batch.len());
            for (k, v) in batch.iter() {
                self.care.step().await?;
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
                let often = places.iter().filter(|b| **b < 0x80).count();
                self.kept.add(k.len() + places.len() + EACH)?;
                found.push(([clustered, suffix].concat().into(), (often, places.into())));
                if own {
                    entries.push(k.into());
                }
            }
            if own {
                // Entries of rows this transaction changed itself are still there: they count no more.
                let keys: Vec<Key> = found.iter().map(|f| f.0.clone()).collect();
                let mut kept = vec![false; found.len()];
                let mut all = Few::of(&keys);
                while let Some(some) = all.next(rows, index, self.cx).await? {
                    for (at, row) in some {
                        kept[at] = has_word(rows, index, &row, &entries[at], &mut self.care).await?;
                    }
                }
                let mut kept = kept.into_iter();
                found.retain(|_| kept.next() == Some(true));
                entries.clear();
            }
            out.entries += found.len();
            for (key, places) in found {
                // Of several words that begin so, a row's first counts.
                out.rows.entry(key).or_insert(places);
            }
        }
    }

    fn of<'s>(&'s mut self, t: &'s Term) -> Deep<'s, Result<Ranks>> {
        nested(async move {
            match t {
                Term::Nothing => Ok(self.nothing()),
                Term::Word { word, prefix } => {
                    let mut out = self.nothing();
                    let Some(p) = self.known.get(&(word.clone(), *prefix)) else { return Ok(out) };
                    for (key, (often, _)) in &p.rows {
                        self.care.step().await?;
                        out.add(key, &[p.rank(*often, self.total)], Sign::None)?;
                    }
                    Ok(out)
                }
                Term::Phrase { words, within } => self.phrase(words, *within).await,
                Term::Group(list) => self.group(list).await,
            }
        })
    }

    fn nothing(&self) -> Ranks {
        Ranks::new(&self.care.budget)
    }

    async fn group(&mut self, list: &[(Sign, Term)]) -> Result<Ranks> {
        let mut out = None;
        for (_, t) in list.iter().filter(|(s, _)| *s == Sign::Must) {
            let mut found = self.of(t).await?;
            if let Some(before) = &out {
                let before: &Ranks = before;
                let mut both = self.nothing();
                for (k, r) in &before.rows {
                    self.care.step().await?;
                    if let Some(more) = found.rows.get(k) {
                        both.add(k, r, Sign::None)?;
                        both.add(k, more, Sign::None)?;
                    }
                }
                found = both;
            }
            out = Some(found);
        }
        // Where some words must be there, the others only add to a row's rank.
        let (must, mut out) = (out.is_some(), out.unwrap_or_else(|| self.nothing()));
        for (sign, t) in list.iter().filter(|(s, _)| matches!(s, Sign::None | Sign::More | Sign::Less)) {
            for (k, more) in &self.of(t).await?.rows {
                self.care.step().await?;
                if !must || out.rows.contains_key(k) {
                    out.add(k, more, *sign)?;
                }
            }
        }
        for (_, t) in list.iter().filter(|(s, _)| *s == Sign::Not) {
            let found = self.of(t).await?;
            out.rows.retain(|k, _| !found.rows.contains_key(k));
        }
        Ok(out)
    }

    /// The rows that have all indexed words of a phrase, and them where it says.
    async fn phrase(&mut self, words: &[(u64, String, bool)], within: Option<u64>) -> Result<Ranks> {
        let mut out = self.nothing();
        let mut seen = HashSet::new();
        let indexed: Vec<&str> = words.iter().filter(|w| w.2).map(|w| &*w.1).filter(|w| seen.insert(*w)).collect();
        // The place of each word's list among them.
        let of: Vec<(u64, usize)> = words.iter().filter(|w| w.2).map(|w| (w.0, indexed.iter().position(|i| *i == w.1).expect("one of them"))).collect();
        let lists: Vec<&Postings> = indexed.iter().filter_map(|w| self.known.get(&(w.to_string(), false))).collect();
        let Some(fewest) = lists.iter().min_by_key(|p| p.rows.len()).filter(|_| lists.len() == indexed.len()) else { return Ok(out) };
        // One with words no index has is looked for in the texts themselves.
        let whole = words.iter().all(|w| w.2) || within.is_some();
        let (mut unsure, mut room) = (Vec::new(), Charge::new(&self.care.budget));
        for key in fewest.rows.keys() {
            self.care.step().await?;
            if !lists.iter().all(|p| p.rows.contains_key(key)) {
                continue;
            }
            if !whole {
                room.add(key.len() + EACH)?;
                unsure.push(key.clone());
                continue;
            }
            let places: Vec<(u64, Places)> = of.iter().map(|(at, n)| (*at, Places(&lists[*n].rows[key].1, 0))).collect();
            let there = match within {
                Some(n) => is_near(places, n, &mut self.care).await?,
                None => is_there(places, &mut self.care).await?,
            };
            if there {
                out.add(key, &ranks_of(&lists, key, self.total), Sign::None)?;
            }
        }
        if unsure.is_empty() {
            return Ok(out);
        }
        let keys: Vec<(u64, Vec<u8>)> = words.iter().map(|w| (w.0 - words[0].0, self.sort_key(&w.1))).collect();
        let ngram = self.rows.table.indexes[self.index].ngram;
        let mut all = Few::of(&unsure);
        while let Some(some) = all.next(self.rows, self.index, self.cx).await? {
            for (at, row) in some {
                let key = &unsure[at];
                if has_phrase(texts(self.rows, self.index, &row), ngram, &keys, self.collation(), &mut self.care).await? {
                    out.add(key, &ranks_of(&lists, key, self.total), Sign::None)?;
                }
            }
        }
        Ok(out)
    }
}

impl Postings {
    fn rank(&self, often: usize, total: f64) -> f32 {
        // A word that every row has says next to nothing, and still finds them.
        let rare = if self.entries as f64 >= total { 1.0001 } else { total / self.entries as f64 };
        (often as f64 * rare.log10().powi(2)) as f32
    }
}

fn ranks_of(lists: &[&Postings], key: &[u8], total: f64) -> Vec<f32> {
    lists.iter().map(|p| p.rank(p.rows[key].0, total)).collect()
}

/// Whether the words stand together as in the phrase. Each comes with its place in that.
async fn is_there(mut lists: Vec<(u64, Places<'_>)>, care: &mut Care<'_>) -> Result<bool> {
    let (first, mut rest) = (lists.remove(0), lists.into_iter().map(|(at, l)| (at, l.peekable())).collect::<Vec<(u64, Peekable<Places>)>>());
    for p in first.1 {
        let mut all = true;
        for (at, list) in &mut rest {
            let wanted = p + *at - first.0;
            while list.next_if(|q| *q < wanted).is_some() {
                care.step().await?;
            }
            all = list.peek() == Some(&wanted);
            if !all {
                break;
            }
        }
        if all {
            return Ok(true);
        }
        care.step().await?;
    }
    Ok(false)
}

/// Whether all words of `"a b" @n` are in one column, among so many words from the first of them to the
/// last.
async fn is_near(mut lists: Vec<(u64, Places<'_>)>, within: u64, care: &mut Care<'_>) -> Result<bool> {
    // The next place of each word, and the last one met.
    let mut next: BinaryHeap<Reverse<(u64, usize)>> = lists.iter_mut().enumerate().filter_map(|(n, (_, l))| l.next().map(|p| Reverse((p, n)))).collect();
    let (mut last, mut met) = (vec![None; lists.len()], BTreeSet::new());
    while let Some(Reverse((p, n))) = next.pop() {
        care.step().await?;
        if let Some(before) = last[n].replace(p) {
            met.remove(&(before, n));
        }
        met.insert((p, n));
        if met.len() == lists.len() && met.first().is_some_and(|(first, _)| p - first < within) {
            return Ok(true);
        }
        if let Some(p) = lists[n].1.next() {
            next.push(Reverse((p, n)));
        }
    }
    Ok(false)
}

/// Whether one of the texts has the words, by their sort keys, in these places from the first on.
async fn has_phrase(texts: impl Iterator<Item = Cow<'_, str>>, ngram: bool, words: &[(u64, Vec<u8>)], c: Collation, care: &mut Care<'_>) -> Result<bool> {
    for text in texts {
        let mut last: VecDeque<(u64, Vec<u8>)> = VecDeque::with_capacity(words.len());
        for t in tokens(&text, ngram) {
            care.step().await?;
            let mut key = if last.len() == words.len() { last.pop_front().map(|(_, k)| k).unwrap_or_default() } else { Vec::new() };
            key.clear();
            c.sort_key(&c.charset().encode(t.word), &mut key);
            last.push_back((t.place, key));
            if last.len() == words.len() && last.iter().zip(words).all(|(a, b)| a.0 - last[0].0 == b.0 && a.1 == b.1) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// A stored row with the index's columns filled.
fn decoded(rows: &Rows, index: usize, stored: &Bytes) -> Result<Row> {
    let mut columns: Vec<usize> = rows.indexes[index].parts.iter().map(|(at, _)| *at).collect();
    columns.sort_unstable();
    let mut row = vec![Value::Null; rows.types.len()];
    rows.decode(stored, &columns, &mut row)?;
    Ok(row)
}

/// Rows by their keys, some at a time: many while they are small.
struct Few<'k> {
    keys: &'k [Key],
    at: usize,
    many: usize,
}

impl<'k> Few<'k> {
    fn of(keys: &'k [Key]) -> Few<'k> {
        Few { keys, at: 0, many: 4 }
    }

    /// Those that are there, by the places of their keys and with the index's columns filled; `None` at
    /// the end.
    async fn next(&mut self, rows: &Rows, index: usize, cx: &Cx<'_>) -> Result<Option<Vec<(usize, Row)>>> {
        let from = self.at;
        if from == self.keys.len() {
            return Ok(None);
        }
        self.at = (from + self.many).min(self.keys.len());
        let some = &self.keys[from..self.at];
        let keys: Vec<Bytes> = some.iter().map(|k| Bytes::copy_from_slice(k)).collect();
        let stored = cx.killer.guard(std::pin::pin!(cx.tx.multi_get(&keys))).await?.map_err(from_store)?;
        let bytes: usize = stored.iter().flatten().map(Bytes::len).sum();
        self.many = if bytes > 1 << 20 { (self.many / 4).max(1) } else { (self.many * 4).min(256) };
        (from..).zip(&stored).filter_map(|(at, s)| s.as_ref().map(|s| Ok((at, decoded(rows, index, s)?)))).collect::<Result<_>>().map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_mean_what_the_manual_says() {
        let word = |w: &str| Term::Word { word: w.into(), prefix: false };
        let dir = tempfile::tempdir().unwrap();
        let mut room = Charge::new(&Budget::new(crate::exec::work::Work::new(crate::exec::work::WorkOptions::new(dir.path())).unwrap(), None));
        let mut of = |q: &str| Boolean { rest: q, ngram: false, room: &mut room }.group(0).map_err(|e| e.message);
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
        assert_eq!(Places(&b, 0).collect::<Vec<_>>(), places);
        let two: Vec<&str> = tokens("MySQL tx", true).filter(|t| t.indexed).map(|t| t.word).collect();
        assert_eq!(two, ["My", "yS", "SQ", "QL", "tx"]);
    }
}
