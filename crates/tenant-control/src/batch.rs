//! Statements about many databases at once. A node writes what its databases did once a minute, and has few connections to
//! the catalog: so none of that takes a statement for each of them, nor holds a connection for long.

use code_sql::{Backend, Conn, Db, Isolation, Value};

/// The most databases that one transaction is about.
pub(crate) const PART: usize = 512;

/// These, as the one value that [`each`] and [`table`] read: a statement's text is the same for however many. (A connection
/// keeps each text that it ever ran prepared.)
pub(crate) fn json<T: serde::Serialize>(of: &[T]) -> Value {
    Value::Text(serde_json::to_string(of).unwrap_or_else(|e| unreachable!("text and numbers: {e}")))
}

/// What goes into the parentheses of `id IN ()`, of the statement's value `n`.
pub(crate) fn each(on: Backend, n: usize) -> String {
    match on {
        Backend::Postgres => format!("SELECT json_array_elements_text(CAST(CAST(?{n} AS TEXT) AS json))"),
        Backend::Sqlite => format!("SELECT value FROM json_each(?{n})"),
    }
}

/// `WITH n (…) AS (…)`: the statement's first value, rows of an id and numbers, which have these names.
pub(crate) fn table(on: Backend, numbers: &[&str]) -> String {
    let (row, from) = match on {
        Backend::Postgres => ("r.v", "json_array_elements(CAST(CAST(?1 AS TEXT) AS json)) AS r (v)"),
        Backend::Sqlite => ("value", "json_each(?1)"),
    };
    let of: Vec<_> = (1..=numbers.len()).map(|i| format!("CAST({row} ->> {i} AS BIGINT)")).collect();
    format!("WITH n (id, {}) AS (SELECT {row} ->> 0, {} FROM {from})", numbers.join(", "), of.join(", "))
}

/// A transaction in which each statement sees what was committed before it. With a serializable one a statement about so many
/// rows, which may read a whole table for them, would be in the way of every other node's.
pub(crate) fn write<T>(db: &Db, f: impl FnMut(&Conn<'_>) -> code_sql::Result<T>) -> code_sql::Result<T> {
    db.write_with(Isolation::ReadCommitted, f)
}

/// Those of these databases that the catalog has, the transaction's own until it ends. Whoever changes what is counted of a
/// database takes it so first, several in the order of their ids: two nodes that have some in common wait for each other,
/// never in a circle, and each sees what the other wrote. So [`write`] is enough.
///
/// Answers each one's id and tenant. Those that have one of these `tenants` are among them.
pub(crate) fn lock(c: &Conn<'_>, ids: &[&str], tenants: &[&str]) -> code_sql::Result<Vec<(String, String)>> {
    // (SQLite has one writer.)
    let lock = if c.backend() == Backend::Postgres { "FOR UPDATE" } else { "" };
    let (of, theirs) = (each(c.backend(), 1), each(c.backend(), 2));
    c.query(
        &format!("SELECT id, tenant FROM databases WHERE id IN ({of} UNION SELECT d.id FROM databases d WHERE d.tenant IN ({theirs})) ORDER BY id {lock}"),
        [json(ids), json(tenants)],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}
