//! Random schemas, data, queries and writes whose answers are determined: no ties that a plan may
//! break as it likes, no sums that depend on the order of rows.

use std::fmt::Write;

/// splitmix64
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5dee_ce66)
    }
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let z = (self.0 ^ (self.0 >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    /// True `n` times in 100.
    pub fn pct(&mut self, n: usize) -> bool {
        self.below(100) < n
    }
    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len())]
    }
    pub fn word(&mut self, of: &str) -> String {
        let words: Vec<&str> = of.split('|').collect();
        self.pick(&words).to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Num,
    Str,
    Time,
}
use Kind::{Num, Str, Time};

#[derive(Debug, Clone)]
struct Column {
    name: String,
    kind: Kind,
    ty: String,
}

#[derive(Debug, Clone)]
pub struct Table {
    name: String,
    columns: Vec<Column>,
    /// No two rows have the same id.
    unique: bool,
}

pub struct Schema {
    pub setup: Vec<String>,
    tables: Vec<Table>,
}

/// One statement to compare. (REPLACE never makes a text longer: MySQL cuts such results where a
/// temporary table holds them.)
#[derive(Clone)]
pub struct Query {
    pub sql: String,
    /// Which of several equal strings comes out is the plan's choice: compare them folded.
    pub fold: bool,
    pub ordered: bool,
    pub write: bool,
}

const TYPES: &[(Kind, &str)] = &[
    (Num, "INT|INT|TINYINT|SMALLINT|BIGINT|INT UNSIGNED|BIGINT UNSIGNED|MEDIUMINT|DECIMAL(10,2)|DECIMAL(20,6)|DOUBLE|FLOAT|YEAR|BIT(5)"),
    (Str, "VARCHAR(20)|VARCHAR(255)|CHAR(10)|TEXT|VARCHAR(20) COLLATE utf8mb4_bin|VARCHAR(20) COLLATE utf8mb4_unicode_ci|VARCHAR(20) COLLATE utf8mb4_general_ci|ENUM('b','a','C')|VARCHAR(20) CHARACTER SET latin1"),
    (Time, "DATE|DATE|DATETIME|DATETIME(3)|TIMESTAMP NULL"),
];

fn literal(r: &mut Rng, kind: Kind) -> String {
    match kind {
        Num => r.word("0|1|2|3|-1|7|10|100|2.5|-0.75|1.25e0|0.5|42"),
        Str => r.word("'a'|'A'|'b'|'B'|''|'abc'|'Abd'|'10'|'2'|'a b'|'c%'|'b_'|'é'|'zz'|' x'"),
        Time => r.word("DATE'2024-02-29'|DATE'2023-12-31'|TIMESTAMP'2024-01-01 00:00:00'|TIMESTAMP'2024-02-29 23:59:59'|DATE'1999-01-31'"),
    }
}

fn value(r: &mut Rng, c: &Column, nullable: bool) -> String {
    if nullable && r.pct(20) {
        return "NULL".into();
    }
    match (c.kind, c.ty.split(['(', ' ']).next().unwrap()) {
        (_, "YEAR") => r.word("1999|2000|2023|2024|2155"),
        (_, "BIT") => r.word("0|1|5|31"),
        (_, "TINYINT") => r.word("0|1|1|2|3|-1|127|-128"),
        (_, "INT" | "BIGINT") if c.ty.ends_with("UNSIGNED") => r.word("0|1|2|3|3|10|4294967295"),
        (_, "INT" | "BIGINT") => r.word("0|1|1|2|3|3|-1|10|2147483647|-2147483648"),
        (_, "SMALLINT" | "MEDIUMINT") => r.word("0|1|1|2|3|3|-1|10|32767"),
        // Binary fractions: their sums are exact in any order.
        (_, "DOUBLE" | "FLOAT") => r.word("0|1|1.5|-2.25|0.125|1024|3|3"),
        (Num, _) => r.word("0|1|1.50|-2.25|0.10|99999.99|3|10.01"),
        (_, "ENUM") => r.word("'a'|'b'|'c'"),
        // (No accents: MySQL groups by a CHAR and a TEXT as if 'é' and 'e' weren't equal.)
        (_, "CHAR") => r.word("'a'|'A'|'b'|'B'|'b'|''|'abc'|'ABC'|'abd'|'10'|'2'|'a b'|'E'|'zz'"),
        (Str, _) => r.word("'a'|'A'|'b'|'B'|'blue'|''|'abc'|'ABC'|'abd'|'10'|'2'|'a b'|'é'|'e'|'E'|'c%d'|'zz'|'green'|'turquoise'"),
        (Time, "DATE") => r.word("'2024-02-29'|'2024-01-31'|'2023-12-31'|'1999-01-31'|'2024-02-29'"),
        (Time, "DATETIME") if c.ty.ends_with("(3)") => r.word("'2024-02-29 12:00:00.123'|'2024-01-01 00:00:00.999'|'1999-01-31 01:02:03'"),
        (Time, _) => r.word("'2024-02-29 00:00:00'|'2024-02-29 23:59:59'|'2024-01-01 00:00:00'|'1999-01-31 01:02:03'"),
    }
}

