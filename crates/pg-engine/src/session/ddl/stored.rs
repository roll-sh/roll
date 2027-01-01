//! Stored definitions follow renames, the way Postgres's trees (which name objects by oid and
//! columns by attnum) do: views, materialized views, rules, column defaults and generation
//! expressions, CHECK constraints, index expressions and predicates, partition key
//! expressions, statistics expressions, policies, trigger WHEN conditions, domain CHECKs and
//! SQL-standard function bodies keep working, and print the new names, after a relation,
//! column, function, type or schema is renamed or moved.
//!
//! The engine keeps those definitions as SQL text. A rename binds each definition that may
//! name the object (against the catalog from before it), recording where each name resolved
//! (`binder::refs`), then edits the text at the recorded positions:
//!
//! - a relation's name is replaced (qualified when it was, when it moved, or when the new
//!   name would resolve to something else); a FROM item named without an alias gets an
//!   alias the engine marks as its own (`ast::alias_name`), holding the old name, so the
//!   column references qualified by it keep resolving without being touched — the deparser
//!   shows the relation under its current name, as Postgres does;
//! - a column's references (and INSERT / UPDATE target names) are replaced, except through a
//!   FROM item whose column a JOIN USING joins on: that column keeps its old name through
//!   column aliases the engine adds (which Postgres shows the same way, `t t(a, b)`);
//! - functions, types and reg* literals naming the object are replaced; a function in FROM without an alias, whose name
//!   its columns are read by, gets the old one as its alias (which Postgres shows with any function there).

use super::Ddl;
use crate::catalog::{Catalog, ConstraintKind, IndexKey, quote_ident};
use crate::error::Result;
use crate::sql::binder::ast;
use crate::sql::binder::place::Place;
use crate::sql::binder::refs::{LitRef, RefLog, RelUse};
use crate::sql::binder::Binder;
use crate::sql::expr::Expr;
use crate::types::Value;
use std::collections::HashSet;
use std::sync::Arc;

/// What was renamed or moved (the names before and after come from the catalogs).
#[derive(Clone, Debug)]
pub(super) enum Change {
    /// A table, view, materialized view or sequence.
    Rel(u32),
    /// A column of a table or view: (relation, attnum).
    Column(u32, i16),
    Func(u32),
    Type(u32),
    Schema(u32),
    /// A column added to a relation (its name): the column aliases the engine keeps for the
    /// relation take it, under a name of its own (`c_1` when they hold `c` already).
    AddColumn(u32, String),
    /// A column dropped (relation, attnum): those column aliases lose it.
    DropColumn(u32, i16),
}

/// One text edit: replace `start..end` with `text` (an insertion when empty).
struct Edit {
    start: usize,
    end: usize,
    text: String,
}

/// Apply edits (overlapping ones after the first are dropped).
fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|e| (e.start, e.end));
    let mut out = String::with_capacity(text.len() + 16);
    let mut at = 0;
    for e in edits {
        if e.start < at || e.end > text.len() {
            continue;
        }
        out.push_str(&text[at..e.start]);
        out.push_str(&e.text);
        at = e.end;
    }
    out.push_str(&text[at..]);
    out
}

// ── a small lexer for names at a position ──

