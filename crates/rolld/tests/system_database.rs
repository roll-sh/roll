//! What goes on while the system database doesn't answer for a while. Needs a Postgres 18 that nobody minds
//! (`ROLL_CODE_TEST_DATABASE`, as the catalogs' tests on Postgres; `pnpm test:code --docker` runs this too): the test makes a
//! database of its own there.

mod common;

use serde_json::json;
use std::process::Command;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const ADMIN: &str = "rlt_op_system_database_test_0123456789";

/// The Postgres at `to`, by another address. While `quiet` it says nothing: connections stay open, and new ones are taken.
async fn between(to: String, quiet: watch::Receiver<bool>) -> u16 {
    async fn pass(mut from: impl AsyncReadExt + Unpin, mut to: impl AsyncWriteExt + Unpin, mut quiet: watch::Receiver<bool>) {
        let mut some = vec![0; 32 << 10];
        while let Ok(n @ 1..) = from.read(&mut some).await {
            if quiet.wait_for(|q| !*q).await.is_err() || to.write_all(&some[..n]).await.is_err() {
                return;
            }
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (to, mut quiet) = (to.clone(), quiet.clone());
            tokio::spawn(async move {
                if quiet.wait_for(|q| !*q).await.is_err() {
                    return;
                }
                let Ok(server) = TcpStream::connect(to).await else { return };
                let ((cr, cw), (sr, sw)) = (client.into_split(), server.into_split());
                tokio::select! {
                    _ = pass(cr, sw, quiet.clone()) => {}
                    _ = pass(sr, cw, quiet) => {}
                }
            });
        }
    });
    port
}

