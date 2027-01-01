//! What `/v1/mysql`'s `query` answers (docs/mysql/http-api.md).

use serde::Serialize;
use serde_json::json;
use tenant_control::Error;
pub use tenant_control::sql::{Params, Query, Statement, Value};

#[derive(Debug, Serialize)]
pub struct Column {
    pub name: String,
    /// `bigint unsigned`, `varchar(255)`.
    #[serde(rename = "type")]
    pub kind: String,
}

#[derive(Debug, Serialize)]
pub struct Warning {
    /// `Note`, `Warning` or `Error`.
    pub level: &'static str,
    pub errno: u16,
    pub message: String,
}

#[derive(Debug, Default, Serialize)]
pub struct Rows {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Value>>,
    /// There were more rows than an answer holds.
    pub truncated: bool,
    pub rows_read: i64,
    pub rows_written: i64,
    pub affected_rows: i64,
    pub last_insert_id: Option<String>,
    pub warnings: Vec<Warning>,
}

#[derive(Debug, Serialize)]
pub struct Answer {
    pub results: Vec<Rows>,
    pub ms: f64,
    /// It only read, and no function it called wrote anything: asked again it's the same.
    #[serde(skip)]
    pub changed_nothing: bool,
}

/// MySQL refused statement `n`.
pub fn refused(message: impl Into<String>, errno: u16, sqlstate: &str, n: usize) -> Error {
    // (It may repeat what was sent, and nobody counts what an answer like this holds.)
    let mut message = message.into();
    message.truncate(message.floor_char_boundary(1024));
    message.shrink_to_fit();
    Error::Sql { message, extra: json!({ "errno": errno, "sqlstate": sqlstate, "statement": n }) }
}
