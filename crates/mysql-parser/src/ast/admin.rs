//! Accounts, transactions, the session, SHOW and EXPLAIN, and upkeep.

use super::*;

/// `'user'@'host'`, a role, or `CURRENT_USER`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Account {
    Named {
        user: String,
        /// Absent when not written: `%`.
        host: Option<String>,
        span: Span,
    },
    Current,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateUser {
    pub if_not_exists: bool,
    pub users: Vec<UserSpec>,
    /// `DEFAULT ROLE`
    pub default_roles: Vec<Account>,
    pub options: UserOptions,
}

/// ALTER USER. `USER()` (the user who asks, whatever the definer) is `Account::Current`.
#[derive(Clone, Debug, PartialEq)]
pub struct AlterUser {
    pub if_exists: bool,
    pub users: Vec<UserSpec>,
    /// `ALTER USER u DEFAULT ROLE …`, which comes alone.
    pub default_role: Option<RoleChoice>,
    pub options: UserOptions,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserSpec {
    pub account: Account,
    /// Up to three factors: `IDENTIFIED BY … AND IDENTIFIED BY …`.
    pub auth: Vec<AuthOption>,
    /// `DISCARD OLD PASSWORD`
    pub discard_old: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuthOption {
    /// `WITH plugin`
    pub plugin: Option<String>,
    pub secret: Option<AuthSecret>,
    /// `REPLACE 'current'`
    pub replace: Option<Vec<u8>>,
    /// `RETAIN CURRENT PASSWORD`
    pub retain: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum AuthSecret {
    /// `BY 'password'`
    Password(Vec<u8>),
    Random,
    /// `AS 'hash'`
    Hash(Vec<u8>),
}

/// A password never shows in a log.
impl std::fmt::Debug for AuthSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            AuthSecret::Password(_) => "Password(…)",
            AuthSecret::Random => "Random",
            AuthSecret::Hash(_) => "Hash(…)",
        })
    }
}