pub fn schema(r: &mut Rng) -> Schema {
    let (mut setup, mut tables) = (Vec::new(), Vec::new());
    // Strings of several collations often don't mix (1267), so half of the schemas have only one.
    let one_collation = r.pct(50);
    for t in 0..2 + r.below(3) {
        let name = format!("t{t}");
        let mut columns = vec![Column { name: "id".into(), kind: Num, ty: "INT".into() }];
        let mut parts = vec!["id INT NOT NULL".to_string()];
        let mut nullable = vec![false];
        for c in 0..2 + r.below(5) {
            let (kind, types) = if c == 0 { TYPES[0] } else { *r.pick(TYPES) };
            let ty = r.word(if kind == Str && one_collation { "VARCHAR(20)|VARCHAR(255)|CHAR(10)|TEXT|ENUM('b','a','C')" } else { types });
            let null = !r.pct(20);
            parts.push(format!("c{c} {ty}{}", if null || ty.ends_with("NULL") { "" } else { " NOT NULL" }));
            columns.push(Column { name: format!("c{c}"), kind, ty });
            nullable.push(null || columns.last().unwrap().ty.ends_with("NULL"));
        }
        let key = |r: &mut Rng, c: &Column| {
            let prefix = if c.ty == "TEXT" { "(8)" } else { "" };
            format!("{}{prefix}{}", c.name, if r.pct(15) { " DESC" } else { "" })
        };
        let second = columns.iter().zip(&nullable).position(|(c, null)| c.ty != "TEXT" && c.name != "id" && !null);
        let may_be_null = columns.iter().zip(&nullable).position(|(c, null)| c.ty != "TEXT" && *null);
        // (Without a key at all, and with one that takes several NULLs: rows may be there twice.)
        let (kind, mut unique) = (r.below(6), true);
        match (kind, second) {
            (4 | 5, _) => {
                unique = false;
                if let (5, Some(c)) = (kind, may_be_null) {
                    parts.push(format!("UNIQUE KEY ({})", columns[c].name));
                }
            }
            (0, _) => parts.push("UNIQUE KEY (id)".into()),
            (1, Some(c)) => parts.push(format!("PRIMARY KEY ({}, id), UNIQUE KEY (id)", columns[c].name)),
            _ => parts.push("PRIMARY KEY (id)".into()),
        }
        for _ in 0..r.below(4) {
            let a = r.below(columns.len());
            let mut k = key(r, &columns[a]);
            let b = r.below(columns.len());
            if a != b && r.pct(50) {
                let _ = write!(k, ", {}", key(r, &columns[b]));
            }
            parts.push(format!("KEY ({k})"));
        }
        setup.push(format!("CREATE TABLE {name} ({})", parts.join(", ")));
        let rows = *r.pick(&[0, 1, 5, 12, 12, 30]);
        for id in 1..=rows {
            let values: Vec<String> =
                columns.iter().zip(&nullable).skip(1).map(|(c, null)| value(r, c, *null)).collect();
            let ignore = if kind == 5 { "IGNORE " } else { "" };
            setup.push(format!("INSERT {ignore}INTO {name} VALUES ({id}, {})", values.join(", ")));
            if !unique && r.pct(30) {
                setup.push(setup.last().unwrap().clone());
            }
        }
        tables.push(Table { name, columns, unique });
    }
    Schema { setup, tables }
}

/// A column that an expression may name.
#[derive(Clone)]
struct Seen {
    sql: String,
    kind: Kind,
}

struct Gen<'a> {
    r: &'a mut Rng,
    tables: &'a [Table],
    /// Innermost last.
    scopes: Vec<Vec<Seen>>,
    aliases: usize,
}

struct Select {
    sql: String,
    kinds: Vec<Kind>,
    fold: bool,
    /// What orders its rows without ties, when it has that.
    order: Option<String>,
}

