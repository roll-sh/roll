//! What applications connect with: libSQL's own JavaScript client over HTTP and over a WebSocket, Drizzle and Prisma on it, libSQL's
//! Go client, and two of Python's. Each needs something that a machine may not have, and is skipped without it: `scripts/test-databases.sh`
//! (`pnpm test:sqlite`) gets all of it.

mod common;

use std::path::PathBuf;

sqlite_worker::test_worker!();

async fn run(program: PathBuf, args: &[&str], scheme: &str) {
    let (_, at) = common::start(|_| {}).await;
    let out = tokio::process::Command::new(&program).args(args).arg(format!("{scheme}://{at}")).arg("full").output().await.unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    println!("{} {args:?} over {scheme}: {said}", program.display());
    assert!(out.status.success(), "{} {args:?} over {scheme}: {said}", program.display());
}

/// Where something is, if this machine has it.
fn there(variable: &str) -> Option<PathBuf> {
    let path = std::env::var_os(variable).map(PathBuf::from);
    if path.is_none() {
        eprintln!("skipped: {variable} isn't set");
    }
    path
}

/// `ROLL_TEST_LIBSQL`: a directory whose `node_modules` has `@libsql/client` and `drizzle-orm`.
#[tokio::test]
async fn the_javascript_client() {
    let Some(dir) = there("ROLL_TEST_LIBSQL") else { return };
    for script in ["client.mjs", "drizzle.mjs"] {
        std::fs::copy(format!("{}/tests/js/{script}", env!("CARGO_MANIFEST_DIR")), dir.join(script)).unwrap();
    }
    let (client, drizzle) = (dir.join("client.mjs"), dir.join("drizzle.mjs"));
    let (client, drizzle) = ([client.to_str().unwrap()], [drizzle.to_str().unwrap()]);
    // (Each on a node of its own, at once.)
    tokio::join!(run("node".into(), &client, "http"), run("node".into(), &client, "ws"), run("node".into(), &drizzle, "http"), run("node".into(), &drizzle, "ws"));
}

/// `ROLL_TEST_PRISMA`: a copy of `tests/js/prisma` with its packages, Prisma's generated client and the schema as SQL.
#[tokio::test]
async fn prisma() {
    let Some(dir) = there("ROLL_TEST_PRISMA") else { return };
    run("node".into(), &[dir.join("run.mjs").to_str().unwrap()], "http").await;
}

/// `ROLL_TEST_GO`: the program that `tests/go` builds.
#[tokio::test]
async fn the_go_client() {
    let Some(program) = there("ROLL_TEST_GO") else { return };
    run(program, &[], "http").await;
}

/// `ROLL_TEST_PYTHON`: a Python that has `libsql` and `turso_serverless`.
#[tokio::test]
async fn the_python_clients() {
    let Some(python) = there("ROLL_TEST_PYTHON") else { return };
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/python/client.py");
    let (libsql, turso) = ([script, "libsql"], [script, "turso_serverless"]);
    tokio::join!(run(python.clone(), &libsql, "http"), run(python, &turso, "http"));
}
