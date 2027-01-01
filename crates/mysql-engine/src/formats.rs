//! What a database's catalog and its connections are kept as (docs/databases/README.md, "What a release may write"). Everything is
//! written out here, every field and every kind of a thing: a new one has to say what it is in a version of its own.

#[path = "../tests/support/mod.rs"]
#[allow(clippy::duplicate_mod)]
mod support;

use crate::access::account::{Account, Grants, RoutineGrant, Settings, TableGrant, Who};
use crate::access::privilege::Privileges;
use crate::api::{Access, Asleep, ClientOptions, Login, StoredVariable};
use crate::catalog::*;
use crate::names::Name;
use crate::partitions::{By, Part, Partition, Partitioning, Said};
use kept_formats::{Kept, from_text, kept, to_text};
use kv_store::{KeyRange, ScanOptions, Span, TxOptions};
use mysql_types::Type;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use support::{Client, Server};

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

/// These are written as `version` was, a line for each, and read as what they are.
#[track_caller]
fn holds<T: Serialize + DeserializeOwned + PartialEq + Debug>(name: &str, version: u32, all: &[T]) {
    let lines: Vec<_> = all.iter().map(|t| serde_json::to_string(t).unwrap()).collect();
    of(name).same(version, lines.join("\n").as_bytes());
    for (version, text) in of(name).all() {
        let read: Vec<T> = std::str::from_utf8(&text).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(read, all, "{name}, version {version}");
    }
}

fn stored(kind: &str) -> StoredType {
    StoredType { kind: kind.into(), unsigned: false, zerofill: false, length: 11, scale: 0, collation: 63, members: Vec::new(), inherited_collation: false }
}

fn types() -> Vec<StoredType> {
    let kinds = [
        "null", "tinyint", "smallint", "mediumint", "int", "bigint", "decimal", "float", "double", "bit", "year", "date", "time", "datetime", "timestamp", "char",
        "varchar", "tinytext", "text", "mediumtext", "longtext", "enum", "set", "json", "geometry",
    ];
    let full = StoredType { unsigned: true, zerofill: true, scale: 3, collation: 255, members: vec![b"a".to_vec(), vec![0, 255]], inherited_collation: true, ..stored("enum") };
    kinds.into_iter().map(stored).chain([full]).collect()
}

fn made() -> Made {
    Made { definer: "root@%".into(), sql_mode: "ANSI_QUOTES".into(), client: "latin1".into(), connection: "latin1_swedish_ci".into(), database: "utf8mb4_bin".into(), created: 1_800_000_000_000_001 }
}

fn columns() -> Vec<Column> {
    let plain = |id: u32| Column::plain(id, &format!("c{id}"), &Type::int(mysql_types::Kind::Int, false));
    let defaults = [
        None, Some(DefaultValue::Null), Some(DefaultValue::Text { text: "1".into(), literal: false }), Some(DefaultValue::Text { text: "b'1'".into(), literal: true }),
        Some(DefaultValue::Now(6)), Some(DefaultValue::Expr("uuid()".into())),
    ];
    let mut all: Vec<_> = defaults.into_iter().zip(0..).map(|(default, id)| Column { default, ..plain(id) }).collect();
    let generated = |stored, part| Some(Generated { expr: "(`c0` + 1)".into(), stored, part });
    all.push(Column { generated: generated(true, false), ..plain(6) });
    all.push(Column {
        nullable: false, default: None, on_update_now: Some(3), auto_increment: true, generated: generated(false, true), invisible: true, comment: "é".into(),
        absent: Some(vec![1, 255]), ..plain(7)
    });
    all
}

fn indexes() -> Vec<Index> {
    let plain = Index { id: 0, name: "PRIMARY".into(), kind: IndexKind::Primary, parts: vec![IndexPart { column: 0, prefix: None, desc: false }], invisible: false, comment: String::new(), using_written: false, implicit: false, ngram: false, rules: None };
    let full = Index {
        id: 1, name: "i".into(), kind: IndexKind::Unique, parts: vec![IndexPart { column: 1, prefix: Some(10), desc: true }], invisible: true, comment: "c".into(), using_written: true,
        implicit: true, ngram: true, rules: None,
    };
    let kinds = [IndexKind::Plain, IndexKind::Hidden, IndexKind::FullText].into_iter().zip(2..).map(|(kind, id)| Index { id, kind, ..plain.clone() });
    [plain.clone(), full].into_iter().chain(kinds).collect()
}

