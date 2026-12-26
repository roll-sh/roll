//! What customers' queries are made of, at random: a shop's tables with NULLs and dangling
//! references, joins of up to five of them, groups with HAVING, correlated subqueries, windows,
//! MIN and MAX and ORDER BY … LIMIT that an index may answer. Every order is without ties.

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
        columns: &[("name", Str, "VARCHAR(30) NOT NULL"), ("city", Str, "VARCHAR(20)"), ("born", Date, "DATE"), ("credit", Dec, "DECIMAL(10,2)"), ("ref", Int, "INT")],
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
        columns: &[("cat_id", Int, "INT"), ("name", Str, "VARCHAR(30)"), ("price", Dec, "DECIMAL(8,2)"), ("since", Date, "DATE")],
        keys: &["cat_id", "name", "cat_id, price", "price", "since", "cat_id, since DESC"],
    },
    Table { name: "cat", columns: &[("name", Str, "VARCHAR(20) NOT NULL"), ("up", Int, "INT")], keys: &["name", "up", "up, name"] },
];

/// Which columns lead to which: child table, column, parent table.
const EDGES: &[(usize, &str, usize)] = &[(1, "cust_id", 0), (2, "ord_id", 1), (2, "prod_id", 3), (3, "cat_id", 4), (0, "ref", 0), (4, "up", 4)];

pub struct World {
    pub setup: Vec<String>,
}

fn value(r: &mut Rng, table: usize, column: &str, kind: Kind, rows: &[usize]) -> String {
    if let Some((_, _, parent)) = EDGES.iter().find(|(t, c, _)| *t == table && *c == column) {
        // (Some lead nowhere.)
        return (1 + r.below(rows[*parent] + 2)).to_string();
    }
    match (kind, column) {
        (Int, _) => r.word("0|1|1|2|3|5|10|12"),
        (Dec, "off") => r.word("0|0|0.1|0.125|0.333|1"),
        (Dec, _) => r.word("0|1|9.99|9.99|10|19.95|100|0.01|-5.50|1234.56"),
        (Str, "city") => r.word("'Rome'|'Oslo'|'oslo'|'Paris'|'Ulm'|''"),
        (Str, "state") => r.word("'new'|'paid'|'sent'|'back'"),
        (Str, _) => r.word("'Ann'|'Bob'|'bob'|'Cy'|'Dee'|'Ann Lee'|'Zoe'|'a1'|'10'"),
        (Date, _) => r.word("'2024-02-29'|'2023-12-31'|'2024-01-01'|'2024-01-31'|'1999-12-31'|'2024-03-01'"),
        (Time, "paid") => r.word("'2024-02-29 12:00:00.123'|'2024-01-01 00:00:00'|'2024-03-01 08:30:00.5'"),
        (Time, _) => r.word("'2024-02-29 00:00:00'|'2024-02-29 23:59:59'|'2023-12-31 23:59:59'|'2024-01-01 00:00:00'|'2024-01-15 10:20:30'"),
    }
}

impl World {
    pub fn new(r: &mut Rng) -> World {
        let rows: Vec<usize> = [25, 60, 120, 15, 6].iter().map(|most| if r.pct(6) { 0 } else { 1 + r.below(*most) }).collect();
        let collation = r.word("|||| COLLATE utf8mb4_general_ci| COLLATE utf8mb4_unicode_ci| COLLATE utf8mb4_bin");
        let mut setup = Vec::new();
        for (n, t) in TABLES.iter().enumerate() {
            let mut parts = vec!["id INT NOT NULL PRIMARY KEY".to_string()];
            parts.extend(t.columns.iter().map(|(name, _, ty)| format!("{name} {ty}")));
            parts.extend(t.keys.iter().filter(|_| r.pct(45)).map(|k| format!("KEY ({k})")).collect::<Vec<_>>());
            setup.push(format!("CREATE TABLE {} ({}){collation}", t.name, parts.join(", ")));
            for id in 1..=rows[n] {
                let mut row = id.to_string();
                for (name, kind, ty) in t.columns {
                    let null = !ty.ends_with("NOT NULL") && r.pct(18);
                    let _ = write!(row, ", {}", if null { "NULL".into() } else { value(r, n, name, *kind, &rows) });
                }
                setup.push(format!("INSERT INTO {} VALUES ({row})", t.name));
            }
        }
        World { setup }
    }