impl Gen<'_> {
    fn column(&mut self, kind: Kind) -> Option<String> {
        let outer = self.scopes.len() > 1 && self.r.pct(15);
        let scope = if outer { self.r.below(self.scopes.len()) } else { self.scopes.len().checked_sub(1)? };
        let fit: Vec<&Seen> = self.scopes[scope].iter().filter(|c| c.kind == kind).collect();
        if fit.is_empty() { None } else { Some(self.r.pick(&fit).sql.clone()) }
    }

    fn leaf(&mut self, kind: Kind) -> String {
        let column = if self.r.pct(80) { self.column(kind) } else { None };
        column.unwrap_or_else(|| if self.r.pct(4) { "NULL".into() } else { literal(self.r, kind) })
    }

    fn expr(&mut self, kind: Kind, depth: usize) -> String {
        if depth == 0 || self.r.pct(35) {
            return self.leaf(kind);
        }
        let d = depth - 1;
        let same = |g: &mut Self| g.expr(kind, d);
        match self.r.below(10) {
            0 => return format!("COALESCE({}, {})", same(self), same(self)),
            1 => return format!("IF({}, {}, {})", self.truth(d), same(self), same(self)),
            2 => {
                let otherwise = if self.r.pct(60) { format!(" ELSE {}", same(self)) } else { String::new() };
                return format!("CASE WHEN {} THEN {} WHEN {} THEN {}{otherwise} END", self.truth(d), same(self), self.truth(d), same(self));
            }
            3 if self.r.pct(50) => return format!("NULLIF({}, {})", same(self), same(self)),
            4 if self.r.pct(40) => return self.scalar(kind),
            _ => {}
        }
        match kind {
            Num => match self.r.below(12) {
                0..=3 => format!("({} {} {})", same(self), self.r.word("+|-|*|/|DIV|%"), same(self)),
                4 => format!("{}({})", self.r.word("ABS|FLOOR|CEIL|SIGN|-|ROUND"), same(self)),
                5 => format!("ROUND({}, {})", same(self), self.r.word("0|1|2|-1")),
                6 => format!("{}({})", self.r.word("LENGTH|CHAR_LENGTH|ASCII"), self.expr(Str, d)),
                7 => format!("{}({})", self.r.word("YEAR|MONTH|DAYOFWEEK|DAYOFYEAR|HOUR|TO_DAYS"), self.expr(Time, d)),
                8 => format!("DATEDIFF({}, {})", self.expr(Time, d), self.expr(Time, d)),
                9 => format!("CAST({} AS {})", same(self), self.r.word("SIGNED|DECIMAL(12,3)|DOUBLE")),
                10 => format!("({})", self.truth(d)),
                _ => format!("{}({}, {})", self.r.word("LOCATE|INSTR|STRCMP"), self.expr(Str, d), self.expr(Str, d)),
            },
            Str => match self.r.below(8) {
                0..=1 => format!("CONCAT({}, {})", same(self), same(self)),
                2 => format!("{}({})", self.r.word("UPPER|LOWER|TRIM|LTRIM|RTRIM|REVERSE|HEX"), same(self)),
                3 => format!("{}({}, {})", self.r.word("LEFT|RIGHT|SUBSTRING"), same(self), self.r.word("1|2|3|0|-1")),
                4 => format!("REPLACE({}, 'b', {})", same(self), self.r.word("''|'x'|'é'")),
                5 => format!("{}({}, {}, '*')", self.r.word("LPAD|RPAD"), same(self), self.r.word("0|2|5")),
                6 => format!("DATE_FORMAT({}, '{}')", self.expr(Time, d), self.r.word("%Y-%m|%W %e|%H:%i:%s|%j %U")),
                _ => format!("CONCAT_WS('-', {}, {})", same(self), self.expr(Num, d)),
            },
            Time => match self.r.below(4) {
                0..=1 => format!("({} {} INTERVAL {} {})", same(self), self.r.word("+|-"), self.r.word("1|2|13"), self.r.word("DAY|MONTH|HOUR|YEAR")),
                2 => format!("DATE({})", same(self)),
                _ => format!("LAST_DAY({})", same(self)),
            },
        }
    }

    fn kind(&mut self) -> Kind {
        *self.r.pick(&[Num, Num, Str, Str, Time])
    }

    /// A condition.
    fn truth(&mut self, depth: usize) -> String {
        let d = depth.saturating_sub(1);
        let k = self.kind();
        match self.r.below(if depth == 0 { 5 } else { 14 }) {
            0..=2 => format!("{} {} {}", self.expr(k, d), self.r.word("=|=|<|<=|>|>=|<>|<=>"), self.expr(k, d)),
            3 => format!("{} IS {}NULL", self.expr(k, d), self.r.word("|NOT ")),
            4 => format!("{} IN ({}, {}, {})", self.leaf(k), literal(self.r, k), literal(self.r, k), self.leaf(k)),
            5..=7 => format!("({} {} {})", self.truth(d), self.r.word("AND|AND|OR|XOR"), self.truth(d)),
            8 => format!("NOT ({})", self.truth(d)),
            9 => format!("{} {}BETWEEN {} AND {}", self.expr(k, d), self.r.word("|NOT "), self.expr(k, d), self.expr(k, d)),
            10 => format!("{} {}LIKE {}", self.expr(Str, d), self.r.word("|NOT "), self.r.word("'a%'|'%b%'|'_'|'%'|'A_c'|'%é'")),
            11 => {
                let sub = self.nested(vec![k]);
                format!("{} {}IN ({})", self.leaf(k), self.r.word("|NOT "), sub)
            }
            12 => {
                let sub = self.nested(vec![Num]);
                format!("{}EXISTS ({})", self.r.word("|NOT "), sub)
            }
            _ => {
                let sub = self.nested(vec![k]);
                format!("{} {} {} ({})", self.leaf(k), self.r.word("=|<|>=|<>"), self.r.word("ANY|ALL"), sub)
            }
        }
    }

    /// A subquery's SELECT that can see the scopes around it.
    fn nested(&mut self, kinds: Vec<Kind>) -> String {
        if self.scopes.len() > 2 {
            return format!("SELECT {}", kinds.iter().map(|k| literal(self.r, *k)).collect::<Vec<_>>().join(", "));
        }
        self.select(Some(kinds), 1).sql
    }

    fn scalar(&mut self, kind: Kind) -> String {
        if self.scopes.len() > 2 {
            return self.leaf(kind);
        }
        let (from, scope, _) = self.from(1);
        self.scopes.push(scope);
        // (Which of several equal strings is the greatest is the plan's choice.)
        let of = self.leaf(kind);
        let of = if kind == Str { format!("HEX({}(CAST(LOWER({of}) AS CHAR CHARACTER SET utf8mb4) COLLATE utf8mb4_bin))", self.r.word("MIN|MAX")) } else { format!("{}({of})", self.r.word("MIN|MAX")) };
        let filter = self.truth(1);
        self.scopes.pop();
        format!("(SELECT {of} FROM {from} WHERE {filter})")
    }

    /// FROM: its SQL, its columns, and columns that together are unique for each row.
    fn from(&mut self, depth: usize) -> (String, Vec<Seen>, Option<Vec<String>>) {
        let (mut sql, mut scope, mut keys) = (String::new(), Vec::new(), Some(Vec::new()));
        for n in 0..*self.r.pick(if depth > 1 { &[1, 1, 2, 2, 3] } else { &[1, 1, 1, 2] }) {
            let alias = format!("a{}", self.aliases);
            self.aliases += 1;
            let mut of = if depth > 1 && self.r.pct(20) {
                // A derived table sees nothing around it.
                let outer = std::mem::take(&mut self.scopes);
                let inner = self.select(None, depth - 1);
                self.scopes = outer;
                keys = None;
                let columns = (0..inner.kinds.len()).map(|c| Seen { sql: format!("{alias}.o{c}"), kind: inner.kinds[c] }).collect();
                (format!("({}) {alias}", inner.sql), columns)
            } else {
                let t = self.r.pick(self.tables).clone();
                match &mut keys {
                    Some(keys) if t.unique => keys.push(format!("{alias}.id")),
                    _ => keys = None,
                }
                let columns: Vec<Seen> = t.columns.iter().map(|c| Seen { sql: format!("{alias}.{}", c.name), kind: c.kind }).collect();
                (format!("{} {alias}", t.name), columns)
            };
            if n == 0 {
                (sql, scope) = of;
                continue;
            }
            let join = self.r.word("JOIN|JOIN|LEFT JOIN|LEFT JOIN|RIGHT JOIN|CROSS JOIN");
            let (left, right) = (self.r.pick(&scope).clone(), of.1.clone());
            scope.append(&mut of.1);
            let _ = write!(sql, " {join} {}", of.0);
            if join != "CROSS JOIN" {
                let fit: Vec<&Seen> = right.iter().filter(|c| c.kind == left.kind).collect();
                let on = if !fit.is_empty() && self.r.pct(85) {
                    format!("{} = {}", left.sql, self.r.pick(&fit).sql)
                } else {
                    self.scopes.push(scope.clone());
                    let on = self.truth(1);
                    self.scopes.pop();
                    on
                };
                let _ = write!(sql, " ON {on}");
            }
        }
        (sql, scope, keys)
    }

    fn select(&mut self, kinds: Option<Vec<Kind>>, depth: usize) -> Select {
        let top = self.scopes.is_empty();
        let kinds = kinds.unwrap_or_else(|| (0..1 + self.r.below(4)).map(|_| self.kind()).collect());
        let (from, scope, keys) = self.from(depth);
        self.scopes.push(scope);
        let mut sql = format!(" FROM {from}");
        if self.r.pct(65) {
            let _ = write!(sql, " WHERE {}", self.truth(depth));
        }
        let list = |items: &[String]| {
            let named = items.iter().enumerate().map(|(n, e)| format!("{e} AS o{n}"));
            named.collect::<Vec<_>>().join(", ")
        };
        let mut out = Select { sql: String::new(), kinds: kinds.clone(), fold: true, order: None };
        match self.r.below(10) {
            // Grouped: keys, then aggregates.
            0..=2 => {
                let by: Vec<Seen> = (0..1 + self.r.below(2)).map(|_| {
                    let k = self.kind();
                    Seen { sql: self.leaf(k), kind: k }
                }).filter(|s| s.sql.contains('.') && s.sql.starts_with('a')).collect();
                let all = std::mem::replace(self.scopes.last_mut().unwrap(), by.clone());
                let items: Vec<String> = kinds.iter().map(|k| {
                    if self.r.pct(40) && by.iter().any(|b| b.kind == *k) {
                        return self.expr(*k, 1);
                    }
                    let grouped = std::mem::replace(self.scopes.last_mut().unwrap(), all.clone());
                    let item = self.aggregate(*k);
                    *self.scopes.last_mut().unwrap() = grouped;
                    item
                }).collect();
                if !by.is_empty() {
                    let by: Vec<String> = by.into_iter().map(|b| b.sql).collect();
                    let _ = write!(sql, " GROUP BY {}", by.join(", "));
                }
                *self.scopes.last_mut().unwrap() = all;
                if self.r.pct(30) {
                    let _ = write!(sql, " HAVING {} {} {}", self.aggregate(Num), self.r.word("=|<|>=|<>"), literal(self.r, Num));
                }
                out.sql = format!("SELECT {}{sql}", list(&items));
            }
            3 => {
                let items: Vec<String> = kinds.iter().map(|k| self.expr(*k, 1)).collect();
                out.sql = format!("SELECT DISTINCT {}{sql}", list(&items));
            }
            4 if keys.is_some() => {
                let order = keys.clone().unwrap().join(", ");
                let items: Vec<String> = kinds.iter().map(|k| self.window(*k, &order)).collect();
                out.sql = format!("SELECT {}{sql}", list(&items));
            }
            _ => {
                let items: Vec<String> = kinds.iter().map(|k| self.expr(*k, depth)).collect();
                out.sql = format!("SELECT {}{sql}", list(&items));
                out.fold = false;
                if top {
                    out.order = keys.map(|k| {
                        let sorted = if self.r.pct(50) { format!("{}{}, ", self.leaf_column(), self.r.word("| DESC")) } else { String::new() };
                        sorted + &k.join(", ")
                    });
                }
            }
        }
        self.scopes.pop();
        out
    }

    fn leaf_column(&mut self) -> String {
        let scope = self.scopes.last().unwrap().clone();
        self.r.pick(&scope).sql.clone()
    }

    fn aggregate(&mut self, kind: Kind) -> String {
        match kind {
            Num => match self.r.below(6) {
                0 => "COUNT(*)".into(),
                1 => {
                    let k = self.kind();
                    format!("COUNT({}{})", self.r.word("|DISTINCT "), self.leaf(k))
                }
                2..=3 => format!("{}({}{})", self.r.word("SUM|AVG"), self.r.word("||DISTINCT "), self.leaf(Num)),
                4 => format!("{}({})", self.r.word("BIT_OR|BIT_AND|BIT_XOR"), self.leaf(Num)),
                _ => format!("{}({})", self.r.word("MIN|MAX"), self.leaf(Num)),
            },
            Str if self.r.pct(40) => {
                let of = self.leaf(Str);
                format!("GROUP_CONCAT({}HEX({of}) ORDER BY HEX({of}){})", self.r.word("|DISTINCT "), self.r.word("| DESC| SEPARATOR ';'"))
            }
            _ => format!("{}({})", self.r.word("MIN|MAX"), self.leaf(kind)),
        }
    }

    /// `order` has no ties, so every frame is determined.
    fn window(&mut self, kind: Kind, order: &str) -> String {
        let by = if self.r.pct(50) { format!("PARTITION BY {} ", self.leaf_column()) } else { String::new() };
        let frame = self.r.word("|| ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING| ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING| ROWS 2 PRECEDING");
        match (kind, self.r.below(3)) {
            (Num, 0) => format!("{}() OVER ({by}ORDER BY {order})", self.r.word("ROW_NUMBER|RANK|DENSE_RANK|CUME_DIST")),
            (Num, 1) => format!("{}({}) OVER ({by}ORDER BY {order}{frame})", self.r.word("SUM|AVG|COUNT"), self.leaf(Num)),
            (_, 0..=1) => format!("{}({}, {}) OVER ({by}ORDER BY {order})", self.r.word("LAG|LEAD"), self.leaf(kind), self.r.word("1|2")),
            _ => format!("{}({}) OVER ({by}ORDER BY {order}{frame})", self.r.word("FIRST_VALUE|LAST_VALUE"), self.leaf(kind)),
        }
    }
}