fn partitionings() -> Vec<Partitioning> {
    let names = || vec!["a".to_string(), "b".into()];
    let ways = [
        By::Hash { linear: false, expr: "`a`".into() }, By::Hash { linear: true, expr: "`a`".into() }, By::Key { linear: false, algorithm: None, columns: names() },
        By::Key { linear: true, algorithm: Some(2), columns: Vec::new() }, By::Range("year(`a`)".into()), By::RangeColumns(names()), By::List("`a`".into()), By::ListColumns(names()),
    ];
    let said = Said { max_rows: Some(1), min_rows: Some(2), comment: "c".into() };
    let parts = |sub: bool| match sub {
        false => vec![Part { id: 1, ..Part::default() }],
        true => vec![Part { id: 1, name: "s0".into(), said: said.clone() }, Part { id: 2, name: "s1".into(), said: Said::default() }],
    };
    let one = |by: By, sub: Option<By>| Partitioning {
        column: 9, by, partitions: vec![Partition { name: "p0".into(), values: vec![vec!["1".into(), "MAXVALUE".into()]], said: said.clone(), parts: parts(sub.is_some()) }],
        listed: true, sub_listed: sub.is_some(), sub, next: 3, rules: None, bound: Default::default(),
    };
    let bare = Partitioning { partitions: vec![Partition { name: "p0".into(), parts: parts(false), ..Partition::default() }], listed: false, ..one(ways[0].clone(), None) };
    let divided = one(ways[4].clone(), Some(ways[2].clone()));
    [bare, divided].into_iter().chain(ways.into_iter().map(|w| one(w, None))).collect()
}

fn tables() -> Vec<Table> {
    let least = Table { id: 7, schema: "s".into(), name: "t".into(), columns: columns()[..1].to_vec(), indexes: indexes()[..1].to_vec(), next_column: 1, next_index: 1, version: 1, created_ms: 1, ..Table::NONE };
    let actions = [Action::NoAction, Action::Restrict, Action::Cascade, Action::SetNull];
    let key = |a: Action| ForeignKey {
        name: "fk".into(), columns: vec![0, 1], parent_schema: "s".into(), parent_table: "p".into(), parent_columns: vec!["a".into(), "b".into()], on_delete: a, on_update: actions[(a as usize + 1) % 4],
    };
    let trigger = |(event, before)| Trigger { name: "tr".into(), before, event, body: "SET @a = 1".into(), made: made(), program: Default::default() };
    let full = Table {
        columns: columns(), indexes: indexes(), foreign_keys: actions.map(key).to_vec(), checks: [true, false].map(|enforced| Check { name: "ch".into(), expr: "(`c0` > 0)".into(), enforced }).to_vec(),
        comment: "é".into(), options: vec![("ROW_FORMAT".into(), "DYNAMIC".into())],
        triggers: [(RowEvent::Insert, true), (RowEvent::Update, false), (RowEvent::Delete, true)].map(trigger).to_vec(), dropped: vec![(8, stored("int"))], partitioning: Some(partitionings().remove(1)),
        next_column: 10, next_index: 5, version: 3, ..least.clone()
    };
    vec![least, full]
}

#[test]
fn definitions_of_tables() {
    holds("schema", 1, &[false, true].map(|read_only| Schema { name: "s".into(), collation: 255, read_only }));
    holds("type", 1, &types());
    types().iter().for_each(|t| assert_eq!((t.to_type().unwrap().kind as usize, t.to_type().unwrap().length), (types().iter().position(|o| o.kind == t.kind).unwrap(), 11)));
    holds("column", 1, &columns());
    holds("index", 1, &indexes());
    holds("partitioning", 1, &partitionings());
    holds("table", 1, &tables().into_iter().map(|t| Relation::Table(t.into())).collect::<Vec<_>>());
    let view = View {
        schema: "s".into(), name: "v".into(), query: "select 1 AS `1`".into(), columns: vec!["1".into()], named: true, algorithm: "MERGE".into(), definer: "root@%".into(), invoker: true,
        check_option: Some("LOCAL".into()), version: 2, updatable: true, client: "latin1".into(), connection: "latin1_swedish_ci".into(),
    };
    holds("view", 1, &[Relation::View(View { check_option: None, ..view.clone() }), Relation::View(view)]);
    holds("statistics", 1, &[Stats { rows: 5, sampled: 4, distinct: BTreeMap::from([(1, vec![2.0, 2.5])]) }]);
    holds("temporary", 1, &[5u32]);
    holds("unfinished", 1, &[(5u32, 2u32)]);
    holds("child", 1, &[Name { schema: "s".into(), name: "t".into() }]);
}

#[test]
fn definitions_of_programs() {
    let param = |mode| Param { mode, name: "p".into(), ty: stored("int") };
    let least = Routine {
        schema: "s".into(), name: "f".into(), params: Vec::new(), params_text: String::new(), returns: None, deterministic: false, data: "CONTAINS SQL".into(), invoker: false, comment: String::new(),
        body: "SELECT 1".into(), made: made(), altered: 1, program: Default::default(),
    };
    let full = Routine {
        params: [ParamMode::In, ParamMode::Out, ParamMode::InOut].map(param).to_vec(), params_text: "p INT".into(), returns: Some(stored("int")), deterministic: true, invoker: true, comment: "c".into(),
        ..least.clone()
    };
    holds("routine", 1, &[least, full]);
    let every = |end: Option<&str>| Schedule::Every { value: "1:1".into(), unit: "DAY_HOUR".into(), starts: end.map(Into::into), ends: end.map(Into::into) };
    let event = |schedule, preserve: bool| Event {
        schema: "s".into(), name: "e".into(), schedule, preserve, comment: if preserve { "c".into() } else { String::new() }, body: "SELECT 1".into(), made: made(), altered: 1, time_zone: "SYSTEM".into(),
    };
    let at = "2030-01-01 00:00:00";
    holds("event", 1, &[event(Schedule::At(at.into()), false), event(every(None), true), event(every(Some(at)), false)]);
}

