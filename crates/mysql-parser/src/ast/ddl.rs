//! Definitions: databases, tables, indexes, views, triggers, routines and events.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub enum DatabaseOption {
    Charset(Ident),
    Collate(Ident),
    Encryption(Vec<u8>),
    /// `READ ONLY = 0 | 1 | DEFAULT` (`None`).
    ReadOnly(Option<bool>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTable {
    pub temporary: bool,
    pub if_not_exists: bool,
    pub name: ObjectName,
    /// `LIKE other`: then the rest is empty.
    pub like: Option<ObjectName>,
    pub elements: Vec<TableElement>,
    pub options: Vec<TableOption>,
    pub partitioning: Option<Partitioning>,
    /// `IGNORE SELECT …`, `REPLACE SELECT …`
    pub duplicates: Option<OnDuplicate>,
    pub query: Option<Box<Query>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableElement {
    Column(Box<ColumnDef>),
    Index(IndexDef),
    ForeignKey(ForeignKey),
    Check(Check),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: Ident,
    pub ty: DataType,
    /// `NULL` and `NOT NULL`, when written.
    pub nullable: Option<bool>,
    /// `DEFAULT value`, or `DEFAULT (expr)`: see [`ColumnDefault`].
    pub default: Option<ColumnDefault>,
    /// `ON UPDATE CURRENT_TIMESTAMP`: a call of `now`.
    pub on_update: Option<Expr>,
    pub auto_increment: bool,
    pub unique: bool,
    pub primary: bool,
    pub visible: Option<bool>,
    pub comment: Option<Vec<u8>>,
    pub generated: Option<Generated>,
    pub checks: Vec<Check>,
    /// Checked and then ignored by the server, as the manual says of inline REFERENCES.
    pub references: Option<References>,
    pub srid: Option<u32>,
    pub column_format: Option<ColumnFormat>,
    pub storage: Option<ColumnStorage>,
    pub engine_attribute: Option<Vec<u8>>,
    pub secondary_engine_attribute: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ColumnDefault {
    /// A literal (perhaps negative), or a call of `now` (CURRENT_TIMESTAMP).
    Value(Expr),
    /// Any expression, in parentheses.
    Expr(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Generated {
    pub expr: Expr,
    /// Without it, VIRTUAL.
    pub stored: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColumnFormat {
    Fixed,
    Dynamic,
    Default,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColumnStorage {
    Disk,
    Memory,
}

/// A column's type. `SERIAL` is `BIGINT UNSIGNED` with `NOT NULL AUTO_INCREMENT UNIQUE` on the column.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DataType {
    pub kind: TypeKind,
    /// Of the character types, ENUM and SET.
    pub charset: Option<Charset>,
    pub collate: Option<Ident>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TypeKind {
    /// `BOOL` is `TINYINT(1)`. `zerofill` sets `unsigned` too, as the server does.
    Int { size: IntSize, width: Option<u32>, unsigned: bool, zerofill: bool },
    Decimal { precision: Option<u32>, scale: Option<u32>, unsigned: bool, zerofill: bool },
    /// `FLOAT(p)` with p over 24 is `Double`. `digits` is the deprecated `(m, d)`.
    Float { digits: Option<(u32, u32)>, unsigned: bool, zerofill: bool },
    Double { digits: Option<(u32, u32)>, unsigned: bool, zerofill: bool },
    Bit(Option<u32>),
    Date,
    Time(Option<u32>),
    DateTime(Option<u32>),
    Timestamp(Option<u32>),
    Year,
    /// `NCHAR` and `NVARCHAR` have the charset `utf8mb3`.
    Char(Option<u64>),
    VarChar(u64),
    Binary(Option<u64>),
    VarBinary(u64),
    TinyText,
    /// `TEXT(n)`: the smallest that holds n characters.
    Text(Option<u64>),
    /// `LONG` and `LONG VARCHAR` too.
    MediumText,
    LongText,
    TinyBlob,
    Blob(Option<u64>),
    MediumBlob,
    LongBlob,
    Enum(Vec<Vec<u8>>),
    Set(Vec<Vec<u8>>),
    Json,
    Geometry(GeometryType),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntSize {
    /// `BOOL`, which is `TINYINT(1)`. Written so, that warns of its width.
    Bool,
    Tiny,
    Small,
    Medium,
    Int,
    Big,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexDef {
    pub kind: IndexKind,
    /// `CONSTRAINT name` before PRIMARY KEY and UNIQUE; the index's name if it has none.
    pub constraint: Option<Ident>,
    pub name: Option<Ident>,
    pub parts: Vec<IndexPart>,
    pub options: IndexOptions,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexKind {
    Primary,
    Unique,
    Plain,
    FullText,
    Spatial,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexPart {
    pub key: IndexKey,
    pub desc: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum IndexKey {
    Column { name: Ident, length: Option<u32> },
    /// `((expr))`: a functional index.
    Expr(Expr),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IndexOptions {
    pub using: Option<IndexAlgorithm>,
    pub key_block_size: Option<u64>,
    pub parser: Option<Ident>,
    pub comment: Option<Vec<u8>>,
    pub visible: Option<bool>,
    pub engine_attribute: Option<Vec<u8>>,
    pub secondary_engine_attribute: Option<Vec<u8>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexAlgorithm {
    BTree,
    Hash,
    RTree,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    pub constraint: Option<Ident>,
    /// The index's name.
    pub name: Option<Ident>,
    pub columns: Vec<Ident>,
    pub references: References,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub struct References {
    pub table: ObjectName,
    /// Empty when not written, which the server refuses for a foreign key.
    pub columns: Vec<Ident>,
    pub matching: Option<FkMatch>,
    pub on_delete: Option<FkAction>,
    pub on_update: Option<FkAction>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FkMatch {
    Full,
    Partial,
    Simple,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FkAction {
    Restrict,
    Cascade,
    SetNull,
    NoAction,
    SetDefault,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: Option<Ident>,
    pub expr: Expr,
    /// `[NOT] ENFORCED`, when written.
    pub enforced: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableOption {
    Engine(Ident),
    SecondaryEngine(Option<Ident>),
    AutoIncrement(u64),
    AvgRowLength(u64),
    AutoextendSize(u64),
    Charset(Ident),
    Collate(Ident),
    Checksum(bool),
    Comment(Vec<u8>),
    Compression(Vec<u8>),
    Connection(Vec<u8>),
    DataDirectory(Vec<u8>),
    IndexDirectory(Vec<u8>),
    DelayKeyWrite(bool),
    Encryption(Vec<u8>),
    EngineAttribute(Vec<u8>),
    SecondaryEngineAttribute(Vec<u8>),
    InsertMethod(InsertMethod),
    KeyBlockSize(u64),
    MaxRows(u64),
    MinRows(u64),
    /// `None` is DEFAULT, here and below.
    PackKeys(Option<bool>),
    Password(Vec<u8>),
    RowFormat(RowFormat),
    StartTransaction,
    StatsAutoRecalc(Option<bool>),
    StatsPersistent(Option<bool>),
    StatsSamplePages(Option<u64>),
    Tablespace(Ident),
    Storage(ColumnStorage),
    Union(Vec<ObjectName>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InsertMethod {
    No,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RowFormat {
    Default,
    Dynamic,
    Fixed,
    Compressed,
    Redundant,
    Compact,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Partitioning {
    pub by: PartitionBy,
    /// `PARTITIONS n`
    pub count: Option<u64>,
    /// `SUBPARTITION BY` (hash or key) and `SUBPARTITIONS n`.
    pub sub: Option<(PartitionBy, Option<u64>)>,
    pub partitions: Vec<PartitionDef>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartitionBy {
    Hash { linear: bool, expr: Expr },
    /// No columns: the primary key's.
    Key { linear: bool, algorithm: Option<u32>, columns: Vec<Ident> },
    Range(Expr),
    RangeColumns(Vec<Ident>),
    List(Expr),
    ListColumns(Vec<Ident>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PartitionDef {
    pub name: Ident,
    pub values: Option<PartitionValues>,
    pub options: Vec<PartitionOption>,
    pub subpartitions: Vec<(Ident, Vec<PartitionOption>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartitionValues {
    /// One for each column.
    LessThan(Vec<PartitionBound>),
    /// Rows of one value for each column.
    In(Vec<Vec<Expr>>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartitionBound {
    MaxValue,
    Value(Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartitionOption {
    Engine(Ident),
    Comment(Vec<u8>),
    DataDirectory(Vec<u8>),
    IndexDirectory(Vec<u8>),
    MaxRows(u64),
    MinRows(u64),
    Tablespace(Ident),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterTable {
    pub name: ObjectName,
    /// In order. A change of partitions is alone, or last.
    pub actions: Vec<AlterAction>,
    pub algorithm: Option<AlterAlgorithm>,
    pub lock: Option<AlterLock>,
    /// `WITH VALIDATION` (true) and `WITHOUT VALIDATION`.
    pub validation: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlterAlgorithm {
    Default,
    Instant,
    InPlace,
    Copy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AlterLock {
    Default,
    None,
    Shared,
    Exclusive,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AlterAction {
    /// `ADD COLUMN a INT AFTER b`; `ADD COLUMN (a INT, b INT)` is one of each.
    AddColumn { column: Box<ColumnDef>, position: Option<ColumnPosition> },
    AddIndex(IndexDef),
    AddForeignKey(ForeignKey),
    AddCheck(Check),
    DropColumn(Ident),
    DropIndex(Ident),
    DropPrimaryKey,
    DropForeignKey(Ident),
    DropCheck(Ident),
    /// `DROP CONSTRAINT name`, of any kind.
    DropConstraint(Ident),
    /// `ALTER CHECK` and `ALTER CONSTRAINT`.
    AlterCheck { name: Ident, enforced: bool },
    SetDefault { column: Ident, default: ColumnDefault },
    DropDefault(Ident),
    SetVisible { column: Ident, visible: bool },
    AlterIndex { name: Ident, visible: bool },
    /// CHANGE, and MODIFY (whose `old` is the column's own name).
    ChangeColumn { old: Ident, column: Box<ColumnDef>, position: Option<ColumnPosition> },
    RenameColumn { old: Ident, new: Ident },
    RenameIndex { old: Ident, new: Ident },
    Rename(ObjectName),
    Options(Vec<TableOption>),
    ConvertCharset { charset: Option<Ident>, collate: Option<Ident> },
    /// By column.
    OrderBy(Vec<(ColumnName, bool)>),
    EnableKeys,
    DisableKeys,
    Force,
    DiscardTablespace,
    ImportTablespace,
    SecondaryLoad,
    SecondaryUnload,

    PartitionBy(Partitioning),
    RemovePartitioning,
    AddPartitions(Vec<PartitionDef>),
    /// `ADD PARTITION PARTITIONS n`
    AddPartitionCount(u64),
    DropPartitions(Vec<Ident>),
    CoalescePartitions(u64),
    /// No names and no definitions: `REORGANIZE PARTITION` of a hash table.
    ReorganizePartitions { names: Vec<Ident>, into: Vec<PartitionDef> },
    ExchangePartition { name: Ident, table: ObjectName, validation: Option<bool> },
    /// Of these partitions, or (`names` empty) ALL.
    Partitions { what: PartitionTask, names: Vec<Ident> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PartitionTask {
    Truncate,
    Discard,
    Import,
    Analyze,
    Check,
    Optimize,
    Rebuild,
    Repair,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ColumnPosition {
    First,
    After(Ident),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateIndex {
    pub table: ObjectName,
    /// Its name is always there.
    pub index: IndexDef,
    pub algorithm: Option<AlterAlgorithm>,
    pub lock: Option<AlterLock>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateView {
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub algorithm: Option<ViewAlgorithm>,
    pub definer: Option<Account>,
    pub security: Option<Security>,
    pub name: ObjectName,
    pub columns: Vec<Ident>,
    pub query: Box<Query>,
    pub check_option: Option<CheckOption>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewAlgorithm {
    Undefined,
    Merge,
    TempTable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Security {
    Definer,
    Invoker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckOption {
    Cascaded,
    Local,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTrigger {
    pub if_not_exists: bool,
    pub definer: Option<Account>,
    pub name: ObjectName,
    pub time: TriggerTime,
    pub event: TriggerEvent,
    pub table: ObjectName,
    pub order: Option<TriggerOrder>,
    /// Its `span` is the text SHOW CREATE TRIGGER keeps, here and in the other stored programs.
    pub body: Box<Statement>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerTime {
    Before,
    After,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TriggerEvent {
    Insert,
    Update,
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum TriggerOrder {
    Follows(Ident),
    Precedes(Ident),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RoutineKind {
    Procedure,
    Function,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateRoutine {
    pub if_not_exists: bool,
    pub definer: Option<Account>,
    pub name: ObjectName,
    pub params: Vec<RoutineParam>,
    /// A function's; absent for a procedure.
    pub returns: Option<DataType>,
    pub characteristics: Characteristics,
    pub body: Box<Statement>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RoutineParam {
    pub mode: ParamMode,
    pub name: Ident,
    pub ty: DataType,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ParamMode {
    In,
    Out,
    InOut,
}

/// Each absent when not written; the last one counts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Characteristics {
    pub comment: Option<Vec<u8>>,
    pub deterministic: Option<bool>,
    pub data: Option<DataAccess>,
    pub security: Option<Security>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataAccess {
    ContainsSql,
    NoSql,
    ReadsSqlData,
    ModifiesSqlData,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEvent {
    pub if_not_exists: bool,
    pub definer: Option<Account>,
    pub name: ObjectName,
    pub schedule: Schedule,
    /// `ON COMPLETION PRESERVE` (true) and `NOT PRESERVE`.
    pub preserve: Option<bool>,
    pub status: Option<EventStatus>,
    pub comment: Option<Vec<u8>>,
    pub body: Box<Statement>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlterEvent {
    pub definer: Option<Account>,
    pub name: ObjectName,
    pub schedule: Option<Schedule>,
    pub preserve: Option<bool>,
    pub rename: Option<ObjectName>,
    pub status: Option<EventStatus>,
    pub comment: Option<Vec<u8>>,
    pub body: Option<Box<Statement>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Schedule {
    At(Expr),
    Every { amount: Expr, unit: IntervalUnit, starts: Option<Expr>, ends: Option<Expr> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventStatus {
    Enable,
    Disable,
    /// `DISABLE ON REPLICA`
    DisableOnReplica,
}
