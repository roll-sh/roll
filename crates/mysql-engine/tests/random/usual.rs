//! What customers' queries are made of, at random: a shop's tables with NULLs and dangling
//! references, joins of up to five of them, groups with HAVING, correlated subqueries, windows,
//! MIN and MAX and ORDER BY … LIMIT that an index may answer. Every order is without ties.
//!
//! In half of the schemas the references are foreign keys, two of them of a table to itself, and
//! triggers and cascades change other rows, also the one that is being changed. Constants round, or
//! aren't a number or a date at all.

use crate::generate::{Query, Rng};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Int,
    Dec,
    Str,
    Date,
    Time,
}
use Kind::{Date, Dec, Int, Str, Time};

struct Table {
    name: &'static str,
    columns: &'static [(&'static str, Kind, &'static str)],
    /// What indexes it may have.
    keys: &'static [&'static str],
}

const TABLES: &[Table] = &[
    Table {
        name: "cust",
        columns: &[("name", Str, "VARCHAR(30) NOT NULL"), ("city", Str, "VARCHAR(255)"), ("born", Date, "DATE"), ("credit", Dec, "DECIMAL(10,2)"), ("ref", Int, "INT")],
        keys: &["name", "city, name", "born DESC", "credit", "ref", "city, credit DESC", "ref, id"],
    },
    Table {
        name: "ord",
        columns: &[("cust_id", Int, "INT"), ("at", Time, "DATETIME"), ("total", Dec, "DECIMAL(12,2)"), ("state", Str, "VARCHAR(10)"), ("paid", Time, "DATETIME(3)")],
        keys: &["cust_id", "cust_id, at", "at", "total", "state, at DESC", "cust_id, total", "paid", "state"],
    },
    Table {
        name: "item",
        columns: &[("ord_id", Int, "INT NOT NULL"), ("prod_id", Int, "INT"), ("qty", Int, "INT"), ("price", Dec, "DECIMAL(8,2)"), ("off", Dec, "DECIMAL(4,3) NOT NULL")],
        keys: &["ord_id", "prod_id", "ord_id, prod_id", "prod_id, qty", "price DESC", "qty", "ord_id, price"],
    },
    Table {
        name: "prod",
        columns: &[("cat_id", Int, "INT"), ("name", Str, "VARCHAR(191)"), ("price", Dec, "DECIMAL(8,2)"), ("since", Date, "DATE")],
        keys: &["cat_id", "name(3)", "cat_id, price", "price", "since", "cat_id, since DESC"],
    },
    Table { name: "cat", columns: &[("name", Str, "VARCHAR(20) NOT NULL"), ("up", Int, "INT"), ("code", Int, "INT")], keys: &["name", "up", "up, name", "UNIQUE code"] },
];

/// Which columns lead to which: child table, column, parent table.
const EDGES: &[(usize, &str, usize)] = &[(1, "cust_id", 0), (2, "ord_id", 1), (2, "prod_id", 3), (3, "cat_id", 4), (0, "ref", 0), (4, "up", 4)];

/// What changes more than the statement says. Where the references are foreign keys, the cascades of
/// the last four reach the row that is being changed.
const TRIGGERS: &[&str] = &[
    "BEFORE UPDATE ON item FOR EACH ROW SET NEW.qty = COALESCE(OLD.qty, 0) + 1",
    "BEFORE INSERT ON cust FOR EACH ROW SET NEW.credit = COALESCE(NEW.credit, 1.005)",
    "AFTER INSERT ON item FOR EACH ROW UPDATE ord SET total = COALESCE(total, 0) + COALESCE(NEW.price, 0) WHERE id = NEW.ord_id",
    "AFTER DELETE ON item FOR EACH ROW UPDATE ord SET state = 'back' WHERE id = OLD.ord_id",
    "AFTER UPDATE ON prod FOR EACH ROW UPDATE item SET price = NEW.price WHERE prod_id = NEW.id AND NOT OLD.price <=> NEW.price",
    "BEFORE UPDATE ON ord FOR EACH ROW DELETE FROM cust WHERE id = OLD.cust_id AND id % 3 = 0",
    "BEFORE DELETE ON ord FOR EACH ROW DELETE FROM cust WHERE id = OLD.cust_id AND id % 3 = 1",
    "BEFORE UPDATE ON prod FOR EACH ROW UPDATE cat SET id = id + 500 WHERE id = OLD.cat_id AND id < 500",
    "BEFORE DELETE ON item FOR EACH ROW DELETE FROM prod WHERE id = OLD.prod_id AND id % 2 = 0",
];

pub struct World {
    pub setup: Vec<String>,
    /// How many rows each table has at first.
    rows: Vec<usize>,
    /// The references are foreign keys.
    linked: bool,
}

/// A value for a column of the row `id`. References lead somewhere where they are foreign keys.
fn value(r: &mut Rng, table: usize, id: usize, column: &str, kind: Kind, rows: &[usize], linked: bool) -> String {
    if let Some((_, _, parent)) = EDGES.iter().find(|(t, c, _)| *t == table && *c == column) {
        return match (linked, rows[*parent]) {
            (true, 0) => "NULL".into(),
            (true, n) => (1 + r.below(n)).to_string(),
            (false, n) => (1 + r.below(n + 2)).to_string(),
        };
    }
    match (kind, column) {
        (Int, "code") => (id * 10).to_string(),
        (Int, _) => r.word("0|1|1|2|3|5|10|12"),
        (Dec, "off") => r.word("0|0|0.1|0.125|0.333|1"),
        (Dec, _) => r.word("0|1|9.99|9.99|10|19.95|100|0.01|-5.50|1234.56"),
        (Str, "city") => r.word("'Rome'|'Oslo'|'oslo'|'Paris'|'Ulm'|''"),
        (Str, "state") => r.word("'new'|'paid'|'sent'|'back'"),
        (Str, _) => r.word("'Ann'|'Bob'|'bob'|'Cy'|'Jane'|'Ann Lee'|'Zoe'|'a1'|'10'|'E'|'Maria'|'Alexandra'"),
        (Date, _) => r.word("'2024-02-29'|'2023-12-31'|'2024-01-01'|'2024-01-31'|'1999-12-31'|'2024-03-01'"),
        (Time, "paid") => r.word("'2024-02-29 12:00:00.123'|'2024-01-01 00:00:00'|'2024-03-01 08:30:00.5'"),
        (Time, _) => r.word("'2024-02-29 00:00:00'|'2024-02-29 23:59:59'|'2023-12-31 23:59:59'|'2024-01-01 00:00:00'|'2024-01-15 10:20:30'"),
    }
}

