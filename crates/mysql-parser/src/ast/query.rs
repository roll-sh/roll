//! Queries, and the statements that change rows.

use super::*;

/// A query expression, with what applies to all of it.
#[derive(Debug, PartialEq)]
pub struct Query {
    pub with: Option<With>,
    pub body: QueryBody,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Limit>,
    pub locking: Vec<Locking>,
    /// `INTO @a`, `INTO OUTFILE`…: only on a statement's own query.
    pub into: Option<SelectInto>,
    pub span: Span,
}

/// By hand: each level asks for stack.
impl Clone for Query {
    fn clone(&self) -> Query {
        crate::deeper(|| Query { with: self.with.clone(), body: self.body.clone(), order_by: self.order_by.clone(), limit: self.limit.clone(), locking: self.locking.clone(), into: self.into.clone(), span: self.span })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum QueryBody {
    Select(Box<Select>),
    /// `VALUES ROW(1, 2), ROW(3, 4)`
    Values(Vec<Vec<Expr>>),
    /// `TABLE t`
    Table(ObjectName),
    SetOperation(Box<SetOperation>),
    /// In parentheses, with an ORDER BY, LIMIT, WITH… of its own. Parentheses that change nothing
    /// are not kept.
    Nested(Box<Query>),
}

/// `first op rest[0] op rest[1]…`, from left to right. INTERSECT binds closer than the others, so a
/// side that is an INTERSECT of its own is a [`QueryBody::SetOperation`].
#[derive(Clone, Debug, PartialEq)]
pub struct SetOperation {
    pub first: QueryBody,
    /// One or more.
    pub rest: Vec<SetArm>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetArm {
    pub op: SetOp,
    /// Without it, DISTINCT.
    pub all: bool,
    pub body: QueryBody,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SetOp {
    Union,
    Except,
    Intersect,
}

#[derive(Clone, Debug, PartialEq)]
pub struct With {
    pub recursive: bool,
    pub tables: Vec<CommonTable>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommonTable {
    pub name: Ident,
    /// Empty when not written.
    pub columns: Vec<Ident>,
    pub query: Query,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub hints: Vec<Hint>,
    pub options: SelectOptions,
    pub items: Vec<SelectItem>,
    /// The tables between commas; empty without FROM and for `FROM DUAL`.
    pub from: Vec<TableRef>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub rollup: bool,
    pub having: Option<Expr>,
    /// `WINDOW w AS (…)`
    pub windows: Vec<(Ident, WindowSpec)>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SelectOptions {
    pub distinct: bool,
    pub high_priority: bool,
    pub straight_join: bool,
    pub small_result: bool,
    pub big_result: bool,
    pub buffer_result: bool,
    pub no_cache: bool,
    pub calc_found_rows: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelectItem {
    /// `*`, `t.*`, `s.t.*`
    Wildcard { schema: Option<Ident>, table: Option<Ident>, span: Span },
    Expr {
        expr: Expr,
        alias: Option<Ident>,
        /// What the server calls the column: the alias, a column's own name, a string's value, or
        /// the expression's text as it was written.
        name: String,
    },
}

/// An optimizer hint of a `/*+ … */`. One that the server would only warn about is not here.
#[derive(Clone, Debug, PartialEq)]
pub enum Hint {
    /// Milliseconds.
    MaxExecutionTime(u64),
    /// `SET_VAR(name = value)`
    SetVar { name: Ident, value: Literal },
    QueryBlockName(Ident),
    /// Any other, by its upper-case name and the text in its parentheses.
    Other { name: String, args: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
}

/// Each is an integer literal, a parameter or a stored program's variable.
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub offset: Option<Expr>,
    pub count: Expr,
}

/// `FOR UPDATE OF t SKIP LOCKED`; `LOCK IN SHARE MODE` is `FOR SHARE`.
#[derive(Clone, Debug, PartialEq)]
pub struct Locking {
    pub strength: LockStrength,
    /// Empty for every table.
    pub of: Vec<ObjectName>,
    pub wait: LockWait,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LockStrength {
    Update,
    Share,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LockWait {
    Wait,
    NoWait,
    SkipLocked,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelectInto {
    Vars(Vec<IntoVar>),
    OutFile { path: Vec<u8>, charset: Option<Ident>, format: FileFormat },
    DumpFile(Vec<u8>),
}

/// Where a value goes: `@a`, or a stored program's variable.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IntoVar {
    User(Ident),
    Local(Ident),
}

#[derive(Debug, PartialEq)]
pub struct TableRef {
    pub kind: TableRefKind,
    pub span: Span,
}

/// By hand: each level asks for stack.
impl Clone for TableRef {
    fn clone(&self) -> TableRef {
        crate::deeper(|| TableRef { kind: self.kind.clone(), span: self.span })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TableRefKind {
    Table(NamedTable),
    /// `[LATERAL] (query) AS alias (columns)`
    Derived { lateral: bool, query: Box<Query>, alias: Ident, columns: Vec<Ident> },
    JsonTable(Box<JsonTable>),
    Join(Box<Join>),
    /// `(a, b)`: a cross join of two or more.
    List(Vec<TableRef>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct NamedTable {
    pub name: ObjectName,
    /// Empty for all.
    pub partitions: Vec<Ident>,
    pub alias: Option<Ident>,
    pub index_hints: Vec<IndexHint>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexHint {
    pub kind: IndexHintKind,
    pub scope: Option<IndexHintScope>,
    /// `PRIMARY` is a name like the others. Empty (`USE INDEX ()`) for none.
    pub indexes: Vec<Ident>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexHintKind {
    Use,
    Force,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndexHintScope {
    Join,
    OrderBy,
    GroupBy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub left: TableRef,
    pub right: TableRef,
    pub kind: JoinKind,
    pub natural: bool,
    pub on: Option<JoinOn>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JoinKind {
    /// JOIN, INNER JOIN and CROSS JOIN.
    Inner,
    Straight,
    Left,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinOn {
    On(Expr),
    Using(Vec<Ident>),
}

/// `JSON_TABLE(doc, path COLUMNS (…)) AS alias`
#[derive(Clone, Debug, PartialEq)]
pub struct JsonTable {
    pub doc: Expr,
    pub path: Vec<u8>,
    pub columns: Vec<JsonTableColumn>,
    pub alias: Ident,
}

#[derive(Debug, PartialEq)]
pub enum JsonTableColumn {
    Ordinality(Ident),
    /// `name ty PATH '…' … ON EMPTY … ON ERROR`
    Path {
        name: Ident,
        ty: DataType,
        path: Vec<u8>,
        on_empty: Option<OnJson>,
        on_error: Option<OnJson>,
    },
    /// `name ty EXISTS PATH '…'`
    Exists { name: Ident, ty: DataType, path: Vec<u8> },
    Nested { path: Vec<u8>, columns: Vec<JsonTableColumn> },
}

/// By hand: each level asks for stack.
impl Clone for JsonTableColumn {
    fn clone(&self) -> JsonTableColumn {
        use JsonTableColumn::*;
        match self {
            Ordinality(name) => Ordinality(name.clone()),
            Path { name, ty, path, on_empty, on_error } => {
                Path { name: name.clone(), ty: ty.clone(), path: path.clone(), on_empty: on_empty.clone(), on_error: on_error.clone() }
            }
            Exists { name, ty, path } => Exists { name: name.clone(), ty: ty.clone(), path: path.clone() },
            Nested { path, columns } => Nested { path: path.clone(), columns: crate::deeper(|| columns.clone()) },
        }
    }
}

/// INSERT, and REPLACE.
#[derive(Clone, Debug, PartialEq)]
pub struct Insert {
    pub hints: Vec<Hint>,
    pub replace: bool,
    pub priority: Option<InsertPriority>,
    pub ignore: bool,
    pub table: ObjectName,
    pub partitions: Vec<Ident>,
    /// Absent when not written: every column. (`()` is `Some` of none.)
    pub columns: Option<Vec<ColumnName>>,
    pub source: InsertSource,
    /// `VALUES … AS new (a, b)`
    pub row_alias: Option<RowAlias>,
    pub on_duplicate: Vec<Assignment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InsertPriority {
    Low,
    High,
    Delayed,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InsertSource {
    /// Rows may be empty (`VALUES ()`), and their values [`ExprKind::Default`].
    Values(Vec<Vec<Expr>>),
    /// Many rows in which there are only literals: where they stand in the text, and how many there are.
    /// [`crate::rows`] reads them a few at a time; a tree of all takes hundreds of times their text.
    Listed { span: Span, rows: usize },
    Query(Box<Query>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowAlias {
    pub name: Ident,
    /// Empty when not written.
    pub columns: Vec<Ident>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Assignment {
    pub column: ColumnName,
    pub value: Expr,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub with: Option<With>,
    pub hints: Vec<Hint>,
    pub low_priority: bool,
    pub ignore: bool,
    /// One plain table, or a join: then neither `order_by` nor `limit`, which the engine refuses.
    pub tables: Vec<TableRef>,
    pub set: Vec<Assignment>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Delete {
    pub with: Option<With>,
    pub hints: Vec<Hint>,
    pub low_priority: bool,
    pub quick: bool,
    pub ignore: bool,
    /// The tables to delete from in a multi-table DELETE (`DELETE a, b FROM …`, `DELETE FROM a USING
    /// …`), by name or alias. Empty for a DELETE of the one table in `from`.
    pub targets: Vec<ObjectName>,
    pub from: Vec<TableRef>,
    pub filter: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Expr>,
}

/// LOAD DATA and LOAD XML.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadData {
    pub xml: bool,
    pub local: bool,
    pub priority: Option<LoadPriority>,
    pub path: Vec<u8>,
    pub duplicates: Option<OnDuplicate>,
    pub table: ObjectName,
    pub partitions: Vec<Ident>,
    pub charset: Option<Ident>,
    /// XML's `ROWS IDENTIFIED BY '<tag>'`.
    pub row_tag: Option<Vec<u8>>,
    pub format: FileFormat,
    /// `IGNORE n LINES`
    pub skip_lines: u64,
    /// Empty when not written: every column.
    pub columns: Vec<LoadTarget>,
    pub set: Vec<Assignment>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LoadPriority {
    Low,
    Concurrent,
}

/// Rows that meet a unique key's value twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OnDuplicate {
    Ignore,
    Replace,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadTarget {
    Column(ColumnName),
    UserVar(Ident),
}

/// FIELDS and LINES, each absent when not written (the server's defaults are the engine's to apply).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileFormat {
    pub fields_terminated: Option<Vec<u8>>,
    pub enclosed: Option<Vec<u8>>,
    pub optionally_enclosed: bool,
    pub escaped: Option<Vec<u8>>,
    pub lines_starting: Option<Vec<u8>>,
    pub lines_terminated: Option<Vec<u8>>,
}

/// HANDLER, which reads a table without a query.
#[derive(Clone, Debug, PartialEq)]
pub enum HandlerStatement {
    Open { table: ObjectName, alias: Option<Ident> },
    Close(Ident),
    Read {
        table: ObjectName,
        /// Absent to read in the table's own order.
        index: Option<Ident>,
        what: HandlerRead,
        filter: Option<Expr>,
        limit: Option<Limit>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum HandlerRead {
    First,
    Next,
    Prev,
    Last,
    /// One of `=`, `<=`, `>=`, `<`, `>`.
    Key(BinaryOp, Vec<Expr>),
}
