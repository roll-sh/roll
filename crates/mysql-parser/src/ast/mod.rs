//! The syntax tree.
//!
//! What holds everywhere:
//!
//! - **Spans** are byte ranges of the text that was parsed. Every node an error can name has one,
//!   and **two trees are equal whatever their spans**: `GROUP BY a+1` finds `SELECT a + 1` with `==`.
//! - **One way to say a thing.** Spellings that mean the same are one node: `<>` and `!=`, `ceil` and
//!   `ceiling`, `INSERT … SET a = 1` and `INSERT (a) VALUES (1)`, `a->'$.b'` and
//!   `json_extract(a, '$.b')`, `BOOL` and `TINYINT(1)`. The names are those the server prints.
//! - **Bounded height.** The parser refuses a tree higher than [`crate::Mode::max_depth`] (256), so a
//!   recursive walk (and drop) has a bounded stack. Bounded isn't small: a walk with large frames
//!   does as this crate does and grows its stack (`stacker`). What people do write long is flat: `AND` and `OR`
//!   ([`ExprKind::And`]), set operations ([`SetOperation::rest`]), value lists.
//! - **String literals are bytes**: a statement carries binary data as it is. Names are UTF-8.

mod admin;
mod ddl;
mod expr;
mod program;
mod query;
mod walk;

pub use admin::*;
pub use ddl::*;
pub use expr::*;
pub use program::*;
pub use query::*;

/// A byte range of the parsed text. Equal to every other span, so that trees compare by meaning.
#[derive(Clone, Copy, Debug, Default, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl PartialEq for Span {
    fn eq(&self, _: &Span) -> bool {
        true
    }
}

impl std::hash::Hash for Span {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl Span {
    pub fn new(start: usize, end: usize) -> Span {
        Span { start: start as u32, end: end as u32 }
    }

    /// From this span's start to `other`'s end.
    pub fn to(self, other: Span) -> Span {
        Span { start: self.start, end: other.end }
    }

    /// The text it covers.
    pub fn of(self, sql: &[u8]) -> &[u8] {
        sql.get(self.start as usize..self.end as usize).unwrap_or_default()
    }
}

/// A name, unquoted, in the case it was written in.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

/// A table, view, routine, trigger or event, perhaps with its database.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ObjectName {
    pub schema: Option<Ident>,
    pub name: Ident,
}

/// One statement. `span` leaves out the `;` and the comments around it.
#[derive(Debug, PartialEq)]
pub struct Statement {
    pub kind: StatementKind,
    pub span: Span,
}

/// By hand: each level asks for stack.
impl Clone for Statement {
    fn clone(&self) -> Statement {
        crate::deeper(|| Statement { kind: self.kind.clone(), span: self.span })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum StatementKind {
    // Queries and data.
    /// SELECT, TABLE, VALUES, and set operations of them.
    Query(Box<Query>),
    /// INSERT and REPLACE.
    Insert(Box<Insert>),
    Update(Box<Update>),
    Delete(Box<Delete>),
    LoadData(Box<LoadData>),
    /// Of nothing, for a text of comments only.
    Do(Vec<Expr>),
    Call { name: ObjectName, args: Vec<Expr> },
    Handler(Box<HandlerStatement>),

    // Definitions.
    CreateDatabase { if_not_exists: bool, name: Ident, options: Vec<DatabaseOption> },
    /// `name` is absent for the current database.
    AlterDatabase { name: Option<Ident>, options: Vec<DatabaseOption> },
    DropDatabase { if_exists: bool, name: Ident },
    CreateTable(Box<CreateTable>),
    AlterTable(Box<AlterTable>),
    DropTable { temporary: bool, if_exists: bool, names: Vec<ObjectName>, behavior: Option<DropBehavior> },
    TruncateTable(ObjectName),
    RenameTable(Vec<(ObjectName, ObjectName)>),
    CreateIndex(Box<CreateIndex>),
    DropIndex { name: Ident, table: ObjectName, algorithm: Option<AlterAlgorithm>, lock: Option<AlterLock> },
    CreateView(Box<CreateView>),
    /// `ALTER VIEW` says all a view is: `or_replace` and `if_not_exists` are false.
    AlterView(Box<CreateView>),
    DropView { if_exists: bool, names: Vec<ObjectName>, behavior: Option<DropBehavior> },
    CreateTrigger(Box<CreateTrigger>),
    DropTrigger { if_exists: bool, name: ObjectName },
    CreateRoutine(Box<CreateRoutine>),
    AlterRoutine { kind: RoutineKind, name: ObjectName, characteristics: Characteristics },
    DropRoutine { kind: RoutineKind, if_exists: bool, name: ObjectName },
    CreateEvent(Box<CreateEvent>),
    AlterEvent(Box<AlterEvent>),
    DropEvent { if_exists: bool, name: ObjectName },

    // Accounts.
    CreateUser(Box<CreateUser>),
    AlterUser(Box<AlterUser>),
    DropUser { if_exists: bool, users: Vec<Account> },
    RenameUser(Vec<(Account, Account)>),
    CreateRole { if_not_exists: bool, roles: Vec<Account> },
    DropRole { if_exists: bool, roles: Vec<Account> },
    SetRole(RoleChoice),
    SetDefaultRole { roles: RoleChoice, users: Vec<Account> },
    SetPassword(Box<SetPassword>),
    Grant(Box<Grant>),
    Revoke(Box<Revoke>),

    // Transactions and locks.
    /// `BEGIN` and `START TRANSACTION`.
    Begin { snapshot: bool, access: Option<Access> },
    Commit(Completion),
    Rollback(Completion),
    Savepoint(Ident),
    RollbackTo(Ident),
    ReleaseSavepoint(Ident),
    SetTransaction { scope: Option<Scope>, isolation: Option<Isolation>, access: Option<Access> },
    Xa(Xa),
    LockTables(Vec<TableLock>),
    UnlockTables,
    /// `LOCK INSTANCE FOR BACKUP`
    LockInstance,
    UnlockInstance,

    // The session.
    /// Assignments in the order they take effect.
    Set(Vec<SetItem>),
    Use(Ident),
    Prepare { name: Ident, source: PrepareSource },
    /// The variables' names, without `@`.
    Execute { name: Ident, using: Vec<Ident> },
    Deallocate(Ident),
    Kill { query: bool, id: Box<Expr> },

    // Asking.
    Show(Box<Show>),
    Explain(Box<Explain>),
    /// `DESCRIBE t`, `DESCRIBE t col`, `DESCRIBE t 'pattern'` (EXPLAIN and DESC say the same).
    Describe { table: ObjectName, column: Option<DescribeColumn> },
    Help(Vec<u8>),

    // Upkeep.
    TableMaintenance(Box<TableMaintenance>),
    Flush { local: bool, what: Vec<Flush>, },

    // Only in a stored program's body.
    Program(Box<ProgramStatement>),
    /// SIGNAL and RESIGNAL (`resignal`, whose condition may be absent).
    Signal { resignal: bool, condition: Option<ConditionValue>, items: Vec<(SignalItem, Expr)> },
    GetDiagnostics(Box<GetDiagnostics>),

    /// A statement of MySQL's that a server manages itself with (replication, plugins, tablespaces,
    /// servers, resource groups…). Recognised by its first words and not checked further: answer
    /// that it isn't supported, by this name.
    Unsupported(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropBehavior {
    Restrict,
    Cascade,
}