    pub fn query(&self, r: &mut Rng) -> Query {
        let mut g = Gen { r, from: Vec::new(), aliases: 0 };
        match g.r.below(100) {
            0..=29 => g.plain(),
            30..=49 => g.grouped(),
            50..=61 => g.ends(),
            62..=73 => g.windows(),
            74..=83 => g.derived(),
            84..=92 => g.sets(),
            _ => g.write(),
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
        for _ in 1..1 + self.r.below(most) {
            let (old, table) = self.r.pick(&self.from).clone();
            let fit: Vec<_> = EDGES.iter().filter(|(c, _, p)| *c == table || *p == table).collect();
            let (child, column, parent) = **self.r.pick(&fit);
            let new = self.alias();
            // (An edge from a table to itself goes either way.)
            let up = child == table && (parent != table || self.r.pct(50));
            let (other, on) = if up { (parent, format!("{new}.id = {old}.{column}")) } else { (child, format!("{new}.{column} = {old}.id")) };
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

    fn literal(&mut self, kind: Kind) -> String {
        match kind {
            Int => self.r.word("1|2|3|5|10|0"),
            Dec => self.r.word("9.99|10|0|100|19.95|5|1.5"),
            Str => self.r.word("'Bob'|'ann'|'Rome'|'oslo'|'paid'|'new'|''|'M'"),
            Date => self.r.word("'2024-01-01'|'2024-02-29'|DATE'2023-12-31'|'2024-03-01'"),
            Time => self.r.word("'2024-01-01'|'2024-02-29 12:00:00'|TIMESTAMP'2024-01-15 10:20:30'|'2023-12-31 23:59:59'"),
        }
    }

    /// A condition on one table's columns.
    fn simple(&mut self, alias: &str, table: usize) -> String {
        let (name, kind) = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap();
        let c = format!("{alias}.{name}");
        match self.r.below(10) {
            0..=3 => format!("{c} {} {}", self.r.word("=|=|<|>=|>|<=|<>"), self.literal(kind)),
            4 => format!("{c} BETWEEN {} AND {}", self.literal(kind), self.literal(kind)),
            5 => format!("{c} IN ({}, {}, {})", self.literal(kind), self.literal(kind), self.literal(kind)),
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

    fn write(&mut self) -> Query {
        let table = self.r.below(TABLES.len());
        let t = TABLES[table].name;
        self.from = vec![(t.to_string(), table)];
        let sql = match self.r.below(5) {
            0 | 1 => {
                let (c, kind) = self.column_of(table, &[Int, Dec, Str, Date, Time]).unwrap();
                let to = if kind == Dec && c != "off" { format!("{c} * 1.1") } else { self.literal(kind) };
                format!("UPDATE {t} SET {c} = {to} WHERE {}", self.simple(t, table))
            }
            2 => format!("DELETE FROM {t} WHERE {} AND {}", self.simple(t, table), self.simple(t, table)),
            3 => {
                let (child, column, parent) = *self.r.pick(EDGES);
                let filter = self.simple("p", parent);
                format!("DELETE c FROM {} c JOIN {} p ON c.{column} = p.id WHERE {filter} AND c.id > 3", TABLES[child].name, TABLES[parent].name)
            }
            _ => format!("UPDATE {t} SET id = id + 1000 WHERE {} ORDER BY id DESC LIMIT 2", self.simple(t, table)),
        };
        Query { sql, fold: false, ordered: true, write: true }
    }
}
