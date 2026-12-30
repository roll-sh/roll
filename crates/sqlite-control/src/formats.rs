//! What nodes of two releases share is as it was (docs/databases/README.md, "What a release may write").

use crate::tokens::{SCHEMA, hash};
use kept_formats::{COLUMNS, kept};

#[test]
fn the_tokens_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_sqlite(&dir.path().join("c.db"), Default::default()).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    kept(env!("CARGO_MANIFEST_DIR"), "columns").columns(&db.query(COLUMNS, code_sql::params![], |r| r.get::<_, String>(0)).unwrap());
}

/// What is stored of a token: made otherwise, nobody's would be known any more.
#[test]
fn a_tokens_hash() {
    kept(env!("CARGO_MANIFEST_DIR"), "token").same(1, hash("a token").as_bytes());
}
