//! What nodes of two releases share is as it was (docs/databases/README.md, "What a release may write").

use crate::users::{Login, SCHEMA, verifier};
use kept_formats::{COLUMNS, Kept, kept};

fn of(name: &str) -> Kept {
    kept(env!("CARGO_MANIFEST_DIR"), name)
}

#[test]
fn the_logins_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_sqlite(&dir.path().join("c.db"), Default::default()).unwrap();
    db.ensure_schema(SCHEMA).unwrap();
    of("columns").columns(&db.query(COLUMNS, code_sql::params![], |r| r.get::<_, String>(0)).unwrap());
}

/// What is stored of a password: made otherwise, nobody's would be right any more.
#[test]
fn a_passwords_verifier() {
    of("password").same(1, verifier("a password").as_bytes());
}

/// One node tells the others whom to throw out.
#[test]
fn whom_to_throw_out() {
    let login = Login { db: "my-1".into(), user: "app".into(), account: 5 };
    of("end-user").same(1, format!("{}\n{}", crate::api::END_USER, serde_json::to_string(&login).unwrap()).as_bytes());
    for (_, text) in of("end-user").all() {
        let text = String::from_utf8(text).unwrap();
        assert_eq!(serde_json::from_str::<Login>(text.lines().last().unwrap()).unwrap(), login);
    }
}
