//! Which statements may store what a user variable has that they give a value and read: `INSERT INTO w SELECT id, @n := @n + 1 FROM t`.
//!
//! What such a variable has hangs on which row comes when, and on what is worked out before what. MySQL calls that undefined: for most
//! statements it follows from the plan, and a DELETE that counts in its condition takes other rows with another index. So where the answer is
//! shown it is what it is, and where it would be stored a statement has to have one of the shapes below, which are recorded to do what 8.4.13
//! does (`tests/compat/sql/query/variables_row_by_row.sql`). Any other is refused. It is asked of the text, and only of a statement with `:=`.
//!
//! All places of the variable are together in one of these, or in a `(SELECT @n := 0) i` beside its table:
//!
//! - the select list of a query over one table, which is the statement's own, a common table or a query in FROM. It has no groups,
//!   aggregates, windows, DISTINCT or HAVING, and its order isn't by what has the variable. (Conditions and LIMIT may be there.) Its rows
//!   have an order: an ORDER BY, here or of the query in FROM, or a table without partitions that has no other index than its clustered one.
//!   No subquery is in its conditions or its order.
//! - SET of an UPDATE of one table, with an ORDER BY, without a condition, or of such a table
//! - the rows of VALUES
//!
//! And it is given its value where that is worked out for each row ([`always_asked`]).
//!
//! What a function that the statement calls gives a variable or reads stands where the call does ([`Behind`]), so the statement itself may have no
//! `:=`. What a trigger of the table does is a part of SET, or of the list that is written. (What only a
//! trigger names is no matter: it goes through the rows in the order in which they are written, as an AUTO_INCREMENT does.)
//!
//! One table is a base table, or a query in FROM that is one: not a join that MySQL would take into the query around it.

use super::*;
use crate::walk;
use ast::{ExprKind as A, ObjectName, QueryBody, SelectItem, TableRef, TableRefKind};

