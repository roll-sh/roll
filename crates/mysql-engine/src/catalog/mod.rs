//! What the database holds, as definitions: schemas, tables, views and their parts.
//!
//! Definitions are kept in the store beside the rows, one entry each and by name, so that a woken
//! database reads those a statement names and no others. Rows find their columns by [`Column::id`],
//! never by position: adding, dropping and moving a column changes the definition alone.

pub mod programs;
pub mod shelf;
pub mod store;

pub use programs::{Event, Kind as ProgramKind, Made, Param, ParamMode, Routine, RowEvent, Schedule, Trigger};

use crate::exec::spill::Kept;
use mysql_types::{Collation, Error, Kind, Type};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

/// How a row's keys and its partition are made of its values: the weights of the collations, how a value is made into a key, the
/// words of a FULLTEXT index, what the expressions of functional indexes and partitions answer. An index made by others doesn't find
/// its rows, so one that a newer release made isn't touched here. If they change, a release first has to know the new ones, and one
/// that has lower ones has to be built anew before it is used (docs/databases/README.md, "What a release may write").
///
/// Whoever raises this: CREATE TABLE … LIKE and an ALTER that copies the rows take the definition over, with the rules of the old
/// keys, and make new ones. They have to set [`rules_now`] then, as those do that make an index or divide a table.
pub const RULES: u32 = 1;

/// What the definition says of keys that are made now. (Of the first rules nothing.)
pub fn rules_now() -> Option<u32> {
    Some(RULES).filter(|r| *r > 1)
}

/// What is kept as JSON in the store.
pub trait Definition: serde::de::DeserializeOwned {
    /// The highest [`RULES`] that keys were made by which this describes.
    fn rules(&self) -> Option<u32> {
        None
    }
}

impl Definition for Relation {
    fn rules(&self) -> Option<u32> {
        let Relation::Table(t) = self else { return None };
        t.indexes.iter().map(|i| i.rules).chain(t.partitioning.iter().map(|p| p.rules)).max().flatten()
    }
}

impl Definition for Schema {}
impl Definition for Stats {}
impl Definition for Routine {}
impl Definition for Event {}
impl Definition for crate::names::Name {}
/// A temporary table that somebody made, and an index that isn't finished: what a crash leaves is dropped by these.
impl Definition for u32 {}
impl Definition for (u32, u32) {}

/// `CREATE DATABASE`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Schema {
    pub name: String,
    /// The default collation's id: its character set is the schema's.
    pub collation: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub read_only: bool,
}

/// A base table.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Table {
    /// Never used again. TRUNCATE and a rebuilding ALTER give the table a new one, and the old
    /// one's rows are dropped as a range.
    pub id: u32,
    pub schema: String,
    pub name: String,
    /// In the order `SELECT *` has them.
    pub columns: Vec<Column>,
    /// The clustered index first: the primary key; without one, the first UNIQUE of NOT NULL columns;
    /// without that, [`Index::hidden`].
    pub indexes: Vec<Index>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub foreign_keys: Vec<ForeignKey>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<Check>,
    pub collation: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// Options that change nothing here and that SHOW CREATE TABLE repeats: `ROW_FORMAT=DYNAMIC`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<(String, String)>,
    /// The next ids. A dropped column's or index's is never given again: old rows still hold it.
    pub next_column: u32,
    pub next_index: u32,
    /// Moves with every change of the definition: a prepared plan made for another is made again.
    pub version: u64,
    pub created_ms: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub triggers: Vec<Trigger>,
    /// Types of the columns that were dropped, by id: rows written before still have them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<(u32, StoredType)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partitioning: Option<crate::partitions::Partitioning>,
    /// What was counted last, read beside the definition.
    #[serde(skip)]
    pub stats: Option<Arc<Stats>>,
}

/// A sample's findings, for the planner.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    pub rows: u64,
    /// How many there were when `distinct` was found: 0 if it never was.
    #[serde(default)]
    pub sampled: u64,
    /// By index id: how many different values its first part has, its first two, and so on.
    pub distinct: BTreeMap<u32, Vec<f64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    /// From 0 in a new table. It is the value's place in a stored row too.
    pub id: u32,
    pub name: String,
    pub ty: StoredType,
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<DefaultValue>,
    /// `ON UPDATE CURRENT_TIMESTAMP`, with its digits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_update_now: Option<u8>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_increment: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<Generated>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub invisible: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// What a row written before the column was added has: the value as `row` stores it. `None` is
    /// NULL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub absent: Option<Vec<u8>>,
}