#[test]
fn accounts() {
    let who = |u: &str| Who::new(u, "%");
    let some = Privileges::SELECT | Privileges::GRANT;
    let grants = Grants {
        global: Privileges::GLOBAL, dynamic: BTreeMap::from([("ROLE_ADMIN".into(), true)]), revoked: BTreeMap::from([("mysql".into(), some)]), schemas: BTreeMap::from([("a\\_%".into(), some)]),
        tables: BTreeMap::from([("s".into(), BTreeMap::from([("t".into(), TableGrant { all: some, columns: BTreeMap::from([("c".into(), Privileges::UPDATE)]) })]))]),
        routines: BTreeSet::from([RoutineGrant { schema: "s".into(), function: true, name: "f".into(), privileges: Privileges::EXECUTE }]),
    };
    let full = Account {
        who: who("a"), id: 5, managed: Some(1_800_000_000_000), locked: true, expired: true, password_ms: 1, lifetime_days: Some(90), require_tls: true, max_user_connections: 3,
        attributes: serde_json::json!({ "comment": "c" }).as_object().cloned(), grants, roles: vec![(who("r"), true)], default_roles: BTreeSet::from([who("r")]), role_ids: vec![(who("r"), 6)],
    };
    holds("account", 1, &[Account { who: who("b"), id: 6, ..Account::default() }, full]);
    holds("account-settings", 1, &[Settings::default(), Settings { partial_revokes: true, activate_all_roles_on_login: true, mandatory_roles: "r@%".into() }]);
    // A privilege is a bit: its number is what stands there.
    let bits: Vec<_> = Privileges::GLOBAL.each().chain([Privileges::GRANT]).map(|p| format!("{} {}", serde_json::to_string(&p).unwrap(), p.names().collect::<String>())).collect();
    of("privileges").same(1, bits.join("\n").as_bytes());
}

/// A connection whose database sleeps, or moves to another node.
#[test]
fn a_sleeping_connection() {
    let access = [Access::Full, Access::Data, Access::ReadOnly, Access::Account { host: "%".into(), id: 5, owners: true }];
    let on = ClientOptions { found_rows: true, multi_statements: true, ignore_space: true, interactive: true, local_files: true };
    let login = |access, options| Login {
        connection_id: 9, user: "app".into(), host: "10.0.0.1".into(), port: 1234, tls: Some(("TLSv1.3".into(), "TLS_AES_128_GCM_SHA256".into())), access, database: Some("s".into()),
        attributes: vec![("program_name".into(), "p".into())], collation: 255, options,
    };
    let least = Asleep {
        login: Login { tls: None, database: None, attributes: Vec::new(), ..login(Access::Full, ClientOptions::default()) }, roles: BTreeSet::new(), database: None, variables: BTreeMap::new(),
        user_variables: Vec::new(), prepared: Vec::new(), next_statement: 1, begun: false, read_only: false, next: (None, None), lost: false, counts: Default::default(), last_insert_id: 0, found_rows: 0, row_count: -1,
    };
    let text = |bytes: &[u8]| StoredVariable::Text { bytes: bytes.to_vec(), collation: 255 };
    let values = [StoredVariable::Null, StoredVariable::Int(-1), StoredVariable::Unsigned(u64::MAX), StoredVariable::Double(0.1), StoredVariable::Decimal("1.50".into()), text(b"as it is"), text(&[0, 255])];
    let full = Asleep {
        roles: BTreeSet::from([Who::new("r", "%")]), database: Some("s".into()), variables: BTreeMap::from([("sql_mode".into(), Some("ANSI".into())), ("character_set_results".into(), None)]),
        user_variables: values.into_iter().zip(0..).map(|(v, n)| (format!("v{n}"), v)).collect(), prepared: vec![(1, None, "SELECT ?".into()), (2, Some("p".into()), "SELECT 1".into())], next_statement: 3,
        begun: true, read_only: true, next: (Some("SERIALIZABLE".into()), Some(true)), lost: true, counts: serde_json::from_str(r#"{"questions":3,"select":2}"#).unwrap(), last_insert_id: 7, found_rows: 8, row_count: 9,
        login: login(Access::Full, on),
    };
    let all: Vec<_> = [least, full.clone()].into_iter().chain(access.map(|a| Asleep { login: login(a, on), ..full.clone() })).collect();
    let lines = |all: &[Asleep]| all.iter().map(|a| serde_json::to_string(a).unwrap()).collect::<Vec<_>>().join("\n").into_bytes();
    let read = |version| -> Vec<Asleep> { std::str::from_utf8(&of("asleep").read(version)).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect() };
    of("asleep").same(1, &lines(&all));
    assert_eq!(read(1), all);
    // Version 2 has a NULL that is of a type. It is read, and written once a release that reads it is everywhere.
    let like = [StoredVariable::Int(0), StoredVariable::Unsigned(0), StoredVariable::Double(0.0), StoredVariable::Decimal("0.00".into()), text(b"")];
    let typed = Asleep { user_variables: like.into_iter().zip(0..).map(|(v, n)| (format!("v{n}"), StoredVariable::NullOf(Box::new(v)))).collect(), ..full.clone() };
    of("asleep").once(2, || lines(std::slice::from_ref(&typed)));
    assert_eq!(read(2), [typed]);
    // What a newer release adds isn't passed over: the node it came from offers the connection to another.
    // (The last one is an account's, and its sixth variable a text.)
    for more in ["", "/login", "/login/options", "/login/access/account", "/user_variables/5/1/Text"] {
        let mut json = serde_json::to_value(all.last().unwrap()).unwrap();
        json.pointer_mut(more).unwrap()["more"] = 1.into();
        assert!(serde_json::from_value::<Asleep>(json).is_err(), "{more}");
    }
}

/// Which variables such a connection may bring along, and which values of those that have a list. Another release may not know a new
/// one, so with one the version of what goes from node to node is another too (mysql-server, resume.rs).
#[test]
fn what_a_session_may_set() {
    of("session-variables").same(1, crate::vars::a_session_may_set().join("\n").as_bytes());
}

const EVERY: &str = "CREATE TABLE every (
    id INT UNSIGNED NOT NULL AUTO_INCREMENT PRIMARY KEY, ti TINYINT, su SMALLINT UNSIGNED, mi MEDIUMINT, bi BIGINT, f FLOAT, d DOUBLE, n DECIMAL(20,5), b BIT(9), y YEAR, da DATE, t TIME(3),
    dt DATETIME(6), ts TIMESTAMP NULL, c CHAR(5), v VARCHAR(40), tx TEXT, vb VARBINARY(20), e ENUM('x','y'), s SET('p','q','r'), j JSON, gone INT,
    up VARCHAR(40) GENERATED ALWAYS AS (UPPER(v)) STORED, len INT GENERATED ALWAYS AS (CHAR_LENGTH(v)) VIRTUAL,
    UNIQUE KEY v (v), KEY up (up DESC), KEY len (len, ti), KEY low ((LOWER(v))), KEY tx (tx(3)), KEY a ((CAST(j->>'$.a' AS SIGNED))), KEY ti (ti), KEY su (su DESC), KEY bi (bi), KEY f (f), KEY d (d), KEY n (n),
    KEY b (b), KEY y (y), KEY da (da), KEY t (t), KEY dt (dt), KEY ts (ts), KEY c (c), KEY vb (vb), KEY e (e), KEY s (s), FULLTEXT KEY words (tx, v), FULLTEXT KEY grams (tx) WITH PARSER ngram);