/// What writes.
pub enum Writes<'a> {
    Insert(&'a ast::Insert),
    Update(&'a ast::Update),
    Delete(&'a ast::Delete),
    /// CREATE TABLE … SELECT
    Create(&'a ast::Query),
}

/// What the body of a program names.
#[derive(Default)]
pub struct Named {
    pub variables: Mentioned,
    /// Functions: a schema, if one is said, and a name.
    pub functions: BTreeSet<(Option<String>, String)>,
    pub procedures: BTreeSet<(Option<String>, String)>,
    /// Tables and views that it changes: their triggers do their part.
    pub changed: BTreeSet<(Option<String>, String)>,
}

/// User variables that a program gives a value, and those that it reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mentioned {
    given: BTreeSet<String>,
    read: BTreeSet<String>,
}

/// What a statement that writes does with user variables where its text doesn't say so. Only of programs that name one.
#[derive(Default)]
pub struct Behind {
    /// By the key that [`Functions`] has.
    pub functions: HashMap<Name, Mentioned>,
    /// Of a table's triggers, by its id.
    pub triggers: HashMap<u32, Mentioned>,
}

impl Mentioned {
    pub fn is_empty(&self) -> bool {
        self.given.is_empty() && self.read.is_empty()
    }

    pub fn add(&mut self, other: &Mentioned) {
        self.given.extend(other.given.iter().cloned());
        self.read.extend(other.read.iter().cloned());
    }

}

/// Stands for a name in quotes, or with a schema, where the last word is asked for.
const NAME: &str = "`";

impl Named {
    /// What it takes in memory, about.
    pub fn bytes(&self) -> usize {
        let calls = self.functions.iter().chain(&self.procedures).chain(&self.changed).map(|(schema, name)| schema.as_ref().map_or(0, String::len) + name.len() + 64);
        self.variables.given.iter().chain(&self.variables.read).map(|n| n.len() + 32).chain(calls).sum()
    }

    /// Of a body's text. (A variable that is compared with `=` counts as given too, and with INTO in the body all do.)
    pub fn of(body: &str) -> Named {
        Named::gathered(body, false)
    }

    /// Of a view's query: what changes the view changes one of its tables.
    pub fn of_view(query: &str) -> Named {
        Named::gathered(query, true)
    }

    fn gathered(body: &str, view: bool) -> Named {
        let (b, mut at) = (body.as_bytes(), 0);
        let (mut named, mut into) = (Named::default(), false);
        let all = &mut named.variables;
        // The word right before, if nothing but spaces is between.
        let mut last = String::new();
        // Here stand the tables that a statement changes.
        let mut changes = false;
        let in_name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.') || c >= 0x80;
        // What is quoted ends with the same mark, and a doubled one doesn't end it.
        let quoted = |from: usize| {
            let mut i = from + 1;
            while i < b.len() && (b[i] != b[from] || b.get(i + 1) == Some(&b[from])) {
                i += if b[i] == b[from] || b[i] == b'\\' && b[from] != b'`' { 2 } else { 1 };
            }
            i.min(b.len())
        };
        let spaces = |mut i: usize| {
            while b.get(i).is_some_and(u8::is_ascii_whitespace) {
                i += 1;
            }
            i
        };
        let text = |from: usize, to: usize| String::from_utf8_lossy(b.get(from..to).unwrap_or_default()).into_owned();
        while at < b.len() {
            if b[at].is_ascii_whitespace() {
                at += 1;
                continue;
            }
            let before = std::mem::take(&mut last);
            match b[at] {
                b'\'' | b'"' => {
                    let end = quoted(at) + 1;
                    // (With ANSI_QUOTES it may be a name.)
                    if b[at] == b'"' {
                        let name = || (None, text(at + 1, end - 1));
                        if changes && !matches!(&*before, "as" | NAME) {
                            named.changed.insert(name());
                        }
                        if b.get(spaces(end)) == Some(&b'(') {
                            named.functions.insert(name());
                        }
                        last = NAME.to_string();
                    }
                    at = end;
                }
                b'-' if b[at..].starts_with(b"-- ") => (last, at) = (before, at + b[at..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - at)),
                b'#' => (last, at) = (before, at + b[at..].iter().position(|c| *c == b'\n').unwrap_or(b.len() - at)),
                b'/' if b[at..].starts_with(b"/*") && b.get(at + 2) != Some(&b'!') => (last, at) = (before, at + b[at..].windows(2).position(|w| w == b"*/").map_or(b.len() - at, |n| n + 2)),
                b'@' if b.get(at + 1) == Some(&b'@') => {
                    at += 2;
                    while at < b.len() && in_name(b[at]) {
                        at += 1;
                    }
                }
                b'@' => {
                    let (name, end) = match b.get(at + 1) {
                        Some(b'`' | b'\'' | b'"') => (text(at + 2, quoted(at + 1)), quoted(at + 1) + 1),
                        _ => {
                            let end = (at + 1..b.len()).find(|i| !in_name(b[*i])).unwrap_or(b.len());
                            (text(at + 1, end), end)
                        }
                    };
                    let name = name.to_lowercase();
                    let next = spaces(end);
                    if b.get(next) == Some(&b'=') || b.get(next..next + 2) == Some(b":=") {
                        all.given.insert(name.clone());
                    }
                    all.read.insert(name);
                    at = end;
                }
                c if c == b'`' || in_name(c) => {
                    // A name, of one part or with a schema in front, each in quotes or not.
                    let (mut parts, mut end) = (vec![], at);
                    loop {
                        let from = end;
                        if b.get(from) == Some(&b'`') {
                            end = quoted(from) + 1;
                            parts.push(text(from + 1, end - 1));
                        } else {
                            end = (from..b.len()).find(|i| !in_name(b[*i]) || b[*i] == b'.').unwrap_or(b.len());
                            parts.push(text(from, end));
                        }
                        if b.get(end) != Some(&b'.') {
                            break;
                        }
                        end += 1;
                    }
                    let end = end.min(b.len());
                    let word = if c != b'`' && parts.len() == 1 { parts[0].to_ascii_lowercase() } else { String::new() };
                    into |= word == "into";
                    match &*word {
                        "" => {}
                        "insert" | "delete" => changes = true,
                        "replace" if b.get(spaces(end)) != Some(&b'(') => changes = true,
                        "update" => changes = !matches!(&*before, "key" | "for"),
                        "into" => changes &= matches!(&*before, "insert" | "replace" | "ignore" | "low_priority" | "high_priority" | "delayed"),
                        "from" | "join" => changes |= view,
                        "ignore" | "low_priority" | "high_priority" | "delayed" | "quick" | "inner" | "cross" | "left" | "right" | "outer" | "natural" | "straight_join" | "as" => {}
                        w if mysql_parser::is_reserved(w) => changes = false,
                        // (What stands behind a name is what else the table is called.)
                        _ if changes && matches!(&*before, "" | "into" | "insert" | "replace" | "delete" | "update" | "from" | "join" | "straight_join" | "ignore" | "low_priority" | "high_priority" | "delayed" | "quick") => _ = named.changed.insert((None, word.clone())),
                        _ => {}
                    }
                    if word.is_empty() && changes && !matches!(&*before, "as" | NAME) {
                        named.changed.insert((parts.len().checked_sub(2).map(|n| parts[n].clone()), parts[parts.len() - 1].clone()));
                    }
                    let called = b.get(spaces(end)) == Some(&b'(') && (word.is_empty() || !mysql_parser::is_grammars_call(&word) && !typing::Typing::is_builtin(&word));
                    let name = parts.pop().unwrap_or_default();
                    match &*before {
                        "call" => _ = named.procedures.insert((parts.pop(), name)),
                        // (A table, with its columns behind it.)
                        "into" => {}
                        _ if called => _ = named.functions.insert((parts.pop(), name)),
                        _ => {}
                    }
                    last = if word.is_empty() { NAME.to_string() } else { word };
                    at = end;
                }
                c => {
                    changes &= c == b',' || c == b'(' && matches!(&*before, "update" | "from" | "join");
                    at += 1;
                }
            }
        }
        if into {
            all.given.extend(all.read.iter().cloned());
        }
        named
    }
}

impl Binder<'_> {
    /// A variable that the statement gives a value and reads, and not in one of the shapes whose values are MySQL's. Asked once it is bound.
    /// `targets`: the tables that it writes. `alone`: an UPDATE of one table, by whatever name.
    pub(crate) fn unsure(&self, writes: Writes<'_>, targets: &[u32], alone: bool) -> Option<String> {
        let behind = self.settings.behind?;
        if !self.assigns && behind.functions.is_empty() && behind.triggers.is_empty() {
            return None;
        }
        // (And its number, or that of none: a view may read any.)
        let is_table = |name: &ObjectName| match self.name(name).ok().and_then(|name| self.relations.get(&Called { name, shared: false })?.as_deref()) {
            Some(Relation::Table(t)) if t.indexes.len() == 1 && t.partitioning.is_none() => (Table::Ordered, t.id),
            Some(Relation::Table(t)) if t.partitioning.is_some() => (Table::Parted, t.id),
            Some(Relation::Table(t)) => (Table::One, t.id),
            _ => (Table::Other, u32::MAX),
        };
        // (What is made anew for each row gives a variable its value as often as the plan asks for it.)
        let called = |name: &ObjectName| behind.functions.get(&self.name(name).ok().map(|n| crate::catalog::ProgramKind::Function.name(&n.schema, &n.name))?);
        let set_off = targets.iter().filter_map(|t| behind.triggers.get(t));
        unsure(writes, Look { is_table: &is_table, called: &called, common: vec![], seen: vec![], shapes: 0, own: true, met: vec![], calls: vec![], assigned: BTreeSet::new(), compared: BTreeSet::new() }, behind.functions.values(), set_off, targets, self.lateral, alone)
    }
}

/// Where a variable stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    /// In one of the shapes, by its number.
    Shape(usize),
    /// In another select list, or what ON DUPLICATE KEY UPDATE gives.
    List,
    /// In a condition, an order, a group.
    Apart,
}