struct Ends(std::process::Child);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Every new connection is taken and answered meanwhile, whatever else waits for the database: requests, and what a node does by
/// itself (here a stream's records are due to be filed). And afterwards all is as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs ROLL_CODE_TEST_DATABASE"]
async fn a_node_answers_while_the_system_database_doesnt() {
    let url = std::env::var("ROLL_CODE_TEST_DATABASE").expect("ROLL_CODE_TEST_DATABASE");
    let (db, driver) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(driver);
    let name = format!("roll_quiet_{}", std::process::id());
    db.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    let mut direct = url::Url::parse(&url).unwrap();
    let (quiet, heard) = watch::channel(false);
    let port = between(format!("{}:{}", direct.host_str().unwrap(), direct.port().unwrap_or(5432)), heard).await;
    direct.set_host(Some("127.0.0.1")).unwrap();
    direct.set_port(Some(port)).unwrap();
    direct.set_path(&name);

    let http = reqwest::Client::new();
    // The object storage of a node that is one of several: another rolld's.
    let homes = tempfile::tempdir().unwrap();
    let start = async |name: &str, products: &str, env: &[(&str, &str)]| {
        let home = homes.path().join(name);
        std::fs::create_dir_all(&home).unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
        cmd.env_clear().env("PATH", &home).env("ROLL_HOME", &home).env("RUST_LOG", "info").env("ROLL_PRODUCTS", products).env("ROLL_ADMIN_TOKEN", ADMIN);
        cmd.envs(env.iter().copied());
        let started = common::on_any_port(&mut cmd, common::LISTENERS, &home);
        let mut rolld = Ends(cmd.spawn().expect("rolld starts"));
        let addrs = started.addrs(&mut rolld.0).await;
        (rolld, started, addrs)
    };
    let (id, secret) = ("systemdatabasetest", ADMIN);
    let (_storage, _, addrs) = start("storage", "storage", &[("ROLL_S3_ACCESS_KEY", id), ("ROLL_S3_SECRET_KEY", secret)]).await;
    let made = http.post(format!("{}/v1/storage/buckets", addrs.url("api"))).bearer_auth(ADMIN).json(&json!({ "name": "roll-data" })).send().await.unwrap();
    assert!(made.status().is_success(), "{}", made.text().await.unwrap());
    let s3 = addrs.url("s3");

    // As a node of the fleet: two threads for all requests, and what the streams' catalog holds is in the system database.
    let env = [
        ("TOKIO_WORKER_THREADS", "2"),
        ("ROLL_SYSTEM_DB_CONNECTIONS", "7"),
        ("ROLL_SYSTEM_DATABASE", direct.as_str()),
        ("ROLL_CLUSTER_SECRET", "0123456789abcdef0123456789abcdef0123456789abcdef"),
        ("ROLL_SECRET_KEY", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
        ("ROLL_NODE_ID", "one"),
        ("ROLL_ADVERTISE_URL", "http://127.0.0.1:1"),
        ("ROLL_S3_BUCKET", "roll-data"),
        ("ROLL_S3_ENDPOINT", &s3),
        ("AWS_ACCESS_KEY_ID", id),
        ("AWS_SECRET_ACCESS_KEY", secret),
        ("AWS_REGION", "us-east-1"),
    ];
    let (rolld, started, addrs) = start("node", "code,streams", &env).await;
    let api = addrs.url("api");

    let post = async |path: &str, body: serde_json::Value| {
        let r = http.post(format!("{api}{path}")).bearer_auth(ADMIN).json(&body).send().await.unwrap();
        assert!(r.status().is_success(), "{path}: {} {}", r.status(), started.tail());
        r.json::<serde_json::Value>().await.unwrap()
    };
    let stream = post("/v1/streams", json!({ "name": "s" })).await["id"].as_str().unwrap().to_string();
    post(&format!("/v1/streams/{stream}/topics"), json!({ "name": "t", "partitions": 1 })).await;
    // Filed ten seconds from now.
    post(&format!("/v1/streams/{stream}/topics/t/records"), json!({ "value": 1 })).await;
    tokio::time::sleep(Duration::from_secs(8)).await;

    quiet.send(true).unwrap();
    let waiting: Vec<_> = (0..4).map(|_| tokio::spawn(http.get(format!("{api}/v1/code/owners")).bearer_auth(ADMIN).send())).collect();
    let (each_new, began) = (reqwest::Client::builder().pool_max_idle_per_host(0).timeout(Duration::from_secs(2)).build().unwrap(), Instant::now());
    let mut unanswered = vec![];
    while began.elapsed() < Duration::from_secs(16) {
        let at = began.elapsed();
        if each_new.get(format!("{api}/v1/info")).send().await.is_err() {
            unanswered.push(at);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let token = format!("rlc_{}", "0".repeat(48));
    // By now nobody waits for it any more, and who asks for what is in it is to ask again: also a login, which nobody can tell to be
    // wrong (git would forget it). (Every ten seconds one call goes through all the same and waits. That may be one of these, not two.)
    let mut one_waited = false;
    for ask in [
        each_new.get(format!("{api}/v1/code/owners")).bearer_auth(ADMIN),
        each_new.get(format!("{api}/v1/code/owners")).bearer_auth(&token),
        each_new.get(format!("{api}/git/acme/app.git/info/refs?service=git-upload-pack")).basic_auth("ada", Some(&token)),
    ] {
        let r = match ask.try_clone().unwrap().send().await {
            Err(e) if e.is_timeout() && !std::mem::replace(&mut one_waited, true) => ask.send().await.unwrap(),
            r => r.unwrap(),
        };
        let (status, again) = (r.status(), r.headers().contains_key("retry-after"));
        assert!(status == 503 && again, "{status} {}\n{}", r.text().await.unwrap(), started.tail());
    }
    quiet.send(false).unwrap();
    assert!(unanswered.is_empty(), "nobody answered at {unanswered:.1?}\n{}", started.tail());

    // (Those that waited may have been told to try again.)
    for r in waiting {
        let _ = r.await.unwrap();
    }
    let began = Instant::now();
    while !http.get(format!("{api}/v1/code/owners")).bearer_auth(ADMIN).send().await.is_ok_and(|r| r.status().is_success()) {
        assert!(began.elapsed() < Duration::from_secs(30), "{}", started.tail());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    drop(rolld);
    db.batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)")).await.unwrap();
}
