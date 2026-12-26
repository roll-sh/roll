//! libSQL's own JavaScript client, over HTTP (protobuf and JSON) and over a WebSocket, and Drizzle on it. Runs where `node` is,
//! with the packages in `ROLL_TEST_LIBSQL` (a directory whose `node_modules` has `@libsql/client` and `drizzle-orm`).

mod common;

sqlite_worker::test_worker!();

#[tokio::test]
async fn the_javascript_client() {
    let Some(dir) = std::env::var_os("ROLL_TEST_LIBSQL") else {
        eprintln!("skipped: ROLL_TEST_LIBSQL isn't set");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    for script in ["client.mjs", "drizzle.mjs"] {
        std::fs::copy(format!("{}/tests/js/{script}", env!("CARGO_MANIFEST_DIR")), dir.join(script)).unwrap();
    }
    // (Each on a node of its own, at once.)
    let run = async |script: &str, scheme: &str| {
        let (_, at) = common::start(|_| {}).await;
        let out = tokio::process::Command::new("node").arg(dir.join(script)).arg(format!("{scheme}://{at}")).arg("full").output().await.unwrap();
        assert!(out.status.success(), "{script} over {scheme}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    };
    tokio::join!(run("client.mjs", "http"), run("client.mjs", "ws"), run("drizzle.mjs", "http"), run("drizzle.mjs", "ws"));
}