pub fn query(r: &mut Rng, schema: &Schema) -> Query {
    let mut g = Gen { r, tables: &schema.tables, scopes: Vec::new(), aliases: 0 };
    match g.r.below(20) {
        0..=1 => write(&mut g),
        2..=3 => {
            let kinds: Vec<Kind> = (0..1 + g.r.below(3)).map(|_| g.kind()).collect();
            let mut sql = g.select(Some(kinds.clone()), 2).sql;
            for _ in 0..1 + g.r.below(2) {
                let _ = write!(sql, " {} {}", g.r.word("UNION|UNION ALL|INTERSECT|EXCEPT"), g.select(Some(kinds.clone()), 2).sql);
            }
            Query { sql, fold: true, ordered: false, write: false }
        }
        4 => {
            let inner = g.select(None, 2);
            let columns = |a: &str| (0..inner.kinds.len()).map(|c| Seen { sql: format!("{a}.o{c}"), kind: inner.kinds[c] }).collect::<Vec<_>>();
            g.scopes.push([columns("x"), columns("y")].concat());
            let (k, on) = (g.kind(), g.truth(1));
            let sql = format!("WITH q AS ({}) SELECT x.*, {} AS e FROM q x LEFT JOIN q y ON {on}", inner.sql, g.expr(k, 1));
            Query { sql, fold: true, ordered: false, write: false }
        }
        _ => {
            let s = g.select(None, 3);
            let (mut sql, ordered) = match s.order {
                Some(order) if g.r.pct(50) => (format!("{} ORDER BY {order}", s.sql), true),
                _ => (s.sql, false),
            };
            if ordered && g.r.pct(50) {
                let _ = write!(sql, " LIMIT {}{}", g.r.word("|1, |3, "), g.r.word("1|2|5|0"));
            }
            Query { sql, fold: s.fold, ordered, write: false }
        }
    }
}