INSERT INTO every (ti, su, mi, bi, f, d, n, b, y, da, t, dt, ts, c, v, tx, vb, e, s, j, gone) VALUES
    (-128, 65535, -8388608, -9223372036854775808, 0.1, -1e300, -12.34500, 257, 1999, '2024-02-29', '-10:00:00.5', '2024-02-29 01:02:03.000004', '2024-02-29 01:02:03', 'a', 'Äpfel', 'The quick brown fox', x'00FF', 'x', 'p,r', '{\"a\": 5, \"b\": [1.5, null, \"é\"]}', 1),
    (0, 0, 0, 0, 0, 0, 0, 0, 0, '1000-01-01', '00:00:00', '1000-01-01', '1970-01-01 00:00:01', '', '', '', '', 'y', '', '[]', 2),
    (127, 1, 1, 9223372036854775807, 3.4e38, 0.1, 99999.99999, 1, 2155, '9999-12-31', '838:59:59', '9999-12-31 23:59:59.999999', '2038-01-19 03:14:07', 'ß', 'straße 中文 😀', 'Jumped over the lazy dog, foxes', 'ab', 'x', 'q', '{\"a\": -7}', 3),
    (NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL);
INSERT INTO every (v, tx) VALUES ('long', REPEAT('many words of a text ', 2000));
ALTER TABLE every DROP COLUMN gone, ADD COLUMN later VARCHAR(10) DEFAULT 'before';
INSERT INTO every (v, later) VALUES ('after', NULL)";

const OTHERS: &str = "CREATE TABLE texts (id INT PRIMARY KEY, de VARCHAR(20) COLLATE utf8mb4_de_pb_0900_ai_ci, es VARCHAR(20) COLLATE utf8mb4_es_trad_0900_ai_ci, ja VARCHAR(20) COLLATE utf8mb4_ja_0900_as_cs_ks,
    zh VARCHAR(20) COLLATE utf8mb4_zh_0900_as_cs, g VARCHAR(20) COLLATE utf8mb4_general_ci, u VARCHAR(20) COLLATE utf8mb4_unicode_ci, b VARCHAR(20) COLLATE utf8mb4_bin, l VARCHAR(20) CHARACTER SET latin1,
    KEY de (de), KEY es (es), KEY ja (ja), KEY zh (zh), KEY g (g), KEY u (u DESC), KEY b (b), KEY l (l), UNIQUE KEY two (g(2), de(3), id));
INSERT INTO texts VALUES (1, 'Öl', 'llama', 'かー', '中文', 'É ', 'ß', 'a ', 'é'), (2, 'Oel', 'luz', 'カヽ', '啊', 'e', 'ss', 'A', 'E'), (3, 'oz', 'chico', 'きゃ', '一', 'f\\0', 'sz', '😀', 'ü');
CREATE TABLE bare (a INT, b VARCHAR(10), KEY b (b));
INSERT INTO bare VALUES (1, 'x'), (1, 'x'), (NULL, NULL);
CREATE TABLE ranges (id INT, d DATE, v VARCHAR(10), PRIMARY KEY (id, d), KEY v (v)) PARTITION BY RANGE (YEAR(d)) SUBPARTITION BY HASH (id) SUBPARTITIONS 2
    (PARTITION old VALUES LESS THAN (2000), PARTITION new VALUES LESS THAN MAXVALUE);
