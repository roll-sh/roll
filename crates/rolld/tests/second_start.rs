//! A start on a finished schema makes nothing, and waits for nobody who writes. Needs a Postgres 18 that nobody minds
//! (`ROLL_CODE_TEST_DATABASE`; `pnpm test:code --docker` runs this too): the test makes a database of its own there.

mod common;

use std::process::{Child, Command};

struct Ends(Child);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Every product starts a second time while a write is open on every table, and anything it would make is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs ROLL_CODE_TEST_DATABASE"]
async fn a_second_start_makes_nothing_and_waits_for_no_writer() {
    let url = std::env::var("ROLL_CODE_TEST_DATABASE").expect("ROLL_CODE_TEST_DATABASE");
    let connect = async |url: &str| {
        let (db, driver) = tokio_postgres::connect(url, tokio_postgres::NoTls).await.unwrap();
        tokio::spawn(driver);
        db
    };
    let name = format!("roll_second_{}", std::process::id());
    let admin = connect(&url).await;
    admin.batch_execute(&format!("CREATE DATABASE {name}")).await.unwrap();
    let mut own = url::Url::parse(&url).unwrap();
    own.set_path(&name);

    let homes = tempfile::tempdir().unwrap();
    let home = homes.path().join("node");
    std::fs::create_dir_all(&home).unwrap();
    // The only program a start finds: roll postgres and roll apps ask Docker what's there, and hear of nothing.
    let docker = home.join("docker");
    std::fs::write(&docker, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&docker, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let start = async || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_rolld"));
        cmd.env_clear().env("PATH", &home).env("ROLL_HOME", &home).env("RUST_LOG", "info").env("ROLL_ADMIN_TOKEN", "rlt_op_second_start_test_0123456789");
        cmd.env("ROLL_PRODUCTS", "postgres,redis,streams,tasks,storage,nosql,queues,code,apps,search,packages,sqlite,mysql");
        cmd.env("ROLL_APPS_NETWORKS", "198.18.0.0/16").env("ROLL_SYSTEM_DATABASE", own.as_str()).env("ROLL_SYSTEM_DB_CONNECTIONS", "7");
        cmd.env("ROLL_SECRET_KEY", "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef");
        cmd.env("ROLL_S3_ACCESS_KEY", "secondstarttest").env("ROLL_S3_SECRET_KEY", "secondstarttestsecondstarttest");
        let started = common::on_any_port(&mut cmd, common::LISTENERS, &home);
        let mut rolld = Ends(cmd.spawn().expect("rolld starts"));
        started.addrs(&mut rolld.0).await;
        rolld
    };
    drop(start().await);

    let db = connect(own.as_str()).await;
    db.batch_execute(
        "CREATE FUNCTION public.nothing_made() RETURNS event_trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION 'a second start: %', tg_tag; END $$;
         CREATE EVENT TRIGGER nothing_made ON ddl_command_start
             WHEN TAG IN ('CREATE TABLE', 'CREATE INDEX', 'ALTER TABLE', 'DROP TABLE', 'CREATE TRIGGER', 'CREATE FUNCTION', 'CREATE EXTENSION')
             EXECUTE FUNCTION public.nothing_made();",
    )
    .await
    .unwrap();
    let tables: String = db
        .query_one("SELECT string_agg(format('%I.%I', schemaname, tablename), ', ') FROM pg_tables WHERE schemaname NOT IN ('pg_catalog', 'information_schema')", &[])
        .await
        .unwrap()
        .get(0);
    assert!(tables.split(", ").count() > 300, "{tables}");
    db.batch_execute(&format!("BEGIN; LOCK TABLE {tables} IN ROW EXCLUSIVE MODE")).await.unwrap();
    let rolld = start().await;
    db.batch_execute("COMMIT").await.unwrap();
    drop(rolld);
    drop(db);
    admin.batch_execute(&format!("DROP DATABASE {name} WITH (FORCE)")).await.unwrap();
}
