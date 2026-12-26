//! libSQL's own JavaScript client, over HTTP (protobuf and JSON) and over a WebSocket. Runs where `node` is, with the client in
//! `ROLL_TEST_LIBSQL` (a directory whose `node_modules` has `@libsql/client`; `pnpm test:sqlite` makes one).

mod common;

sqlite_worker::test_worker!();

#[tokio::test]
async fn the_javascript_client() {
    let Some(dir) = std::env::var_os("ROLL_TEST_LIBSQL") else {
        eprintln!("skipped: ROLL_TEST_LIBSQL isn't set");
        return;
    };
    let script = std::path::Path::new(&dir).join("roll-client.mjs");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/js/client.mjs"), &script).unwrap();
    // (Each on a node of its own, at once.)
    let run = async |scheme: &str| {
        let (_, at) = common::start(|_| {}).await;
        let out = tokio::process::Command::new("node").arg(&script).arg(format!("{scheme}://{at}")).arg("full").output().await.unwrap();
        assert!(out.status.success(), "{scheme}: {}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    };
    tokio::join!(run("http"), run("ws"));
}