CREATE TABLE lists (id INT PRIMARY KEY, KEY k (id)) PARTITION BY LIST COLUMNS (id) (PARTITION a VALUES IN (1, 2, 3, 4, 5), PARTITION b VALUES IN (6, 7, 8, 9, 10));
CREATE TABLE hashes (id INT PRIMARY KEY) PARTITION BY HASH (id * 3) PARTITIONS 5;
CREATE TABLE in_lines (id INT PRIMARY KEY) PARTITION BY LINEAR HASH (id) PARTITIONS 6;
CREATE TABLE by_key (id INT, v VARCHAR(10), d DATETIME(3), n DECIMAL(8,2), f DOUBLE, PRIMARY KEY (id, v, d, n, f)) PARTITION BY KEY () PARTITIONS 7;
CREATE TABLE by_line (v VARCHAR(10) PRIMARY KEY) PARTITION BY LINEAR KEY (v) PARTITIONS 5;
INSERT INTO ranges SELECT id, MAKEDATE(1990 + 2 * id, 7), CONCAT('v', id % 3) FROM ten;
INSERT INTO lists SELECT id FROM ten;
INSERT INTO hashes SELECT id * 11 FROM ten;
INSERT INTO in_lines SELECT id * 11 FROM ten;
INSERT INTO by_key SELECT id, CONCAT('Vé', id), '2024-01-01 00:00:00.123', id / 4, id / 3 FROM ten;
INSERT INTO by_line SELECT CONCAT('ä', id) FROM ten;
CREATE TABLE parents (id INT PRIMARY KEY, up INT, KEY up (up), CONSTRAINT itself FOREIGN KEY (up) REFERENCES parents (id) ON DELETE CASCADE, CONSTRAINT above CHECK (id > 0));
INSERT INTO parents VALUES (1, NULL), (2, 1), (3, 2);
CREATE VIEW seen AS SELECT id, UPPER(v) AS v FROM every WHERE id < 4;
CREATE TRIGGER adds BEFORE INSERT ON bare FOR EACH ROW SET NEW.a = NEW.a + 1;
CREATE PROCEDURE p (IN a INT) SELECT a + COUNT(*) FROM parents;
CREATE FUNCTION f (a INT) RETURNS INT DETERMINISTIC RETURN a * 2;
CREATE EVENT later ON SCHEDULE AT '2099-01-01 00:00:00' DISABLE DO DELETE FROM bare";

/// Values that are written in pieces, the other ways to divide a table, other keys to keep its rows by, and other character sets.
const MORE: &str = "CREATE TABLE large (id INT PRIMARY KEY, t LONGTEXT, j JSON);
INSERT INTO large VALUES (1, REPEAT('a large text ', 25000), JSON_OBJECT('a', REPEAT('in a document ', 22000), 'b', 1));
CREATE TABLE range_columns (id INT, v VARCHAR(10), d DATE, KEY v (v)) PARTITION BY RANGE COLUMNS (v, d)
    (PARTITION a VALUES LESS THAN ('v5', '2005-01-01'), PARTITION b VALUES LESS THAN ('v8', MAXVALUE), PARTITION c VALUES LESS THAN (MAXVALUE, MAXVALUE));
CREATE TABLE list_by (id INT) PARTITION BY LIST (id % 3) (PARTITION zero VALUES IN (0), PARTITION rest VALUES IN (1, 2));
CREATE TABLE sub_key (id INT, v VARCHAR(10)) PARTITION BY RANGE (id) SUBPARTITION BY KEY (v) SUBPARTITIONS 3 (PARTITION a VALUES LESS THAN (6), PARTITION b VALUES LESS THAN MAXVALUE);
CREATE TABLE by_unique (a INT NOT NULL, b VARCHAR(10) NOT NULL, c INT, UNIQUE KEY ab (b, a), KEY c (c));
CREATE TABLE sets (u VARCHAR(10) CHARACTER SET utf16, a VARCHAR(10) COLLATE utf8mb4_0900_as_cs, b VARCHAR(10) COLLATE utf8mb4_0900_bin, k VARBINARY(10), n INT, PRIMARY KEY (n DESC, k), KEY u (u), KEY a (a), KEY b (b));
INSERT INTO range_columns SELECT id, CONCAT('V', id), MAKEDATE(2000 + id, 1) FROM ten;
INSERT INTO list_by SELECT id FROM ten;
INSERT INTO sub_key SELECT id, CONCAT('é', id) FROM ten;
INSERT INTO by_unique SELECT id, CONCAT('u', id % 4), id % 3 FROM ten;
INSERT INTO sets SELECT CONCAT('é😀', id), CONCAT('É', id), CONCAT('é ', id), CONCAT(id, x'00FF'), id % 5 FROM ten";