/// A row's values, the id first.
fn row(r: &mut Rng, table: usize, id: usize, rows: &[usize], linked: bool) -> String {
    let mut row = id.to_string();
    for (name, kind, ty) in TABLES[table].columns {
        let null = !ty.ends_with("NOT NULL") && r.pct(18);
        let _ = write!(row, ", {}", if null { "NULL".into() } else { value(r, table, id, name, *kind, rows, linked) });
    }
    row
}

impl World {
    pub fn new(r: &mut Rng) -> World {
        let linked = r.pct(50);
        let mut rows: Vec<usize> = [25, 60, 120, 15, 6].iter().map(|most| if r.pct(6) { 0 } else { 1 + r.below(*most) }).collect();
        if linked && rows[1] == 0 {
            rows[2] = 0;
        }
        let collation = r.word("|||| COLLATE utf8mb4_general_ci| COLLATE utf8mb4_unicode_ci| COLLATE utf8mb4_bin");
        let mut setup = vec!["SET foreign_key_checks = 0".to_string()];
        for (n, t) in TABLES.iter().enumerate() {
            let mut parts = vec!["id INT NOT NULL PRIMARY KEY".to_string()];
            parts.extend(t.columns.iter().map(|(name, _, ty)| format!("{name} {ty}")));
            for k in t.keys.iter().filter(|_| r.pct(45)) {
                parts.push(k.strip_prefix("UNIQUE ").map_or_else(|| format!("KEY ({k})"), |k| format!("UNIQUE KEY ({k})")));
            }
            for (_, column, parent) in EDGES.iter().filter(|(child, _, _)| linked && *child == n) {
                if r.pct(25) {
                    continue;
                }
                let rule = |r: &mut Rng, on: &str| match r.below(4) {
                    0 => String::new(),
                    1 if *column != "ord_id" => format!(" ON {on} SET NULL"),
                    2 => format!(" ON {on} RESTRICT"),
                    _ => format!(" ON {on} CASCADE"),
                };
                let (delete, update) = (rule(r, "DELETE"), rule(r, "UPDATE"));
                parts.push(format!("CONSTRAINT f_{column} FOREIGN KEY ({column}) REFERENCES {} (id){delete}{update}", TABLES[*parent].name));
            }
            setup.push(format!("CREATE TABLE {} ({}){collation}", t.name, parts.join(", ")));
            for id in 1..=rows[n] {
                setup.push(format!("INSERT INTO {} VALUES ({})", t.name, row(r, n, id, &rows, linked)));
            }
        }
        // A table without a primary key: its rows have numbers of their own, which go on after a copy.
        let unique = r.word("|, UNIQUE KEY (n)");
        setup.push(format!("CREATE TABLE note (n INT, txt VARCHAR(20), amount DECIMAL(10,2), KEY (txt){unique}){collation}"));
        for n in 1..=r.below(8) {
            setup.push(format!("INSERT INTO note VALUES ({n}, 'row {n}', {n}.50)"));
        }
        setup.push("SET foreign_key_checks = 1".into());
        for (n, t) in TRIGGERS.iter().enumerate() {
            if r.pct(if linked { 22 } else { 8 }) {
                setup.push(format!("CREATE TRIGGER g{n} {t}"));
            }
        }
        World { setup, rows, linked }
    }

    pub fn query(&self, r: &mut Rng) -> Query {
        let mut g = Gen { r, world: self, from: Vec::new(), aliases: 0 };
        if g.r.pct(if self.linked { 25 } else { 12 }) {
            return g.write();
        }
        match g.r.below(93) {
            0..=29 => g.plain(),
            30..=49 => g.grouped(),
            50..=61 => g.ends(),
            62..=73 => g.windows(),
            74..=83 => g.derived(),
            _ => g.sets(),
        }
    }
}

/// `sql` without the indexes that only make it faster.
pub fn bare(sql: &str) -> String {
    let mut out = sql.to_string();
    while let Some(at) = out.find(", KEY (") {
        let mut depth = 0;
        let end = out[at..].char_indices().find(|(_, c)| {
            depth += (*c == '(') as i32 - (*c == ')') as i32;
            *c == ')' && depth == 0
        });
        let Some((end, _)) = end else { return out };
        out.replace_range(at..at + end + 1, "");
    }
    out
}

struct Gen<'a> {
    r: &'a mut Rng,
    world: &'a World,
    /// The aliases in FROM, and their tables.
    from: Vec<(String, usize)>,
    aliases: usize,
}