/// What a name in FROM is.
#[derive(Clone, Copy, PartialEq)]
enum Table {
    /// A view, a join, or no table.
    Other,
    One,
    /// And its rows are in several places, so without an order they come as the plan has it.
    Parted,
    /// And its rows come in an order that no plan changes.
    Ordered,
}

struct Look<'a> {
    is_table: &'a dyn Fn(&ObjectName) -> (Table, u32),
    /// What a stored function does.
    called: &'a dyn Fn(&ObjectName) -> Option<&'a Mentioned>,
    /// Common tables in sight.
    common: Vec<(&'a str, Table)>,
    /// Each variable, whether it is given a value there or read, and where.
    seen: Vec<(String, bool, Place)>,
    shapes: usize,
    /// It isn't in a query in FROM or a common table. Those may be taken into the query around them, and a function in one is called for the rows
    /// that stay there, and for each time that its column is named.
    own: bool,
    /// The tables that are read, by their numbers.
    met: Vec<u32>,
    /// What the functions do that are called in the text: a view may call others.
    calls: Vec<&'a Mentioned>,
    /// The variables with a `:=` in the text.
    assigned: BTreeSet<String>,
    /// Those that are read there for a comparison, or for what may be one.
    compared: BTreeSet<String>,
}

/// A variable that the statement gives a value and reads, not all in one of the shapes.
fn unsure<'a>(writes: Writes<'a>, mut l: Look<'a>, functions: impl Iterator<Item = &'a Mentioned>, triggers: impl Iterator<Item = &'a Mentioned>, targets: &[u32], lateral: bool, alone: bool) -> Option<String> {
    let inserts = matches!(writes, Writes::Insert(_));
    // What its triggers do belongs to the list that is written, or to SET.
    let written = match writes {
        Writes::Insert(i) => {
            let its = match &i.source {
                ast::InsertSource::Values(rows) => {
                    let its = Place::Shape(l.shape());
                    rows.iter().flatten().for_each(|e| l.expr(e, its));
                    its
                }
                ast::InsertSource::Listed { .. } => Place::List,
                ast::InsertSource::Query(q) => l.query(q, true, Place::List),
            };
            i.on_duplicate.iter().for_each(|a| l.expr(&a.value, Place::List));
            its
        }
        Writes::Create(q) => l.query(q, true, Place::List),
        Writes::Update(u) => {
            l.with(u.with.as_ref());
            let its = l.shape();
            let from = l.tables(&u.tables, its);
            let sorted = orders(&u.order_by) || u.order_by.is_empty() && (u.filter.is_none() && from != Table::Parted || from == Table::Ordered);
            let place = if sorted && (from != Table::Other || alone) && !asks(u.filter.iter().chain(u.order_by.iter().map(|o| &o.expr))) { Place::Shape(its) } else { Place::List };
            u.set.iter().for_each(|a| l.expr(&a.value, place));
            l.apart(u.filter.iter().chain(&u.limit).chain(u.order_by.iter().map(|o| &o.expr)));
            place
        }
        Writes::Delete(d) => {
            l.with(d.with.as_ref());
            let its = l.shape();
            l.tables(&d.from, its);
            l.apart(d.filter.iter().chain(&d.limit).chain(d.order_by.iter().map(|o| &o.expr)));
            Place::List
        }
    };
    for m in functions.filter(|m| !l.calls.iter().any(|c| std::ptr::eq(*c, *m))).collect::<Vec<_>>() {
        l.mentioned(m, Place::Apart);
    }
    // (Of a table that is filled from itself all rows are read before the first is written.)
    let from_itself = inserts && l.met.iter().any(|t| *t == u32::MAX || targets.contains(t));
    let mut all: BTreeMap<String, ([bool; 2], BTreeSet<Place>)> = BTreeMap::new();
    for (name, given, place) in std::mem::take(&mut l.seen) {
        let (how, places) = all.entry(name).or_default();
        how[given as usize] = true;
        places.insert(place);
    }
    let mut set_off = Mentioned::default();
    triggers.for_each(|m| set_off.add(m));
    let Look { assigned, compared, .. } = l;
    all.into_iter().find(|(name, ([read, given], places))| {
        let (gives, reads) = (set_off.given.contains(name), set_off.read.contains(name));
        let apart = lateral || places.len() > 1 || !matches!(places.first(), Some(Place::Shape(_))) || (gives || reads) && (from_itself || places.first() != Some(&written));
        // (Without a `:=` for it in the text MySQL takes one that is NULL for a constant, and what compares it for NULL in every row.)
        let taken = compared.contains(name) && !assigned.contains(name);
        (*given || gives) && (*read || reads) && (apart || taken)
    }).map(|(name, _)| name)
}