/// Numbers as texts, in the keys of functional indexes.
const NUMBERS: &str = "CREATE TABLE numbers (d DOUBLE, f FLOAT, n DECIMAL(12,3), KEY d ((CONCAT(d))), KEY f ((CONCAT(f))), KEY n ((CONCAT(n))));
INSERT INTO numbers VALUES (1e20, 1e20, 1.5), (1e-7, 1e-7, 0), (0.1, 0.1, -12.345), (1e15, 1e15, 3), (123456789012345678, 16777216, 1), (-0.0001, 3.4e38, 2), (1e300, 1e-30, 4), (0, 123456.7, 5)";

const TABLES: [&str; 17] = [
    "every", "texts", "bare", "ranges", "lists", "hashes", "in_lines", "by_key", "by_line", "parents", "large", "range_columns", "list_by", "sub_key", "by_unique", "sets", "numbers",
];

async fn make(c: &mut Client) {
    let ten = "CREATE TABLE ten (id INT PRIMARY KEY); INSERT INTO ten VALUES (1), (2), (3), (4), (5), (6), (7), (8), (9), (10)";
    for one in [ten, EVERY, OTHERS, MORE, NUMBERS].iter().flat_map(|all| all.split(";\n").flat_map(|s| s.split("; "))) {
        let said = c.run(one).await;
        assert!(said.starts_with("ok"), "{one}: {said}");
    }
}

/// What clients see of it: all rows, through every index and partition, and every definition.
async fn answers(c: &mut Client) -> Vec<String> {
    let mut asked = Vec::new();
    for t in TABLES {
        asked.extend([format!("SELECT * FROM {t}"), format!("SHOW CREATE TABLE {t}"), format!("CHECK TABLE {t} EXTENDED")]);
        let parts = c.run(&format!("SELECT DISTINCT IFNULL(SUBPARTITION_NAME, PARTITION_NAME) FROM information_schema.PARTITIONS WHERE TABLE_NAME = '{t}' AND PARTITION_NAME IS NOT NULL")).await;
        asked.extend(parts.lines().map(|p| format!("SELECT * FROM {t} PARTITION ({p})")));
    }
    let rows = [
        "every WHERE v = 'APFEL'", "every WHERE up = 'STRASSE 中文 😀'", "every WHERE LOWER(v) = 'after'", "every WHERE len = 5 AND ti = -128", "every WHERE tx LIKE 'jum%'", "every WHERE CAST(j->>'$.a' AS SIGNED) = -7",
        "every WHERE n = -12.345", "every WHERE dt = '2024-02-29 01:02:03.000004'", "every WHERE ts = '2038-01-19 03:14:07'", "every WHERE t < '00:00:00'", "every WHERE b = 257", "every WHERE s = 'p,r'", "every WHERE e = 'y'",
        "every WHERE vb = x'00FF'", "every WHERE f < 0.2 AND f > 0", "every WHERE d = 0.1", "every WHERE c = 'SS'", "every WHERE y = 1999", "every WHERE bi < 0", "every WHERE da > '2024-01-01'", "every WHERE su = 65535",
        "every WHERE MATCH (tx, v) AGAINST ('fox')", "every WHERE MATCH (tx) AGAINST ('mpe')", "every WHERE v = 'long'", "texts WHERE de = 'oel'", "texts WHERE es > 'luz'", "texts WHERE ja = 'かー'", "texts WHERE zh > '啊'",
        "texts WHERE g = 'e'", "texts WHERE u = 'SS'", "texts WHERE b = 'a'", "texts WHERE l = 'e'", "ranges WHERE v = 'v1'", "ranges WHERE d = '2004-01-07'", "hashes WHERE id = 55", "in_lines WHERE id = 66", "by_line WHERE v = 'Ä7'",
        "by_key WHERE id = 3 AND v = 'VÉ3' AND d = '2024-01-01 00:00:00.123' AND n = 0.75 AND f = 1", "parents WHERE up = 2",
        "range_columns WHERE v = 'v5'", "sub_key WHERE v = 'E7'", "by_unique WHERE b = 'U1' AND a = 5", "by_unique WHERE c = 2", "sets WHERE u = 'é😀3'", "sets WHERE a = 'É4'", "sets WHERE b = 'é 5'", "sets WHERE n = 2",
        "numbers WHERE CONCAT(d) = CONCAT(1e20)", "numbers WHERE CONCAT(f) = '0.1'", "numbers WHERE CONCAT(n) = '1.500'",
    ];
    asked.extend(rows.map(|r| format!("SELECT * FROM {r}")));
    let more = ["SELECT * FROM seen", "CALL p(1)", "SELECT f(4)", "SHOW CREATE VIEW seen", "SHOW CREATE EVENT later", "SHOW CREATE FUNCTION f", "SELECT TRIGGER_NAME, ACTION_STATEMENT FROM information_schema.TRIGGERS"];
    asked.extend(more.map(String::from));
    let (mut all, mut wrong) = (Vec::new(), Vec::new());
    for q in asked {
        let mut lines: Vec<_> = c.run(&q).await.lines().map(String::from).collect();
        lines.sort();
        let empty = lines.is_empty() && !q.contains("PARTITION (");
        let failed = lines.iter().any(|l| l.split(' ').next().is_some_and(|w| w.len() == 4 && w.parse::<u16>().is_ok()));
        if empty || failed || q.starts_with("CHECK") && !lines.iter().all(|l| l.ends_with("|status|OK")) {
            wrong.push(format!("{q}: {lines:?}"));
        }
        all.push(format!("{q}\n{}", lines.join("\n")));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    all
}

/// What is under a key; of a large value its two ends, how long it is, and its SHA-256.
fn shown(v: &[u8]) -> Vec<u8> {
    use roll_crypto::sha2::{Digest, Sha256};
    match v.len() {
        ..2000 => v.to_vec(),
        n => [&v[..100], &v[n - 100..], &(n as u64).to_be_bytes(), &Sha256::digest(v)[..]].concat(),
    }
}

/// A whole database as an earlier release left it: all of its rows are found, by each of their indexes; and today's code puts the same
/// rows under the same keys.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_that_an_earlier_release_left() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    make(&mut c).await;
    let now = answers(&mut c).await;
    drop(c);
    s.engine.close().await.unwrap();
    // (Of the definitions only the keys: when they were made is in them.)
    let db = s.store.open(support::TENANT).await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    let mut entries = Vec::new();
    for kind in 1..=16 {
        let mut scan = tx.scan(KeyRange::from(Span::prefix(vec![kind])), ScanOptions::default()).unwrap();
        loop {
            let batch = scan.next_batch().await.unwrap();
            if batch.is_empty() {
                break;
            }
            entries.extend(batch.iter().map(|(k, v)| {
                let key: String = k.iter().map(|b| format!("{b:02x}")).collect();
                (key, if kind == 16 { shown(v) } else { Vec::new() })
            }));
        }
    }
    tx.rollback().await.unwrap();
    db.close().await.unwrap();
    of("rows").same(1, &to_text(&entries));

    let all = s.objects().await;
    of("database").once(1, || to_text(&all));
    for (version, text) in of("database").all() {
        let s = Server::of(from_text(&text)).await;
        let mut c = s.connect(Some("test")).await;
        for (was, is) in answers(&mut c).await.iter().zip(&now) {
            assert_eq!(was, is, "version {version}");
        }
        // And it is written to.
        assert_eq!(c.run("INSERT INTO bare VALUES (5, 'y')").await, "ok 1");
        assert!(c.run("INSERT INTO every (v) VALUES ('ÄPFEL')").await.starts_with("1062 "));
        assert_eq!(c.run("DELETE FROM parents WHERE id = 1; SELECT COUNT(*) FROM parents").await, "ok 1\n0");
    }
}