fn write(g: &mut Gen) -> Query {
    let t = g.r.pick(g.tables).clone();
    g.scopes.push(t.columns.iter().map(|c| Seen { sql: format!("{}.{}", t.name, c.name), kind: c.kind }).collect());
    let set = g.r.pick(&t.columns[1..]).clone();
    let columns = |of: &Table| of.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>().join(", ");
    let sql = match g.r.below(4) {
        0..=1 => format!("UPDATE {} SET {} = {} WHERE {}", t.name, set.name, g.expr(set.kind, 1), g.truth(1)),
        2 => format!("DELETE FROM {} WHERE {} AND {}", t.name, g.truth(1), g.truth(1)),
        _ => {
            let same: Vec<String> = t.columns[1..].iter().map(|c| c.name.clone()).collect();
            let verb = g.r.word("INSERT|INSERT IGNORE|REPLACE");
            let update = if verb == "INSERT" { format!(" ON DUPLICATE KEY UPDATE {0} = VALUES({0})", set.name) } else { String::new() };
            format!("{verb} INTO {} ({}) SELECT id + {}, {} FROM {} ORDER BY id{update}", t.name, columns(&t), g.r.word("1|100"), same.join(", "), t.name)
        }
    };
    Query { sql, fold: false, ordered: true, write: true }
}
