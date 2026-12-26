//! Clients people use: mysql_async, and MySQL's own `mysql`.

use crate::common::*;
use mysql_async::prelude::*;
use mysql_async::{Conn, OptsBuilder, SslOpts};
use mysql_server::tls_acceptor;
use std::net::SocketAddr;
use std::sync::atomic::Ordering::SeqCst;

fn tls() -> (tokio_rustls::TlsAcceptor, String) {
    roll_tls::install(tokio_rustls::rustls::crypto::ring::default_provider);
    let ck = rcgen::generate_simple_self_signed(vec!["*.mysql.localhost".into()]).unwrap();
    (tls_acceptor(ck.cert.pem().as_bytes(), ck.signing_key.serialize_pem().as_bytes()).unwrap(), ck.cert.pem())
}

fn options(addr: SocketAddr, user: &str, password: &str) -> OptsBuilder {
    OptsBuilder::default().ip_or_hostname("127.0.0.1").tcp_port(addr.port()).user(Some(user)).pass(Some(password)).prefer_socket(false)
}

#[tokio::test]
async fn mysql_async_finds_its_database_by_the_server_name() {
    let (acceptor, pem) = tls();
    let s = server(quick(), Some(acceptor)).await;
    let ssl = SslOpts::default().with_root_certs(vec![pem.into_bytes().into()]).with_disable_built_in_roots(true).with_danger_tls_hostname_override(Some("my-1.mysql.localhost"));
    let tls = |o: OptsBuilder| o.ssl_opts(ssl.clone());
    let mut c = Conn::new(tls(options(s.addr, "app", PASSWORD)).db_name(Some("shop"))).await.unwrap();
    let got: (String, String, String, String) = c.query_first("get").await.unwrap().unwrap();
    assert_eq!((got.1.as_str(), got.2.as_str()), ("shop", "app"));
    let rows: Vec<String> = c.query("rows 1000 100").await.unwrap();
    assert!(rows.len() == 1000 && rows[999].starts_with("999x"));
    let row: (String, String) = c.exec_first("echo ?, ?", ("ab", 7)).await.unwrap().unwrap();
    assert_eq!(row, ("ab".into(), "Int(7)".into()));
    let e = c.query_drop("fail").await.unwrap_err();
    assert!(e.to_string().contains("doesn't exist"), "{e}");
    c.ping().await.unwrap();
    until("it sleeps", || s.node.loaded() == 0).await;
    let row: (String, String) = c.exec_first("echo ?, ?", ("cd", 8)).await.unwrap().unwrap();
    assert_eq!(row, ("cd".into(), "Int(8)".into()));
    c.disconnect().await.unwrap();
    // A password people chose is kept as a slow hash, so the client sends it whole, over TLS.
    let mut c = Conn::new(tls(options(s.addr, "person", "a person's password"))).await.unwrap();
    let got: Vec<(String, String, String, String)> = c.query("get").await.unwrap();
    assert_eq!(got[0].2, "person");
    let opened = s.counts.opened.load(SeqCst);
    assert!(Conn::new(tls(options(s.addr, "person", "another password"))).await.is_err());
    assert!(Conn::new(tls(options(s.addr, "app", "wrong"))).await.is_err());
    assert_eq!(s.counts.opened.load(SeqCst), opened);
}

#[tokio::test]
async fn mysql_async_works_compressed_and_without_tls() {
    let s = server(quick(), None).await;
    for compression in [None, Some(mysql_async::Compression::default())] {
        let mut c = Conn::new(options(s.addr, "app.my-1", PASSWORD).compression(compression)).await.unwrap();
        let rows: Vec<String> = c.query("rows 1000 100").await.unwrap();
        assert!(rows.len() == 1000 && rows[999].starts_with("999x"));
        c.disconnect().await.unwrap();
    }
}

/// `ROLL_MYSQL_CLIENT` is the path of MySQL 8.4's `mysql` (on the build machines
/// `~/ref/mysql/bin/mysql`); without it this test has nothing to run.
#[tokio::test(flavor = "multi_thread")]
async fn the_mysql_command_line_client_works() {
    let Ok(mysql) = std::env::var("ROLL_MYSQL_CLIENT") else {
        eprintln!("skipped: ROLL_MYSQL_CLIENT isn't set");
        return;
    };
    let (acceptor, pem) = tls();
    let s = server(quick(), Some(acceptor)).await;
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.crt");
    std::fs::write(&ca, pem).unwrap();
    let port = s.addr.port().to_string();
    let run = async |args: &[&str], password: &str| {
        let out = tokio::process::Command::new(&mysql).args(["--no-defaults", "-h127.0.0.1", "-P", &port, "--batch", "--skip-column-names"]).args(args).env("MYSQL_PWD", password).output().await.unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let ca = format!("--ssl-ca={}", ca.display());
    let sni = ["--ssl-mode=VERIFY_CA", &ca, "--tls-sni-servername=my-1.mysql.localhost"];
    let with = |more: &[&'static str]| -> Vec<String> { sni.iter().map(|s| s.to_string()).chain(more.iter().map(|s| s.to_string())).collect() };
    let cases = [
        (with(&["-uapp", "shop", "-e", "get"]), PASSWORD, "\tshop\tapp\tfalse\n", ""),
        (with(&["-uperson", "-e", "get"]), "a person's password", "\t\tperson\tfalse\n", ""),
        (with(&["-uapp", "--compression-algorithms=zstd", "-e", "select a, b"]), PASSWORD, "a\tb\n", ""),
        (with(&["-uapp", "--compression-algorithms=zlib", "-e", "select a, b"]), PASSWORD, "a\tb\n", ""),
        (with(&["-uapp", "-e", "select 1; fail"]), PASSWORD, "1\n", "ERROR 1146 (42S02) at line 1: Table 'app.nothing' doesn't exist\n"),
        (with(&["-uapp", "-e", "select 1"]), "wrong", "", "ERROR 1045 (28000): Access denied for user 'app'@'127.0.0.1' (using password: YES)\n"),
        // Without TLS: the fast path tells nobody the password, and the full one uses the server's key.
        (["-uapp.my-1", "--ssl-mode=DISABLED", "-e", "select 7"].map(String::from).to_vec(), PASSWORD, "7\n", ""),
        (["-uperson.my-1", "--ssl-mode=DISABLED", "--get-server-public-key", "-e", "select 7"].map(String::from).to_vec(), "a person's password", "7\n", ""),
        (["-uperson.my-1", "--ssl-mode=DISABLED", "--get-server-public-key", "-e", "select 7"].map(String::from).to_vec(), "not it", "", "ERROR 1045 (28000): Access denied for user 'person'@'127.0.0.1' (using password: YES)\n"),
    ];
    for (args, password, out, err) in cases {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        assert_eq!(run(&refs, password).await, (out.to_string(), err.to_string()), "{args:?}");
    }
}