/// What CONCAT makes of numbers whose text is longer than it may be: functional indexes and partitions have it in their keys. (Before 30
/// December 2026 these were other texts. Nobody had such an index then: this is the first version.)
#[tokio::test(flavor = "multi_thread")]
async fn long_numbers_as_texts() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    c.run("CREATE TABLE t (id INT PRIMARY KEY, d DOUBLE, f FLOAT); INSERT INTO t VALUES (1, 1.2345678901234567e-7, -1.23457e-5), (2, -1.7976931348623157e308, 1.17549e-38), (3, -0.00012345678901234567, -123457e10)").await;
    of("long-numbers").same(1, c.run("SELECT CONCAT(d), CONCAT(d + 0), CONCAT(f), CONCAT(f + 0) FROM t ORDER BY id").await.as_bytes());
}

/// Where everything is, by its key.
#[test]
fn keys_of_the_catalog() {
    let name = |s: &str, n: &str| Name { schema: s.into(), name: n.into() };
    let kinds = [ProgramKind::Function, ProgramKind::Procedure, ProgramKind::Event, ProgramKind::Trigger];
    let all = [
        keys::schema("s"), keys::relation("s", "t"), keys::next_table(), keys::child(&name("s", "p"), &name("s", "c")), keys::temporary(1), keys::unfinished(1, 2), keys::stats(1), keys::index(1, 2),
        vec![keys::ACCOUNT_SETTINGS], crate::access::account::key(&Who::new("a", "%")),
    ];
    let programs = kinds.map(|k| keys::program(&k.name("s", "Än")));
    of("keys").same(1, &to_text(&all.into_iter().chain(programs).map(|k| (String::from("key"), k)).collect::<Vec<_>>()));
}

