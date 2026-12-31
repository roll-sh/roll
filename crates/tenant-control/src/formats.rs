//! What nodes of two releases share is as it was (docs/databases/README.md, "What a release may write").

use crate::{Catalog, Product};
use kept_formats::{COLUMNS, kept};

#[test]
fn the_catalogs_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_sqlite(&dir.path().join("c.db"), Default::default()).unwrap();
    Catalog::open(db.clone(), Product { name: "mysql", id_prefix: "my-" }).unwrap();
    kept(env!("CARGO_MANIFEST_DIR"), "columns").columns(&db.query(COLUMNS, code_sql::params![], |r| r.get::<_, String>(0)).unwrap());
}

/// Whose a database is, in a cluster.
#[test]
fn a_lease() {
    kept(env!("CARGO_MANIFEST_DIR"), "lease").same(1, crate::lease_key(Product { name: "mysql", id_prefix: "my-" }, "my-1").as_bytes());
}