impl<'a> Look<'a> {
    fn shape(&mut self) -> usize {
        self.shapes += 1;
        self.shapes
    }

    fn apart(&mut self, all: impl Iterator<Item = &'a ast::Expr>) {
        all.for_each(|e| self.expr(e, Place::Apart));
    }

    fn mentioned(&mut self, m: &Mentioned, place: Place) {
        self.seen.extend([(&m.given, true), (&m.read, false)].into_iter().flat_map(|(names, given)| names.iter().map(move |n| (n.clone(), given, place))));
    }

    fn expr(&mut self, e: &'a ast::Expr, place: Place) {
        self.within(e, place, true, true);
    }

    /// `always`: whatever the values beside it are, it is worked out for each row. `plain`: nothing is compared with it.
    fn within(&mut self, e: &'a ast::Expr, place: Place, always: bool, plain: bool) {
        let given = if always { place } else { place.max(Place::List) };
        match &e.kind {
            A::UserVar(v) => {
                let name = v.name.to_lowercase();
                if !plain {
                    self.compared.insert(name.clone());
                }
                self.seen.push((name, false, place));
            }
            A::Func { name, .. } => {
                if let Some(m) = (self.called)(name) {
                    self.calls.push(m);
                    self.mentioned(m, if m.given.is_empty() || self.own { given } else { given.max(Place::List) });
                }
            }
            A::AssignUserVar { name, .. } => {
                self.assigned.insert(name.name.to_lowercase());
                self.seen.push((name.name.to_lowercase(), true, given));
            }
            // (How often one runs, and when, is the plan's.)
            A::Subquery(q) | A::Exists(q) | A::InQuery { query: q, .. } | A::Quantified { query: q, .. } => _ = self.query(q, false, place.max(Place::List)),
            _ => {}
        }
        let first = always_asked(e);
        walk::deeper(|| walk::children(e).into_iter().enumerate().for_each(|(n, c)| self.within(c, place, always && n < first, plain && hands_on(e, n))));
    }

