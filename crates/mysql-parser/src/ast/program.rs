//! The statements of a stored program's body. The parser checks what the server's does: labels exist,
//! declarations come first and in order, RETURN is in a function.

use super::*;

#[derive(Clone, Debug, PartialEq)]
pub enum ProgramStatement {
    Block(Block),
    If { branches: Vec<(Expr, Vec<Statement>)>, otherwise: Option<Vec<Statement>> },
    /// No branch and no ELSE: the server's error 1339 at run time.
    Case { operand: Option<Expr>, branches: Vec<(Expr, Vec<Statement>)>, otherwise: Option<Vec<Statement>> },
    Loop { label: Option<Ident>, body: Vec<Statement> },
    While { label: Option<Ident>, condition: Expr, body: Vec<Statement> },
    Repeat { label: Option<Ident>, body: Vec<Statement>, until: Expr },
    Leave(Ident),
    Iterate(Ident),
    Return(Expr),
    Open(Ident),
    Fetch { cursor: Ident, into: Vec<Ident> },
    Close(Ident),
}

/// `BEGIN … END`, with its declarations by kind: the server wants them in this order.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub label: Option<Ident>,
    pub variables: Vec<DeclareVariables>,
    pub conditions: Vec<(Ident, ConditionValue)>,
    pub cursors: Vec<DeclareCursor>,
    pub handlers: Vec<DeclareHandler>,
    pub body: Vec<Statement>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeclareVariables {
    pub names: Vec<Ident>,
    pub ty: DataType,
    pub default: Option<Expr>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeclareCursor {
    pub name: Ident,
    pub query: Box<Query>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeclareHandler {
    /// EXIT; without it, CONTINUE.
    pub exit: bool,
    pub conditions: Vec<ConditionValue>,
    pub body: Statement,
}

/// What a handler, a condition or SIGNAL names.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConditionValue {
    ErrorCode(u32),
    SqlState([u8; 5]),
    Named(Ident),
    SqlWarning,
    NotFound,
    SqlException,
}

/// What `SIGNAL … SET` sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignalItem {
    ClassOrigin,
    SubclassOrigin,
    ConstraintCatalog,
    ConstraintSchema,
    ConstraintName,
    CatalogName,
    SchemaName,
    TableName,
    ColumnName,
    CursorName,
    MessageText,
    MysqlErrno,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GetDiagnostics {
    /// STACKED; without it, CURRENT.
    pub stacked: bool,
    pub what: DiagnosticsItems,
}

#[derive(Clone, Debug, PartialEq)]
pub enum DiagnosticsItems {
    Statement(Vec<(IntoVar, StatementItem)>),
    Condition { number: Expr, items: Vec<(IntoVar, ConditionItem)> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatementItem {
    Number,
    RowCount,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConditionItem {
    Signal(SignalItem),
    ReturnedSqlState,
}