/// A [`mysql_types::Type`] as the catalog keeps it: names and ids that outlive a release.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StoredType {
    pub kind: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsigned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zerofill: bool,
    pub length: u32,
    pub scale: u8,
    pub collation: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Vec<u8>>,
    /// The table's own collation was taken: SHOW CREATE TABLE doesn't repeat it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherited_collation: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultValue {
    /// `DEFAULT NULL`, written or because the column takes NULL.
    Null,
    /// As SHOW CREATE TABLE has it between its quotes, in UTF-8; `literal` is a BIT's or a binary
    /// string's `b'1'` or `0x41`.
    Text { text: String, literal: bool },
    /// `CURRENT_TIMESTAMP(n)`
    Now(u8),
    /// `DEFAULT (expr)`, as the server prints it.
    Expr(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Generated {
    /// As the server prints it.
    pub expr: String,
    pub stored: bool,
    /// The column is a functional index's part: nobody can name it, or sees it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub part: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Index {
    pub id: u32,
    pub name: String,
    pub kind: IndexKind,
    pub parts: Vec<IndexPart>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub invisible: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// `USING BTREE`, when it was written.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub using_written: bool,
    /// A foreign key made it for itself: it goes when another index serves the key.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub implicit: bool,
    /// `WITH PARSER ngram`, of a FULLTEXT index.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ngram: bool,
    /// The rules its keys were made by, which is [`RULES`] when it's made. Nothing writes them yet: none is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexKind {
    Primary,
    Unique,
    Plain,
    /// A table with no key of its own: rows are kept by a number nobody sees.
    Hidden,
    FullText,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IndexPart {
    /// A functional part is a hidden generated column.
    pub column: u32,
    /// Characters of a string, bytes of a binary one: `KEY (a(10))`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub desc: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForeignKey {
    pub name: String,
    pub columns: Vec<u32>,
    pub parent_schema: String,
    pub parent_table: String,
    /// By name: the parent may be made later (`foreign_key_checks = 0`).
    pub parent_columns: Vec<String>,
    pub on_delete: Action,
    pub on_update: Action,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::enum_variant_names, reason = "NO ACTION is its name")]
pub enum Action {
    /// Nothing written: refuses as RESTRICT does.
    NoAction,
    Restrict,
    Cascade,
    SetNull,
}

impl Action {
    pub fn sql(self) -> &'static str {
        match self {
            Action::NoAction => "NO ACTION",
            Action::Restrict => "RESTRICT",
            Action::Cascade => "CASCADE",
            Action::SetNull => "SET NULL",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    /// As the server prints it.
    pub expr: String,
    pub enforced: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct View {
    pub schema: String,
    pub name: String,
    /// Every table's name in full, as `print::query` writes it.
    pub query: String,
    /// Its columns' names; and whether they were given beside the query (`v (a, b)`).
    pub columns: Vec<String>,
    #[serde(default)]
    pub named: bool,
    /// `UNDEFINED`, `MERGE`, `TEMPTABLE`
    pub algorithm: String,
    /// `user@host`
    pub definer: String,
    pub invoker: bool,
    /// `CASCADED` or `LOCAL`.
    pub check_option: Option<String>,
    pub version: u64,
    /// Rows could be changed through it when it was made.
    #[serde(default)]
    pub updatable: bool,
    /// `character_set_client` and `collation_connection` when it was made: its strings are read with
    /// them. (Of `sql_mode` nothing is left to know: `query` means the same in any.)
    #[serde(default = "utf8mb4")]
    pub client: String,
    #[serde(default = "default_collation")]
    pub connection: String,
}

fn utf8mb4() -> String {
    "utf8mb4".into()
}

fn default_collation() -> String {
    Collation::DEFAULT.name().into()
}

/// What a name in FROM means. Tables and views share their names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[allow(clippy::large_enum_variant, reason = "always behind an Arc")]
pub enum Relation {
    Table(Arc<Table>),
    View(View),
    /// A table made for one statement, with its rows: information_schema's.
    #[serde(skip)]
    Made(Arc<Table>, Arc<Kept>),
}

const KINDS: [(Kind, &str); 25] = [
    (Kind::Null, "null"), (Kind::TinyInt, "tinyint"), (Kind::SmallInt, "smallint"), (Kind::MediumInt, "mediumint"),
    (Kind::Int, "int"), (Kind::BigInt, "bigint"), (Kind::Decimal, "decimal"), (Kind::Float, "float"), (Kind::Double, "double"),
    (Kind::Bit, "bit"), (Kind::Year, "year"), (Kind::Date, "date"), (Kind::Time, "time"), (Kind::DateTime, "datetime"),
    (Kind::Timestamp, "timestamp"), (Kind::Char, "char"), (Kind::VarChar, "varchar"), (Kind::TinyText, "tinytext"),
    (Kind::Text, "text"), (Kind::MediumText, "mediumtext"), (Kind::LongText, "longtext"), (Kind::Enum, "enum"),
    (Kind::Set, "set"), (Kind::Json, "json"), (Kind::Geometry, "geometry"),
];

impl StoredType {
    pub fn of(t: &Type, inherited_collation: bool) -> StoredType {
        StoredType {
            kind: KINDS.iter().find(|(k, _)| *k == t.kind).expect("every kind has a name").1.into(),
            unsigned: t.unsigned,
            zerofill: t.zerofill,
            length: t.length,
            scale: t.scale,
            collation: t.collation.id(),
            members: t.members.iter().flat_map(|m| m.iter()).map(|m| m.to_vec()).collect(),
            inherited_collation,
        }
    }

    pub fn to_type(&self) -> Result<Type, Error> {
        let unknown = |what: &str| Error::new(1033, format!("Incorrect information in the catalog: {what}"));
        let kind = KINDS.iter().find(|(_, n)| *n == self.kind).ok_or_else(|| unknown("a type"))?.0;
        Ok(Type {
            unsigned: self.unsigned,
            zerofill: self.zerofill,
            length: self.length,
            scale: self.scale,
            collation: Collation::by_id(self.collation).ok_or_else(|| unknown("a collation"))?,
            members: (!self.members.is_empty()).then(|| self.members.iter().map(|m| Arc::from(&m[..])).collect()),
            ..Type::new(kind)
        }.of_column())
    }
}

impl Index {
    /// No two rows have the same whole key, unless there's a NULL in it.
    pub fn is_unique(&self) -> bool {
        matches!(self.kind, IndexKind::Primary | IndexKind::Unique | IndexKind::Hidden)
    }

    /// It is unique by its columns. (The hidden key of a table that has no other is so by a number, and has no columns: whoever asks
    /// whether all of them are there is told so.)
    pub fn is_key(&self) -> bool {
        matches!(self.kind, IndexKind::Primary | IndexKind::Unique)
    }
}

impl Column {
    /// The value of a part of a functional index: [`Generated::part`].
    pub fn is_part(&self) -> bool {
        self.generated.as_ref().is_some_and(|g| g.part)
    }

    /// The expression of that part.
    pub fn part(&self) -> Option<&str> {
        self.generated.as_ref().filter(|g| g.part).map(|g| &*g.expr)
    }

    /// A column of a table made for a moment.
    pub fn plain(id: u32, name: &str, ty: &Type) -> Column {
        Column {
            id, name: name.into(), ty: StoredType::of(ty, false), nullable: true, default: Some(DefaultValue::Null), on_update_now: None,
            auto_increment: false, generated: None, invisible: false, comment: String::new(), absent: None,
        }
    }
}

impl Table {
    /// A table of nothing.
    pub const NONE: Table = Table {
        id: 0, schema: String::new(), name: String::new(), columns: Vec::new(), indexes: Vec::new(), foreign_keys: Vec::new(), checks: Vec::new(),
        collation: 255, comment: String::new(), options: Vec::new(), next_column: 0, next_index: 0, version: 0, created_ms: 0,
        triggers: Vec::new(), dropped: Vec::new(), stats: None, partitioning: None,
    };
}

impl Relation {
    pub fn name(&self) -> &str {
        match self {
            Relation::Table(t) | Relation::Made(t, _) => &t.name,
            Relation::View(v) => &v.name,
        }
    }
}

impl Table {
    pub fn clustered(&self) -> &Index {
        &self.indexes[0]
    }

    /// Column names are the same whatever their case.
    pub fn column(&self, name: &str) -> Option<&Column> {
        self.columns.iter().find(|c| same_name(&c.name, name))
    }

    pub fn column_by_id(&self, id: u32) -> Option<&Column> {
        self.columns.iter().find(|c| c.id == id)
    }

    pub fn index(&self, name: &str) -> Option<&Index> {
        self.indexes.iter().find(|i| i.kind != IndexKind::Hidden && same_name(&i.name, name))
    }

    pub fn auto_increment(&self) -> Option<&Column> {
        self.columns.iter().find(|c| c.auto_increment)
    }

    /// How many values the first `parts` parts of an index have together, once somebody counted.
    pub fn distinct(&self, index: u32, parts: usize) -> Option<f64> {
        let its = self.stats.as_ref()?.distinct.get(&index)?;
        its.get(parts - 1).copied().filter(|d| *d >= 1.0)
    }

    /// The columns of the clustered key that `index` doesn't have itself: its entries end with
    /// them, and so an entry finds its row, and answers for those columns too.
    pub fn key_suffix<'a>(&'a self, index: &'a Index) -> impl Iterator<Item = &'a IndexPart> {
        self.clustered().parts.iter().filter(|p| !index.parts.iter().any(|q| q.column == p.column && q.prefix.is_none()))
    }

    /// The name the server gives an index without one: its first column's, then `_2`, `_3`….
    /// The functional parts that no index has any more go, and the others stand behind the columns that
    /// can be seen.
    pub fn tidy_parts(&mut self) {
        let used: std::collections::HashSet<u32> = self.indexes.iter().flat_map(|i| i.parts.iter().map(|p| p.column)).collect();
        let gone = |c: &Column| c.is_part() && !used.contains(&c.id);
        self.dropped.extend(self.columns.iter().filter(|c| gone(c)).map(|c| (c.id, c.ty.clone())));
        self.columns.retain(|c| !gone(c));
        self.columns.sort_by_key(Column::is_part);
    }

    pub fn free_index_name(&self, first_column: &str) -> String {
        free_index_name(first_column, |n| self.index(n).is_some())
    }
}

pub fn free_index_name(first_column: &str, taken: impl Fn(&str) -> bool) -> String {
    let taken = |n: &str| same_name(n, "PRIMARY") || taken(n);
    if !taken(first_column) {
        return first_column.to_string();
    }
    (2..).map(|n| format!("{first_column}_{n}")).find(|n| !taken(n)).expect("there are more numbers than names")
}

/// Names of columns, indexes and constraints compare without case. Those of schemas and tables
/// compare byte by byte: `lower_case_table_names` is 0, as on every Linux server.
pub fn same_name(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    a.chars().flat_map(char::to_lowercase).eq(b.chars().flat_map(char::to_lowercase))
}

/// Where things are in the store. All numbers are big-endian, so that keys sort as they do.
pub mod keys {
    const SCHEMA: u8 = 1;
    const RELATION: u8 = 2;
    const COUNTER: u8 = 3;
    const STATS: u8 = 4;
    const CHILD: u8 = 5;
    const PROGRAM: u8 = 6;
    const TEMPORARY: u8 = 7;
    /// What `access` keeps: the settings about accounts, and each account.
    pub const ACCOUNT_SETTINGS: u8 = 8;
    pub const ACCOUNT: u8 = 9;
    const UNFINISHED: u8 = 10;
    const ROWS: u8 = 16;

    pub fn schema(name: &str) -> Vec<u8> {
        [&[SCHEMA], name.as_bytes()].concat()
    }

    pub fn schemas() -> Vec<u8> {
        vec![SCHEMA]
    }

    /// A name has no NUL (the parser refuses it), so a schema's relations are one range.
    pub fn relation(schema: &str, name: &str) -> Vec<u8> {
        [&[RELATION], schema.as_bytes(), &[0], name.as_bytes()].concat()
    }

    pub fn relations(schema: &str) -> Vec<u8> {
        [&[RELATION], schema.as_bytes(), &[0]].concat()
    }

    /// The next table id.
    pub fn next_table() -> Vec<u8> {
        vec![COUNTER, 0]
    }

    /// That `child` has a foreign key to `parent`: names end where a NUL is.
    pub fn child(parent: &crate::names::Name, child: &crate::names::Name) -> Vec<u8> {
        [&children(parent)[..], child.schema.as_bytes(), &[0], child.name.as_bytes()].concat()
    }

    pub fn children(parent: &crate::names::Name) -> Vec<u8> {
        [&[CHILD], parent.schema.as_bytes(), &[0], parent.name.as_bytes(), &[0]].concat()
    }

    /// A temporary table that somebody made.
    pub fn temporary(table: u32) -> Vec<u8> {
        [&[TEMPORARY][..], &table.to_be_bytes()].concat()
    }

    pub fn temporaries() -> Vec<u8> {
        vec![TEMPORARY]
    }

    /// An index that an ALTER TABLE makes while others use its table.
    pub fn unfinished(table: u32, index: u32) -> Vec<u8> {
        [&[UNFINISHED][..], &table.to_be_bytes(), &index.to_be_bytes()].concat()
    }

    pub fn all_unfinished() -> Vec<u8> {
        vec![UNFINISHED]
    }

    /// All indexes of a table.
    pub fn table(table: u32) -> Vec<u8> {
        [&[ROWS][..], &table.to_be_bytes()].concat()
    }

    /// A routine or an event, by the name `programs::Kind::name` gives it.
    pub fn program(n: &crate::names::Name) -> Vec<u8> {
        [&programs(&n.schema)[..], n.name.as_bytes()].concat()
    }

    /// All of a schema's.
    pub fn programs(schema: &str) -> Vec<u8> {
        [&[PROGRAM], schema.as_bytes(), &[0]].concat()
    }

    pub fn stats(table: u32) -> Vec<u8> {
        [&[STATS][..], &table.to_be_bytes()].concat()
    }

    pub fn index(table: u32, index: u32) -> Vec<u8> {
        [&[ROWS][..], &table.to_be_bytes(), &index.to_be_bytes()].concat()
    }
}

#[cfg(test)]
#[path = "../../tests/support/mod.rs"]
#[allow(clippy::duplicate_mod)]
mod support;

#[cfg(test)]
mod tests {
    use super::support::Server;
    use super::*;
    use std::time::{Duration, Instant};

    /// Nobody gets a table id that somebody had, one who then failed or whose node died included. And whoever waits for one ends with KILL.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_table_id_is_given_once_and_who_waits_for_it_can_be_killed() {
        let s = Server::start().await;
        let killer = crate::Killer::default();
        let mut given = futures::future::join_all((0..20).map(|_| s.engine.catalog.new_table_id(&killer))).await.into_iter().collect::<Result<Vec<_>, _>>().unwrap();
        // Two definitions that aren't through yet: the one has a number, the other waits for its own.
        let one = s.engine.catalog.change().unwrap();
        given.push(one.new_table_id(&killer).await.unwrap());
        let mut c = s.connect(Some("test")).await;
        let its = c.0.killer();
        let waits = tokio::spawn(async move { c.run("CREATE TABLE waits (id INT)").await });
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!waits.is_finished());
        let began = Instant::now();
        its.kill_query();
        assert_eq!(waits.await.unwrap(), "1317 Query execution was interrupted");
        assert!(began.elapsed() < Duration::from_secs(1), "{:?}", began.elapsed());
        drop(one);
        given.push(s.engine.catalog.new_table_id(&killer).await.unwrap());
        let s = s.dies().await;
        given.push(s.engine.catalog.new_table_id(&killer).await.unwrap());
        let all = given.len();
        given.sort_unstable();
        given.dedup();
        assert_eq!(given.len(), all, "{given:?}");
    }

    #[test]
    fn a_schemas_relations_are_one_range_of_keys() {
        let all = kv_store::Span::prefix(keys::relations("app"));
        let inside = |k: Vec<u8>| k >= all.start && k < all.end;
        assert!(inside(keys::relation("app", "users")) && inside(keys::relation("app", "é")));
        assert!(!inside(keys::relation("app2", "users")) && !inside(keys::relation("ap", "users")));
    }

    #[test]
    fn names_differ_by_case_only_where_the_server_says_so() {
        assert!(same_name("Straße", "STRAßE") && same_name("ID", "id") && !same_name("id", "id2"));
    }
}