    fn with(&mut self, with: Option<&'a ast::With>) {
        for t in with.iter().flat_map(|w| &w.tables) {
            let own = std::mem::take(&mut self.own);
            self.query(&t.query, true, Place::List);
            self.own = own;
            let is = if with.is_some_and(|w| w.recursive) { Table::Other } else { self.is(&t.query) };
            self.common.push((&t.name.name, is));
        }
    }

    /// `listed`: its select list may be one of the shapes. `other`: where that stands otherwise. Which it is.
    fn query(&mut self, q: &'a ast::Query, listed: bool, other: Place) -> Place {
        let sight = self.common.len();
        self.with(q.with.as_ref());
        let its = match &q.body {
            QueryBody::Select(s) => self.select(s, &q.order_by, listed, other),
            body => {
                let its = self.body(body, listed && q.order_by.is_empty() && q.limit.is_none(), other);
                self.apart(q.order_by.iter().map(|o| &o.expr));
                its
            }
        };
        self.common.truncate(sight);
        its
    }

    fn body(&mut self, b: &'a QueryBody, listed: bool, other: Place) -> Place {
        walk::deeper(|| match b {
            QueryBody::Select(s) => self.select(s, &[], listed, other),
            QueryBody::Nested(q) => self.query(q, listed, other),
            QueryBody::SetOperation(s) => {
                self.body(&s.first, false, other);
                for a in &s.rest {
                    self.body(&a.body, false, other);
                }
                other
            }
            QueryBody::Values(rows) => {
                rows.iter().flatten().for_each(|e| self.expr(e, other));
                other
            }
            QueryBody::Table(_) => other,
        })
    }

    fn select(&mut self, s: &'a ast::Select, order: &'a [ast::OrderItem], listed: bool, other: Place) -> Place {
        let its = self.shape();
        let from = self.tables(&s.from, its);
        let sorted = from == Table::Ordered || matches!(from, Table::One | Table::Parted) && orders(order);
        let sorted = sorted && !asks(s.filter.iter().chain(order.iter().map(|o| &o.expr)));
        let place = match () {
            // (What starts a variable belongs to the query around it, which says so.)
            _ if listed && is_start(s) => other,
            _ if listed && sorted && !s.from.is_empty() && !collects(s) && s.having.is_none() && !is_by_its_list(s, order) => Place::Shape(its),
            _ => other.max(Place::List),
        };
        for i in &s.items {
            if let SelectItem::Expr { expr, .. } = i {
                self.expr(expr, place);
            }
        }
        let windows = s.windows.iter().flat_map(|(_, w)| w.partition_by.iter().chain(w.order_by.iter().map(|o| &o.expr)));
        self.apart(s.filter.iter().chain(&s.group_by).chain(&s.having).chain(windows).chain(order.iter().map(|o| &o.expr)));
        place
    }