/// Each absent when not written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserOptions {
    pub require: Option<TlsRequirement>,
    pub max_queries: Option<u64>,
    pub max_updates: Option<u64>,
    pub max_connections: Option<u64>,
    pub max_user_connections: Option<u64>,
    pub password_expire: Option<PasswordExpire>,
    pub password_history: Option<Setting>,
    pub password_reuse_days: Option<Setting>,
    /// `PASSWORD REQUIRE CURRENT` is 1, `… OPTIONAL` 0.
    pub password_require_current: Option<Setting>,
    pub failed_login_attempts: Option<u64>,
    pub password_lock: Option<PasswordLock>,
    pub locked: Option<bool>,
    pub comment: Option<Vec<u8>>,
    pub attribute: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TlsRequirement {
    None,
    Ssl,
    X509,
    Specific { cipher: Option<Vec<u8>>, issuer: Option<Vec<u8>>, subject: Option<Vec<u8>> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PasswordExpire {
    Now,
    Default,
    Never,
    Days(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PasswordLock {
    Days(u64),
    Unbounded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Setting {
    Default,
    Value(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoleChoice {
    Default,
    None,
    All,
    AllExcept(Vec<Account>),
    Roles(Vec<Account>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetPassword {
    /// Absent for one's own.
    pub user: Option<Account>,
    pub password: AuthSecret,
    pub replace: Option<Vec<u8>>,
    pub retain: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Grant {
    Privileges {
        privileges: Vec<Privilege>,
        on: PrivilegeLevel,
        to: Vec<Account>,
        with_grant_option: bool,
        /// `AS user WITH ROLE …`
        as_user: Option<(Account, Option<RoleChoice>)>,
    },
    Roles { roles: Vec<Account>, to: Vec<Account>, with_admin_option: bool },
    Proxy { on: Account, to: Vec<Account>, with_grant_option: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Revoke {
    pub if_exists: bool,
    pub ignore_unknown_user: bool,
    pub from: Vec<Account>,
    pub what: RevokeWhat,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RevokeWhat {
    Privileges { privileges: Vec<Privilege>, on: PrivilegeLevel },
    /// `REVOKE ALL PRIVILEGES, GRANT OPTION FROM …`
    Everything,
    Roles(Vec<Account>),
    Proxy(Account),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Privilege {
    pub kind: PrivilegeKind,
    /// `SELECT (a, b)`
    pub columns: Vec<Ident>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PrivilegeKind {
    All,
    /// One of the manual's static privileges, upper case: `SELECT`, `CREATE TEMPORARY TABLES`.
    Static(&'static str),
    /// Any other name, upper case: `BACKUP_ADMIN`.
    Dynamic(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrivilegeLevel {
    /// `*.*`
    Global,
    /// `*`
    CurrentDatabase,
    /// `db.*`, where `%` and `_` are wild unless escaped.
    Database(Ident),
    Table(ObjectName),
    Routine(RoutineKind, ObjectName),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Isolation {
    ReadUncommitted,
    ReadCommitted,
    RepeatableRead,
    Serializable,
}

/// `AND [NO] CHAIN`, `[NO] RELEASE`; absent for the session's `completion_type`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Completion {
    pub chain: Option<bool>,
    pub release: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Xa {
    Start { xid: Xid, join: Option<XaJoin> },
    End { xid: Xid, suspend: Option<XaSuspend> },
    Prepare(Xid),
    Commit { xid: Xid, one_phase: bool },
    Rollback(Xid),
    Recover { convert_xid: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XaJoin {
    Join,
    Resume,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum XaSuspend {
    Suspend,
    SuspendForMigrate,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Xid {
    /// At most 64 bytes, like `branch`.
    pub global: Vec<u8>,
    pub branch: Vec<u8>,
    /// 1 when not written.
    pub format: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableLock {
    pub table: ObjectName,
    pub alias: Option<Ident>,
    pub kind: TableLockKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TableLockKind {
    Read,
    ReadLocal,
    Write,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    Global,
    Session,
    Persist,
    PersistOnly,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SetItem {
    /// `@name = expr`
    UserVar { name: Ident, value: Expr },
    /// A system variable, or in a stored program its own variable or a trigger's `NEW.column` (`base`
    /// is `NEW`), when it has no `scope`. `None` is DEFAULT. A bare word is a string: `SET a = on`.
    Variable { scope: Option<Scope>, base: Option<Ident>, name: Ident, value: Option<Expr> },
    /// `NAMES charset COLLATE collation`; no charset is DEFAULT.
    Names { charset: Option<Ident>, collate: Option<Ident> },
    /// `CHARACTER SET charset`; none is DEFAULT.
    Charset(Option<Ident>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrepareSource {
    Text(Vec<u8>),
    UserVar(Ident),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Explain {
    pub analyze: bool,
    pub format: Option<ExplainFormat>,
    /// `INTO @var`
    pub into: Option<Ident>,
    /// `FOR SCHEMA name`
    pub schema: Option<Ident>,
    pub what: ExplainWhat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExplainFormat {
    Traditional,
    Json,
    Tree,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ExplainWhat {
    /// A query, INSERT, REPLACE, UPDATE or DELETE.
    Statement(Box<Statement>),
    Connection(u64),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescribeColumn {
    Name(Ident),
    Pattern(Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    Databases(Option<ShowFilter>),
    Tables { extended: bool, full: bool, schema: Option<Ident>, filter: Option<ShowFilter> },
    /// SHOW COLUMNS and SHOW FIELDS.
    Columns { extended: bool, full: bool, table: ObjectName, filter: Option<ShowFilter> },
    /// SHOW INDEX, INDEXES and KEYS.
    Index { extended: bool, table: ObjectName, filter: Option<Expr> },
    TableStatus { schema: Option<Ident>, filter: Option<ShowFilter> },
    OpenTables { schema: Option<Ident>, filter: Option<ShowFilter> },
    Triggers { full: bool, schema: Option<Ident>, filter: Option<ShowFilter> },
    Events { schema: Option<Ident>, filter: Option<ShowFilter> },
    RoutineStatus { kind: RoutineKind, filter: Option<ShowFilter> },
    RoutineCode { kind: RoutineKind, name: ObjectName },

    CreateDatabase { if_not_exists: bool, name: Ident },
    CreateTable(ObjectName),
    CreateView(ObjectName),
    CreateTrigger(ObjectName),
    CreateRoutine { kind: RoutineKind, name: ObjectName },
    CreateEvent(ObjectName),
    CreateUser(Account),

    Variables { scope: Option<Scope>, filter: Option<ShowFilter> },
    Status { scope: Option<Scope>, filter: Option<ShowFilter> },
    Charsets(Option<ShowFilter>),
    Collations(Option<ShowFilter>),
    Engines,
    /// `SHOW ENGINE name …`; ALL is no name.
    Engine { name: Option<Ident>, what: EngineReport },
    Plugins,
    Privileges,
    ProcessList { full: bool },
    Grants { user: Option<Account>, using: Vec<Account> },
    Warnings(Option<Limit>),
    Errors(Option<Limit>),
    /// `SHOW COUNT(*) WARNINGS`
    CountWarnings,
    CountErrors,
    Profiles,
    Profile { types: Vec<ProfileType>, query: Option<u64>, limit: Option<Limit> },

    BinaryLogs,
    BinaryLogStatus,
    BinlogEvents { relay: bool, file: Option<Vec<u8>>, position: Option<u64>, limit: Option<Limit>, channel: Option<Vec<u8>> },
    Replicas,
    ReplicaStatus { channel: Option<Vec<u8>> },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShowFilter {
    Like(Vec<u8>),
    Where(Expr),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EngineReport {
    Status,
    Mutex,
    Logs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProfileType {
    All,
    BlockIo,
    ContextSwitches,
    Cpu,
    Ipc,
    Memory,
    PageFaults,
    Source,
    Swaps,
}

/// ANALYZE, OPTIMIZE, CHECK, REPAIR and CHECKSUM TABLE.
#[derive(Clone, Debug, PartialEq)]
pub struct TableMaintenance {
    pub task: MaintenanceTask,
    /// `NO_WRITE_TO_BINLOG`, `LOCAL`
    pub local: bool,
    pub tables: Vec<ObjectName>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MaintenanceTask {
    Analyze,
    /// `ANALYZE TABLE t UPDATE HISTOGRAM ON a, b …`
    UpdateHistogram {
        columns: Vec<Ident>,
        buckets: Option<u64>,
        /// `MANUAL UPDATE` and `AUTO UPDATE`.
        auto_update: Option<bool>,
        /// `USING DATA '…'`
        data: Option<Vec<u8>>,
    },
    DropHistogram { columns: Vec<Ident> },
    Optimize,
    Check(Vec<CheckOptionKind>),
    Repair { quick: bool, extended: bool, use_frm: bool },
    Checksum { quick: bool, extended: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CheckOptionKind {
    ForUpgrade,
    Quick,
    Fast,
    Medium,
    Extended,
    Changed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Flush {
    /// `FLUSH TABLES a, b`; empty for all.
    Tables { tables: Vec<ObjectName>, lock: Option<FlushLock> },
    Privileges,
    Status,
    UserResources,
    OptimizerCosts,
    /// `FLUSH ERROR LOGS` and the like, by the kind of log; `None` for `FLUSH LOGS`.
    Logs(Option<&'static str>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FlushLock {
    ReadLock,
    ForExport,
}