/// Damage is something else, and still told as that.
#[test]
fn a_definition_of_a_newer_release_is_refused() {
    let table = serde_json::to_string(&Relation::Table(tables().remove(1).into())).unwrap();
    let read = |s: &str| crate::catalog::store::parse::<Relation>(s.as_bytes()).map(|_| ()).map_err(|e| e.code);
    assert_eq!(read(&table), Ok(()));
    assert_eq!(read(&format!(r#"{{"v":2,"is":{table}}}"#)), Err(1030));
    assert_eq!(read(r#"{"v":2,"is":{"table":"in another way"}}"#), Err(1030));
    // An index's rules, and the partitioning's.
    for (before, from) in [("using_written", 0), ("\"listed\"", 0)] {
        let at = table[from..].find(before).unwrap();
        let at = table[..at].rfind(['{', ',']).unwrap() + 1;
        assert_eq!(read(&format!("{}\"rules\":1,{}", &table[..at], &table[at..])), Ok(()), "{before}");
        assert_eq!(read(&format!("{}\"rules\":2,{}", &table[..at], &table[at..])), Err(1030), "{before}");
    }
    assert_eq!(read(&table[1..]), Err(1033));
    // What has nothing that it must have isn't taken for an empty one.
    assert_eq!(crate::catalog::store::parse::<Settings>(br#"{"v":2,"is":{}}"#).map_err(|e| e.code), Err(1030));
    assert_eq!(crate::catalog::store::parse::<Settings>(b"{}"), Ok(Settings::default()));
}

/// Another node of a newer release made an index by rules of its own. Nothing writes it here, or drops it.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_with_an_index_of_a_newer_release_isnt_touched() {
    let s = Server::start().await;
    let mut c = s.connect(Some("test")).await;
    assert_eq!(c.run("CREATE TABLE t (id INT PRIMARY KEY, v VARCHAR(10), KEY v (v)); INSERT INTO t VALUES (1, 'a'); CREATE TABLE other (id INT PRIMARY KEY)").await, "ok 0\nok 1\nok 0");
    let Relation::Table(old) = &*s.engine.catalog.relation("test", "t").await.unwrap().unwrap() else { panic!("a table") };
    let mut new = (**old).clone();
    new.indexes[1].rules = Some(RULES + 1);
    let mut change = s.engine.catalog.change().unwrap();
    change.put_table(new, Some(old)).await.unwrap();
    change.commit().await.unwrap();
    drop(c);
    // And of the other table only what was counted for the planner: that is a guess, and no reason to refuse it.
    let Relation::Table(other) = &*s.engine.catalog.relation("test", "other").await.unwrap().unwrap() else { panic!("a table") };
    s.engine.close().await.unwrap();
    let db = s.store.open(support::TENANT).await.unwrap();
    let tx = db.begin(TxOptions::default()).unwrap();
    tx.load(keys::stats(other.id).into(), Some(br#"{"v":2,"is":"counted otherwise"}"#[..].into())).await.unwrap();
    tx.commit().await.unwrap();
    db.close().await.unwrap();
    let mut s = s;
    s.engine = s.open().await.unwrap();
    let mut c = s.connect(Some("test")).await;
    let all = [
        "SELECT * FROM t", "INSERT INTO t VALUES (2, 'b')", "UPDATE t SET v = 'c'", "DELETE FROM t", "ALTER TABLE t DROP INDEX v", "ALTER TABLE t ADD COLUMN w INT", "TRUNCATE t", "DROP TABLE t",
        "RENAME TABLE t TO u", "CHECK TABLE t", "ANALYZE TABLE t", "SHOW CREATE TABLE t", "DROP DATABASE test",
    ];
    for q in all {
        let said = c.run(q).await;
        assert!(said.contains("A newer release of roll wrote this definition") && said.contains("try again"), "{q}: {said}");
    }
    assert_eq!(c.run("INSERT INTO other VALUES (1); SELECT * FROM other").await, "ok 1\n1");
}

/// What a newer release may bring in without any number that is there already: a kind of entry in the store's log, and a field of its
/// state. Neither is opened, by anybody, and all that is stored stays as it was.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_whose_store_a_newer_release_wrote_isnt_opened() {
    for flushed in [false, true] {
        let s = Server::start().await;
        let mut c = s.connect(Some("test")).await;
        assert_eq!(c.run("CREATE TABLE t (id INT PRIMARY KEY); INSERT INTO t VALUES (1)").await, "ok 0\nok 1");
        drop(c);
        s.engine.close().await.unwrap();
        let mut o = s.log.open(support::TENANT).await.unwrap();
        let mut last = o.state.covered;
        while let Some(f) = futures::StreamExt::next(&mut o.replay).await {
            last = f.unwrap().lsn;
        }
        if flushed {
            let mut state = o.state.clone();
            assert!(state.state.is_object(), "closing it wrote a state: {:?}", state.state);
            state.state["rules"] = serde_json::json!(2);
            o.tenant.advance(tenant_log::State { covered: last, ..state }).await.unwrap();
        } else {
            let lsn = o.tenant.append(&[&[18, 0, 0, 0, 1]]).unwrap();
            o.tenant.durable(lsn).await.unwrap();
        }
        o.tenant.close().await.unwrap();
        s.log.flush().await.unwrap();
        // (The log's own bookkeeping aside.)
        let its = async |s: &Server| s.objects().await.into_iter().filter(|(k, _)| k.starts_with("dblog/t/")).collect::<Vec<_>>();
        let before = its(&s).await;
        let e = s.store.open(support::TENANT).await.map(|_| ()).unwrap_err();
        let (kv_store::Error::Storage(why) | kv_store::Error::Log(tenant_log::Error::Storage(why))) = e else { panic!("{e}") };
        assert!(tenant_log::is_newer(&why) && !tenant_log::is_damage(&why), "{why:#}");
        // Whatever a client asks for, DROP DATABASE too, begins with this.
        let e = s.open().await.map(|_| ()).unwrap_err();
        assert_eq!(e.code, 1030, "{e:?}");
        let done = s.log.collect_garbage().await.unwrap();
        assert!(done.held.is_empty(), "{done:?}");
        assert!(its(&s).await == before, "flushed: {flushed}");
    }
}