    /// Goes through what is in FROM, and says what it is together, but for what starts a variable beside it.
    fn tables(&mut self, all: &'a [TableRef], its: usize) -> Table {
        let mut met = vec![];
        all.iter().for_each(|t| self.table(t, its, true, &mut met));
        match met[..] {
            [] => Table::Ordered,
            [one] => one,
            _ => Table::Other,
        }
    }

    /// `crossed`: every row of it meets every row beside it. A variable is started once, before, only there.
    fn table(&mut self, t: &'a TableRef, its: usize, crossed: bool, met: &mut Vec<Table>) {
        walk::deeper(|| match &t.kind {
            TableRefKind::Derived { lateral, query, .. } => {
                let starts = crossed && !lateral && query.order_by.is_empty() && matches!(&query.body, QueryBody::Select(s) if is_start(s));
                let own = std::mem::take(&mut self.own);
                self.query(query, !lateral, if starts { Place::Shape(its) } else { Place::List });
                self.own = own;
                if !starts {
                    met.push(self.is(query));
                }
            }
            TableRefKind::Table(t) => {
                if !self.is_common(&t.name) {
                    self.met.push((self.is_table)(&t.name).1);
                }
                met.push(self.named(&t.name));
            }
            TableRefKind::JsonTable(j) => {
                met.push(Table::Ordered);
                self.expr(&j.doc, Place::Apart);
            }
            TableRefKind::List(l) => l.iter().for_each(|t| self.table(t, its, crossed, met)),
            TableRefKind::Join(j) => {
                let crossed = crossed && j.kind == ast::JoinKind::Inner && j.on.is_none() && !j.natural;
                self.table(&j.left, its, crossed, met);
                self.table(&j.right, its, crossed, met);
                if let Some(ast::JoinOn::On(e)) = &j.on {
                    self.expr(e, Place::Apart);
                }
            }
        })
    }

    fn named(&self, name: &ObjectName) -> Table {
        let common = self.common.iter().rev().find(|(c, _)| name.schema.is_none() && same_name(c, &name.name.name));
        common.map_or_else(|| (self.is_table)(name).0, |(_, is)| *is)
    }

    fn is_common(&self, name: &ObjectName) -> bool {
        name.schema.is_none() && self.common.iter().any(|(c, _)| same_name(c, &name.name.name))
    }

    /// What a query in FROM is: made before it is read, or the rows of one table in their order.
    fn is(&self, q: &ast::Query) -> Table {
        let gives = |s: &ast::Select| s.items.iter().any(|i| matches!(i, SelectItem::Expr { expr, .. } if walk::any(expr, &mut |e| matches!(e.kind, A::AssignUserVar { .. }))));
        let of = |t: &TableRef| match &t.kind {
            TableRefKind::Table(t) => self.named(&t.name),
            TableRefKind::Derived { query, .. } => self.is(query),
            TableRefKind::JsonTable(_) => Table::Ordered,
            TableRefKind::Join(_) | TableRefKind::List(_) => Table::Other,
        };
        let is = walk::deeper(|| match &q.body {
            QueryBody::Select(s) if asks(s.filter.iter().chain(q.order_by.iter().map(|o| &o.expr))) => Table::Other,
            QueryBody::Select(s) => match &s.from[..] {
                [] => Table::Ordered,
                [t] if !collects(s) => match of(t) {
                    Table::Other if q.limit.is_some() || s.having.is_some() || gives(s) => Table::One,
                    is => is,
                },
                _ if collects(s) || q.limit.is_some() || s.having.is_some() || gives(s) => Table::One,
                _ => Table::Other,
            },
            QueryBody::Nested(q) => self.is(q),
            QueryBody::Table(name) => self.named(name),
            QueryBody::SetOperation(_) => Table::One,
            QueryBody::Values(_) => Table::Ordered,
        });
        let placed = |o: &ast::OrderItem| matches!(o.expr.kind, A::Literal(ast::Literal::Int(_)));
        if matches!(is, Table::One | Table::Parted) && (orders(&q.order_by) || q.order_by.iter().any(placed)) { Table::Ordered } else { is }
    }
}