/// Skip whitespace and comments.
fn skip_ws(t: &[u8], mut i: usize) -> usize {
    loop {
        while i < t.len() && t[i].is_ascii_whitespace() {
            i += 1;
        }
        if t[i..].starts_with(b"--") {
            while i < t.len() && t[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if t[i..].starts_with(b"/*") {
            let mut depth = 0;
            while i < t.len() {
                if t[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if t[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
            continue;
        }
        return i;
    }
}

/// An identifier in the text: its span and its value (folded like the scanner folds it).
#[derive(Clone, Debug)]
struct Ident {
    start: usize,
    end: usize,
    value: String,
}

fn ident_at(text: &str, i: usize) -> Option<Ident> {
    let t = text.as_bytes();
    let c = *t.get(i)?;
    if c == b'"' {
        let mut j = i + 1;
        let mut value = Vec::new();
        loop {
            let c = *t.get(j)?;
            if c == b'"' {
                if t.get(j + 1) == Some(&b'"') {
                    value.push(b'"');
                    j += 2;
                    continue;
                }
                break;
            }
            value.push(c);
            j += 1;
        }
        return Some(Ident {
            start: i,
            end: j + 1,
            value: String::from_utf8(value).ok()?,
        });
    }
    if !(c.is_ascii_alphabetic() || c == b'_' || c >= 0x80) {
        return None;
    }
    if (c == b'U' || c == b'u') && t.get(i + 1) == Some(&b'&') {
        return None;
    }
    let mut j = i;
    while j < t.len() && (t[j].is_ascii_alphanumeric() || t[j] == b'_' || t[j] == b'$' || t[j] >= 0x80)
    {
        j += 1;
    }
    Some(Ident {
        start: i,
        end: j,
        value: text.get(i..j)?.to_ascii_lowercase(),
    })
}

/// A dotted name at `i` (`a`, `s.t`, `t.*`): its identifiers, and where it ends.
fn chain_at(text: &str, i: usize) -> (Vec<Ident>, usize) {
    let t = text.as_bytes();
    let mut out: Vec<Ident> = Vec::new();
    let mut end = i;
    let mut at = i;
    while let Some(id) = ident_at(text, at) {
        end = id.end;
        out.push(id);
        let j = skip_ws(t, end);
        if t.get(j) != Some(&b'.') {
            break;
        }
        let k = skip_ws(t, j + 1);
        if t.get(k) == Some(&b'*') {
            end = k + 1;
            break;
        }
        at = k;
    }
    (out, end)
}

/// A string literal at `i` (`'…'`, `E'…'`): its span and value.
fn literal_at(text: &str, i: usize) -> Option<(usize, usize, String)> {
    let t = text.as_bytes();
    let (q, esc) = match t.get(i)? {
        b'\'' => (i, false),
        b'E' | b'e' if t.get(i + 1) == Some(&b'\'') => (i + 1, true),
        _ => return None,
    };
    let mut j = q + 1;
    let mut value = Vec::new();
    loop {
        let c = *t.get(j)?;
        if c == b'\\' && esc {
            value.push(*t.get(j + 1)?);
            j += 2;
            continue;
        }
        if c == b'\'' {
            if t.get(j + 1) == Some(&b'\'') {
                value.push(b'\'');
                j += 2;
                continue;
            }
            break;
        }
        value.push(c);
        j += 1;
    }
    Some((i, j + 1, String::from_utf8(value).ok()?))
}

fn quote_literal(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

/// An identifier quoted whatever it holds (the engine's alias markers).
fn quote_always(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

fn qualified(schema: &str, name: &str) -> String {
    format!("{}.{}", quote_ident(schema), quote_ident(name))
}

/// The alias part of a FROM item at `chain_end`: (where it starts, the alias identifier, the
/// column aliases' span and names).
struct AliasPart {
    name: Option<Ident>,
    cols: Option<(usize, usize, Vec<String>)>,
    /// Where an alias would go (after the name and any `*`).
    after_name: usize,
}

fn alias_part(text: &str, chain_end: usize, aliased: bool) -> AliasPart {
    let t = text.as_bytes();
    let mut i = skip_ws(t, chain_end);
    let mut after_name = chain_end;
    if t.get(i) == Some(&b'*') {
        after_name = i + 1;
        i = skip_ws(t, i + 1);
    }
    if !aliased {
        return AliasPart {
            name: None,
            cols: None,
            after_name,
        };
    }
    if let Some(id) = ident_at(text, i)
        && id.value == "as"
        && !text[id.start..id.end].starts_with('"')
    {
        i = skip_ws(t, id.end);
    }
    let Some(name) = ident_at(text, i) else {
        return AliasPart {
            name: None,
            cols: None,
            after_name,
        };
    };
    let j = skip_ws(t, name.end);
    let mut cols = None;
    if t.get(j) == Some(&b'(') {
        let mut k = skip_ws(t, j + 1);
        let mut names = Vec::new();
        while let Some(id) = ident_at(text, k) {
            names.push(id.value.clone());
            k = skip_ws(t, id.end);
            if t.get(k) == Some(&b',') {
                k = skip_ws(t, k + 1);
            }
        }
        if t.get(k) == Some(&b')') {
            cols = Some((j, k + 1, names));
        }
    }
    AliasPart {
        name: Some(name),
        cols,
        after_name,
    }
}

// ── names before and after ──

/// A relation's (schema, name, row type) in a catalog.
fn rel_names(cat: &Catalog, oid: u32) -> Option<(String, String, u32)> {
    if let Some(t) = cat.tables.get(&oid) {
        return Some((cat.schema_name(t.schema).to_string(), t.name.clone(), t.rowtype));
    }
    if let Some(v) = cat.views.get(&oid) {
        return Some((cat.schema_name(v.schema).to_string(), v.name.clone(), v.rowtype));
    }
    cat.sequences
        .get(&oid)
        .map(|q| (cat.schema_name(q.schema).to_string(), q.name.clone(), 0))
}

/// A relation's live column names.
fn live_columns(cat: &Catalog, oid: u32) -> Option<Vec<String>> {
    if let Some(t) = cat.tables.get(&oid) {
        return Some(t.live_columns().map(|(_, c)| c.name.clone()).collect());
    }
    cat.views
        .get(&oid)
        .map(|v| v.columns.iter().map(|c| c.0.clone()).collect())
}

/// A column's name, and its position among the live ones.
fn column(cat: &Catalog, oid: u32, attnum: i16) -> Option<(String, usize)> {
    let i = usize::try_from(attnum).ok()?.checked_sub(1)?;
    if let Some(t) = cat.tables.get(&oid) {
        let c = t.columns.get(i).filter(|c| !c.dropped)?;
        let pos = t.columns[..i].iter().filter(|c| !c.dropped).count();
        return Some((c.name.clone(), pos));
    }
    let v = cat.views.get(&oid)?;
    Some((v.columns.get(i)?.0.clone(), i))
}

fn func_names(cat: &Catalog, oid: u32) -> Option<(String, String)> {
    if let Some(f) = cat.functions.get(&oid) {
        return Some((cat.schema_name(f.schema).to_string(), f.name.clone()));
    }
    // A range type's constructors (two of the range, three of the multirange).
    let r = cat.ranges.values().find(|r| r.fn_oids.iter().take(5).any(|o| *o == oid))?;
    let i = r.fn_oids.iter().position(|o| *o == oid)?;
    let (ctor, name, schema) = if i < 2 {
        (&r.ctors.0, &r.name, r.schema)
    } else {
        (&r.ctors.1, &r.multi_name, cat.multirange_schema(r))
    };
    let name = if ctor.is_empty() { name } else { ctor };
    Some((cat.schema_name(schema).to_string(), name.clone()))
}

fn type_names(cat: &Catalog, oid: u32) -> Option<(String, String)> {
    let (schema, name) = if let Some(d) = cat.domains.get(&oid) {
        (d.schema, d.name.clone())
    } else if let Some(e) = cat.enums.get(&oid) {
        (e.schema, e.name.clone())
    } else if let Some(c) = cat.composites.get(&oid) {
        (c.schema, c.name.clone())
    } else if let Some(r) = cat.ranges.values().find(|r| r.oid == oid) {
        (r.schema, r.name.clone())
    } else if let Some(b) = cat.base_types.get(&oid) {
        (b.ty.schema, b.ty.name.to_string())
    } else if let Some(t) = cat.tables.values().find(|t| t.rowtype == oid) {
        (t.schema, t.name.clone())
    } else if let Some(v) = cat.views.values().find(|v| v.rowtype == oid) {
        (v.schema, v.name.clone())
    } else {
        let r = cat.ranges.values().find(|r| r.multi_oid == oid)?;
        (r.schema, r.multi_name.clone())
    };
    Some((cat.schema_name(schema).to_string(), name))
}

/// Where element `n` of the parenthesized list that opens at (or after) `at` starts.
fn element_at(text: &str, at: usize, n: usize) -> Option<usize> {
    let (mut depth, mut left, mut quote) = (0, n, None);
    for (i, c) in text[at..].char_indices().map(|(i, c)| (at + i, c)) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => {
                depth -= 1;
                if depth <= 0 {
                    return None;
                }
            }
            (None, ',') if depth == 1 && left > 0 => left -= 1,
            _ => {}
        }
        if left == 0 && depth == 1 && quote.is_none() && matches!(c, '(' | ',') {
            let rest = &text[i + 1..];
            return Some(i + 1 + (rest.len() - rest.trim_start().len()));
        }
    }
    None
}

/// The words a text must contain to possibly name what changed.
fn words(before: &Catalog, c: &Change) -> Vec<String> {
    let w = match c {
        Change::Rel(oid) => rel_names(before, *oid).map(|n| n.1),
        Change::Column(rel, attnum) => column(before, *rel, *attnum).map(|n| n.0),
        Change::Func(oid) => func_names(before, *oid).map(|n| n.1),
        Change::Type(oid) => type_names(before, *oid).map(|n| n.1),
        Change::Schema(oid) => before.schemas.get(oid).map(|s| s.name.clone()),
        Change::AddColumn(rel, _) | Change::DropColumn(rel, _) => {
            rel_names(before, *rel).map(|n| n.1)
        }
    };
    w.into_iter().collect()
}

/// Whether `text` may name something in `words`: one of them as a whole word (not inside a
/// longer identifier), in any letter case. A one-letter table name (`t`) is in nearly every
/// text as a letter, and each text that may name it is bound again: with many stored objects
/// every ALTER TABLE of it rebound them all.
pub(crate) fn mentions(text: &str, words: &[String]) -> bool {
    // (Most texts contain none of the words at all: tell so without copying the text.)
    let contains = |w: &str| {
        let (t, w) = (text.as_bytes(), w.as_bytes());
        !w.is_empty() && t.len() >= w.len() && t.windows(w.len()).any(|x| x.eq_ignore_ascii_case(w))
    };
    if !words.iter().any(|w| contains(w)) {
        return false;
    }
    let ident = |c: char| c.is_alphanumeric() || c == '_' || c == '$' || !c.is_ascii();
    let lower = text.to_ascii_lowercase();
    words.iter().any(|w| {
        let w = w.to_ascii_lowercase();
        if w.is_empty() {
            return false;
        }
        let mut from = 0;
        while let Some(i) = lower[from..].find(&w) {
            let start = from + i;
            let end = start + w.len();
            let before = lower[..start].chars().next_back();
            let after = lower[end..].chars().next();
            if before.is_none_or(|c| !ident(c)) && after.is_none_or(|c| !ident(c)) {
                return true;
            }
            from = start + lower[start..].chars().next().map_or(1, char::len_utf8);
        }
        false
    })
}

/// The edits renaming what changed in one recorded text.
struct Text<'x> {
    text: &'x str,
    /// Recorded locations minus this are positions in `text`.
    base: i32,
    log: &'x RefLog,
    before: &'x Catalog,
    after: &'x Catalog,
    search_path: &'x crate::catalog::names::SearchPath,
    /// A recorded location where the text says something else.
    stray: std::cell::Cell<Option<i32>>,
}

impl Text<'_> {
    fn pos(&self, loc: i32) -> Option<usize> {
        usize::try_from(loc - self.base)
            .ok()
            .filter(|&p| p < self.text.len())
    }

    fn chain(&self, loc: i32) -> Option<(Vec<Ident>, usize)> {
        let (ch, end) = chain_at(self.text, self.pos(loc)?);
        (!ch.is_empty()).then_some((ch, end))
    }

    fn edits(&self, changes: &[Change]) -> Result<Vec<Edit>> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for c in changes {
            match c {
                Change::Rel(oid) => self.rel(*oid, &mut out),
                Change::Column(rel, attnum) => self.column(*rel, *attnum, &mut out),
                Change::Func(oid) => self.func(*oid, &mut out),
                Change::Type(oid) => self.ty(*oid, &mut out),
                Change::Schema(oid) => self.schema(*oid, &mut out),
                Change::AddColumn(rel, name) => self.colnames(*rel, false, &mut out, |cols, live| {
                    if cols.len() == live.len() {
                        let mut n = name.clone();
                        let mut i = 0;
                        while cols.contains(&n) {
                            i += 1;
                            n = crate::catalog::suffixed_name(name, &format!("_{i}"));
                        }
                        cols.push(n);
                    }
                }),
                // (All that a relation loses at once.)
                Change::DropColumn(rel, _) => {
                    let of = |c: &Change| if let Change::DropColumn(r, n) = c && r == rel { column(self.before, *r, *n).map(|x| x.1) } else { None };
                    let mut gone: Vec<usize> = changes.iter().filter_map(of).collect();
                    gone.sort_unstable();
                    if seen.insert(*rel) && !gone.is_empty() {
                        // (The names that were written are those of the others: `a k(u, w, x)` without w is `k(u, x)`.)
                        self.colnames(*rel, true, &mut out, |cols, _| {
                            for &pos in gone.iter().rev().filter(|p| **p < cols.len()).collect::<Vec<_>>() {
                                cols.remove(pos);
                            }
                        })
                    }
                }
            }
        }
        self.all_its_own()?;
        Ok(out)
    }

    /// Replace the dotted name at `loc` (which ends in `old`) with `schema.name` (or `name`,
    /// when it wasn't qualified and `bare` allows).
    fn rename_chain(&self, loc: i32, old: &str, schema: &str, name: &str, bare: bool) -> Option<Edit> {
        let (ch, _) = self.chain(loc)?;
        if ch.last()?.value != old || ch.len() > 3 {
            return None;
        }
        let text = if ch.len() == 1 && bare {
            quote_ident(name)
        } else {
            qualified(schema, name)
        };
        Some(Edit {
            start: ch[0].start,
            end: ch.last()?.end,
            text,
        })
    }

    /// The qualifiers of a column (or whole-row) reference qualified by a relation's name:
    /// (rel name position, schema position).
    fn qualifier_edits(
        &self,
        loc: i32,
        quals: usize,
        old: &(String, String),
        new: &(String, String),
        out: &mut Vec<Edit>,
    ) {
        let Some((ch, _)) = self.chain(loc) else {
            return;
        };
        if quals == 0 || ch.len() < quals {
            return;
        }
        let rel = &ch[quals - 1];
        if rel.value != old.1 {
            return;
        }
        out.push(Edit {
            start: rel.start,
            end: rel.end,
            text: quote_ident(&new.1),
        });
        if quals >= 2 && ch[quals - 2].value == old.0 {
            out.push(Edit {
                start: ch[quals - 2].start,
                end: ch[quals - 2].end,
                text: quote_ident(&new.0),
            });
        }
    }

    /// The recorded literal `l` in the text: where it is.
    fn literal(&self, l: &LitRef) -> Option<(usize, usize)> {
        match self.pos(l.loc).and_then(|p| literal_at(self.text, p)) {
            Some((start, end, value)) if value == l.value => Some((start, end)),
            _ => {
                self.stray.set(Some(l.loc));
                None
            }
        }
    }

    fn literal_edit(&self, l: &LitRef, text: impl FnOnce(&str) -> String) -> Option<Edit> {
        let (start, end) = self.literal(l)?;
        Some(Edit { start, end, text: quote_literal(&text(&l.value)) })
    }

    /// An error when a location recorded wasn't this text's.
    fn all_its_own(&self) -> Result<()> {
        match self.stray.get() {
            None => Ok(()),
            Some(loc) => Err(crate::error::internal(format!("no literal at {loc} of the definition {:?} where one was read", self.text))),
        }
    }

    fn rel(&self, oid: u32, out: &mut Vec<Edit>) {
        let (Some(old), Some(new)) = (rel_names(self.before, oid), rel_names(self.after, oid))
        else {
            return;
        };
        if old.0 == new.0 && old.1 == new.1 {
            return;
        }
        let moved = old.0 != new.0;
        // Unqualified, the new name must still find the relation (and no WITH query).
        let bare = !moved
            && !self.log.ctes.contains(&new.1)
            && self
                .after
                .find(None, &new.1, self.search_path)
                .is_ok_and(|r| r.is_some_and(|r| r.oid() == oid));
        for r in self.log.rels.iter().filter(|r| r.oid == oid) {
            let Some(e) = self.rename_chain(r.loc, &old.1, &new.0, &new.1, bare) else {
                continue;
            };
            let chain_end = e.end;
            out.push(e);
            match r.how {
                // References keep the old name, through an alias the engine adds.
                RelUse::From if !r.aliased => {
                    let a = alias_part(self.text, chain_end, false);
                    out.push(Edit {
                        start: a.after_name,
                        end: a.after_name,
                        text: format!(
                            " AS {}",
                            quote_always(&format!(
                                "{}{}{}{}",
                                ast::IMPLICIT,
                                old.0,
                                ast::IMPLICIT,
                                old.1
                            ))
                        ),
                    });
                }
                _ => {}
            }
        }
        // References qualified by a statement target's (or a stored expression's table's)
        // own name.
        let unaliased_target = self
            .log
            .rels
            .iter()
            .any(|r| r.oid == oid && r.how == RelUse::Target && !r.aliased);
        let olds = (old.0.clone(), old.1.clone());
        let news = (new.0.clone(), new.1.clone());
        for c in &self.log.cols {
            if c.rel == oid
                && c.quals > 0
                && c.src.is_none_or(|s| s < 0)
                && c.refname == old.1
                && (unaliased_target || c.src == Some(-1))
            {
                self.qualifier_edits(c.loc, c.quals, &olds, &news, out);
            }
        }
        for r in &self.log.rows {
            if r.rel == oid && r.src.is_none() && r.refname == old.1 {
                self.qualifier_edits(r.loc, r.quals, &olds, &news, out);
            }
        }
        for l in &self.log.literals {
            if l.class == crate::catalog::depend::REL && l.oid == oid {
                out.extend(self.literal_edit(l, |_| qualified(&new.0, &new.1)));
            }
        }
        // The relation's row type, named as a type.
        if new.2 != 0 {
            for &(loc, t) in &self.log.types {
                if t == new.2 {
                    out.extend(self.rename_chain(loc, &old.1, &new.0, &new.1, bare));
                }
            }
        }
    }

    fn column(&self, rel: u32, attnum: i16, out: &mut Vec<Edit>) {
        let (Some((old, pos)), Some((new, _))) = (
            column(self.before, rel, attnum),
            column(self.after, rel, attnum),
        ) else {
            return;
        };
        if old == new {
            return;
        }
        // FROM items whose column a USING joins on: it keeps its name there.
        let forced: HashSet<i32> = (self.log.usings.iter())
            .filter(|u| u.1 == rel && u.2 == attnum)
            .map(|u| u.0)
            .collect();
        for c in &self.log.cols {
            if c.rel != rel
                || c.attnum != attnum
                || c.name != old
                || c.src.is_none_or(|s| forced.contains(&s))
            {
                continue;
            }
            let Some((ch, _)) = self.chain(c.loc) else {
                continue;
            };
            if let Some(id) = ch.iter().skip(c.quals).find(|i| i.value == old) {
                out.push(Edit {
                    start: id.start,
                    end: id.end,
                    text: quote_ident(&new),
                });
            }
        }
        let infers = (self.log.infers.iter())
            .filter(|i| i.2 == rel && i.3 == attnum)
            .filter_map(|i| element_at(self.text, self.pos(i.0)?, i.1));
        let targets = (self.log.targets.iter()).filter(|t| t.1 == rel && t.2 == attnum).filter_map(|t| self.pos(t.0));
        for p in targets.chain(infers) {
            if let Some(id) = ident_at(self.text, p)
                && id.value == old
            {
                out.push(Edit {
                    start: id.start,
                    end: id.end,
                    text: quote_ident(&new),
                });
            }
        }
        // Column aliases: the engine's follow the column, except where a USING keeps it.
        let Some(live) = live_columns(self.before, rel) else {
            return;
        };
        let Some(names) = rel_names(self.before, rel) else {
            return;
        };
        for r in self.log.rels.iter().filter(|r| r.oid == rel && r.how == RelUse::From) {
            let Some((_, chain_end)) = self.chain(r.loc) else {
                continue;
            };
            let a = alias_part(self.text, chain_end, r.aliased);
            let implicit = a
                .name
                .as_ref()
                .is_some_and(|n| n.value.starts_with(ast::IMPLICIT));
            let list = |keep: Option<&[String]>| -> String {
                let all: Vec<String> = (live.iter().enumerate())
                    .map(|(i, n)| {
                        quote_ident(keep.and_then(|k| k.get(i)).map_or(n.as_str(), |k| k.as_str()))
                    })
                    .collect();
                format!("({})", all.join(", "))
            };
            let is_forced = forced.contains(&r.loc);
            match (&a.name, &a.cols) {
                (Some(_), Some((start, end, cols))) if implicit => {
                    if !is_forced && cols.get(pos).is_some_and(|c| *c == old) {
                        let mut cols = cols.clone();
                        // (A USING may keep the name for another.)
                        let taken = |n: &str| cols.iter().enumerate().any(|(i, c)| i != pos && c == n);
                        let own = unique_name(&new, &taken);
                        cols[pos] = own;
                        out.push(Edit {
                            start: *start,
                            end: *end,
                            text: list(Some(&cols)),
                        });
                    }
                }
                (Some(_), Some((start, end, cols))) if is_forced && cols.len() <= pos => {
                    // Written column aliases that don't reach the column: the engine's
                    // complete them.
                    let name = a.name.as_ref().unwrap();
                    let full = (cols.iter().cloned())
                        .chain(live.iter().skip(cols.len()).cloned())
                        .collect::<Vec<_>>();
                    out.push(Edit {
                        start: name.start.min(*start),
                        end: *end,
                        text: format!(
                            "{}{}",
                            quote_always(&format!("{}{}{}", ast::IMPLICIT, ast::IMPLICIT, name.value)),
                            list(Some(&full))
                        ),
                    });
                }
                (Some(name), None) if is_forced => {
                    let alias = if implicit {
                        format!("\"{}\"", name.value.replace('"', "\"\""))
                    } else {
                        quote_always(&format!("{}{}{}", ast::IMPLICIT, ast::IMPLICIT, name.value))
                    };
                    out.push(Edit {
                        start: name.start,
                        end: name.end,
                        text: format!("{alias}{}", list(None)),
                    });
                }
                (None, _) if is_forced => {
                    out.push(Edit {
                        start: a.after_name,
                        end: a.after_name,
                        text: format!(
                            " AS {}{}",
                            quote_always(&format!(
                                "{}{}{}{}",
                                ast::IMPLICIT,
                                names.0,
                                ast::IMPLICIT,
                                names.1
                            )),
                            list(None)
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    /// Change the column aliases of `rel`'s FROM items, those the engine keeps and, if `written`, those of the text (`f` gets
    /// them and the relation's live columns before the change).
    fn colnames(
        &self,
        rel: u32,
        written: bool,
        out: &mut Vec<Edit>,
        f: impl Fn(&mut Vec<String>, &[String]),
    ) {
        let Some(live) = live_columns(self.before, rel) else {
            return;
        };
        for r in self.log.rels.iter().filter(|r| r.oid == rel && r.how == RelUse::From) {
            let Some((_, chain_end)) = self.chain(r.loc) else {
                continue;
            };
            let a = alias_part(self.text, chain_end, r.aliased);
            if !written && !a.name.as_ref().is_some_and(|n| n.value.starts_with(ast::IMPLICIT)) {
                continue;
            }
            let Some((start, end, cols)) = a.cols else {
                continue;
            };
            let mut cols = cols;
            f(&mut cols, &live);
            let all: Vec<String> = cols.iter().map(|c| quote_ident(c)).collect();
            out.push(Edit {
                start,
                end,
                text: if all.is_empty() { String::new() } else { format!("({})", all.join(", ")) },
            });
        }
    }

    fn func(&self, oid: u32, out: &mut Vec<Edit>) {
        let (Some(old), Some(new)) = (func_names(self.before, oid), func_names(self.after, oid))
        else {
            return;
        };
        if old == new {
            return;
        }
        let bare = old.0 == new.0;
        for &(loc, f) in &self.log.funcs {
            if f == oid {
                out.extend(self.rename_chain(loc, &old.1, &new.0, &new.1, bare));
            }
        }
        for l in &self.log.literals {
            if l.class == crate::catalog::depend::PROC && l.oid == oid {
                out.extend(self.literal_edit(l, |v| {
                    let args = v.find('(').map_or("", |i| &v[i..]);
                    format!("{}{args}", qualified(&new.0, &new.1))
                }));
            }
        }
    }

    fn ty(&self, oid: u32, out: &mut Vec<Edit>) {
        let (Some(old), Some(new)) = (type_names(self.before, oid), type_names(self.after, oid))
        else {
            return;
        };
        if old == new {
            return;
        }
        let bare = old.0 == new.0;
        for &(loc, t) in &self.log.types {
            if t == oid {
                out.extend(self.rename_chain(loc, &old.1, &new.0, &new.1, bare));
            }
        }
        for l in &self.log.literals {
            if l.class == crate::catalog::depend::TYPE && l.oid == oid {
                out.extend(self.literal_edit(l, |_| qualified(&new.0, &new.1)));
            }
        }
    }

    fn schema(&self, oid: u32, out: &mut Vec<Edit>) {
        let (Some(old), Some(new)) = (self.before.schemas.get(&oid), self.after.schemas.get(&oid))
        else {
            return;
        };
        if old.name == new.name {
            return;
        }
        let (old, new) = (old.name.clone(), new.name.clone());
        let requalify = |loc: i32, out: &mut Vec<Edit>| {
            if let Some((ch, _)) = self.chain(loc)
                && ch.len() >= 2
                && ch[ch.len() - 2].value == old
            {
                let s = &ch[ch.len() - 2];
                out.push(Edit {
                    start: s.start,
                    end: s.end,
                    text: quote_ident(&new),
                });
            }
        };
        for r in &self.log.rels {
            requalify(r.loc, out);
        }
        for &(loc, _) in self.log.funcs.iter().chain(&self.log.types) {
            requalify(loc, out);
        }
        // `schema.table.column`: through a FROM item, an alias keeps the old schema; else the
        // schema is renamed.
        let mut keep: HashSet<i32> = HashSet::new();
        for (loc, src, quals) in (self.log.cols.iter().map(|c| (c.loc, c.src, c.quals)))
            .chain(self.log.rows.iter().map(|r| (r.loc, r.src, r.quals)))
        {
            if quals < 2 {
                continue;
            }
            let Some((ch, _)) = self.chain(loc) else {
                continue;
            };
            if ch.len() < quals || ch[quals - 2].value != old {
                continue;
            }
            match src {
                Some(s) if s >= 0 => {
                    keep.insert(s);
                }
                _ => out.push(Edit {
                    start: ch[quals - 2].start,
                    end: ch[quals - 2].end,
                    text: quote_ident(&new),
                }),
            }
        }
        for r in self.log.rels.iter().filter(|r| keep.contains(&r.loc) && !r.aliased) {
            let Some((ch, end)) = self.chain(r.loc) else {
                continue;
            };
            let a = alias_part(self.text, end, false);
            out.push(Edit {
                start: a.after_name,
                end: a.after_name,
                text: format!(
                    " AS {}",
                    quote_always(&format!(
                        "{}{}{}{}",
                        ast::IMPLICIT,
                        old,
                        ast::IMPLICIT,
                        ch.last().map_or("", |i| i.value.as_str())
                    ))
                ),
            });
        }
        for l in &self.log.literals {
            if l.class == crate::catalog::depend::REL
                && let Some((schema, name, _)) = rel_names(self.after, l.oid)
                && schema == new
            {
                out.extend(self.literal_edit(l, |v| {
                    if v.contains('.') {
                        qualified(&schema, &name)
                    } else {
                        v.to_string()
                    }
                }));
            }
        }
    }
}

/// After names changed in a definition's text (`expr`: an expression's), its output columns and those of
/// every query in it keep theirs (Postgres keeps a target's name in the tree): an unnamed item whose name
/// (FigureColname) changed is given the one it had.
fn keep_names(old: &str, new: String, expr: bool) -> String {
    // (The running statement is short, the definition's trees may be deep.)
    let room = crate::stack::tree_headroom(old.len().max(new.len()));
    crate::stack::with_headroom(room, || kept_names(old, new, expr))
}

fn kept_names(old: &str, new: String, expr: bool) -> String {
    use pg_query::protobuf::{Node, SelectStmt};
    let parse = |s: &str| if expr { ast::parse_written_expr(s) } else { ast::parse_stmt(s) };
    let (Ok(mut a), Ok(mut b)) = (parse(old), parse(&new)) else {
        return new;
    };
    /// Each output list of `n` and of what is in it, in one order.
    fn lists(n: &mut Node, f: &mut dyn FnMut(&mut Vec<Node>)) {
        fn select(s: &mut SelectStmt, f: &mut dyn FnMut(&mut Vec<Node>)) {
            f(&mut s.target_list);
            for x in [s.larg.as_deref_mut(), s.rarg.as_deref_mut()].into_iter().flatten() {
                select(x, f);
            }
        }
        use pg_query::NodeEnum as N;
        crate::sql::nodewalk::node(n, &mut |n| {
            let returning = match n.node.as_mut() {
                Some(N::SelectStmt(s)) => return select(s, f),
                Some(N::InsertStmt(s)) => s.returning_clause.as_mut(),
                Some(N::UpdateStmt(s)) => s.returning_clause.as_mut(),
                Some(N::DeleteStmt(s)) => s.returning_clause.as_mut(),
                Some(N::MergeStmt(s)) => s.returning_clause.as_mut(),
                _ => None,
            };
            if let Some(r) = returning {
                f(&mut r.exprs);
            }
        });
    }
    let mut were: Vec<Vec<Node>> = Vec::new();
    lists(&mut a, &mut |l| were.push(l.clone()));
    let (mut at, mut changed) = (0, false);
    lists(&mut b, &mut |l| {
        if let Some(was) = were.get(at) {
            pair_targets(was, l, &mut changed);
        }
        at += 1;
    });
    if !changed || at != were.len() {
        return new;
    }
    let text = if expr { ast::deparse_expr(&b) } else { ast::deparse_stmt(&b) };
    text.unwrap_or(new)
}

fn pair_targets(
    a: &[pg_query::protobuf::Node],
    b: &mut [pg_query::protobuf::Node],
    changed: &mut bool,
) {
    use pg_query::NodeEnum as N;
    if a.len() != b.len() {
        return;
    }
    for (p, q) in a.iter().zip(b.iter_mut()) {
        if let (Some(N::ResTarget(p)), Some(N::ResTarget(q))) = (p.node.as_ref(), q.node.as_mut())
            && p.name.is_empty()
            && q.name.is_empty()
            && let (Some(pv), Some(qv)) = (p.val.as_deref(), q.val.as_deref())
            && !matches!(pv.node.as_ref(), Some(N::ColumnRef(c)) if matches!(c.fields.last().and_then(|f| f.node.as_ref()), Some(N::AStar(_))))
        {
            let (old, new) = (
                crate::sql::binder::figure_colname(pv),
                crate::sql::binder::figure_colname(qv),
            );
            if old != new {
                q.name = old;
                *changed = true;
            }
        }
    }
}

/// `text` with the names `log` recorded that have no schema qualified (relations,
/// functions, types, reg* literals). None: nothing to qualify.
fn qualify_text(text: &str, log: &RefLog, cat: &Catalog, search_path: &crate::catalog::names::SearchPath, own: bool) -> Result<Option<String>> {
    let t = Text {
        text,
        base: 0,
        log,
        before: cat,
        after: cat,
        search_path,
        stray: Default::default(),
    };
    let mut edits = Vec::new();
    let mut bare = |loc: i32, schema: &str, name: &str| {
        if let Some((ch, _)) = t.chain(loc)
            && ch.len() == 1
            && ch[0].value == name
        {
            edits.push(Edit {
                start: ch[0].start,
                end: ch[0].end,
                text: qualified(schema, name),
            });
        }
    };
    for r in &log.rels {
        if let Some((schema, name, _)) = rel_names(cat, r.oid) {
            bare(r.loc, &schema, &name);
        }
    }
    for &(loc, oid) in &log.funcs {
        if let Some((schema, name)) = func_names(cat, oid) {
            bare(loc, &schema, &name);
        }
    }
    for &(loc, oid) in &log.types {
        if let Some((schema, name)) = type_names(cat, oid) {
            bare(loc, &schema, &name);
        }
    }
    // A user operator: `OPERATOR(schema.op)`.
    for &(loc, oid) in &log.opers {
        if let Some(o) = cat.operators.get(&oid)
            && let Some(p) = t.pos(loc)
            && text[p..].starts_with(o.name.as_str())
        {
            edits.push(Edit {
                start: p,
                end: p + o.name.len(),
                text: format!("OPERATOR({}.{})", quote_ident(cat.schema_name(o.schema)), o.name),
            });
        }
    }
    // The columns of the table a definition is of go without its name (`t.a`): a copy is of another.
    for c in log.cols.iter().filter(|c| own && c.quals > 0 && c.src == Some(-1)) {
        if let Some((ch, _)) = t.chain(c.loc)
            && let Some(col) = ch.get(c.quals)
        {
            edits.push(Edit { start: ch[0].start, end: col.start, text: String::new() });
        }
    }
    // A CREATE COLLATION collation: `COLLATE schema.name`.
    for &(loc, oid) in &log.colls {
        if let Some(d) = cat.collations.get(&oid)
            && let Some(p) = t.pos(loc)
            && text.get(p..p + 7).is_some_and(|k| k.eq_ignore_ascii_case("collate"))
        {
            let (ch, _) = chain_at(text, skip_ws(text.as_bytes(), p + 7));
            if ch.len() == 1 && ch[0].value == d.name {
                edits.push(Edit {
                    start: ch[0].start,
                    end: ch[0].end,
                    text: qualified(cat.schema_name(d.namespace), &d.name),
                });
            }
        }
    }
    for l in &log.literals {
        let oid = l.oid;
        use crate::catalog::depend as d;
        use crate::catalog::tsearch::TsKind;
        let ts = |kind| {
            let (ns, name) = cat.ts_ident(kind, oid)?;
            Some((cat.schema_name(ns).to_string(), name))
        };
        let named = match l.class {
            d::REL => rel_names(cat, oid).map(|(s, n, _)| (s, n)),
            d::PROC => func_names(cat, oid),
            d::TYPE => type_names(cat, oid),
            d::TSCONFIG => ts(TsKind::Config),
            d::TSDICT => ts(TsKind::Dict),
            _ => None,
        };
        if let Some((schema, name)) = named
            && schema != "pg_catalog"
            && let Some((start, end)) = t.literal(l)
        {
            let value = &l.value;
            // (A regprocedure's arguments, a type's `[]`, follow the name.)
            let rest = value.find(['(', '[']).map_or("", |i| &value[i..]);
            if !value[..value.len() - rest.len()].contains('.') {
                edits.push(Edit {
                    start,
                    end,
                    text: quote_literal(&format!("{}{rest}", qualified(&schema, &name))),
                });
            }
        }
    }
    t.all_its_own()?;
    Ok((!edits.is_empty()).then(|| apply(text, edits)))
}

/// Each join in a query (walking its levels' FROM items, children first): `f` gets it and
/// the locations of the relation names (RangeVars) under it.
fn each_join(
    n: &mut pg_query::protobuf::Node,
    f: &mut dyn FnMut(&mut pg_query::protobuf::JoinExpr, &[i32]),
) {
    use pg_query::NodeEnum as N;
    /// The relation names under a FROM item.
    fn from(n: &mut pg_query::protobuf::Node, f: &mut dyn FnMut(&mut pg_query::protobuf::JoinExpr, &[i32])) -> Vec<i32> {
        match n.node.as_mut() {
            Some(N::RangeVar(rv)) => vec![rv.location],
            Some(N::JoinExpr(j)) => {
                let mut locs = Vec::new();
                for x in [j.larg.as_deref_mut(), j.rarg.as_deref_mut()].into_iter().flatten() {
                    locs.extend(from(x, f));
                }
                f(j, &locs);
                locs
            }
            _ => Vec::new(),
        }
    }
    each_select(n, &mut |s| {
        for item in &mut s.from_clause {
            from(item, f);
        }
    });
}

/// The recorded join an AST join is (and its index): the one whose relations are the
/// recorded ones under it.
fn join_rec<'l>(
    log: &'l RefLog,
    locs: &[i32],
) -> Option<(usize, &'l crate::sql::binder::refs::JoinRec)> {
    let mut rels: Vec<i32> = (locs.iter().copied())
        .filter(|l| log.rels.iter().any(|r| r.loc == *l && r.how == RelUse::From))
        .collect();
    rels.sort_unstable();
    if rels.is_empty() {
        return None;
    }
    log.joins
        .iter()
        .enumerate()
        .find(|(_, j)| j.members() == rels)
}

/// What a `recorder` records: a tree bound as it is, or the first stored definition it is given to bind.
#[derive(PartialEq)]
enum Of {
    Tree,
    Def,
}

/// A binder recording what the names of one text resolve to, over `cat`.
fn recorder<'b, 'a>(ctx: &'b crate::exec::ExecCtx<'a>, cat: &Arc<Catalog>, of: Of) -> Binder<'b, 'a> {
    let mut b = Binder::of_bound(ctx, Vec::new());
    b.cat = cat.clone();
    b.deparse = true;
    b.unplanned = true;
    b.refs = Some(Box::new(RefLog { inside: of == Of::Tree, ..Default::default() }));
    b
}

/// The recorder that follows a definition through a rename: its own names only. What stands beside it may be one that
/// nobody can tell the meaning of (`old_defs`), or not have been followed yet.
fn follower<'b, 'a>(ctx: &'b crate::exec::ExecCtx<'a>, before: &Arc<Catalog>) -> Binder<'b, 'a> {
    let mut b = recorder(ctx, before, Of::Def);
    (b.closed_bodies, b.following) = (true, true);
    b
}

/// A definition that can't be bound isn't followed through a rename. One that nobody can tell the meaning of is expected
/// to be (its text stays as it is): of any other somebody should hear.
fn left_behind(e: &crate::error::Error) {
    if !crate::sql::binder::decisions::is_unusable(e) {
        tracing::warn!(error = %e.message, "a stored definition can't be bound, and wasn't followed through a rename");
    }
}

/// The prefix `ast::parse_expr` puts before an expression.
const EXPR_BASE: i32 = "SELECT ".len() as i32;

/// A log recorded binding an expression parsed by `ast::parse_expr`, its positions in the
/// expression's own text.
fn expr_log(mut log: RefLog) -> RefLog {
    for r in &mut log.rels {
        r.loc -= EXPR_BASE;
    }
    for x in (log.funcs.iter_mut().chain(log.types.iter_mut()))
        .chain(log.opers.iter_mut())
        .chain(log.colls.iter_mut())
    {
        x.0 -= EXPR_BASE;
    }
    for c in &mut log.cols {
        c.loc -= EXPR_BASE;
    }
    for x in &mut log.literals {
        x.loc -= EXPR_BASE;
    }
    log
}

/// `text`, recorded in `log`, whose edits made `new` of it (None: none), without the columns `changes` drop in its joins' lists of
/// column names, `(a join b using (x)) j(x, y, z)`: their place isn't in the parse tree, so by their order in it.
fn join_lists(text: &str, new: Option<String>, expr: bool, log: &RefLog, changes: &[Change]) -> Option<String> {
    let gone: Vec<(u32, i16)> = changes.iter().filter_map(|c| if let Change::DropColumn(rel, attnum) = c { Some((*rel, *attnum)) } else { None }).collect();
    if !log.joins.iter().any(|j| j.aliases > 0 && j.cols.iter().any(|c| gone.contains(c))) {
        return new;
    }
    let parse = |t: &str| if expr { ast::parse_written_expr(t) } else { ast::parse_written_stmt(t) }.ok();
    let mut lose: Vec<Vec<usize>> = Vec::new();
    let Some(mut was) = parse(text) else { return new };
    each_join(&mut was, &mut |j, locs| {
        let names = j.alias.as_ref().map_or(0, |a| a.colnames.len());
        lose.push(match join_rec(log, locs) {
            Some((_, rec)) if rec.aliases > 0 => (0..names.min(rec.cols.len())).filter(|i| gone.contains(&rec.cols[*i])).collect(),
            _ => Vec::new(),
        });
    });
    let Some(mut node) = parse(new.as_deref().unwrap_or(text)) else { return new };
    let mut lose = lose.into_iter();
    let mut changed = false;
    each_join(&mut node, &mut |j, _| {
        let (at, Some(alias)) = (lose.next().unwrap_or_default(), j.alias.as_mut()) else { return };
        for i in at.into_iter().rev().filter(|i| *i < alias.colnames.len()).collect::<Vec<_>>() {
            alias.colnames.remove(i);
            changed = true;
        }
    });
    if !changed {
        return new;
    }
    if expr { ast::deparse_expr(&node) } else { ast::deparse_stmt(&node) }.ok().or(new)
}

/// `text`, recorded in `log`, whose edits made `new` of it: a function in FROM without an alias is known by its name, or by that of
/// the column or type it casts. One that has another name now keeps the old one, as its alias.
fn call_names(text: &str, new: Option<String>, expr: bool, log: &RefLog) -> Option<String> {
    use pg_query::protobuf::{Alias, RangeFunction};
    let edited = new.as_deref()?;
    let parse = |t: &str| if expr { ast::parse_written_expr(t) } else { ast::parse_written_stmt(t) }.ok();
    fn each(n: &mut pg_query::protobuf::Node, f: &mut dyn FnMut(&mut RangeFunction)) {
        crate::sql::nodewalk::node(n, &mut |n| {
            if let Some(pg_query::NodeEnum::RangeFunction(rf)) = n.node.as_mut()
                && rf.alias.is_none()
            {
                f(rf);
            }
        });
    }
    let names = |rf: &RangeFunction| -> Vec<String> {
        rf.functions.iter().filter_map(ast::function_of).map(crate::sql::binder::figure_colname).collect()
    };
    let Some(mut was) = parse(text) else { return new };
    let mut old: Vec<(Vec<String>, i32)> = Vec::new();
    each(&mut was, &mut |rf| old.push((names(rf), rf.functions.iter().find_map(ast::function_at).unwrap_or(-1))));
    if old.is_empty() {
        return new;
    }
    let Some(mut node) = parse(edited) else { return new };
    let mut old = old.into_iter();
    let mut changed = false;
    each(&mut node, &mut |rf| {
        let Some((was, at)) = old.next() else { return };
        if names(rf) == was {
            return;
        }
        let Some(first) = was.first() else { return };
        // (Several functions' columns are named by each of them, a lone one's by the alias.)
        let cols = if was.len() > 1 { log.calls.iter().find(|c| c.0 == at).map(|c| c.1.clone()).unwrap_or_default() } else { Vec::new() };
        rf.alias = Some(Alias { aliasname: first.clone(), colnames: cols.iter().map(|c| string_node(c)).collect() });
        changed = true;
    });
    if !changed {
        return new;
    }
    if expr { ast::deparse_expr(&node) } else { ast::deparse_stmt(&node) }.ok().or(new)
}

/// Whether `changes` only take columns from lists of names, or give them one. A definition that such a change can't be followed
/// in stays as it is, and says so where it is used: the ALTER isn't refused for it.
fn only_lists(changes: &[Change]) -> bool {
    changes.iter().all(|c| matches!(c, Change::AddColumn(..) | Change::DropColumn(..)))
}

/// `r`, a definition followed through `changes`; None where it is to stay as it is (`only_lists`).
fn or_left<T>(changes: &[Change], r: Result<Option<T>>) -> Result<Option<T>> {
    match r {
        Err(e) if only_lists(changes) => {
            left_behind(&e);
            Ok(None)
        }
        r => r,
    }
}

impl Ddl<'_, '_> {
    /// Bind with `f`, recording, then rename what changed in `text`. None: unchanged (or not
    /// bindable: broken before the rename, but for what a table must know).
    fn rewrite_text(
        &self,
        before: &Arc<Catalog>,
        changes: &[Change],
        text: &str,
        base: i32,
        f: impl FnOnce(&mut Binder) -> Result<()>,
    ) -> Result<Option<String>> {
        let over = self.over(self.ctx, before);
        let mut b = follower(&over, before);
        match f(&mut b) {
            Err(e) if e.code == crate::error::code::INTERNAL_ERROR => return Err(e),
            Err(e) => {
                left_behind(&e);
                return Ok(None);
            }
            Ok(()) => {}
        }
        let Some(log) = b.refs.take() else { return Ok(None) };
        let t = Text {
            text,
            base,
            log: &log,
            before,
            after: &self.cat,
            search_path: self.search_path(),
            stray: Default::default(),
        };
        let edits = t.edits(changes)?;
        let new = (!edits.is_empty()).then(|| apply(text, edits));
        let new = call_names(text, new, base != 0, &log);
        Ok(join_lists(text, new, base != 0, &log, changes))
    }

    /// A view's joins with column aliases after a column was added to a relation under them (one dropped: `join_lists`): the aliases keep standing for the same columns, the new column
    /// taking its own name (made unique among them), as Postgres shows them. None: no change.
    fn join_aliases(
        &self,
        before: &Arc<Catalog>,
        changes: &[Change],
        v: &crate::catalog::ViewDef,
        text: &str,
    ) -> Option<String> {
        if !changes.iter().any(|c| matches!(c, Change::AddColumn(..))) {
            return None;
        }
        let after = Arc::new(self.cat.clone());
        let mut node = ast::parse_stmt(text).ok()?;
        // (Bound as it was: a column added may make it ambiguous until named apart.)
        let tmp = crate::catalog::ViewDef {
            query: crate::catalog::Def { sql: text.to_string(), uses: v.query.uses.clone() },
            ..v.clone()
        };
        let over = self.over(self.ctx, before);
        let mut b = follower(&over, before);
        b.bind_view_query(&tmp).ok()?;
        let log = b.refs.take()?;
        let mut changed = false;
        for c in changes {
            // (relation, the name the column was added under)
            let Change::AddColumn(rel, name) = c else { continue };
            let rel = *rel;
            each_join(&mut node, &mut |j, locs| {
                let Some((_, rec)) = join_rec(&log, locs) else {
                    return;
                };
                if rec.aliases == 0 {
                    return;
                }
                // A new column comes after its relation's others.
                let Some(pos) = rec.cols.iter().rposition(|x| x.0 == rel).map(|p| p + 1) else {
                    return;
                };
                let Some(alias) = j.alias.as_mut() else {
                    return;
                };
                let mut names = ast::names(&alias.colnames);
                if pos >= names.len() {
                    return;
                }
                let mut u = name.clone();
                let mut i = 0;
                while names.contains(&u) {
                    i += 1;
                    u = crate::catalog::suffixed_name(name, &format!("_{i}"));
                }
                names.insert(pos, u);
                alias.colnames = names.iter().map(|n| string_node(n)).collect();
                changed = true;
            });
        }
        // A column added takes a name of its own where it would clash with a USING name.
        let text = if changed { Some(ast::deparse_stmt(&node).ok()?) } else { None };
        if changes.iter().any(|c| matches!(c, Change::AddColumn(..)))
            && using_names(&mut node, &log, &after)
            && let Ok(renamed) = ast::deparse_stmt(&node)
            // (Or its own names stay, which still bind: they only show otherwise.)
            && self.follow_view(before, v, renamed.clone()).is_ok()
        {
            return Some(renamed);
        }
        text
    }

    /// Make every stored definition follow `changes`, already made in the catalog; `before`:
    /// the catalog from before them.
    pub(super) fn follow_renames(&mut self, before: &Arc<Catalog>, changes: &[Change]) -> Result<()> {
        self.follow_texts(before, changes)?;
        // (After the texts, which are only followed where the definition is still the one of before.)
        for c in changes {
            if let Change::Column(rel, attnum) = c
                && let (Some((old, _)), Some((new, _))) = (column(before, *rel, *attnum), column(&self.cat, *rel, *attnum))
                && old != new
            {
                self.own_columns_now(*rel, None, &|c| Some(if c == old { new.clone() } else { c.to_string() }));
            }
        }
        Ok(())
    }

    /// Relation `oid`'s columns are called what `now` says (None: gone): every definition over it remembers them so, whatever
    /// its text says (`Ask::Own`). `table`: the table while a command has it, else the catalog's.
    pub(super) fn own_columns_now(&mut self, oid: u32, table: Option<&mut crate::catalog::Table>, now: &dyn Fn(&str) -> Option<String>) {
        use crate::catalog::Def;
        let fix = |d: &mut Def| -> bool {
            let Some(uses) = d.uses.own_columns_now(now) else { return false };
            d.uses = Arc::new(uses);
            true
        };
        let fix_table = |t: &mut crate::catalog::Table| -> bool {
            let mut n = 0;
            for c in &mut t.columns {
                n += c.default.iter_mut().chain(&mut c.generated).filter_map(|d| fix(d).then_some(())).count();
            }
            for c in &mut t.constraints {
                match &mut c.kind {
                    ConstraintKind::Check { expr, .. } => n += usize::from(fix(expr)),
                    ConstraintKind::Exclusion { ops, .. } => n += ops.iter_mut().filter_map(|d| fix(d).then_some(())).count(),
                    _ => {}
                }
            }
            n += t.partkey.iter_mut().flat_map(|k| &mut k.cols).filter_map(|k| k.expr.as_mut()).filter_map(|d| fix(d).then_some(())).count();
            n > 0
        };
        match table {
            Some(t) => drop(fix_table(t)),
            None => {
                if let Some(mut t) = self.cat.tables.get(&oid).map(|t| (**t).clone())
                    && fix_table(&mut t)
                {
                    self.cat.put_storage(t);
                }
            }
        }
        for ix in self.cat.indexes.values().filter(|ix| ix.table == oid).cloned().collect::<Vec<_>>() {
            let mut ix = (*ix).clone();
            let keys = ix.columns.iter_mut().filter_map(|c| if let IndexKey::Expr(d) = &mut c.key { fix(d).then_some(()) } else { None }).count();
            if ix.predicate.as_mut().is_some_and(&fix) || keys > 0 {
                self.cat.put_index(ix);
            }
        }
        for s in self.cat.statistics.values_mut().filter(|s| s.table == oid) {
            let mut n = (**s).clone();
            if n.exprs.iter_mut().filter_map(|d| fix(d).then_some(())).count() > 0 {
                *s = Arc::new(n);
            }
        }
        for p in self.cat.policies.values_mut().filter(|p| p.table == oid) {
            let mut n = (**p).clone();
            if n.qual.iter_mut().chain(&mut n.with_check).filter_map(|d| fix(d).then_some(())).count() > 0 {
                *p = Arc::new(n);
            }
        }
        for t in self.cat.triggers.values_mut().filter(|t| t.table == oid) {
            let mut n = (**t).clone();
            if n.when.as_mut().is_some_and(&fix) {
                *t = Arc::new(n);
            }
        }
        for r in self.cat.rules.values_mut().filter(|r| r.table == oid) {
            let mut n = (**r).clone();
            if n.qual.iter_mut().chain(&mut n.actions).filter_map(|d| fix(d).then_some(())).count() > 0 {
                *r = Arc::new(n);
            }
        }
        for p in self.cat.publications.values_mut().filter(|p| p.rels.iter().any(|r| r.rel == oid)) {
            let mut n = (**p).clone();
            if n.rels.iter_mut().filter(|r| r.rel == oid).filter_map(|r| r.qual.as_mut()).filter_map(|d| fix(d).then_some(())).count() > 0 {
                *p = Arc::new(n);
            }
        }
    }

    /// `follow_renames`, the texts that name what `changes` changed.
    fn follow_texts(&mut self, before: &Arc<Catalog>, changes: &[Change]) -> Result<()> {
        let words: Vec<String> = changes.iter().flat_map(|c| words(before, c)).collect();
        if words.is_empty() {
            return Ok(());
        }
        let hit = |s: &str| mentions(s, &words);
        let hit_def = |d: &crate::catalog::Def| hit(&d.sql);
        // Views and materialized views. (Those whose query may name a word: the views map's
        // word index, when it can look all of them up.)
        let mut named_views = std::collections::BTreeSet::new();
        let views: Vec<&Arc<crate::catalog::ViewDef>> =
            if crate::catalog::relindex::words_lookup(&before.views.ix().words, &words, &mut named_views) {
                named_views.iter().filter_map(|o| before.views.get(o)).collect()
            } else {
                before.views.values().collect()
            };
        // (Those a view reads before it, so that each is bound over definitions that bind.)
        let mut ordered: Vec<&Arc<crate::catalog::ViewDef>> = Vec::new();
        fn order<'v>(cat: &'v Catalog, v: &'v Arc<crate::catalog::ViewDef>, seen: &mut HashSet<u32>, out: &mut Vec<&'v Arc<crate::catalog::ViewDef>>) {
            if !seen.insert(v.oid) {
                return;
            }
            for (_, oid) in v.query.uses.users() {
                if let Some(under) = cat.views.get(&oid) {
                    order(cat, under, seen, out);
                }
            }
            out.push(v);
        }
        let mut seen = HashSet::new();
        for v in &views {
            order(before, v, &mut seen, &mut ordered);
        }
        for v in ordered {
            // (One that went with what changed: nothing to follow.)
            if !hit(&v.query.sql) || !self.cat.views.contains_key(&v.oid) {
                continue;
            }
            // (A column added only renames what clashes with it: `join_aliases`.)
            let added = changes.iter().any(|c| matches!(c, Change::AddColumn(..)));
            let mut q = if added {
                None
            } else {
                or_left(changes, self.rewrite_text(before, changes, &v.query.sql, 0, |b| b.bind_view_query(v).map(|_| ())))?
            };
            // Joins with column aliases over a relation whose columns came or went.
            let text = q.clone().unwrap_or_else(|| v.query.sql.clone());
            if let Some(j) = self.join_aliases(before, changes, v, &text) {
                q = Some(j);
            }
            let Some(q) = q else {
                continue;
            };
            if let Some(cur) = self.cat.views.get(&v.oid).cloned()
                && cur.query == v.query
            {
                let mut nv = (*cur).clone();
                if let Some(followed) = or_left(changes, self.follow_view(before, v, keep_names(&v.query.sql, q, false)).map(Some))? {
                    nv.query = followed;
                    self.cat.put_view(nv);
                }
            }
        }
        // Tables: defaults, generation expressions, CHECK constraints, partition keys.
        // (A column added or dropped changes only the column lists of FROM items, which these
        // expressions never have: no subqueries in defaults, constraints, keys or WHEN.)
        let exprs = if changes
            .iter()
            .all(|c| matches!(c, Change::AddColumn(..) | Change::DropColumn(..)))
        {
            0
        } else {
            usize::MAX
        };
        // (Only the tables and indexes whose texts may name a word: the maps' word indexes,
        // when they can look all of them up.)
        let indexed = |ix: &crate::catalog::pmap::PHash<String, crate::catalog::pmap::Counts>| {
            let mut out = std::collections::BTreeSet::new();
            crate::catalog::relindex::words_lookup(ix, &words, &mut out).then_some(out)
        };
        let named_tables = indexed(&before.tables.ix().words);
        let tables: Vec<&Arc<crate::catalog::Table>> = match &named_tables {
            Some(s) => s.iter().filter_map(|o| before.tables.get(o)).collect(),
            None => before.tables.values().collect(),
        };
        for t in tables.into_iter().take(exprs) {
            // (Only tables with a text that may name something changed are copied.)
            let named = t.columns.iter().any(|c| c.default.iter().chain(&c.generated).any(hit_def))
                || t.constraints.iter().any(|con| match &con.kind {
                    ConstraintKind::Check { expr, .. } => hit_def(expr),
                    ConstraintKind::Exclusion { ops, .. } => ops.iter().any(hit_def),
                    _ => false,
                })
                || t.partkey.iter().any(|pk| pk.cols.iter().any(|k| k.expr.as_ref().is_some_and(hit_def)));
            if !named {
                continue;
            }
            let Some(cur) = self.cat.tables.get(&t.oid).cloned() else {
                continue;
            };
            let mut nt = (*cur).clone();
            let mut changed = false;
            let mut follow = |d: &crate::catalog::Def, was: Place, now: Place, to: Option<&mut crate::catalog::Def>| -> Result<()> {
                if hit_def(d)
                    && let Some(to) = to.filter(|to| **to == *d)
                    && let Some(new) = self.follow_at(before, changes, was, now, d)?
                {
                    *to = new;
                    changed = true;
                }
                Ok(())
            };
            for (i, c) in t.columns.iter().enumerate() {
                let Some(now) = cur.columns.get(i) else { continue };
                if let Some(d) = &c.default {
                    follow(d, Place::Default(&c.ty, &c.name), Place::Default(&now.ty, &now.name), nt.columns[i].default.as_mut())?;
                }
                if let Some(d) = &c.generated {
                    follow(d, Place::Generated(t, &c.ty, &c.name), Place::Generated(&cur, &now.ty, &now.name), nt.columns[i].generated.as_mut())?;
                }
            }
            for (i, con) in t.constraints.iter().enumerate() {
                if let ConstraintKind::Check { expr, .. } = &con.kind
                    && let Some(ConstraintKind::Check { expr: to, .. }) = nt.constraints.get_mut(i).map(|c| &mut c.kind)
                {
                    follow(expr, Place::Check(t), Place::Check(&cur), Some(to))?;
                }
                if let ConstraintKind::Exclusion { ops, index } = &con.kind
                    && ops.iter().any(hit_def)
                    && let Some(ConstraintKind::Exclusion { ops: to, .. }) = nt.constraints.get_mut(i).map(|c| &mut c.kind)
                {
                    let types = self.exclusion_types(&cur, *index);
                    for ((op, to), ty) in ops.iter().zip(to).zip(&types) {
                        if let Some(ty) = ty {
                            follow(op, Place::Exclude(ty), Place::Exclude(ty), Some(to))?;
                        }
                    }
                }
            }
            if let (Some(pk), Some(npk)) = (&t.partkey, &mut nt.partkey) {
                for (k, to) in pk.cols.iter().zip(&mut npk.cols) {
                    if let Some(d) = &k.expr {
                        follow(d, Place::Key(t), Place::Key(&cur), to.expr.as_mut())?;
                    }
                }
            }
            if changed {
                self.cat.put_storage(nt);
            }
        }
        // Index expressions and predicates.
        let named_indexes = indexed(&before.indexes.ix().words);
        let indexes: Vec<&Arc<crate::catalog::Index>> = match &named_indexes {
            Some(s) => s.iter().filter_map(|o| before.indexes.get(o)).collect(),
            None => before.indexes.values().collect(),
        };
        for ix in indexes.into_iter().take(exprs) {
            if !ix.predicate.as_ref().is_some_and(hit_def) && !ix.columns.iter().any(|c| matches!(&c.key, IndexKey::Expr(d) if hit_def(d))) {
                continue;
            }
            let (Some(t), Some(now), Some(cur)) =
                (before.index_table(ix.table), self.cat.index_table(ix.table), self.cat.indexes.get(&ix.oid).cloned())
            else {
                continue;
            };
            let mut nix = (*cur).clone();
            let mut changed = false;
            for (c, to) in ix.columns.iter().zip(&mut nix.columns) {
                if let (IndexKey::Expr(d), IndexKey::Expr(to)) = (&c.key, &mut to.key)
                    && hit_def(d)
                    && to == d
                    && let Some(new) = self.follow_at(before, changes, Place::Key(&t), Place::Key(&now), d)?
                {
                    *to = new;
                    changed = true;
                }
            }
            if let Some(d) = ix.predicate.as_ref().filter(|d| hit_def(d))
                && nix.predicate.as_ref() == Some(d)
                && let Some(new) = self.follow_at(before, changes, Place::Predicate(&t), Place::Predicate(&now), d)?
            {
                nix.predicate = Some(new);
                changed = true;
            }
            if changed {
                self.cat.put_index(nix);
            }
        }
        // Statistics objects' expressions.
        for st in before.statistics.values().take(exprs) {
            if !st.exprs.iter().any(hit_def) {
                continue;
            }
            let (Some(t), Some(now), Some(cur)) =
                (before.index_table(st.table), self.cat.index_table(st.table), self.cat.statistics.get(&st.oid).cloned())
            else {
                continue;
            };
            if cur.exprs != st.exprs {
                continue;
            }
            let mut ns = (*cur).clone();
            for d in ns.exprs.iter_mut().filter(|d| hit_def(d)) {
                if let Some(new) = self.follow_at(before, changes, Place::Key(&t), Place::Key(&now), d)? {
                    *d = new;
                }
            }
            if ns.exprs != cur.exprs {
                self.cat.statistics.insert(ns.oid, Arc::new(ns));
            }
        }
        // Policies.
        for p in before.policies.values() {
            let (Some(t), Some(now)) = (before.tables.get(&p.table), self.cat.tables.get(&p.table).cloned()) else {
                continue;
            };
            // (One that went with what changed: nothing to follow.)
            if !self.cat.policies.contains_key(&p.oid) {
                continue;
            }
            let rw = |d: &Option<crate::catalog::Def>| match d.as_ref().filter(|d| hit_def(d)) {
                Some(d) => self.follow_at(before, changes, Place::Policy(t), Place::Policy(&now), d),
                None => Ok(None),
            };
            let (qual, check) = (rw(&p.qual)?, rw(&p.with_check)?);
            if (qual.is_some() || check.is_some())
                && let Some(cur) = self.cat.policies.get(&p.oid).cloned()
                && cur.qual == p.qual
                && cur.with_check == p.with_check
            {
                let mut np = (*cur).clone();
                if qual.is_some() {
                    np.qual = qual;
                }
                if check.is_some() {
                    np.with_check = check;
                }
                self.cat.policies.insert(np.oid, Arc::new(np));
            }
        }
        // The defaults of views' columns.
        for v in views.into_iter().take(exprs).filter(|v| v.defaults.iter().flatten().any(hit_def)) {
            let Some(cur) = self.cat.views.get(&v.oid).cloned() else { continue };
            let mut nv = (*cur).clone();
            for (i, to) in nv.defaults.iter_mut().enumerate() {
                if let (Some(to), Some(Some(d)), Some((name, ty)), Some((now, now_ty))) = (to, v.defaults.get(i), v.columns.get(i), cur.columns.get(i))
                    && hit_def(d)
                    && to == d
                    && let Some(new) = self.follow_at(before, changes, Place::Default(ty, name), Place::Default(now_ty, now), d)?
                {
                    *to = new;
                }
            }
            if nv.defaults != cur.defaults {
                self.cat.put_view(nv);
            }
        }
        // Trigger WHEN conditions.
        let table_of = |cat: &Catalog, oid: u32| cat.tables.get(&oid).cloned().or_else(|| cat.views.get(&oid).map(|v| v.as_table()));
        for tg in before.triggers.values().take(exprs) {
            if let Some(d) = tg.when.as_ref().filter(|d| hit_def(d))
                && let (Some(t), Some(now)) = (before.when_table(tg), self.cat.when_table(tg))
                && let Some(new) = self.follow_at(before, changes, Place::When(&t), Place::When(&now), d)?
                && let Some(cur) = self.cat.triggers.get(&tg.oid).cloned()
                && cur.when.as_ref() == Some(d)
            {
                let mut nt = (*cur).clone();
                nt.when = Some(new);
                self.cat.triggers.insert(nt.oid, Arc::new(nt));
            }
        }
        // Publications' row filters.
        for p in before.publications.values().take(exprs) {
            for r in p.rels.iter().filter(|r| r.qual.as_ref().is_some_and(hit_def)) {
                if let (Some(d), Some(t), Some(now)) = (&r.qual, before.tables.get(&r.rel), self.cat.tables.get(&r.rel).cloned())
                    && let Some(new) = self.follow_at(before, changes, Place::Predicate(t), Place::Predicate(&now), d)?
                    && let Some(mut np) = self.cat.publications.get(&p.oid).map(|p| (**p).clone())
                    && let Some(to) = np.rels.iter_mut().find(|x| x.oid == r.oid && x.qual.as_ref() == Some(d))
                {
                    to.qual = Some(new);
                    self.cat.publications.insert(np.oid, Arc::new(np));
                }
            }
        }
        // Domains' defaults and CHECKs.
        for d in before.domains.values() {
            if !d.default.as_ref().is_some_and(hit_def) && !d.checks.iter().any(|(_, c)| hit_def(c)) {
                continue;
            }
            let Some(cur) = self.cat.domains.get(&d.oid).cloned() else {
                continue;
            };
            if cur.checks != d.checks || cur.default != d.default {
                continue;
            }
            let mut nd = (*cur).clone();
            for (_, c) in nd.checks.iter_mut().filter(|(_, c)| hit_def(c)) {
                if let Some(new) = self.follow_at(before, changes, Place::Domain(&d.base, d.over()), Place::Domain(&cur.base, cur.over()), c)? {
                    *c = new;
                }
            }
            if let Some(x) = nd.default.as_mut().filter(|x| hit_def(x))
                && let Some(new) = self.follow_at(before, changes, Place::Default(&d.base, &d.name), Place::Default(&cur.base, &cur.name), x)?
            {
                *x = new;
            }
            if nd.checks != cur.checks || nd.default != cur.default {
                self.cat.domains.insert(nd.oid, Arc::new(nd));
            }
        }
        // Rules: the condition and each action.
        for r in before.rules.values() {
            if !r.qual.iter().chain(&r.actions).any(hit_def) {
                continue;
            }
            let (Some(table), Some(now), Some(cur)) = (table_of(before, r.table), table_of(&self.cat, r.table), self.cat.rules.get(&r.oid).cloned()) else {
                continue;
            };
            if cur.qual != r.qual || cur.actions != r.actions {
                continue;
            }
            let on = (r.event, r.instead);
            let after = Arc::new(self.cat.clone());
            let renamed = |c: &str| {
                let i = table.live_columns().find(|(_, x)| x.name == c)?.0;
                Some(now.columns.get(i)?.name.clone())
            };
            // (Each bound without the others, whose positions are in their own texts.)
            let follow_part = |d: &crate::catalog::Def, qual: bool| -> Result<Option<crate::catalog::Def>> {
                // (Nobody can tell what it means: it stays as it is, and in nobody's way.)
                if d.uses.is_broken() {
                    return Ok(None);
                }
                let parse = |s: &str| if qual { ast::parse_written_expr(s) } else { ast::parse_written_stmt(s) };
                let (old, _) = if qual { d.look_expr()? } else { d.look()? }.apart();
                fn parts(n: &pg_query::protobuf::Node, qual: bool) -> (Option<&pg_query::protobuf::Node>, Option<&pg_query::protobuf::Node>) {
                    if qual { (Some(n), None) } else { (None, Some(n)) }
                }
                let (q, a) = parts(&old, qual);
                let bind = |b: &mut Binder| b.in_def(d, |b| b.check_rule(&table, r.event, q, a.map_or(&[], std::slice::from_ref), r.instead).map(|_| ()));
                let Some(new) = self.rewrite_text(before, changes, &d.sql, if qual { EXPR_BASE } else { 0 }, bind)? else {
                    return Ok(None);
                };
                let sql = keep_names(&d.sql, new, qual);
                let new = parse(&sql)?;
                let (nq, na) = parts(&new, qual);
                let uses = follow(
                    &d.uses,
                    renamed,
                    |m| crate::sql::ruleutils::rule_every_way(&self.over(self.ctx, before), before, &table, on, q, a, m).map(|_| ()),
                    |m| crate::sql::ruleutils::rule_every_way(&self.over(self.ctx, &after), &after, &now, on, nq, na, m).map(|_| ()),
                )?;
                Ok(Some(crate::catalog::Def { sql, uses }))
            };
            let mut nr = (*cur).clone();
            if let Some(q) = nr.qual.as_mut().filter(|q| hit_def(q))
                && let Some(new) = or_left(changes, follow_part(q, true))?
            {
                *q = new;
            }
            for a in nr.actions.iter_mut().filter(|a| hit_def(a)) {
                if let Some(new) = or_left(changes, follow_part(a, false))? {
                    *a = new;
                }
            }
            // (One that only has the word: stored anew, it would be a change to its table for whoever else changes the schema.)
            if nr.qual != cur.qual || nr.actions != cur.actions {
                self.cat.rules.insert(nr.oid, Arc::new(nr));
            }
        }
        // SQL-standard function bodies, statement by statement.
        for f in before.functions.values() {
            if f.sql_body.is_none() || !hit(&f.body) || !self.cat.functions.contains_key(&f.oid) {
                continue;
            }
            let Ok(stmts) = crate::sql::parse::parse(&f.body) else {
                continue;
            };
            let args: Vec<Expr> = f
                .args
                .iter()
                .map(|(_, t)| Expr::Const(Value::Null, t.clone()))
                .collect();
            let mut edits = Vec::new();
            for raw in &stmts {
                let start = (raw.stmt_location.max(0) as usize).min(f.body.len());
                let text = crate::sql::parse::stmt_text(&f.body, raw);
                let lead = f.body[start..].len() - f.body[start..].trim_start().len();
                let text = text.trim_end_matches(';');
                if !hit(text) {
                    continue;
                }
                let one = crate::catalog::Function {
                    body: text.into(),
                    body_at: crate::sql::parse::stmt_offset(&f.body, raw),
                    config: Vec::new(),
                    security_definer: false,
                    ..(**f).clone()
                };
                let over = self.over(self.ctx, before);
                let mut b = follower(&over, before);
                match b.bind_own_body(&one, &args) {
                    Err(e) if e.code == crate::error::code::INTERNAL_ERROR && !only_lists(changes) => return Err(e),
                    Err(e) => {
                        left_behind(&e);
                        continue;
                    }
                    Ok(_) => {}
                }
                let Some(log) = b.refs.take() else {
                    continue;
                };
                let t = Text {
                    text,
                    base: 0,
                    log: &log,
                    before,
                    after: &self.cat,
                    search_path: self.search_path(),
                    stray: Default::default(),
                };
                let off = start + lead;
                let mine = t.edits(changes)?;
                let new = (!mine.is_empty()).then(|| apply(text, mine));
                let new = call_names(text, new, false, &log);
                if let Some(new) = join_lists(text, new, false, &log, changes) {
                    // The statement as a whole (its output names kept).
                    edits.push(Edit {
                        start: off,
                        end: off + text.len(),
                        text: keep_names(text, new, false),
                    });
                }
            }
            if edits.is_empty() {
                continue;
            }
            let body = apply(&f.body, edits);
            if let Some(cur) = self.cat.functions.get(&f.oid).cloned()
                && cur.body == f.body
            {
                let mut nf = (*cur).clone();
                nf.body = body.into();
                if f.uses.is_made() {
                    let after = Arc::new(self.cat.clone());
                    let uses = follow(
                        &f.uses,
                        |_| None,
                        |m| crate::sql::ruleutils::body_every_way(&self.over(self.ctx, before), before, f, m).map(|_| ()),
                        |m| crate::sql::ruleutils::body_every_way(&self.over(self.ctx, &after), &after, &nf, m).map(|_| ()),
                    );
                    let Some(uses) = or_left(changes, uses.map(Some))? else { continue };
                    nf.uses = uses;
                }
                self.cat.functions.insert(nf.oid, Arc::new(nf));
            }
        }
        Ok(())
    }
}

// ── a new view's query, as stored ──

/// Fixes in a view's query what Postgres's stored tree fixes when the view is made: the
/// columns a star stands for, the columns a NATURAL join joins on, the relations named (by
/// schema), and the output names of FROM subqueries and WITH queries.
struct Normalize<'x> {
    log: &'x RefLog,
    natural: &'x std::collections::HashMap<usize, Vec<String>>,
    cat: &'x Catalog,
    changed: bool,
}

fn string_node(s: &str) -> pg_query::protobuf::Node {
    ast::mk(pg_query::NodeEnum::String(pg_query::protobuf::String {
        sval: s.to_string(),
    }))
}

impl Normalize<'_> {
    /// A statement or an expression, and every query in it, wherever one can stand.
    fn all(&mut self, n: &mut pg_query::protobuf::Node) {
        crate::stack::with_tree_headroom(|| {
            each_select(n, &mut |s| self.targets(&mut s.target_list, false));
            crate::sql::nodewalk::node(n, &mut |n| self.one(n));
        });
    }

    fn one(&mut self, n: &mut pg_query::protobuf::Node) {
        use pg_query::NodeEnum as N;
        let returning = match n.node.as_mut() {
            Some(N::InsertStmt(s)) => s.returning_clause.as_mut(),
            Some(N::UpdateStmt(s)) => s.returning_clause.as_mut(),
            Some(N::DeleteStmt(s)) => s.returning_clause.as_mut(),
            Some(N::MergeStmt(s)) => s.returning_clause.as_mut(),
            Some(N::CommonTableExpr(c)) => return self.named(c.ctequery.as_deref_mut()),
            Some(N::RangeSubselect(r)) => return self.named(r.subquery.as_deref_mut()),
            Some(N::RangeVar(rv)) => return self.relation(rv),
            Some(N::JoinExpr(j)) => return self.join(j),
            _ => return,
        };
        if let Some(r) = returning {
            self.targets(&mut r.exprs, false);
        }
    }

    /// A query that others read by its output names: its first arm has them all written.
    fn named(&mut self, q: Option<&mut pg_query::protobuf::Node>) {
        let Some(pg_query::NodeEnum::SelectStmt(s)) = q.and_then(|q| q.node.as_mut()) else { return };
        let mut s = &mut **s;
        while s.larg.is_some() {
            s = s.larg.as_deref_mut().expect("checked");
        }
        self.targets(&mut s.target_list, true);
    }

    /// A select or RETURNING list.
    fn targets(&mut self, list: &mut Vec<pg_query::protobuf::Node>, named: bool) {
        use pg_query::NodeEnum as N;
        use pg_query::protobuf as pb;
        let mut targets = Vec::with_capacity(list.len());
        for mut t in std::mem::take(list) {
            if let Some(N::ResTarget(rt)) = t.node.as_mut() {
                // A star: the columns it stands for, under their names.
                if let Some(N::ColumnRef(c)) = rt.val.as_deref().and_then(|v| v.node.as_ref())
                    && matches!(c.fields.last().and_then(|f| f.node.as_ref()), Some(N::AStar(_)))
                {
                    if let Some((_, Some(items))) =
                        self.log.stars.iter().find(|(loc, _)| *loc == c.location)
                    {
                        for (quals, name) in items {
                            let fields = (quals.iter().chain(std::iter::once(name)))
                                .map(|q| string_node(q))
                                .collect();
                            targets.push(ast::mk(N::ResTarget(Box::new(pb::ResTarget {
                                name: name.clone(),
                                indirection: Vec::new(),
                                val: Some(Box::new(ast::mk(N::ColumnRef(pb::ColumnRef {
                                    fields,
                                    location: -1,
                                })))),
                                location: -1,
                            }))));
                        }
                        self.changed = true;
                        continue;
                    }
                    targets.push(t);
                    continue;
                }
                if let Some(v) = rt.val.as_deref().filter(|_| named && rt.name.is_empty()) {
                    rt.name = crate::sql::binder::figure_colname(v);
                    self.changed = true;
                }
            }
            targets.push(t);
        }
        *list = targets;
    }

    fn relation(&mut self, rv: &mut pg_query::protobuf::RangeVar) {
        if rv.schemaname.is_empty()
            && let Some(r) = (self.log.rels.iter()).find(|r| r.loc == rv.location && r.how == RelUse::From)
            && let Some((schema, name, _)) = rel_names(self.cat, r.oid)
            && name == rv.relname
        {
            rv.schemaname = schema;
            self.changed = true;
        }
    }

    fn join(&mut self, j: &mut pg_query::protobuf::JoinExpr) {
        let key = j as *const pg_query::protobuf::JoinExpr as usize;
        // (Some are bound as a copy: a window's, an UPDATE's.)
        let place = ast::join_place(j);
        if j.is_natural
            && let Some(cols) = self.natural.get(&key).or_else(|| self.log.naturals.iter().find(|n| n.0 == place).map(|n| &n.1))
        {
            join_on(j, cols);
            self.changed = true;
        }
    }
}

/// NATURAL JOIN `j` as the columns `cols` it joins on, marked as the engine's list.
pub(crate) fn join_on(j: &mut pg_query::protobuf::JoinExpr, cols: &[String]) {
    j.is_natural = false;
    j.using_clause = cols.iter().map(|c| string_node(c)).collect();
    if !cols.is_empty() {
        j.using_clause.push(string_node(ast::IMPLICIT_USING));
    }
    // No common columns: a cross join (`ON TRUE` for an outer one).
    if cols.is_empty() && j.jointype != pg_query::protobuf::JoinType::JoinInner as i32 {
        j.quals = Some(Box::new(ast::mk(pg_query::NodeEnum::AConst(pg_query::protobuf::AConst {
            isnull: false,
            location: -1,
            val: Some(pg_query::protobuf::a_const::Val::Boolval(pg_query::protobuf::Boolean { boolval: true })),
        }))));
    }
}

/// Each query level in a statement or expression, wherever one can stand, the arms of a set operation too.
fn each_select(n: &mut pg_query::protobuf::Node, f: &mut dyn FnMut(&mut pg_query::protobuf::SelectStmt)) {
    fn arms(s: &mut pg_query::protobuf::SelectStmt, f: &mut dyn FnMut(&mut pg_query::protobuf::SelectStmt)) {
        f(s);
        for x in [s.larg.as_deref_mut(), s.rarg.as_deref_mut()].into_iter().flatten() {
            arms(x, f);
        }
    }
    crate::sql::nodewalk::node(n, &mut |n| {
        if let Some(pg_query::NodeEnum::SelectStmt(s)) = n.node.as_mut() {
            arms(s, f);
        }
    });
}

impl Ddl<'_, '_> {
    /// Whether two texts of a query give the same columns of the same relations.
    fn reads_alike(&self, cat: &Arc<Catalog>, a: &str, b: &str) -> bool {
        let over = self.over(self.ctx, cat);
        let read = |text: &str| -> Option<Vec<(String, u32, i16, String)>> {
            let mut b = Binder::of_bound(&over, Vec::new());
            b.cat = cat.clone();
            b.unplanned = true;
            let q = b.bind_statement(&ast::parse_written_stmt(text).ok()?).ok()?;
            Some(q.cols.iter().map(|c| (c.name.clone(), c.table, c.attnum, c.ty.display())).collect())
        };
        read(a).is_some_and(|x| Some(x) == read(b))
    }

    /// A new view's (or materialized view's) stored query normalized (`Normalize`); None to keep
    /// it. `cols`: its output columns, as bound. The result must bind to the same columns and
    /// print the same.
    fn normalized_view_query(
        &self,
        original: &str,
        cols: &[crate::sql::plan::OutCol],
        names: &[String],
    ) -> Result<Option<String>> {
        let cat = Arc::new(self.cat.clone());
        let bind = |b: &mut Binder, n: &pg_query::protobuf::Node| b.bind_statement(n).map(|_| ());
        // Relations, NATURAL joins, stars, output names.
        let (mut text, mut changed) = self.normalize_pass(&cat, original, &bind)?;
        // The names Postgres gives USING columns and the columns around them; then the
        // stars they let be written out.
        let mut renamed = false;
        if let Ok(mut node) = ast::parse_written_stmt(&text) {
            let over = self.over(self.ctx, &cat);
            let mut b = recorder(&over, &cat, Of::Tree);
            if b.bind_statement(&node).is_ok()
                && let Some(log) = b.refs.take()
                && using_names(&mut node, &log, &cat)
                // (Only how it shows: a query that doesn't bind under those names, or reads other columns, keeps its own.)
                && let Ok((t, _)) = ast::deparse_stmt(&node).and_then(|t| self.normalize_pass(&cat, &t, &bind))
                && self.reads_alike(&cat, &text, &t)
            {
                text = t;
                changed = true;
                renamed = true;
            }
        }
        if let Some(q) = self.qualify_names(&cat, &text) {
            text = q;
            changed = true;
        }
        if !changed {
            return Ok(None);
        }
        // The same columns …
        let over = self.over(self.ctx, &cat);
        let mut b = Binder::new(&over, Vec::new());
        b.cat = cat.clone();
        b.unplanned = true;
        let bound = b.bind_statement(&ast::parse_written_stmt(&text)?)?;
        if bound.cols.len() != cols.len()
            || bound
                .cols
                .iter()
                .zip(cols)
                .any(|(a, b)| a.name != b.name || a.ty != b.ty)
        {
            return Ok(None);
        }
        // … printed the same (with names resolving as the deparser's do), unless names were
        // given (which show).
        if !renamed {
            let ctx = self.ctx.child(self.ctx.params);
            for pretty in [false, true] {
                let def = |query: &str| {
                    crate::sql::ruleutils::query_def(&ctx, query, names.to_vec(), pretty)
                };
                if def(original) != def(&text) {
                    return Ok(None);
                }
            }
        }
        Ok(Some(text))
    }

    /// One `Normalize` pass over a statement's text, which `bind` binds: the text, and whether it changed.
    fn normalize_pass(&self, cat: &Arc<Catalog>, text: &str, bind: &dyn Fn(&mut Binder, &pg_query::protobuf::Node) -> Result<()>) -> Result<(String, bool)> {
        let node = ast::parse_written_stmt(text)?;
        let over = self.over(self.ctx, cat);
        let mut b = recorder(&over, cat, Of::Tree);
        bind(&mut b, &node).map_err(|e| e.without_position())?;
        let log = b.refs.take().ok_or_else(|| crate::error::internal("definition not recorded"))?;
        let natural = std::mem::take(&mut b.natural_using);
        drop(b);
        let mut node = node;
        let mut n = Normalize {
            log: &log,
            natural: &natural,
            cat,
            changed: false,
        };
        n.all(&mut node);
        if !n.changed {
            return Ok((text.to_string(), false));
        }
        Ok((ast::deparse_stmt(&node)?, true))
    }
}

impl Ddl<'_, '_> {
    /// A statement's text with the relations, functions, types and reg* literals it names
    /// without a schema qualified (they keep naming the same objects, whatever the search
    /// path, as Postgres's stored oids do). None: nothing to qualify.
    fn qualify_names(&self, cat: &Arc<Catalog>, text: &str) -> Option<String> {
        let node = ast::parse_stmt(text).ok()?;
        let over = self.over(self.ctx, cat);
        let mut b = recorder(&over, cat, Of::Tree);
        b.bind_statement(&node).ok()?;
        let log = b.refs.take()?;
        qualify_text(text, &log, cat, self.search_path(), false).ok().flatten()
    }
}

/// A definition whose names are found by the running statement's search path: the statement's own
/// tree, or a text the engine printed under that path to make the definition anew. It is no
/// stored text: `Ddl::store_expr` (and `store_query`, `store_rule`, `store_body`) bind it once and
/// make the text the catalog keeps, which names the user's objects with their schemas. Nothing
/// else may put a definition's text into the catalog.
pub(super) enum Written<'n> {
    Tree(&'n pg_query::protobuf::Node),
    Printed(String),
}

impl<'n> From<&'n pg_query::protobuf::Node> for Written<'n> {
    fn from(n: &'n pg_query::protobuf::Node) -> Self {
        Written::Tree(n)
    }
}

/// Where a definition printed under a column's old type goes back (`Ddl::reprints`).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Reprint {
    /// The CHECK constraint with this oid.
    Check(u32),
    /// An index's nth key.
    Key(u32, usize),
    /// An index's predicate.
    Predicate(u32),
    /// An exclusion constraint's operator of a key.
    Operator(u32, usize),
}

/// Where a definition goes back that reads a field of another relation's row type (`Ddl::row_readers`).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum RowReader {
    /// A domain's nth CHECK.
    Domain(u32, usize),
    /// A table's CHECK constraint.
    Check(u32, u32),
    /// `Reprint::Key` or `Reprint::Predicate`, of an index of this table; `Reprint::Operator`, of a constraint of it.
    Index(u32, Reprint),
}

/// The table of a definition whose text a rename changed. `old` binds the text as it was, `new` as it
/// is, each in the same ways: the questions come up in the same order, and get the same answers
/// (`Reading::Follow`). `columns`: what the columns of the table it is over are called now.
fn follow(
    uses: &Arc<crate::sql::binder::decisions::Decisions>,
    columns: impl Fn(&str) -> Option<String>,
    old: impl FnOnce(crate::sql::binder::decisions::Mode) -> Result<()>,
    new: impl FnOnce(crate::sql::binder::decisions::Mode) -> Result<()>,
) -> Result<Arc<crate::sql::binder::decisions::Decisions>> {
    use crate::sql::binder::decisions::{Answer, Decisions, Mode, Reading};
    let trace = Arc::new(Reading::Trace(uses.clone(), Default::default()));
    old(Mode::Stored(trace.clone()))?;
    let Reading::Trace(_, seen) = &*trace else { unreachable!() };
    let mut trace = std::mem::take(&mut *seen.lock());
    for (_, a) in &mut trace {
        match a {
            Answer::Columns(known) => *known = known.iter().filter_map(|c| columns(c)).collect(),
            Answer::Column(c) if c.own => {
                if let Some(now) = c.name.as_deref().and_then(&columns) {
                    c.name = Some(now);
                }
            }
            _ => {}
        }
    }
    let mut table = Decisions::recording();
    table.casts = uses.casts.clone();
    let follow = Arc::new(Reading::Follow {
        trace,
        at: Default::default(),
        casts: table.casts.clone(),
        table: table.into(),
    });
    new(Mode::Stored(follow.clone()))?;
    let Reading::Follow { table, .. } = &*follow else { unreachable!() };
    let mut table = table.lock().clone();
    // (What only a look into a called function's body leads to ask.)
    table.keep(uses);
    Ok(Arc::new(table))
}

/// The default of a serial column over sequence `name`, as if written.
fn sequence_default(schema: &str, name: &str) -> String {
    format!("pg_catalog.nextval({}::pg_catalog.regclass)", quote_literal(&qualified(schema, name)))
}

impl Ddl<'_, '_> {
    /// `ctx` over `cat`, the names of the command's statement looked up as they are after what it waited for (`Ddl::path`).
    pub(super) fn names_over<'x>(&self, ctx: &'x crate::exec::ExecCtx, cat: &Arc<Catalog>) -> crate::exec::ExecCtx<'x> {
        let path = if ctx.search_path == self.ctx.search_path { self.search_path() } else { &ctx.search_path };
        ctx.child_over_by(cat.clone(), path.clone())
    }

    /// A context to bind definitions over `cat` in, whose names (regclass input ...) are `cat`'s too.
    pub(super) fn over<'x>(&self, ctx: &'x crate::exec::ExecCtx, cat: &Arc<Catalog>) -> crate::exec::ExecCtx<'x> {
        let ctx = self.names_over(ctx, cat);
        #[cfg(test)]
        super::stored_tests::before_binding(self);
        ctx
    }

    /// The stored text of an expression the statement wrote: bound by `bind` as the statement
    /// means it, the relations, functions, operators, types, collations and reg* literals it
    /// names without a schema qualified, so that it keeps naming the same objects under any
    /// search path, as Postgres's stored trees (which name them by oid) do.
    pub(super) fn store_expr<'n>(
        &self,
        e: impl Into<Written<'n>>,
        bind: impl Fn(&mut Binder, &pg_query::protobuf::Node) -> Result<()>,
    ) -> Result<String> {
        self.store_text(self.ctx, e.into(), None, bind)
    }

    /// `store_expr`; `own`: of an expression over this table's columns only.
    fn store_text(&self, ctx: &crate::exec::ExecCtx, e: Written, own: Option<&crate::catalog::Table>, bind: impl Fn(&mut Binder, &pg_query::protobuf::Node) -> Result<()>) -> Result<String> {
        let mut text = match e {
            Written::Tree(n) => ast::deparse_expr(n)?,
            Written::Printed(s) => s,
        };
        if let Some(t) = own.filter(|_| text.contains('*')) {
            let mut n = ast::parse_written_expr(&text)?;
            if crate::sql::binder::place::write_out_stars(t, &mut n) {
                text = ast::deparse_expr(&n)?;
            }
        }
        // Over the catalog as the statement has it: names (regclass input) of a relation being
        // created resolve.
        let cat = Arc::new(self.cat.clone());
        let nctx = self.over(ctx, &cat);
        let read = |text: &str| -> Result<(RefLog, std::collections::HashMap<usize, Vec<String>>, pg_query::protobuf::Node)> {
            let node = ast::parse_written_expr(text)?;
            let mut b = recorder(&nctx, &cat, Of::Tree);
            bind(&mut b, &node).map_err(|e| e.without_position())?;
            let natural = std::mem::take(&mut b.natural_using);
            let log = *b.refs.take().ok_or_else(|| crate::error::internal("definition not recorded"))?;
            drop(b);
            Ok((log, natural, node))
        };
        let (mut log, natural, mut node) = read(&text)?;
        // (A policy's sub-selects: their stars and NATURAL joins are the columns there are, as a view's.)
        let mut n = Normalize { log: &log, natural: &natural, cat: &cat, changed: false };
        n.all(&mut node);
        if n.changed {
            text = ast::deparse_expr(&node)?;
            log = read(&text)?.0;
        }
        Ok(qualify_text(&text, &expr_log(log), &cat, &nctx.search_path, own.is_some())?.unwrap_or(text))
    }

    /// Whether definition `d` reads its table's row as a whole: it can't be copied to another.
    pub(super) fn reads_whole_row(&self, place: Place, d: &crate::catalog::Def) -> Result<bool> {
        let cat = Arc::new(self.cat.clone());
        let nctx = self.over(self.ctx, &cat);
        let mut b = recorder(&nctx, &cat, Of::Def);
        b.bind_def_at(place, d)?;
        Ok(b.refs.is_some_and(|log| !log.rows.is_empty()))
    }

    /// 18.6's error for index `ix` of `table`, to be copied to another, if it reads its table's row as a whole.
    pub(super) fn copyable_index(&self, table: &crate::catalog::Table, ix: &crate::catalog::Index) -> Result<()> {
        // (Its columns are written without the table's name, `own_columns_only`: only a row has it.)
        let named = |d: &crate::catalog::Def| table.name.contains('"') || d.sql.contains(table.name.as_str());
        let keys = ix.columns.iter().filter_map(|c| match &c.key {
            crate::catalog::IndexKey::Expr(d) => Some((false, d)),
            _ => None,
        });
        let mut over = None;
        for (pred, d) in keys.chain(ix.predicate.iter().map(|d| (true, d))).filter(|(_, d)| named(d)) {
            let t = over.get_or_insert_with(|| Arc::new(table.clone()));
            if self.reads_whole_row(if pred { Place::Predicate(t) } else { Place::Key(t) }, d)? {
                return Err(crate::error::Error::new(crate::error::code::FEATURE_NOT_SUPPORTED, "cannot convert whole-row table reference")
                    .detail(format!("Index \"{}\" contains a whole-row table reference.", ix.name)));
            }
        }
        Ok(())
    }

    /// constraints_equivalent: whether two tables' CHECKs print the same.
    pub(super) fn prints_same(&self, a: (&Arc<crate::catalog::Table>, &crate::catalog::Def), b: (&Arc<crate::catalog::Table>, &crate::catalog::Def)) -> Result<bool> {
        use crate::sql::ruleutils::def_text;
        Ok(def_text(self.ctx, Place::Check(a.0), a.1, false)? == def_text(self.ctx, Place::Check(b.0), b.1, false)?)
    }

    /// 18.6's error for a constraint of `table` that `reads_whole_row` as it's copied.
    pub(super) fn copyable_check(&self, table: &Arc<crate::catalog::Table>, name: &str, d: &crate::catalog::Def) -> Result<()> {
        if !self.reads_whole_row(Place::Check(table), d)? {
            return Ok(());
        }
        Err(crate::error::Error::new(crate::error::code::FEATURE_NOT_SUPPORTED, "cannot convert whole-row table reference")
            .detail(format!("Constraint \"{name}\" contains a whole-row reference to table \"{}\".", table.name)))
    }

    /// The definition the running statement makes of expression `e`: its text, and what its names mean
    /// by the statement's search path.
    pub(super) fn store_at<'n>(&self, place: Place, e: impl Into<Written<'n>>) -> Result<crate::catalog::Def> {
        self.store_in(self.ctx, place, e.into())
    }

    fn store_in(&self, ctx: &crate::exec::ExecCtx, place: Place, e: Written) -> Result<crate::catalog::Def> {
        // (The command has bound what is written, and said what there is to say of it.)
        self.ctx.unheard(|| crate::sql::binder::only_looking(|| self.store_here(ctx, place, e)))
    }

    fn store_here(&self, ctx: &crate::exec::ExecCtx, place: Place, e: Written) -> Result<crate::catalog::Def> {
        use crate::sql::binder::decisions;
        let written = match (&e, decisions::compares_written()) {
            (_, false) => None,
            (Written::Tree(n), _) => Some((*n).clone()),
            (Written::Printed(t), _) => Some(ast::parse_written_expr(t)?),
        };
        let sql = self.store_text(ctx, e, place.table().filter(|_| place.own_columns_only()).map(|t| &**t), |b, n| b.bind_at(place, n).map(|_| ()))?;
        let def = self.def_in(ctx, place, sql)?;
        if let Some(n) = written {
            let cat = Arc::new(self.cat.clone());
            let nctx = self.over(ctx, &cat);
            decisions::as_written(
                &nctx,
                &cat,
                &|| def.sql.clone(),
                &|b| b.bind_at(place, &n).map(|e| format!("{e:?}")),
                &|b| b.bind_def_at(place, &def).map(|e| format!("{e:?}")),
            )?;
        }
        Ok(def)
    }

    /// The column that a key of an index, a partitioned table or extended statistics over `t`, written as `x`
    /// (without its COLLATE), is however it is written: `(t.a)`, `(a::int)` of an integer. None: an expression.
    /// (Told by what is written, no call inlined: `f(a)` may be `a` today, but the function can be replaced.)
    pub(super) fn key_column(&self, t: &Arc<crate::catalog::Table>, x: &pg_query::protobuf::Node) -> Result<Option<usize>> {
        let look = |b: &mut Binder| {
            b.deparse = true;
            b.bind_at(Place::Key(t), x)
        };
        Ok(match self.looking(look)? {
            Expr::Col(i, _) if i < t.columns.len() => Some(i),
            _ => None,
        })
    }

    /// The statement's context with no search path: what is printed there names every object of a
    /// user's with its schema, and means the same read there again.
    pub(super) fn pathless(&self) -> crate::exec::ExecCtx<'_> {
        self.ctx.child_with_path(self.ctx.params, crate::catalog::names::SearchPath::engine([]))
    }

    /// `text`, a definition as it printed under the statement's search path, read there again
    /// (ATPostAlterTypeParse of pg_get_constraintdef_command's text, ...).
    /// (It is parsed and analyzed as a statement of whoever runs the command: who has no USAGE any more on a schema it
    /// names is refused.)
    pub(super) fn store_printed(&self, place: Place, text: String) -> Result<crate::catalog::Def> {
        let cat = Arc::new(self.cat.clone());
        let over = self.over(self.ctx, &cat);
        let mut b = Binder::new(&over, Vec::new());
        b.cat = cat.clone();
        (b.skip_procs, b.nothing_runs, b.unplanned) = (true, true, true);
        self.ctx.unheard(|| crate::sql::binder::only_looking(|| b.bind_at(place, &ast::parse_written_expr(&text)?).map(|_| ()))).map_err(|e| e.without_position())?;
        self.store_in(self.ctx, place, Written::Printed(text))
    }

    /// `text`, as a definition printed under no path (`pathless`), stored for `place`: of a definition 18.6 keeps and only coerces to another type. Where it asks what the
    /// definition it was asked (`was`), it is what that was answered.
    pub(super) fn store_anew(&self, place: Place, text: String, was: &crate::sql::binder::decisions::Decisions) -> Result<crate::catalog::Def> {
        use crate::sql::binder::decisions::take_missed;
        let mut d = self.store_in(&self.pathless(), place, Written::Printed(text))?;
        if let Some(uses) = d.uses.answered_as(was) {
            d.uses = Arc::new(uses);
            let node = ast::parse_written_expr(&d.sql)?;
            let cat = Arc::new(self.cat.clone());
            take_missed();
            crate::sql::ruleutils::bind_expr_every_way(&self.over(self.ctx, &cat), &cat, place, &node, d.mode())?;
            if let Some(m) = take_missed() {
                return Err(crate::error::internal(m));
            }
        }
        Ok(d)
    }

    /// `store_at` of column `idx`'s generation expression.
    pub(super) fn store_generated(&self, t: &crate::catalog::Table, idx: usize, e: &pg_query::protobuf::Node) -> Result<crate::catalog::Def> {
        let (ta, c) = (Arc::new(t.clone()), &t.columns[idx]);
        self.store_at(Place::Generated(&ta, &c.ty, &c.name), e)
    }

    /// The default of a serial column over sequence `sq`, which the statement makes.
    pub(super) fn serial_default(&mut self, sq: &crate::catalog::Sequence, ty: &crate::types::DataType, name: &str) -> Result<crate::catalog::Def> {
        let was = self.cat.clone();
        self.cat.put_sequence(sq.clone());
        let r = self.store_at(Place::Default(ty, name), Written::Printed(sequence_default(self.cat.schema_name(sq.schema), &sq.name)));
        self.cat = was;
        r
    }

    /// The stored text of a statement the running one wrote (a view's query), as `store_expr`.
    fn store_query(&self, q: &pg_query::protobuf::Node) -> Result<String> {
        let text = ast::deparse_stmt(q)?;
        let node = ast::parse_written_stmt(&text)?;
        let cat = Arc::new(self.cat.clone());
        let over = self.over(self.ctx, &cat);
        let mut b = recorder(&over, &cat, Of::Tree);
        b.bind_statement(&node).map_err(|e| e.without_position())?;
        let log = b.refs.take().ok_or_else(|| crate::error::internal("definition not recorded"))?;
        Ok(qualify_text(&text, &log, &cat, self.search_path(), false)?.unwrap_or(text))
    }

    /// A new view's (or materialized view's) query as stored: `store_query`, normalized when that
    /// binds to the same columns (`cols`, as bound) and prints the same.
    pub(super) fn store_view_query(
        &self,
        q: &pg_query::protobuf::Node,
        cols: &[crate::sql::plan::OutCol],
        names: &[String],
    ) -> Result<crate::catalog::Def> {
        self.ctx.unheard(|| crate::sql::binder::only_looking(|| self.store_view_query_here(q, cols, names)))
    }

    fn store_view_query_here(&self, q: &pg_query::protobuf::Node, cols: &[crate::sql::plan::OutCol], names: &[String]) -> Result<crate::catalog::Def> {
        use crate::sql::binder::decisions::{Decisions, Mode};
        let stored = self.store_query(q)?;
        let sql = self.normalized_view_query(&stored, cols, names)?.unwrap_or(stored);
        let node = ast::parse_written_stmt(&sql)?;
        let cat = Arc::new(self.cat.clone());
        let Mode::Record(d) = crate::sql::ruleutils::bind_every_way(&self.over(self.ctx, &cat), &cat, &node, names, Mode::Record(Decisions::recording()))? else {
            return Err(crate::error::internal("definition not recorded"));
        };
        let def = crate::catalog::Def { sql, uses: Arc::new(d) };
        // (By the command's own path, worked out again if it waited, as what is stored was bound.)
        crate::sql::binder::decisions::as_written(
            &self.over(self.ctx, &cat),
            &cat,
            &|| def.sql.clone(),
            &|b| b.shown_statement(q),
            &|b| b.in_def(&def, |b| b.shown_statement(&node)),
        )?;
        Ok(def)
    }

    /// The definition whose text is `sql` (as `store_text` made it), with what its names mean by the
    /// statement's search path.
    fn def_in(&self, ctx: &crate::exec::ExecCtx, place: Place, sql: String) -> Result<crate::catalog::Def> {
        use crate::sql::binder::decisions::{Decisions, Mode};
        let node = ast::parse_written_expr(&sql)?;
        let cat = Arc::new(self.cat.clone());
        let nctx = self.over(ctx, &cat);
        match crate::sql::ruleutils::bind_expr_every_way(&nctx, &cat, place, &node, Mode::Record(Decisions::recording()))? {
            Mode::Record(d) => Ok(crate::catalog::Def { sql, uses: Arc::new(d) }),
            _ => Err(crate::error::internal("definition not recorded")),
        }
    }

    /// Definition `d` as the renames `changes` leave it (None: they don't touch it). It stood at `was`,
    /// and stands at `now`.
    fn follow_at(&self, before: &Arc<Catalog>, changes: &[Change], was: Place, now: Place, d: &crate::catalog::Def) -> Result<Option<crate::catalog::Def>> {
        let new = or_left(changes, crate::stack::with_headroom(crate::stack::tree_headroom(d.sql.len()), || self.followed_at(before, changes, was, now, d)))?;
        Ok(new.filter(|new| new != d))
    }

    fn followed_at(&self, before: &Arc<Catalog>, changes: &[Change], was: Place, now: Place, d: &crate::catalog::Def) -> Result<Option<crate::catalog::Def>> {
        use crate::sql::ruleutils::bind_expr_every_way;
        let Some(sql) = self.rewrite_text(before, changes, &d.sql, EXPR_BASE, |b| b.bind_own_def_at(was, d).map(|_| ()))? else {
            return Ok(None);
        };
        let sql = keep_names(&d.sql, sql, true);
        let (old, new) = (d.look_expr()?.apart().0, ast::parse_written_expr(&sql)?);
        let after = Arc::new(self.cat.clone());
        let renamed = |c: &str| {
            let i = was.table()?.live_columns().find(|(_, x)| x.name == c)?.0;
            Some(now.table()?.columns.get(i)?.name.clone())
        };
        let uses = follow(
            &d.uses,
            renamed,
            |m| bind_expr_every_way(&self.over(self.ctx, before), before, was, &old, m).map(|_| ()),
            |m| bind_expr_every_way(&self.over(self.ctx, &after), &after, now, &new, m).map(|_| ()),
        )?;
        Ok(Some(crate::catalog::Def { sql, uses }))
    }

    /// View `v`'s definition with the text `sql` a rename made of its own (`before`: the catalog
    /// from before it): every name means what it meant (`Reading::Follow`).
    fn follow_view(&self, before: &Arc<Catalog>, v: &crate::catalog::ViewDef, sql: String) -> Result<crate::catalog::Def> {
        crate::stack::with_headroom(crate::stack::tree_headroom(sql.len()), || self.followed_view(before, v, sql))
    }

    fn followed_view(&self, before: &Arc<Catalog>, v: &crate::catalog::ViewDef, sql: String) -> Result<crate::catalog::Def> {
        use crate::sql::ruleutils::bind_every_way;
        let names: Vec<String> = v.columns.iter().map(|c| c.0.clone()).collect();
        let (old, new) = (v.query.look()?.apart().0, ast::parse_written_stmt(&sql)?);
        let after = Arc::new(self.cat.clone());
        let uses = follow(
            &v.query.uses,
            |_| None,
            |m| bind_every_way(&self.over(self.ctx, before), before, &old, &names, m).map(|_| ()),
            |m| bind_every_way(&self.over(self.ctx, &after), &after, &new, &names, m).map(|_| ()),
        )?;
        Ok(crate::catalog::Def { sql, uses })
    }

    /// Field `k` of row type `row`, a composite's or table `own`'s, is about to get another type: the CHECKs, index keys and
    /// predicates and statistics of (other) tables and the domains' CHECKs that read it are printed, to be stored again after
    /// (`store_row_readers`). What else reads it is refused (`attribute_type_dependents`).
    pub(super) fn print_row_readers(&mut self, row: u32, k: usize, own: u32) -> Result<()> {
        // (Each table is locked, as its own ALTER would, and what was read before that looked at again.)
        let mut locked = HashSet::new();
        let (out, statistics) = loop {
            let found = self.row_readers_of(row, k, own)?;
            let index_tables = found.0.iter().filter_map(|r| if let RowReader::Check(t, _) | RowReader::Index(t, _) = r.0 { Some(t) } else { None });
            let tables: std::collections::BTreeSet<u32> = index_tables.chain(found.1.iter().map(|s| s.0)).filter(|t| !locked.contains(t)).collect();
            if tables.is_empty() {
                break found;
            }
            for t in tables {
                self.note_lock(t, super::table::lockmode::ACCESS_EXCLUSIVE)?;
                self.reread(t)?;
                locked.insert(t);
            }
        };
        // (Of several fields one statement converts: printed once, with the types of all as they were.)
        for (at, text) in out {
            if !self.row_readers.iter().any(|r| r.0 == at) {
                self.row_readers.push((at, text));
            }
        }
        for (_, x, texts) in statistics {
            if !self.stat_rebuilds.iter().any(|s| s.0 == x) {
                self.stat_rebuilds.push((x, texts));
            }
        }
        Ok(())
    }

    /// What `print_row_readers` prints, and each statistics object with its table.
    #[allow(clippy::type_complexity)]
    fn row_readers_of(&self, row: u32, k: usize, own: u32) -> Result<(Vec<(RowReader, String)>, Vec<(u32, u32, Vec<String>)>)> {
        use crate::sql::ruleutils::def_text;
        let reads = |place: Place, d: &crate::catalog::Def| -> bool {
            if !d.uses.rows().any(|r| r == row) {
                return false;
            }
            let look = |b: &mut Binder| {
                // (As it prints: a field of a ROW() isn't its item yet.)
                b.deparse = true;
                b.bind_def_at(place, d)
            };
            let mut found = false;
            if let Ok(e) = self.looking(look) {
                e.walk(&mut |x| found |= matches!(x, Expr::Field(arg, i, _) if *i == k && arg.ty().row_oid() == Some(row)));
            }
            found
        };
        let printed = |place: Place, d: &crate::catalog::Def| def_text(self.ctx, place, d, false);
        let mut out = Vec::new();
        for d in self.cat.domains.values() {
            for (i, (_, c)) in d.checks.iter().enumerate().filter(|(_, c)| reads(Place::Domain(&d.base, d.over()), &c.1)) {
                out.push((RowReader::Domain(d.oid, i), printed(Place::Domain(&d.base, d.over()), c)?));
            }
        }
        for t in self.cat.tables.values().filter(|t| t.oid != own) {
            for c in &t.constraints {
                if let ConstraintKind::Check { expr, .. } = &c.kind
                    && reads(Place::Check(t), expr)
                {
                    out.push((RowReader::Check(t.oid, c.oid), printed(Place::Check(t), expr)?));
                }
            }
        }
        let mut statistics = Vec::new();
        for ix in self.cat.indexes.values().filter(|ix| ix.table != own) {
            let Some(t) = self.cat.index_table(ix.table) else { continue };
            for (i, c) in ix.columns.iter().enumerate() {
                if let IndexKey::Expr(d) = &c.key
                    && reads(Place::Key(&t), d)
                {
                    out.push((RowReader::Index(t.oid, Reprint::Key(ix.oid, i)), printed(Place::Key(&t), d)?));
                }
            }
            // (An exclusion constraint's operator of such a key.)
            let excludes = t.constraints.iter().find_map(|c| if let ConstraintKind::Exclusion { index, ops } = &c.kind && *index == ix.oid { Some((c.oid, ops)) } else { None });
            if let Some((con, ops)) = excludes {
                let types = self.exclusion_types(&t, ix.oid);
                for (i, op) in ops.iter().enumerate().filter(|(i, _)| out.iter().any(|(at, _)| *at == RowReader::Index(t.oid, Reprint::Key(ix.oid, *i)))).collect::<Vec<_>>() {
                    if let Some(Some(ty)) = types.get(i)
                        && let Some((_, shown)) = crate::sql::ruleutils::exclusion_operator(self.ctx, ty, op)
                    {
                        out.push((RowReader::Index(t.oid, Reprint::Operator(con, i)), format!("a {shown} b")));
                    }
                }
            }
            if let Some(d) = ix.predicate.as_ref().filter(|d| reads(Place::Predicate(&t), d)) {
                out.push((RowReader::Index(t.oid, Reprint::Predicate(ix.oid)), printed(Place::Predicate(&t), d)?));
            }
        }
        for x in self.cat.statistics.values().filter(|x| x.table != own) {
            let Some(t) = self.cat.index_table(x.table) else { continue };
            if x.exprs.iter().any(|d| reads(Place::Key(&t), d)) {
                statistics.push((t.oid, x.oid, x.exprs.iter().map(|d| printed(Place::Key(&t), d)).collect::<Result<Vec<_>>>()?));
            }
        }
        Ok((out, statistics))
    }

    /// What `print_row_readers` printed, stored as the row type is now. The indexes among it have the entries of before:
    /// they are to be built again (`type_built`).
    /// With `adding`, columns are still to be added by the same statement: the indexes' expressions are bound before that
    /// (ATPostAlterTypeParse), the constraints' after it (AT_PASS_OLD_CONSTR).
    pub(super) fn store_row_readers(&mut self, adding: bool) -> Result<()> {
        let mut readers = std::mem::take(&mut self.row_readers);
        readers.sort_by_key(|r| !matches!(r.0, RowReader::Index(..)));
        for (at, text) in readers {
            if adding && !matches!(at, RowReader::Index(..)) {
                self.row_readers.push((at, text));
                continue;
            }
            match at {
                RowReader::Domain(oid, i) => {
                    let Some(d) = self.cat.domains.get(&oid).cloned() else { continue };
                    let new = self.store_printed(Place::Domain(&d.base, d.over()), text)?;
                    let mut d = (*d).clone();
                    d.checks[i].1 = new;
                    self.cat.domains.insert(oid, Arc::new(d));
                }
                RowReader::Check(table, oid) => {
                    let Some(t) = self.cat.tables.get(&table).cloned() else { continue };
                    let new = self.store_printed(Place::Check(&t), text)?;
                    let mut t = (*t).clone();
                    if let Some(c) = t.constraints.iter_mut().find(|c| c.oid == oid)
                        && let ConstraintKind::Check { expr, .. } = &mut c.kind
                    {
                        *expr = new;
                        if c.validated && c.enforced {
                            self.checks_again.push((table, oid));
                        }
                    }
                    self.cat.put_table(t);
                }
                RowReader::Index(table, Reprint::Operator(oid, k)) => {
                    let Some(t) = self.cat.tables.get(&table).cloned() else { continue };
                    let Some(new) = self.store_operator(&t, oid, k, text)? else { continue };
                    let mut t = (*t).clone();
                    if let Some(ConstraintKind::Exclusion { ops, .. }) = t.constraints.iter_mut().find(|c| c.oid == oid).map(|c| &mut c.kind) {
                        ops[k] = new;
                    }
                    self.cat.put_table(t);
                }
                RowReader::Index(_, at) => {
                    let (Reprint::Key(oid, _) | Reprint::Predicate(oid)) = at else { continue };
                    let Some(mut ix) = self.cat.indexes.get(&oid).map(|x| (**x).clone()) else { continue };
                    let Some(t) = self.cat.index_table(ix.table) else { continue };
                    match at {
                        Reprint::Key(_, k) => ix.columns[k].key = IndexKey::Expr(self.store_printed(Place::Key(&t), text)?),
                        _ => ix.predicate = Some(self.store_printed(Place::Predicate(&t), text)?),
                    }
                    // (One that wasn't valid stays so, for a REINDEX.)
                    if ix.valid && t.partkey.is_none() {
                        ix.valid = false;
                        self.type_built.push((t.oid, oid));
                    }
                    self.cat.put_index(ix);
                }
            }
        }
        Ok(())
    }

    /// CHECK constraint `con` of `table`, made anew, holds for the rows there are (ATRewriteTable's phase 3). Its functions
    /// run as whoever changes the type, never as the table's owner: they are chosen anew for the new type, and one that role
    /// made itself would have the owner's rights.
    pub(super) fn check_again(&mut self, table: u32, con: u32) -> Result<()> {
        let Some(t) = self.cat.tables.get(&table).cloned() else { return Ok(()) };
        let Some(c) = t.constraints.iter().find(|c| c.oid == con) else { return Ok(()) };
        let ConstraintKind::Check { expr, .. } = &c.kind else { return Ok(()) };
        // (The catalog was saved, `build_retyped`: that context has it.)
        if self.afresh(|d| crate::exec::dml::breaks_check(&t, expr, d.ctx))? {
            return Err(crate::error::Error::new(
                crate::error::code::CHECK_VIOLATION,
                format!("check constraint \"{}\" of relation \"{}\" is violated by some row", c.name, t.name),
            )
            .table(self.cat.schema_name(t.schema), &t.name)
            .constraint(&c.name));
        }
        Ok(())
    }

    /// The definitions ALTER COLUMN TYPE printed under the old types, stored over the table as
    /// it is now (ATPostAlterTypeParse).
    pub(super) fn store_reprints(&mut self, t: &mut crate::catalog::Table) -> Result<()> {
        let ta = Arc::new(t.clone());
        let mut reprints = std::mem::take(&mut self.reprints);
        // (AT_PASS_OLD_INDEX comes before AT_PASS_OLD_CONSTR.)
        // (An exclusion constraint's operators once its keys are.)
        reprints.sort_by_key(|r| match r.0 {
            Reprint::Key(..) | Reprint::Predicate(_) => 0,
            Reprint::Operator(..) => 1,
            Reprint::Check(_) => 2,
        });
        for (at, text) in reprints {
            let place = match at {
                Reprint::Key(..) => Place::Key(&ta),
                Reprint::Predicate(_) => Place::Predicate(&ta),
                Reprint::Check(_) => Place::Check(&ta),
                Reprint::Operator(oid, k) => {
                    if let Some(new) = self.store_operator(&ta, oid, k, text)?
                        && let Some(ConstraintKind::Exclusion { ops, .. }) = t.constraints.iter_mut().find(|c| c.oid == oid).map(|c| &mut c.kind)
                    {
                        ops[k] = new;
                    }
                    continue;
                }
            };
            let new = self.store_printed(place, text)?;
            match at {
                Reprint::Check(oid) => {
                    if let Some(c) = t.constraints.iter_mut().find(|c| c.oid == oid)
                        && let ConstraintKind::Check { expr, .. } = &mut c.kind
                    {
                        *expr = new;
                    }
                }
                Reprint::Key(oid, _) | Reprint::Predicate(oid) => {
                    let Some(mut ix) = self.cat.indexes.get(&oid).map(|x| (**x).clone()) else { continue };
                    match at {
                        Reprint::Key(_, k) => ix.columns[k].key = IndexKey::Expr(new),
                        _ => ix.predicate = Some(new),
                    }
                    self.cat.put_index(ix);
                }
                Reprint::Operator(..) => {}
            }
        }
        Ok(())
    }

    /// Operator `k` of exclusion constraint `con` of `t`, printed as `text`, stored for the type its key has now.
    fn store_operator(&self, t: &Arc<crate::catalog::Table>, con: u32, k: usize, text: String) -> Result<Option<crate::catalog::Def>> {
        let Some(c) = t.constraints.iter().find(|c| c.oid == con) else { return Ok(None) };
        let ConstraintKind::Exclusion { index, .. } = &c.kind else { return Ok(None) };
        let (Some(ix), Some(Some(ty))) = (self.cat.indexes.get(index), self.exclusion_types(t, *index).into_iter().nth(k)) else { return Ok(None) };
        let new = self.store_printed(Place::Exclude(&ty), text)?;
        if c.period.is_none() {
            // (CheckIndexCompatible asks first where the table isn't written anew, under the caller's search_path. PostgreSQL
            // doesn't write it for text to citext, a cast without a function; this engine does.)
            let was = match ix.columns.get(k).map(|c| &c.key) {
                Some(IndexKey::Column(i)) => self.synced.tables.get(&t.oid).and_then(|t| t.columns.get(*i)).map(|c| c.ty.clone()),
                _ => None,
            };
            let to = crate::catalog::system::type_oid(&self.cat, &ty);
            let alike = was.is_some_and(|was| {
                let from = crate::catalog::system::type_oid(&self.cat, &was);
                self.cat.casts_all().iter().any(|k| (k.source, k.target, k.method) == (from, to, 'b'))
            });
            let named = alike || !self.rewrites.contains(&t.oid);
            self.check_exclusion_operator(&ix.method, ix.columns.get(k).map_or(0, |c| c.opclass), &ty, &new, named)?;
        }
        Ok(Some(new))
    }

    /// The types of the keys of an exclusion constraint's index over `t`.
    pub(super) fn exclusion_types(&self, t: &Arc<crate::catalog::Table>, index: u32) -> Vec<Option<crate::types::DataType>> {
        let Some(ix) = self.cat.indexes.get(&index) else { return Vec::new() };
        // (By the types as the statement has made them: a binder's own catalog is the transaction's.)
        let cat = Arc::new(self.cat.clone());
        let over = self.over(self.ctx, &cat);
        let look = |e: &crate::catalog::Def| {
            let mut b = Binder::new(&over, Vec::new());
            (b.cat, b.deparse) = (cat.clone(), true);
            b.bind_own_def_at(Place::Key(t), e).ok().map(|e| e.ty())
        };
        let key = |e: &crate::catalog::Def| crate::sql::binder::only_looking(|| look(e));
        let ty = |c: &crate::catalog::IndexColumn| match &c.key {
            IndexKey::Column(i) => t.columns.get(*i).map(|c| c.ty.clone()),
            IndexKey::Expr(e) => key(e),
        };
        ix.columns.iter().map(ty).collect()
    }

    /// A new SQL-standard function's body, its statements stored as `store_query` does.
    /// (`f.body`: as written.)
    pub(super) fn store_body(&self, f: crate::catalog::Function) -> Result<crate::catalog::Function> {
        use crate::sql::binder::decisions::{Decisions, Mode};
        let cat = Arc::new(self.cat.clone());
        let args: Vec<Expr> = (f.args.iter())
            .map(|(_, t)| Expr::Const(Value::Null, t.clone()))
            .collect();
        let mut edits = Vec::new();
        for raw in &crate::sql::parse::parse(&f.body)? {
            let start = (raw.stmt_location.max(0) as usize).min(f.body.len());
            let lead = f.body[start..].len() - f.body[start..].trim_start().len();
            let text = crate::sql::parse::stmt_text(&f.body, raw).trim_end_matches(';');
            let one = crate::catalog::Function { body: text.into(), config: Vec::new(), security_definer: false, ..f.clone() };
            let bind = |b: &mut Binder, n: &pg_query::protobuf::Node| {
                b.body_here = true;
                b.bind_written_body(&one, n, &args).map(|_| ())
            };
            let stored = self.store_stmt(&cat, text.to_string(), &bind)?;
            if stored != text {
                edits.push(Edit { start: start + lead, end: start + lead + text.len(), text: stored });
            }
        }
        let body = if edits.is_empty() { f.body.clone() } else { apply(&f.body, edits).into() };
        let written = f.clone();
        // (Read as written from here on.)
        let f = crate::catalog::Function { body, uses: Arc::new(Decisions::recording()), ..f };
        let Mode::Record(d) = crate::sql::ruleutils::body_every_way(&self.over(self.ctx, &cat), &cat, &f, Mode::Record(Decisions::recording()))? else {
            return Err(crate::error::internal("definition not recorded"));
        };
        let f = crate::catalog::Function { uses: Arc::new(d), ..f };
        self.body_as_written(&cat, &written, &f, &args)?;
        Ok(f)
    }

    /// A new rule's condition and actions (`actions`: as `Binder::check_rule` gave them, in the
    /// statement's words) as stored.
    pub(super) fn store_rule(
        &self,
        table: &Arc<crate::catalog::Table>,
        (event, instead): (char, bool),
        qual: Option<&pg_query::protobuf::Node>,
        actions: Vec<String>,
    ) -> Result<(Option<crate::catalog::Def>, Vec<crate::catalog::Def>)> {
        use crate::sql::binder::decisions::{Decisions, Mode};
        let cat = Arc::new(self.cat.clone());
        let def = |sql: String, qual: Option<&pg_query::protobuf::Node>, action: Option<&pg_query::protobuf::Node>| {
            let mode = Mode::Record(Decisions::recording());
            match crate::sql::ruleutils::rule_every_way(&self.over(self.ctx, &cat), &cat, table, (event, instead), qual, action, mode)? {
                Mode::Record(d) => Ok(crate::catalog::Def { sql, uses: Arc::new(d) }),
                _ => Err(crate::error::internal("definition not recorded")),
            }
        };
        let qual = match qual {
            Some(q) => {
                let sql = self.store_expr(q, |b, n| b.check_rule(table, event, Some(n), &[], instead).map(|_| ()))?;
                let node = ast::parse_written_expr(&sql)?;
                let d = def(sql, Some(&node), None)?;
                self.rule_as_written(&cat, table, event, &d, (Some(q), None), (Some(&node), None))?;
                Some(d)
            }
            None => None,
        };
        let actions = actions
            .into_iter()
            .map(|a| {
                let bind = |b: &mut Binder, n: &pg_query::protobuf::Node| b.check_rule(table, event, None, std::slice::from_ref(n), instead).map(|_| ());
                let written = ast::parse_written_stmt(&a)?;
                let sql = self.store_stmt(&cat, a, &bind)?;
                let node = ast::parse_written_stmt(&sql)?;
                let d = def(sql, None, Some(&node))?;
                self.rule_as_written(&cat, table, event, &d, (None, Some(&written)), (None, Some(&node)))?;
                Ok(d)
            })
            .collect::<Result<_>>()?;
        Ok((qual, actions))
    }

    /// `decisions::as_written` of each statement of a SQL-standard body: `was` as written, `f` as stored.
    fn body_as_written(&self, cat: &Arc<Catalog>, was: &crate::catalog::Function, f: &crate::catalog::Function, args: &[Expr]) -> Result<()> {
        use crate::sql::binder::decisions;
        if !decisions::compares_written() {
            return Ok(());
        }
        let (a, b) = (ast::parse_written_stmts(&was.body)?, ast::parse_written_stmts(&f.body)?);
        if a.len() != b.len() {
            return Err(crate::error::internal("a body stored with other statements"));
        }
        let one = crate::catalog::Function { config: Vec::new(), security_definer: false, ..f.clone() };
        let shown = |b: &mut Binder, n: &pg_query::protobuf::Node| {
            b.body_here = true;
            b.bind_written_body(&one, n, args).map(|(plan, _)| format!("{plan:?}"))
        };
        let over = self.over(self.ctx, cat);
        for (w, s) in a.iter().zip(&b) {
            decisions::as_written(&over, cat, &|| f.body.to_string(), &|b| shown(b, w), &|b| b.with_mode(decisions::Mode::of(&f.uses), |b| shown(b, s)).0)?;
        }
        Ok(())
    }

    /// `decisions::as_written` of a rule's WHERE or action (`d`), by how both print.
    #[allow(clippy::type_complexity)]
    fn rule_as_written(
        &self,
        cat: &Arc<Catalog>,
        table: &Arc<crate::catalog::Table>,
        event: char,
        d: &crate::catalog::Def,
        written: (Option<&pg_query::protobuf::Node>, Option<&pg_query::protobuf::Node>),
        stored: (Option<&pg_query::protobuf::Node>, Option<&pg_query::protobuf::Node>),
    ) -> Result<()> {
        use crate::sql::ruleutils::rule_part_text;
        let over = self.over(self.ctx, cat);
        crate::sql::binder::decisions::as_written(
            &over,
            cat,
            &|| d.sql.clone(),
            &|b| rule_part_text(b, &over, table, event, written.0, written.1),
            &|b| b.in_def(d, |b| rule_part_text(b, &over, table, event, stored.0, stored.1)),
        )
    }

    /// The stored text of statement `text`, which `bind` binds: what its stars and NATURAL joins stand
    /// for written out, the names in it qualified.
    fn store_stmt(&self, cat: &Arc<Catalog>, text: String, bind: &dyn Fn(&mut Binder, &pg_query::protobuf::Node) -> Result<()>) -> Result<String> {
        let text = self.normalize_pass(cat, &text, bind)?.0;
        let node = ast::parse_written_stmt(&text)?;
        let over = self.over(self.ctx, cat);
        let mut b = recorder(&over, cat, Of::Tree);
        bind(&mut b, &node).map_err(|e| e.without_position())?;
        let log = b.refs.take().ok_or_else(|| crate::error::internal("definition not recorded"))?;
        Ok(qualify_text(&text, &log, cat, self.search_path(), false)?.unwrap_or(text))
    }

    /// ALTER COLUMN TYPE of column `idx` of `table`: `attribute_type_dependents`.
    pub(super) fn column_type_dependents(&self, table: u32, idx: usize, colname: &str) -> Result<()> {
        self.attribute_type_dependents(table, idx as i32 + 1, colname)
    }

    /// Attribute `attnum` of `relation`, a table or a composite type, gets another type: what depends on it and can't
    /// follow (RememberAllDependentForRebuilding) is an error, the first found in pg_depend's order.
    pub(super) fn attribute_type_dependents(&self, relation: u32, attnum: i32, colname: &str) -> Result<()> {
        use crate::catalog::depend as d;
        let cat = Arc::new(self.cat.clone());
        let column = (d::REL, relation, attnum);
        let mut objs: Vec<d::Addr> = d::depends(self.ctx, &cat)
            .into_iter()
            .filter(|x| x.refobj == column)
            .map(|x| x.obj)
            .collect();
        objs.sort_by_key(|o| o.1);
        objs.dedup();
        for o in objs {
            let msg = match o.0 {
                d::REWRITE => "cannot alter type of a column used by a view or rule",
                d::TRIGGER => "cannot alter type of a column used in a trigger definition",
                d::POLICY => "cannot alter type of a column used in a policy definition",
                d::PROC => "cannot alter type of a column used by a function or procedure",
                // (Of another table's column, by a value of this one's row type. The table's own: `alter_cmd`.)
                d::ATTRDEF => {
                    let of = cat.tables.values().find_map(|t| Some((t, t.columns.iter().find(|c| c.def_oid == o.1)?)));
                    let Some((_, c)) = of.filter(|(t, _)| t.oid != relation) else { continue };
                    return Err(crate::error::Error::new(crate::error::code::FEATURE_NOT_SUPPORTED, "cannot alter type of a column used by a generated column")
                        .detail(format!("Column \"{colname}\" is used by generated column \"{}\".", c.name)));
                }
                // (Another table's partition key, which nothing can make anew.)
                d::REL if o.1 != relation && cat.tables.get(&o.1).is_some_and(|t| t.partkey.is_some()) => {
                    let what = d::describe(&cat, self.search_path(), (o.0, o.1, 0)).unwrap_or_default();
                    return Err(crate::error::internal(format!("unexpected object depending on column: {what}")));
                }
                _ => continue,
            };
            let what = d::describe(&cat, self.search_path(), o).unwrap_or_default();
            return Err(crate::error::Error::new(crate::error::code::FEATURE_NOT_SUPPORTED, msg)
                .detail(format!("{what} depends on column \"{colname}\"")));
        }
        Ok(())
    }
}