impl Gen<'_> {
    fn alias(&mut self) -> String {
        self.aliases += 1;
        format!("x{}", self.aliases)
    }

    /// FROM with `most` tables at most, each joined to one that is there already.
    fn join(&mut self, most: usize) -> String {
        let first = self.r.below(TABLES.len());
        let a = self.alias();
        let mut sql = format!("{} {a}", TABLES[first].name);
        self.from = vec![(a, first)];
        // Once at most by columns of two types, also with an index: few of its values are different.
        let mut mixed = self.r.pct(12);
        for _ in 1..1 + self.r.below(most) {
            let (old, table) = self.r.pick(&self.from).clone();
            let fit: Vec<_> = EDGES.iter().filter(|(c, _, p)| *c == table || *p == table).collect();
            let (child, column, parent) = **self.r.pick(&fit);
            let new = self.alias();
            // (An edge from a table to itself goes either way.)
            let up = child == table && (parent != table || self.r.pct(50));
            let (other, mut on) = if up { (parent, format!("{new}.id = {old}.{column}")) } else { (child, format!("{new}.{column} = {old}.id")) };
            if mixed {
                let (one, two) = *self.r.pick(&[(Dec, Int), (Int, Dec), (Date, Time), (Time, Date), (Str, Int), (Int, Str), (Dec, Str)]);
                if let (Some((a, _)), Some((b, _))) = (self.column_of(other, &[one]), self.column_of(table, &[two])) {
                    (on, mixed) = (format!("{new}.{a} = {old}.{b}"), false);
                }
            }
            let kind = self.r.word("JOIN|JOIN|JOIN|JOIN|LEFT JOIN|LEFT JOIN|LEFT JOIN|RIGHT JOIN");
            self.from.push((new.clone(), other));
            let more = if self.r.pct(20) { format!(" AND {}", self.simple(&new, other)) } else { String::new() };
            let _ = write!(sql, " {kind} {} {new} ON {on}{more}", TABLES[other].name);
        }
        sql
    }

    fn column_of(&mut self, table: usize, kinds: &[Kind]) -> Option<(&'static str, Kind)> {
        let fit: Vec<_> = TABLES[table].columns.iter().filter(|(_, k, _)| kinds.contains(k)).collect();
        if fit.is_empty() {
            return None;
        }
        let (name, kind, _) = **self.r.pick(&fit);
        Some((name, kind))
    }

    /// Any column in FROM of these kinds: its SQL and kind.
    fn column(&mut self, kinds: &[Kind]) -> (String, Kind) {
        for _ in 0..12 {
            let (alias, table) = self.r.pick(&self.from).clone();
            if let Some((name, kind)) = self.column_of(table, kinds) {
                return (format!("{alias}.{name}"), kind);
            }
        }
        (format!("{}.id", self.from[0].0), Int)
    }

    /// A constant to compare a column with or to store in it. Some don't fit the column's type.
    fn literal(&mut self, kind: Kind) -> String {
        let of = match (self.r.below(100), kind) {
            (0..=9, Int) => "'2x'|'x'|''|NULL",
            (0..=9, Dec) => "'abc'|'9.99x'|''|NULL",
            (0..=9, Str) => "NULL|0|10",
            (0..=9, Date | Time) => "'2024-02-30'|'garbage'|''|0|'0000-00-00'|'2024-13-01'|20240230|'2024-02-29x'|'2024-02-29 25:00:00'|NULL",
            (10..=29, Int) => "1.5|2.5|'2.5'|0.5|1e0|'3'|99999999999|-1|'1 '|TRUE",
            (10..=29, Dec) => "9.994|'9.994'|'9.995'|9.9949|'1.005'|0.1249|0.3334|1e1|'99999999'|'-99999999'|99999999999.5|x'61'|-5.505",
            (10..=29, Str) => "'Bob '|'BOB'|x'426f62'",
            (10..=29, Date) => "'2024-01-01 00:00:00.6'|'2023-12-31 23:59:59.6'|TIMESTAMP'2024-02-28 23:59:59.7'|20240101|20240229120000|'2024-1-1'|'24-02-29'|'2024-02-29 12:00'",
            (10..=29, Time) => "'2024-02-28 23:59:59.6'|'2024-02-29 12:00:00.1234'|'2024-02-29 12:00:00.1226'|'2024-03-01 08:30:00.49999'|TIMESTAMP'2023-12-31 23:59:58.5'|'2024-01-01 00:00:00.0000001'|20240101000000.6|DATE'2024-02-29'|20240101",
            (_, Int) => "1|2|3|5|10|0",
            (_, Dec) => "9.99|10|0|100|19.95|5|1.5",
            (_, Str) => "'Bob'|'ann'|'Rome'|'oslo'|'paid'|'new'|''|'M'",
            (_, Date) => "'2024-01-01'|'2024-02-29'|DATE'2023-12-31'|'2024-03-01'",
            (_, Time) => "'2024-01-01'|'2024-02-29 12:00:00'|TIMESTAMP'2024-01-15 10:20:30'|'2023-12-31 23:59:59'",
        };
        self.r.word(of)
    }

    /// A condition on one table's columns.
    fn simple(&mut self, alias: &str, table: usize) -> String {
        let (name, kind) = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap();
        let c = format!("{alias}.{name}");
        // (What begins with something is a range of an index.)
        if kind == Str && self.r.pct(22) {
            let like = self.r.word("'B%'|'bo%'|'Ann%'|'ann %'|'A_n%'|'o%'|'Ro%e'|'1%'|'a1%'|'pa%'|'n%'|'%'|''|'Bob'|'M%'|'Z%'|'a\\_%'|'\\%%'|'Ann Lee%'|'PAID%'");
            return format!("{c} {}LIKE {like}", self.r.word("||||NOT "));
        }
        match self.r.below(10) {
            0..=3 => format!("{c} {} {}", self.r.word("=|=|<|>=|>|<=|<>|<=>"), self.literal(kind)),
            4 => format!("{c} {}BETWEEN {} AND {}", self.r.word("|||NOT "), self.literal(kind), self.literal(kind)),
            5 if self.r.pct(20) => format!("({c} = {} OR {c} IS NULL)", self.literal(kind)),
            5 => format!("{c} {}IN ({}, {}, {})", self.r.word("|||NOT "), self.literal(kind), self.literal(kind), self.literal(kind)),
            6 => format!("{c} IS {}NULL", self.r.word("|NOT ")),
            7 if kind == Str => format!("{c} LIKE {}", self.r.word("'B%'|'%o%'|'a_%'|'%'")),
            7 if kind == Time => format!("{c} >= '2024-02-01' AND {c} < '2024-02-01' + INTERVAL 1 MONTH"),
            7 if kind == Date => format!("YEAR({c}) = 2024"),
            _ => format!("{alias}.id {} {}", self.r.word("=|<|>|<=|<>"), self.r.word("1|3|7|20|50")),
        }
    }

    /// A subquery over what leads to (or from) one of FROM's rows: its FROM and WHERE, its table.
    fn correlated(&mut self) -> (String, String, usize) {
        let (old, table) = self.r.pick(&self.from).clone();
        let fit: Vec<_> = EDGES.iter().filter(|(_, _, p)| *p == table).collect();
        let new = self.alias();
        let (inner, on) = if fit.is_empty() {
            let (_, column, parent) = **self.r.pick(&EDGES.iter().filter(|(c, _, _)| *c == table).collect::<Vec<_>>());
            (parent, format!("{new}.id = {old}.{column}"))
        } else {
            let (child, column, _) = **self.r.pick(&fit);
            (child, format!("{new}.{column} = {old}.id"))
        };
        let more = if self.r.pct(50) { format!(" AND {}", self.simple(&new, inner)) } else { String::new() };
        (format!("FROM {} {new} WHERE {on}{more}", TABLES[inner].name), new, inner)
    }

    fn condition(&mut self) -> String {
        let (alias, table) = self.r.pick(&self.from).clone();
        match self.r.below(12) {
            0 | 1 => {
                let (sub, _, _) = self.correlated();
                format!("{}EXISTS (SELECT 1 {sub})", self.r.word("|NOT "))
            }
            2 => {
                let (_, column, parent) = *self.r.pick(EDGES);
                let (new, inner) = (self.alias(), EDGES.iter().find(|e| e.1 == column).unwrap().0);
                let filter = self.simple(&new, inner);
                match self.from.iter().find(|(_, t)| *t == parent).cloned() {
                    Some((a, _)) => {
                        // NOT IN with a NULL inside is never true: also what people meet.
                        format!("{a}.id {}IN (SELECT {new}.{column} FROM {} {new} WHERE {filter})", self.r.word("||NOT "), TABLES[inner].name)
                    }
                    None => self.simple(&alias, table),
                }
            }
            3 => {
                let (sub, new, inner) = self.correlated();
                match self.column_of(inner, &[Dec]) {
                    Some((c, _)) => format!("{} {} (SELECT {}({new}.{c}) {sub})", self.column(&[Dec]).0, self.r.word("=|<|>="), self.r.word("MAX|MIN|AVG")),
                    None => format!("(SELECT COUNT(*) {sub}) {} {}", self.r.word("=|>|<="), self.r.word("0|1|2")),
                }
            }
            4 => format!("({} OR {})", self.simple(&alias, table), self.condition()),
            5 => {
                let ((a, k), other) = (self.column(&[Dec, Date, Time]), self.r.word("<|<=|<>|="));
                format!("{a} {other} {}", self.column(if k == Dec { &[Dec][..] } else { &[Date, Time] }).0)
            }
            _ => self.simple(&alias, table),
        }
    }

    fn filter(&mut self) -> String {
        match self.r.below(10) {
            0..=2 => String::new(),
            3..=6 => format!(" WHERE {}", self.condition()),
            _ => format!(" WHERE {} AND {}", self.condition(), self.condition()),
        }
    }

    /// Something to select from FROM's row.
    fn item(&mut self) -> String {
        match self.r.below(16) {
            0 => format!("COALESCE({}, 0)", self.column(&[Dec]).0),
            1 => format!("{} * {}", self.column(&[Dec]).0, self.column(&[Int]).0),
            2 => format!("ROUND({} * 1.19, 2)", self.column(&[Dec]).0),
            3 => format!("DATE_FORMAT({}, '%Y-%m')", self.column(&[Date, Time]).0),
            4 => format!("DATEDIFF({}, {})", self.column(&[Date, Time]).0, self.column(&[Date, Time]).0),
            5 => format!("IFNULL({}, '-')", self.column(&[Str]).0),
            6 => format!("CONCAT({}, ' ', {})", self.column(&[Str]).0, self.column(&[Str, Int]).0),
            7 => format!("{} + INTERVAL 1 MONTH", self.column(&[Date, Time]).0),
            8 => format!("CASE WHEN {} THEN 'yes' ELSE 'no' END", self.condition()),
            9 | 10 => {
                let (sub, new, inner) = self.correlated();
                match self.column_of(inner, &[Dec, Int, Date, Time]) {
                    Some((c, _)) if self.r.pct(50) => format!("(SELECT {}({new}.{c}) {sub})", self.r.word("MAX|MIN|COUNT")),
                    Some((c, _)) => format!("(SELECT {new}.{c} {sub} ORDER BY {new}.{c}{}, {new}.id LIMIT 1)", self.r.word("| DESC")),
                    None => format!("(SELECT COUNT(*) {sub})"),
                }
            }
            _ => self.column(&[Int, Dec, Str, Date, Time]).0,
        }
    }

    /// FROM's rows without ties: every table's id.
    fn ids(&self) -> String {
        self.from.iter().map(|(a, _)| format!("{a}.id")).collect::<Vec<_>>().join(", ")
    }

    fn limit(&mut self) -> String {
        match self.r.below(10) {
            0..=2 => String::new(),
            3..=7 => format!(" LIMIT {}", self.r.word("1|2|5|10|20")),
            _ => format!(" LIMIT {} OFFSET {}", self.r.word("1|5|10"), self.r.word("1|3|10|30")),
        }
    }

    fn named(items: &[String]) -> String {
        items.iter().enumerate().map(|(n, i)| format!("{i} AS c{n}")).collect::<Vec<_>>().join(", ")
    }

    fn plain(&mut self) -> Query {
        let from = self.join(5);
        let items: Vec<String> = (0..2 + self.r.below(4)).map(|_| self.item()).collect();
        let filter = self.filter();
        let mut order = Vec::new();
        for _ in 0..self.r.below(3) {
            order.push(format!("{}{}", self.column(&[Int, Dec, Date, Time, Str]).0, self.r.word("|| DESC")));
        }
        // An outer join's NULL ids tie only where the whole row does.
        let down = self.r.word("|||| DESC");
        order.push(self.ids().split(", ").map(|i| format!("{i}{down}")).collect::<Vec<_>>().join(", "));
        let limit = self.limit();
        Query { sql: format!("SELECT {} FROM {from}{filter} ORDER BY {}{limit}", Self::named(&items), order.join(", ")), fold: false, ordered: true, write: false }
    }

    fn aggregate(&mut self) -> String {
        match self.r.below(9) {
            0 | 1 => "COUNT(*)".into(),
            2 => format!("COUNT(DISTINCT {})", self.column(&[Int, Str, Date]).0),
            3 => format!("COUNT({})", self.column(&[Int, Dec, Str, Date, Time]).0),
            4 | 5 => format!("SUM({})", self.column(&[Dec, Int]).0),
            6 => format!("AVG({})", self.column(&[Dec, Int]).0),
            7 => format!("SUM({} * (1 - {}))", self.column(&[Dec]).0, self.column(&[Dec]).0),
            _ => format!("{}({})", self.r.word("MIN|MAX"), self.column(&[Int, Dec, Date, Time]).0),
        }
    }

    fn grouped(&mut self) -> Query {
        let from = self.join(4);
        let mut by: Vec<String> = Vec::new();
        for _ in 0..1 + self.r.below(2) {
            let key = match self.r.below(8) {
                0 => format!("YEAR({})", self.column(&[Date, Time]).0),
                1 => format!("DATE_FORMAT({}, '%Y-%m')", self.column(&[Date, Time]).0),
                2 => format!("{}.id", self.from[0].0),
                _ => self.column(&[Int, Str, Date, Dec]).0,
            };
            if !by.contains(&key) {
                by.push(key);
            }
        }
        let mut items = by.clone();
        items.extend((0..1 + self.r.below(3)).map(|_| self.aggregate()).collect::<Vec<_>>());
        let filter = self.filter();
        let having = if self.r.pct(45) { format!(" HAVING {} {} {}", self.aggregate(), self.r.word(">|>=|<|<>"), self.r.word("1|2|0|10|9.99")) } else { String::new() };
        let mut tail = String::new();
        if self.r.pct(50) {
            // The groups' keys are without ties.
            let first = if self.r.pct(60) { format!("{}{}, ", self.aggregate(), self.r.word("| DESC")) } else { String::new() };
            tail = format!(" ORDER BY {first}{}{}", by.join(", "), self.limit());
        }
        // (Which of 'Bob' and 'bob' stands for both is the plan's choice.)
        Query { sql: format!("SELECT {} FROM {from}{filter} GROUP BY {}{having}{tail}", Self::named(&items), by.join(", ")), fold: true, ordered: false, write: false }
    }

    /// MIN, MAX and the first rows by one column: what an index's ends answer.
    fn ends(&mut self) -> Query {
        let table = self.r.below(TABLES.len());
        let a = self.alias();
        self.from = vec![(a.clone(), table)];
        let from = TABLES[table].name;
        let (c, _) = self.column_of(table, &[Int, Dec, Date, Time]).unwrap();
        let mut filter = String::new();
        if self.r.pct(70) {
            let _ = write!(filter, " WHERE {}", self.simple(&a, table));
            if self.r.pct(30) {
                let _ = write!(filter, " AND {}", self.simple(&a, table));
            }
        }
        let sql = match self.r.below(5) {
            0 | 1 => format!("SELECT MIN({a}.{c}), MAX({a}.{c}) FROM {from} {a}{filter}"),
            2 => format!("SELECT {}({a}.{c}) FROM {from} {a}{filter}", self.r.word("MIN|MAX")),
            3 => {
                let (k, _) = self.column_of(table, &[Int, Str]).unwrap();
                let sql = format!("SELECT {a}.{k} AS k, {}({a}.{c}) FROM {from} {a}{filter} GROUP BY {a}.{k}", self.r.word("MIN|MAX"));
                return Query { sql, fold: true, ordered: false, write: false };
            }
            _ => {
                let down = self.r.word("| DESC");
                format!("SELECT {a}.id, {a}.{c} FROM {from} {a}{filter} ORDER BY {a}.{c}{down}, {a}.id{down} LIMIT {}", self.r.word("1|3|10"))
            }
        };
        Query { sql, fold: false, ordered: true, write: false }
    }

    fn windows(&mut self) -> Query {
        let from = self.join(3);
        let ids = self.ids();
        let mut items = vec![self.item(), self.item()];
        for _ in 0..1 + self.r.below(2) {
            let by = if self.r.pct(70) { format!("PARTITION BY {} ", self.column(&[Int, Str, Date]).0) } else { String::new() };
            let order = format!("ORDER BY {}{}, {ids}", self.column(&[Dec, Date, Time, Int]).0, self.r.word("| DESC"));
            let frame = self.r.word("||| ROWS BETWEEN 2 PRECEDING AND CURRENT ROW| ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING");
            items.push(match self.r.below(5) {
                0 | 1 => format!("{}() OVER ({by}{order})", self.r.word("ROW_NUMBER|RANK|DENSE_RANK")),
                2 => format!("{}({}) OVER ({by}{order})", self.r.word("LAG|LEAD"), self.column(&[Dec, Date, Int]).0),
                _ => format!("{}({}) OVER ({by}{order}{frame})", self.r.word("SUM|AVG|COUNT|MAX"), self.column(&[Dec, Int]).0),
            });
        }
        let filter = self.filter();
        let list = Self::named(&items);
        let sql = if self.r.pct(35) {
            // The first of each group, as everybody writes it.
            let k = self.column(&[Int, Str]).0;
            let order = self.column(&[Dec, Date, Time]).0;
            format!("SELECT * FROM (SELECT {list}, ROW_NUMBER() OVER (PARTITION BY {k} ORDER BY {order} DESC, {ids}) AS rn FROM {from}{filter}) w WHERE w.rn <= {}", self.r.word("1|2"))
        } else {
            format!("SELECT {list} FROM {from}{filter}")
        };
        Query { sql, fold: false, ordered: false, write: false }
    }

    /// Joined to a grouped derived table or CTE.
    fn derived(&mut self) -> Query {
        let (child, column, parent) = *self.r.pick(EDGES);
        let inner = self.alias();
        self.from = vec![(inner.clone(), child)];
        let (n, filter) = (self.aggregate(), self.filter());
        let sub = format!("SELECT {inner}.{column} AS k, COUNT(*) AS n, {n} AS v FROM {} {inner}{filter} GROUP BY {inner}.{column}", TABLES[child].name);
        let from = self.join(3);
        let (a, _) = match self.from.iter().find(|(_, t)| *t == parent).cloned() {
            Some(a) => a,
            None => return self.plain(),
        };
        let kind = self.r.word("JOIN|LEFT JOIN");
        let (items, filter) = (Self::named(&[self.item(), self.item()]), self.filter());
        let end = format!("ORDER BY {}{}, d.n{}", self.ids(), self.r.word("|, d.v"), self.limit());
        let sql = if self.r.pct(50) {
            format!("WITH d AS ({sub}) SELECT {items}, d.n, d.v FROM {from} {kind} d ON d.k = {a}.id{filter} {end}")
        } else {
            format!("SELECT {items}, d.n, d.v FROM {from} {kind} ({sub}) d ON d.k = {a}.id{filter} {end}")
        };
        Query { sql, fold: false, ordered: true, write: false }
    }

    fn sets(&mut self) -> Query {
        let kinds: Vec<Kind> = (0..1 + self.r.below(3)).map(|_| *self.r.pick(&[Int, Dec, Str, Date])).collect();
        let mut arms = Vec::new();
        for _ in 0..2 + self.r.below(2) {
            let from = self.join(3);
            let items: Vec<String> = kinds.iter().map(|k| self.column(&[*k]).0).collect();
            arms.push(format!("SELECT {}{} FROM {from}{}", self.r.word("||DISTINCT "), Self::named(&items), self.filter()));
        }
        let sql = match self.r.below(3) {
            0 => arms.swap_remove(0).replacen("SELECT ", "SELECT DISTINCT ", 1).replace("DISTINCT DISTINCT", "DISTINCT"),
            _ => arms.join(&format!(" {} ", self.r.word("UNION|UNION ALL|UNION|EXCEPT|INTERSECT"))),
        };
        Query { sql, fold: true, ordered: false, write: false }
    }

    /// A column to change and what to, without the column's table.
    fn change(&mut self, table: usize, alias: &str) -> String {
        let (c, kind) = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap();
        let world = self.world;
        let to = match kind {
            _ if EDGES.iter().any(|(t, e, _)| *t == table && *e == c) && self.r.pct(85) => value(self.r, table, 0, c, kind, &world.rows, world.linked),
            Dec if c != "off" && self.r.pct(50) => format!("{alias}.{c} * 1.1"),
            Int if self.r.pct(40) => format!("{alias}.{c} + 1"),
            _ => self.literal(kind),
        };
        format!("{alias}.{c} = {to}")
    }

    /// `t (id, …)`, and a row for it: a new one, or one whose id or unique code is there already.
    fn into(table: usize) -> String {
        let t = &TABLES[table];
        format!("{} (id, {})", t.name, t.columns.iter().map(|c| c.0).collect::<Vec<_>>().join(", "))
    }

    fn row(&mut self, table: usize) -> String {
        let world = self.world;
        let id = if self.r.pct(70) { 1 + self.r.below(world.rows[table] + 3) } else { 3000 + self.r.below(50) };
        let row = row(self.r, table, id, &world.rows, world.linked);
        match TABLES[table].name {
            "cat" if self.r.pct(50) => format!("{}, {}", row.rsplit_once(", ").unwrap().0, 10 * (1 + self.r.below(8))),
            _ => row,
        }
    }

    /// One statement that changes rows. Its order is told where it can be: with foreign keys and
    /// triggers it matters. Where it can't, the real server is asked twice (random.rs).
    fn one_write(&mut self) -> String {
        let table = self.r.below(TABLES.len());
        let t = TABLES[table].name;
        self.from = vec![(t.to_string(), table)];
        let limit = self.r.word("||| LIMIT 1| LIMIT 3");
        match self.r.below(17) {
            0..=2 => {
                let mut sets = self.change(table, t);
                if self.r.pct(40) {
                    let _ = write!(sets, ", {}", self.change(table, t));
                }
                format!("UPDATE {}{t} SET {sets} WHERE {} ORDER BY id{limit}", self.r.word("||||IGNORE "), self.simple(t, table))
            }
            3 | 4 => {
                let more = if self.r.pct(50) { format!(" AND {}", self.simple(t, table)) } else { String::new() };
                format!("DELETE {}FROM {t} WHERE {}{more} ORDER BY id{limit}", self.r.word("||||IGNORE "), self.simple(t, table))
            }
            5 => {
                let (child, column, parent) = *self.r.pick(EDGES);
                let filter = self.simple("p", parent);
                format!("DELETE {} FROM {} c JOIN {} p ON c.{column} = p.id WHERE {filter} AND c.id > 3", self.r.word("c|c|p|c, p"), TABLES[child].name, TABLES[parent].name)
            }
            6 | 7 => format!("UPDATE {t} SET id = id + 1000 WHERE {} ORDER BY id{}{limit}", self.simple(t, table), self.r.word("| DESC")),
            // One table by two names, also one row by both.
            8 | 9 => {
                let to_itself = EDGES.iter().find(|(c, _, p)| *c == table && *p == table);
                let on = match (self.r.below(5), to_itself) {
                    (0..=1, Some((_, column, _))) => format!("b.id = a.{column}"),
                    (2, _) => "b.id = a.id + 1".into(),
                    _ => "a.id = b.id".into(),
                };
                let filter = self.simple("a", table);
                if self.r.pct(35) {
                    return format!("DELETE {} FROM {t} a JOIN {t} b ON {on} WHERE {filter}", self.r.word("a|b|a, b"));
                }
                let ids = if self.r.pct(12) { ", a.id = a.id + 1000" } else { "" };
                format!("UPDATE {t} a JOIN {t} b ON {on} SET {}, {}{ids} WHERE {filter}", self.change(table, "a"), self.change(table, "b"))
            }
            // Whoever is referred to and who refers to it: the cascade changes a row of the statement's.
            10 => {
                let (child, column, parent) = *self.r.pick(EDGES);
                let (change, filter) = (self.change(child, "c"), self.simple("p", parent));
                format!("UPDATE {} p JOIN {} c ON c.{column} = p.id SET p.id = p.id + 1000, {change} WHERE {filter}", TABLES[parent].name, TABLES[child].name)
            }
            11 => format!("REPLACE INTO {} VALUES ({}), ({})", Self::into(table), self.row(table), self.row(table)),
            // (Without INTO: random.rs joins INSERT INTO … VALUES that follow each other.)
            12 | 13 => {
                let c = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap().0;
                let update = if self.r.pct(12) { "id = id + 2000".into() } else if self.r.pct(50) { format!("{c} = VALUES({c})") } else { self.change(table, t) };
                format!("INSERT {} VALUES ({}), ({}) ON DUPLICATE KEY UPDATE {update}", Self::into(table), self.row(table), self.row(table))
            }
            14 => self.copy(table),
            _ => format!("UPDATE {t} SET {} WHERE {} ORDER BY id", self.change(table, t), self.condition()),
        }
    }

    /// Some of a table's rows again, under other ids.
    fn copy(&mut self, table: usize) -> String {
        let columns: Vec<_> = TABLES[table].columns.iter().map(|c| if c.0 == "code" { "s.code + 1000".to_string() } else { format!("s.{}", c.0) }).collect();
        format!("INSERT INTO {} SELECT s.id + 2000, {} FROM {} s WHERE {} ORDER BY s.id", Self::into(table), columns.join(", "), TABLES[table].name, self.simple("s", table))
    }

    fn write(&mut self) -> Query {
        let table = self.r.below(TABLES.len());
        let t = TABLES[table].name;
        let sql = match self.r.below(31) {
            20..=24 => self.both_change(table),
            25..=27 => self.notes(),
            28.. => self.queue(table),
            0 => {
                let (c, kind) = self.column_of(table, &[Dec, Time, Date, Str]).unwrap();
                let key = self.r.pick(TABLES[table].keys).trim_start_matches("UNIQUE ");
                let to = match kind {
                    Dec => self.r.word("DECIMAL(9,1)|DECIMAL(14,4)"), // (A sum of DOUBLE depends on the order.)
                    Str => self.r.word("VARCHAR(40)|TEXT|VARCHAR(255)|VARCHAR(40) COLLATE utf8mb4_bin"),
                    _ => self.r.word("DATETIME|DATETIME(1)|DATETIME(6)|DATE"),
                };
                match self.r.below(4) {
                    0 | 1 => format!("ALTER TABLE {t} ADD KEY ({key})"),
                    2 => format!("ALTER TABLE {t} MODIFY {c} {to}"),
                    _ => format!("ALTER TABLE {t} ENGINE = InnoDB"),
                }
            }
            1 | 2 => self.first_read(table),
            3 | 4 => {
                let (one, two, three, end) = (self.one_write(), self.one_write(), self.one_write(), self.r.word("COMMIT|COMMIT|ROLLBACK"));
                format!("BEGIN;\n{one};\nSAVEPOINT s;\n{two};\nROLLBACK TO s;\n{three};\nSELECT * FROM {t} ORDER BY id;\n{end}")
            }
            _ => self.one_write(),
        };
        Query { sql, fold: false, ordered: true, write: true }
    }

    /// The first few rows by some order, locked as a job queue does it, and what another connection finds
    /// that skips what is locked: that hangs on the index taken.
    fn queue(&mut self, table: usize) -> String {
        let t = TABLES[table].name;
        let (c, _) = self.column_of(table, &[Int, Dec, Date, Time]).unwrap();
        let mut all = vec!["BEGIN".to_string()];
        for second in ["", "/*2*/ "] {
            let filter = if self.r.pct(70) { format!(" WHERE {}", self.simple(t, table)) } else { String::new() };
            let down = self.r.word("|| DESC");
            let order = if self.r.pct(65) { format!("{c}{down}, id{down}") } else { format!("id{down}") };
            let lock = if second.is_empty() { self.r.word("FOR UPDATE|FOR UPDATE|FOR SHARE|FOR UPDATE SKIP LOCKED") } else { "FOR UPDATE SKIP LOCKED".into() };
            all.push(format!("{second}SELECT id, {c} FROM {t}{filter} ORDER BY {order} LIMIT {} {lock}", self.r.word("1|1|2|5|20")));
        }
        if self.r.pct(50) {
            all.push(format!("UPDATE {t} SET {} WHERE id = {}", self.change(table, t), 1 + self.r.below(6)));
        }
        all.push(format!("/*2*/ SELECT COUNT(*) FROM (SELECT id FROM {t} FOR UPDATE SKIP LOCKED) d"));
        all.push(self.r.word("COMMIT|COMMIT|ROLLBACK"));
        all.join(";\n")
    }

    /// The table without a key: made anew in between, or not.
    fn notes(&mut self) -> String {
        let mut all = Vec::new();
        for _ in 0..3 + self.r.below(3) {
            let n = self.r.word("1|2|3|5|9|20|NULL");
            let row = format!("({n}, {}, {})", self.r.word("'Bob'|'new'|NULL|'row 2'"), self.r.word("1.5|2|NULL|9.99"));
            all.push(match self.r.below(9) {
                0 | 1 => format!("ALTER TABLE note MODIFY amount {}", self.r.word("DECIMAL(12,3)|DECIMAL(10,2)|DECIMAL(14,4)")),
                2 => self.r.word("ALTER TABLE note ENGINE = InnoDB|ALTER TABLE note FORCE|ALTER TABLE note MODIFY n BIGINT|ALTER TABLE note MODIFY n INT"),
                3 | 4 => format!("INSERT note (n, txt, amount) VALUES {row}"),
                5 => format!("REPLACE INTO note (n, txt, amount) VALUES {row}"),
                6 => format!("INSERT note (n, txt, amount) VALUES {row} ON DUPLICATE KEY UPDATE amount = 7"),
                7 => format!("DELETE FROM note WHERE n = {n}"),
                _ => format!("UPDATE note SET amount = amount + 1 WHERE n <=> {n}"),
            });
        }
        all.join(";\n")
    }

    /// After the transaction's snapshot another connection changes rows of a table, mostly in columns that
    /// have an index, and then the transaction does, mostly in others. What it reads after that an index
    /// can answer alone.
    fn both_change(&mut self, table: usize) -> String {
        let t = TABLES[table].name;
        let level = self.r.word("||||SET TRANSACTION ISOLATION LEVEL READ COMMITTED;\n");
        let mut all = format!("{level}BEGIN;\nSELECT COUNT(*) FROM {t}");
        for own in [false, true] {
            for _ in 0..1 + self.r.below(2) {
                let which = self.r.word("id <= 10|id = 2|id > 0|id IN (1, 3, 4)");
                let sql = match self.r.below(10) {
                    0 => format!("DELETE FROM {t} WHERE id = {}", 1 + self.r.below(5)),
                    1 => {
                        let id = if own { 1 + self.r.below(5) } else { 5000 + self.r.below(900) };
                        let c = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap().0;
                        let row = row(self.r, table, id, &self.world.rows, self.world.linked);
                        format!("INSERT {} VALUES ({row}) ON DUPLICATE KEY UPDATE {c} = VALUES({c})", Self::into(table))
                    }
                    _ => format!("UPDATE {t} SET {} WHERE {which} ORDER BY id", self.change(table, t)),
                };
                let _ = write!(all, ";\n{}{sql}", if own { "" } else { "/*2*/ " });
            }
        }
        for _ in 0..3 {
            let (c, _) = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap();
            let read = match self.r.below(4) {
                0 => {
                    // (Of 'Bob' and 'bob' either is the least.)
                    let (c, _) = self.column_of(table, &[Int, Dec, Date, Time]).unwrap();
                    format!("SELECT COUNT(*), MIN({c}), MAX({c}) FROM {t}")
                }
                1 => format!("SELECT id FROM {t} WHERE {c} IS NOT NULL ORDER BY id"),
                2 => format!("SELECT id, {c} FROM {t} ORDER BY id"),
                _ => format!("SELECT id FROM {t} WHERE {} ORDER BY id", self.simple(t, table)),
            };
            let _ = write!(all, ";\n{read}");
        }
        format!("{all};\nSELECT * FROM {t} ORDER BY id;\n{}", self.r.word("COMMIT|COMMIT|ROLLBACK"))
    }

    /// A transaction that reads for the first time in one of many ways. Then another connection
    /// (random.rs, `SECOND`) changes another table, and the transaction reads that one.
    fn first_read(&mut self, table: usize) -> String {
        let (t, other) = (TABLES[table].name, (table + 1 + self.r.below(TABLES.len() - 1)) % TABLES.len());
        let u = TABLES[other].name;
        let level = self.r.word("|||SET TRANSACTION ISOLATION LEVEL READ COMMITTED;\n|SET TRANSACTION ISOLATION LEVEL READ UNCOMMITTED;\n");
        let begin = self.r.word("BEGIN|BEGIN|BEGIN|START TRANSACTION WITH CONSISTENT SNAPSHOT");
        let first = match self.r.below(9) {
            0 | 1 => format!("SET @n = (SELECT COUNT(*) FROM {t} s WHERE {})", self.simple("s", table)),
            2 => format!("SELECT MAX(id) INTO @n FROM {t}"),
            3 | 4 => self.copy(table),
            5 => format!("DO (SELECT COUNT(*) FROM {t})"),
            6 => format!("UPDATE {t} SET {} WHERE id = (SELECT 1 + COUNT(*) FROM (SELECT 1 FROM {t} LIMIT 0) d)", self.change(table, t)),
            7 => format!("SELECT COUNT(*) FROM {t}"),
            _ => "SET @n = 1".into(),
        };
        let changed = match self.r.below(6) {
            0 | 1 => format!("UPDATE {u} SET {} WHERE id <= 10 ORDER BY id", self.change(other, u)),
            2 => format!("DELETE FROM {u} WHERE id <= 2 ORDER BY id"),
            3 => {
                let id = 4000 + self.r.below(900);
                format!("INSERT {} VALUES ({})", Self::into(other), row(self.r, other, id, &self.world.rows, self.world.linked))
            }
            4 => format!("ALTER TABLE {u} ADD COLUMN z{} INT NOT NULL DEFAULT 7", self.r.below(100_000)),
            _ => format!("ALTER TABLE {u} ENGINE = InnoDB"),
        };
        let read = format!("SELECT * FROM {u} ORDER BY id");
        let own = if self.r.pct(40) { format!("UPDATE {u} SET {} WHERE id <= 12 ORDER BY id;\n{read};\n", self.change(other, u)) } else { String::new() };
        let end = self.r.word("COMMIT|ROLLBACK");
        format!("{level}{begin};\n{first};\n/*2*/ {changed};\n{read};\n{own}SELECT @n;\n{end}")
    }
}