/// How many of its parts, from the left, are worked out whatever the others are, or only where MySQL's choice is plain: IF, CASE, IFNULL. Most
/// others leave out what follows a NULL, and not all of them always: AND only in the condition of an IF, `n * (@n := x)` and not every function.
/// LEAST and GREATEST work a DECIMAL out twice.
fn always_asked(e: &ast::Expr) -> usize {
    use ast::BinaryOp as B;
    match &e.kind {
        A::Case { operand: None, .. } | A::AssignUserVar { .. } | A::IsNull { .. } | A::Cast { ty: ast::CastType::Char { .. } | ast::CastType::Decimal { .. } | ast::CastType::Signed | ast::CastType::Unsigned, .. } => usize::MAX,
        A::Binary { op: B::Eq | B::NullSafeEq | B::Ne | B::Lt | B::Le | B::Gt | B::Ge, .. } => usize::MAX,
        A::Binary { .. } => 1,
        A::Func { name, .. } if name.schema.is_none() => match &*name.name.name.to_ascii_lowercase() {
            "if" | "ifnull" | "coalesce" | "concat" => usize::MAX,
            "round" | "truncate" | "abs" | "floor" | "ceiling" | "lpad" | "rpad" | "format" => 1,
            _ => 0,
        },
        _ => 0,
    }
}

/// It shows what this part of it is, or calculates with it, and doesn't ask how it compares.
fn hands_on(e: &ast::Expr, part: usize) -> bool {
    use ast::BinaryOp as B;
    match &e.kind {
        A::AssignUserVar { .. } | A::IsNull { .. } | A::Cast { .. } => true,
        A::Binary { op, .. } => matches!(op, B::Add | B::Sub | B::Mul | B::Div),
        A::Func { name, .. } if name.schema.is_none() => match &*name.name.name.to_ascii_lowercase() {
            "ifnull" | "coalesce" | "concat" | "round" => true,
            "if" => part > 0,
            _ => false,
        },
        _ => false,
    }
}

/// It goes by a column. (By a constant it's none.)
fn orders(order: &[ast::OrderItem]) -> bool {
    order.iter().any(|o| walk::any(&o.expr, &mut |e| matches!(e.kind, A::Column(_))))
}

/// There is a subquery in them: MySQL may make a join of it, whose rows come in an order of their own.
fn asks<'a>(mut all: impl Iterator<Item = &'a ast::Expr>) -> bool {
    all.any(|e| walk::any(e, &mut |e| matches!(e.kind, A::Subquery(_) | A::Exists(_) | A::InQuery { .. } | A::Quantified { .. })))
}

/// `(SELECT @n := 0, @p := NULL)`
fn is_start(s: &ast::Select) -> bool {
    s.from.is_empty() && s.filter.is_none() && s.having.is_none() && !collects(s)
}

/// It makes its rows of several.
fn collects(s: &ast::Select) -> bool {
    let of_many = |e: &ast::Expr| walk::any(e, &mut |e| matches!(e.kind, A::Aggregate(_) | A::Window(_)));
    s.options.distinct || s.rollup || !s.group_by.is_empty() || s.items.iter().any(|i| matches!(i, SelectItem::Expr { expr, .. } if of_many(expr)))
}

/// It is sorted by a column of its answer that has a variable: by its name or its place.
fn is_by_its_list(s: &ast::Select, order: &[ast::OrderItem]) -> bool {
    let varies = |i: &SelectItem| matches!(i, SelectItem::Expr { expr, .. } if walk::any(expr, &mut |e| matches!(e.kind, A::UserVar(_) | A::AssignUserVar { .. })));
    let named = |c: &ast::ColumnName| s.items.iter().any(|i| varies(i) && matches!(i, SelectItem::Expr { name, .. } if same_name(name, &c.name.name)));
    s.items.iter().any(varies) && order.iter().any(|o| matches!(o.expr.kind, A::Literal(_)) || walk::any(&o.expr, &mut |e| matches!(&e.kind, A::Column(c) if named(c))))
}