// ── USING names (set_using_names, set_relation_column_names) ──

/// `make_colname_unique`: `name`, else `name_1`, `name_2`, … not taken.
fn unique_name(name: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if !taken(name) {
        return name.to_string();
    }
    (1..)
        .map(|i| crate::catalog::suffixed_name(name, &format!("_{i}")))
        .find(|n| !taken(n))
        .unwrap_or_default()
}

/// The names Postgres gives a query level's USING columns and its relations' columns when
/// it prints them, made part of the query: a USING column's name goes down to the columns
/// it merges, and (when a FULL JOIN's or a coerced USING column can't be read as an input's
/// column, `has_dangerous_join_using`) USING names are unique across the level and no
/// other column takes one — `t t(x_1, z)`, `USING (x_1)`. Relations' columns get the names
/// through the column aliases the engine adds. `cat`: where the relations' columns are
/// read. Whether anything changed.
fn using_names(node: &mut pg_query::protobuf::Node, log: &RefLog, cat: &Catalog) -> bool {
    let mut changed = false;
    crate::stack::with_tree_headroom(|| each_select(node, &mut |s| changed |= level_using_names(s, log, cat)));
    changed
}

fn level_using_names(s: &mut pg_query::protobuf::SelectStmt, log: &RefLog, cat: &Catalog) -> bool {
    use pg_query::NodeEnum as N;
    use std::collections::HashMap;
    let changed = false;

    /// The relation names under a FROM item.
    fn locs(n: &pg_query::protobuf::Node) -> Vec<i32> {
        match n.node.as_ref() {
            Some(N::RangeVar(rv)) => vec![rv.location],
            Some(N::JoinExpr(j)) => [j.larg.as_deref(), j.rarg.as_deref()]
                .into_iter()
                .flatten()
                .flat_map(locs)
                .collect(),
            _ => Vec::new(),
        }
    }
    // This level: is a USING column dangerous anywhere in it?
    fn dangerous(n: &pg_query::protobuf::Node, log: &RefLog) -> bool {
        let Some(N::JoinExpr(j)) = n.node.as_ref() else {
            return false;
        };
        join_rec(log, &locs(n)).is_some_and(|(_, r)| r.dangerous && !r.usings.is_empty())
            || [j.larg.as_deref(), j.rarg.as_deref()]
                .into_iter()
                .flatten()
                .any(|x| dangerous(x, log))
    }
    let unique_using = s.from_clause.iter().any(|f| dangerous(f, log));
    type Side = (Option<i32>, i16);
    struct St {
        using_names: Vec<String>,
        pushed: HashMap<Side, String>,
        parent_using: HashMap<i32, Vec<String>>,
        unique_using: bool,
        changed: bool,
    }
    fn visit(n: &mut pg_query::protobuf::Node, log: &RefLog, parent: &[String], st: &mut St) {
        let here = locs(n);
        match n.node.as_mut() {
            Some(N::RangeVar(rv)) => {
                st.parent_using.insert(rv.location, parent.to_vec());
            }
            Some(N::JoinExpr(j)) => {
                let mut parent = parent.to_vec();
                if let Some((index, rec)) = join_rec(log, &here).filter(|(_, r)| !r.usings.is_empty()) {
                    let written: Vec<String> =
                        j.alias.as_ref().map(|a| ast::names(&a.colnames)).unwrap_or_default();
                    let mut names: Vec<String> = Vec::new();
                    for (i, (name, l, r)) in rec.usings.iter().enumerate() {
                        let mine = (Some(crate::sql::binder::refs::merged_src(index, i)), 0);
                        let colname = match st.pushed.get(&mine) {
                            Some(p) => p.clone(),
                            None => {
                                let base = written.get(i).unwrap_or(name);
                                let n = unique_name(base, &|c| {
                                    names.iter().any(|x| x == c)
                                        || st.unique_using && st.using_names.iter().any(|x| x == c)
                                        || parent.iter().any(|x| x == c)
                                });
                                if st.unique_using {
                                    st.using_names.push(n.clone());
                                }
                                n
                            }
                        };
                        // A merged column below this one is keyed by its join and index.
                        for side in [l, r] {
                            let k = match side.0 {
                                Some(s) if s < -1 => (Some(s), 0),
                                _ => *side,
                            };
                            st.pushed.insert(k, colname.clone());
                        }
                        names.push(colname);
                    }
                    let had = ast::using(j);
                    if names != had && had.len() == names.len() {
                        let mark = ast::natural(j).then(|| string_node(ast::IMPLICIT_USING));
                        j.using_clause = names.iter().map(|n| string_node(n)).chain(mark).collect();
                        st.changed = true;
                    }
                    parent.extend(names);
                }
                for x in [j.larg.as_deref_mut(), j.rarg.as_deref_mut()].into_iter().flatten() {
                    visit(x, log, &parent, st);
                }
            }
            _ => {}
        }
    }
    let mut st = St {
        using_names: Vec::new(),
        pushed: HashMap::new(),
        parent_using: HashMap::new(),
        unique_using,
        changed: false,
    };
    for f in &mut s.from_clause {
        visit(f, log, &[], &mut st);
    }
    // Each relation's columns.
    fn rels(n: &mut pg_query::protobuf::Node, out: &mut Vec<*mut pg_query::protobuf::RangeVar>) {
        match n.node.as_mut() {
            Some(N::RangeVar(rv)) => out.push(rv as *mut _),
            Some(N::JoinExpr(j)) => {
                for x in [j.larg.as_deref_mut(), j.rarg.as_deref_mut()].into_iter().flatten() {
                    rels(x, out);
                }
            }
            _ => {}
        }
    }
    let mut all = Vec::new();
    for f in &mut s.from_clause {
        rels(f, &mut all);
    }
    for p in all {
        // SAFETY: the pointers are to distinct RangeVars of `s`, not otherwise borrowed now.
        let rv = unsafe { &mut *p };
        let Some(r) = log.rels.iter().find(|r| r.loc == rv.location && r.how == RelUse::From) else {
            continue;
        };
        let Some(real) = live_columns(cat, r.oid) else {
            continue;
        };
        let (written, implicit_cols) = match rv.alias.as_ref() {
            Some(a) => (ast::names(&a.colnames), ast::alias_name(a).implicit_cols),
            None => (Vec::new(), false),
        };
        let attnums: Vec<i16> = match cat.tables.get(&r.oid) {
            Some(t) => t.live_columns().map(|(i, _)| i as i16 + 1).collect(),
            None => (1..=real.len() as i16).collect(),
        };
        let parent = st.parent_using.get(&rv.location).cloned().unwrap_or_default();
        // Names given first (pushed down from USING, or kept from before), then the rest.
        let mut names: Vec<Option<String>> = attnums
            .iter()
            .enumerate()
            .map(|(i, a)| {
                st.pushed
                    .get(&(Some(rv.location), *a))
                    .cloned()
                    .or_else(|| implicit_cols.then(|| written.get(i).cloned()).flatten())
            })
            .collect();
        for i in 0..names.len() {
            if names[i].is_some() {
                continue;
            }
            let base = if implicit_cols {
                real[i].clone()
            } else {
                written.get(i).cloned().unwrap_or_else(|| real[i].clone())
            };
            let n = unique_name(&base, &|c| {
                names.iter().flatten().any(|x| x == c)
                    || st.unique_using && st.using_names.iter().any(|x| x == c)
                    || parent.iter().any(|x| x == c)
            });
            names[i] = Some(n);
        }
        let names: Vec<String> = names.into_iter().flatten().collect();
        let shown: Vec<String> = if implicit_cols {
            written.clone()
        } else {
            (0..real.len())
                .map(|i| written.get(i).cloned().unwrap_or_else(|| real[i].clone()))
                .collect()
        };
        if names == shown || names.len() != real.len() {
            continue;
        }
        let aliasname = match rv.alias.as_ref().map(ast::alias_name) {
            Some(a) if !a.written => rv.alias.as_ref().map(|x| x.aliasname.clone()),
            Some(a) => Some(format!("{}{}{}", ast::IMPLICIT, ast::IMPLICIT, a.name)),
            None => rel_names(cat, r.oid).map(|(schema, name, _)| {
                format!("{}{}{}{}", ast::IMPLICIT, schema, ast::IMPLICIT, name)
            }),
        };
        let Some(aliasname) = aliasname else {
            continue;
        };
        rv.alias = Some(pg_query::protobuf::Alias {
            aliasname,
            colnames: names.iter().map(|n| string_node(n)).collect(),
        });
        st.changed = true;
    }
    changed || st.changed
}
