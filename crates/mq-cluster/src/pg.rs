//! Metadata store on Postgres: the system database every product shares (`ROLL_SYSTEM_DATABASE`),
//! in its own schema, `mq`. Writes are serialised through a single version row, so the change log
//! is gap-free and every node can follow it in order.
//!
//! TLS follows the URL's `sslmode` as [`code_sql::pg_config`] reads it: `disable` never, `prefer`
//! (the default) when the server offers it, `require`, `verify-ca` and `verify-full` always.
//! Certificates are always verified, against the system roots plus the CA bundle given to
//! [`PgMeta::connect_with`] (RDS needs its own bundle) and the URL's `sslrootcert`. A lost
//! connection (a Postgres restart, a Multi-AZ failover) is re-established on the next call, and one
//! that doesn't answer any more is given up.
//!
//! Every write notifies `mq_meta_changed` in its transaction, and the connection listens on it, so
//! followers read the change log when something changed ([`MetaStore::changed`]) rather than
//! polling the version row: ten reads a second per node were most of an idle system database's
//! work.

use anyhow::Context;
use async_trait::async_trait;
use mq_core::meta::{Change, MetaStore, Of, Wrote};
use serde_json::Value;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, watch};
use tokio_postgres::{AsyncMessage, Client, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;
use tracing::{info, warn};

pub struct PgMeta {
    client: Mutex<Client>,
    /// It didn't answer in time.
    hangs: AtomicBool,
    /// Bumped on every `mq_meta_changed` notification and whenever the connection is re-opened
    /// (notifications sent while it was down are lost).
    changed: watch::Sender<u64>,
    config: tokio_postgres::Config,
    tls: Option<MakeRustlsConnect>,
    url: String,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mq.mq_meta (kind TEXT NOT NULL, key TEXT NOT NULL, value JSONB NOT NULL, version BIGINT NOT NULL, PRIMARY KEY (kind, key));
CREATE INDEX IF NOT EXISTS mq_meta_vhost ON mq.mq_meta (kind, split_part(key, E'\\x1f', 1));
CREATE TABLE IF NOT EXISTS mq.mq_meta_log (version BIGINT PRIMARY KEY, kind TEXT NOT NULL, key TEXT NOT NULL, value JSONB);
CREATE INDEX IF NOT EXISTS mq_meta_log_key ON mq.mq_meta_log (kind, key);
CREATE TABLE IF NOT EXISTS mq.mq_meta_version (id INT PRIMARY KEY CHECK (id = 1), version BIGINT NOT NULL);
INSERT INTO mq.mq_meta_version (id, version) VALUES (1, 0) ON CONFLICT DO NOTHING;
DELETE FROM mq.mq_meta WHERE kind IN ('mq_node', 'mq_owner')
";

/// Once: the tables of a metadata database from before the system database (in `public`) move
/// into the schema. Membership and queue ownership were rows here then (`mq_node`, `mq_owner`);
/// they're roll-cluster's now, and the schema's last statement drops them.
const MIGRATE: &str = "DO $$ BEGIN
  IF to_regclass('mq.mq_meta') IS NULL AND to_regclass('public.mq_meta') IS NOT NULL THEN
    ALTER TABLE public.mq_meta SET SCHEMA mq;
    ALTER TABLE public.mq_meta_log SET SCHEMA mq;
    ALTER TABLE public.mq_meta_version SET SCHEMA mq;
  END IF;
END $$";

impl PgMeta {
    /// Connect (e.g. `postgres://user:pass@host:5432/db`) and create the tables if needed.
    pub async fn connect(url: &str) -> anyhow::Result<Arc<Self>> {
        Self::connect_with(url, None).await
    }

    /// [`PgMeta::connect`], also trusting the CA certificates in `ca` (PEM).
    pub async fn connect_with(url: &str, ca: Option<&Path>) -> anyhow::Result<Arc<Self>> {
        let (config, tls) = code_sql::pg_config(url, ca)?;
        let (changed, _) = watch::channel(0);
        let client = open(&config, tls.as_ref(), &changed).await?;
        // Nodes starting together would race their `IF NOT EXISTS` statements (Postgres fails the
        // loser on a catalog unique index): they take turns on a session advisory lock. Writers
        // never take it, so it can't deadlock with them.
        client.batch_execute(&format!("SELECT pg_advisory_lock({SCHEMA_LOCK})")).await?;
        let created = create_schema(&client).await;
        client.batch_execute(&format!("SELECT pg_advisory_unlock({SCHEMA_LOCK})")).await?;
        created?;
        limits(&client).await?;
        Ok(Arc::new(PgMeta { client: Mutex::new(client), hangs: AtomicBool::new(false), changed, config, tls, url: redact(url) }))
    }

    /// The connection, re-established if it was lost.
    async fn client(&self) -> anyhow::Result<MutexGuard<'_, Client>> {
        let mut c = self.client.lock().await;
        if c.is_closed() || self.hangs.load(Ordering::Acquire) {
            let opened = async {
                let c = open(&self.config, self.tls.as_ref(), &self.changed).await?;
                limits(&c).await?;
                anyhow::Ok(c)
            };
            *c = tokio::time::timeout(ANSWERS_WITHIN, opened).await.context("connecting to the metadata store took too long")??;
            self.hangs.store(false, Ordering::Release);
            self.changed.send_modify(|n| *n = n.wrapping_add(1));
            info!(url = %self.url, "metadata connection re-established");
        }
        Ok(c)
    }

    /// What was asked, while the caller holds the connection. No answer in time: the connection may
    /// have died without a word, and the next one to ask opens another.
    async fn answer<T, E: Into<anyhow::Error>>(&self, within: Duration, asked: impl Future<Output = Result<T, E>>) -> anyhow::Result<T> {
        match tokio::time::timeout(within, asked).await {
            Ok(r) => r.map_err(Into::into),
            Err(_) => {
                self.hangs.store(true, Ordering::Release);
                anyhow::bail!("the metadata store didn't answer within {} s", within.as_secs())
            }
        }
    }

    async fn write(&self, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Option<i64>> {
        let mut c = self.client().await?;
        Ok(match self.answer(WORKS_WITHIN, Self::write_on(&mut c, None, kind, key, value, expected)).await? {
            Wrote::At(v) => Some(v),
            Wrote::Not | Wrote::Another => None,
        })
    }

    async fn delete_queue_on(c: &mut Client, vhost: &str, name: &str, version: i64) -> anyhow::Result<bool> {
        let row = mq_core::meta::key(&[vhost, name]);
        let tx = c.transaction().await?;
        let v: i64 = tx.query_one("UPDATE mq.mq_meta_version SET version = version + 1 WHERE id = 1 RETURNING version", &[]).await?.get(0);
        let cur: Option<i64> = tx.query_opt("SELECT version FROM mq.mq_meta WHERE kind = 'queue' AND key = $1", &[&row]).await?.map(|r| r.get(0));
        if cur != Some(version) {
            tx.rollback().await?;
            return Ok(false);
        }
        // Each row's deletion is a change of its own, from version `v` on.
        let last: i64 = tx
            .query_one(
                "WITH gone AS (
                   DELETE FROM mq.mq_meta WHERE (kind = 'queue' AND key = $1)
                     OR (kind = 'binding' AND split_part(key, E'\\x1f', 1) = $2 AND split_part(key, E'\\x1f', 3) = 'q' AND split_part(key, E'\\x1f', 4) = $3)
                   RETURNING kind, key),
                 log AS (
                   INSERT INTO mq.mq_meta_log (version, kind, key, value)
                   SELECT $4::bigint - 1 + row_number() OVER (ORDER BY kind, key), kind, key, NULL FROM gone RETURNING version)
                 SELECT max(version) FROM log",
                &[&row, &mq_core::meta::key_part(vhost), &mq_core::meta::key_part(name), &v],
            )
            .await?
            .get(0);
        tx.execute("UPDATE mq.mq_meta_version SET version = $1 WHERE id = 1", &[&last]).await?;
        tx.batch_execute(&format!("NOTIFY {CHANNEL}")).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Write `value` (or delete) inside a transaction that takes the next version.
    async fn write_on(c: &mut Client, of: Option<&Of>, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        let tx = c.transaction().await?;
        // Writes take turns from here on, so what they find is still so when they write. (A row that
        // isn't there yet can't be locked.)
        let v: i64 = tx.query_one("UPDATE mq.mq_meta_version SET version = version + 1 WHERE id = 1 RETURNING version", &[]).await?.get(0);
        if let Some(of) = of {
            let row: Option<Value> = tx.query_opt("SELECT value FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&mq_core::meta::kind::VHOST, &of.vhost]).await?.map(|r| r.get(0));
            if !of.is(row.as_ref()) {
                tx.rollback().await?;
                return Ok(Wrote::Another);
            }
        }
        if let Some(exp) = expected {
            let cur: Option<i64> = tx.query_opt("SELECT version FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&kind, &key]).await?.map(|r| r.get(0));
            if cur != exp || value.is_none() && cur.is_none() {
                tx.rollback().await?;
                return Ok(Wrote::Not);
            }
        } else if value.is_none() {
            let exists = tx.query_opt("SELECT 1 FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&kind, &key]).await?.is_some();
            if !exists {
                tx.rollback().await?;
                return Ok(Wrote::Not);
            }
        }
        match value {
            Some(val) => {
                tx.execute(
                    "INSERT INTO mq.mq_meta (kind, key, value, version) VALUES ($1, $2, $3, $4)
                     ON CONFLICT (kind, key) DO UPDATE SET value = EXCLUDED.value, version = EXCLUDED.version",
                    &[&kind, &key, val, &v],
                )
                .await?;
            }
            None => {
                tx.execute("DELETE FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&kind, &key]).await?;
            }
        }
        tx.execute("INSERT INTO mq.mq_meta_log (version, kind, key, value) VALUES ($1, $2, $3, $4)", &[&v, &kind, &key, &value]).await?;
        if v % 10_000 == 0 {
            tx.execute("DELETE FROM mq.mq_meta_log WHERE version < $1", &[&(v - 200_000)]).await?;
        }
        // Delivered to every listening node when the transaction commits, never before.
        tx.batch_execute(&format!("NOTIFY {CHANNEL}")).await?;
        tx.commit().await?;
        Ok(Wrote::At(v))
    }
}

/// How long the store may take for a row, or to connect.
const ANSWERS_WITHIN: Duration = Duration::from_secs(10);
/// How long it may take for many rows, and for a write: writes wait for each other.
const WORKS_WITHIN: Duration = Duration::from_secs(30);

/// What every write notifies and every connection listens on.
const CHANNEL: &str = "mq_meta_changed";

/// The advisory lock nodes take turns on while they create the schema ("mq" in ASCII).
const SCHEMA_LOCK: i64 = 0x6d71_5f73_6368;

async fn create_schema(client: &Client) -> anyhow::Result<()> {
    client.batch_execute("CREATE SCHEMA IF NOT EXISTS mq").await?;
    client.batch_execute(MIGRATE).await?;
    // One statement per transaction. As one batch (a single transaction) the index's table lock
    // (taken even when the index exists) would be held while the version row waits for another
    // node's running write, and that write's insert into the table would deadlock with it.
    // What's there isn't made again: an index would wait for every open write on its table first.
    let there: std::collections::HashSet<String> = client
        .query(
            "SELECT CAST(c.relname AS TEXT) FROM pg_catalog.pg_class c LEFT JOIN pg_catalog.pg_index i ON i.indexrelid = c.oid
             WHERE c.relnamespace = CAST('mq' AS regnamespace) AND i.indisvalid IS NOT FALSE",
            &[],
        )
        .await?
        .iter()
        .map(|r| r.get(0))
        .collect();
    let makes = |statement: &str| statement.split_once("IF NOT EXISTS ").and_then(|(_, s)| s.split_whitespace().next()).map(|n| n.trim_start_matches("mq.").to_string());
    for statement in SCHEMA.split(';').map(str::trim).filter(|s| !s.is_empty()) {
        if makes(statement).is_none_or(|name| !there.contains(&name)) {
            client.batch_execute(statement).await?;
        }
    }
    Ok(())
}

/// Connect, drive the connection (bumping `changed` on each notification) and listen on [`CHANNEL`].
async fn open(config: &tokio_postgres::Config, tls: Option<&MakeRustlsConnect>, changed: &watch::Sender<u64>) -> anyhow::Result<Client> {
    fn drive<S, T>(mut conn: tokio_postgres::Connection<S, T>, changed: watch::Sender<u64>)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
        T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        tokio::spawn(async move {
            loop {
                match futures_util::future::poll_fn(|cx| conn.poll_message(cx)).await {
                    Some(Ok(AsyncMessage::Notification(_))) => changed.send_modify(|n| *n = n.wrapping_add(1)),
                    Some(Ok(_)) => {}
                    Some(Err(e)) => {
                        warn!(error = %e, "metadata connection lost");
                        break;
                    }
                    None => break,
                }
            }
            // Whoever waits reads the log (and re-opens the connection) now, not at its next timeout.
            changed.send_modify(|n| *n = n.wrapping_add(1));
        });
    }
    let client = match tls {
        Some(tls) => {
            let (client, conn) = config.connect(tls.clone()).await?;
            drive(conn, changed.clone());
            client
        }
        None => {
            let (client, conn) = config.connect(NoTls).await?;
            drive(conn, changed.clone());
            client
        }
    };
    // (Nothing here does anything between two statements of a transaction but send the next.)
    let (listens, alone) = futures_util::join!(async { client.batch_execute(&format!("LISTEN {CHANNEL}")).await }, code_sql::ends_alone(&client, WORKS_WITHIN));
    listens.and(alone)?;
    Ok(client)
}

/// Nobody waits longer than this for a statement, so it doesn't run longer, nor wait for a lock. Not for the schema's steps: on many
/// rows they take their time.
async fn limits(client: &Client) -> anyhow::Result<()> {
    code_sql::set_each(client, [("statement_timeout", WORKS_WITHIN), ("lock_timeout", WORKS_WITHIN)]).await?;
    Ok(())
}

fn redact(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(s), Some(at)) if at > s => format!("{}://…@{}", &url[..s], &url[at + 1..]),
        _ => url.to_string(),
    }
}

#[async_trait]
impl MetaStore for PgMeta {
    async fn get(&self, kind: &str, key: &str) -> anyhow::Result<Option<Value>> {
        let c = self.client().await?;
        Ok(self.answer(ANSWERS_WITHIN, c.query_opt("SELECT value FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&kind, &key])).await?.map(|r| r.get(0)))
    }

    async fn put(&self, kind: &str, key: &str, value: &Value) -> anyhow::Result<i64> {
        Ok(self.write(kind, key, Some(value), None).await?.unwrap_or(0))
    }

    async fn delete(&self, kind: &str, key: &str) -> anyhow::Result<()> {
        self.write(kind, key, None, None).await?;
        Ok(())
    }

    async fn list(&self, kind: &str) -> anyhow::Result<Vec<(String, Value)>> {
        let c = self.client().await?;
        Ok(self.answer(WORKS_WITHIN, c.query("SELECT key, value FROM mq.mq_meta WHERE kind = $1 ORDER BY key", &[&kind])).await?.into_iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    async fn list_vhost(&self, kind: &str, vhost: &str) -> anyhow::Result<Vec<(String, Value)>> {
        // Matches the `mq_meta_vhost` index; unlike a key range it doesn't depend on collation.
        let c = self.client().await?;
        let rows = self.answer(WORKS_WITHIN, c.query("SELECT key, value FROM mq.mq_meta WHERE kind = $1 AND split_part(key, E'\\x1f', 1) = $2 ORDER BY key", &[&kind, &mq_core::meta::key_part(vhost)])).await?;
        Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
    }

    async fn cas(&self, kind: &str, key: &str, expected: Option<i64>, value: &Value) -> anyhow::Result<Option<i64>> {
        self.write(kind, key, Some(value), Some(expected)).await
    }

    async fn get_versioned(&self, kind: &str, key: &str) -> anyhow::Result<Option<(Value, i64)>> {
        let c = self.client().await?;
        Ok(self.answer(ANSWERS_WITHIN, c.query_opt("SELECT value, version FROM mq.mq_meta WHERE kind = $1 AND key = $2", &[&kind, &key])).await?.map(|r| (r.get(0), r.get(1))))
    }

    async fn changes_since(&self, version: i64) -> anyhow::Result<(Vec<Change>, i64)> {
        let c = self.client().await?;
        let latest: i64 = self.answer(ANSWERS_WITHIN, c.query_one("SELECT version FROM mq.mq_meta_version WHERE id = 1", &[])).await?.get(0);
        if version >= latest {
            return Ok((vec![], latest));
        }
        let rows = self.answer(WORKS_WITHIN, c.query("SELECT version, kind, key, value FROM mq.mq_meta_log WHERE version > $1 ORDER BY version LIMIT 10000", &[&version])).await?;
        let changes: Vec<Change> = rows.into_iter().map(|r| Change { version: r.get(0), kind: r.get(1), key: r.get(2), value: r.get(3) }).collect();
        let upto = changes.last().map(|c| c.version).unwrap_or(latest);
        Ok((changes, upto))
    }

    async fn delete_at(&self, kind: &str, key: &str, version: i64) -> anyhow::Result<bool> {
        Ok(self.write(kind, key, None, Some(Some(version))).await?.is_some())
    }

    async fn write_of(&self, of: &Of, kind: &str, key: &str, value: Option<&Value>, expected: Option<Option<i64>>) -> anyhow::Result<Wrote> {
        let mut c = self.client().await?;
        self.answer(WORKS_WITHIN, Self::write_on(&mut c, Some(of), kind, key, value, expected)).await
    }

    async fn delete_queue(&self, vhost: &str, name: &str, version: i64) -> anyhow::Result<bool> {
        let mut c = self.client().await?;
        self.answer(WORKS_WITHIN, Self::delete_queue_on(&mut c, vhost, name, version)).await
    }

    async fn history(&self, kind: &str, key: &str) -> anyhow::Result<Vec<Option<Value>>> {
        let c = self.client().await?;
        let rows = self.answer(ANSWERS_WITHIN, c.query("SELECT value FROM mq.mq_meta_log WHERE kind = $1 AND key = $2 ORDER BY version", &[&kind, &key])).await?;
        Ok(rows.into_iter().map(|r| r.get(0)).collect())
    }

    async fn histories(&self, kind: &str, keys: &[String]) -> anyhow::Result<HashMap<String, Vec<Option<Value>>>> {
        let c = self.client().await?;
        let rows = self.answer(ANSWERS_WITHIN, c.query("SELECT key, value FROM mq.mq_meta_log WHERE kind = $1 AND key = ANY($2) ORDER BY version", &[&kind, &keys])).await?;
        let mut all: HashMap<String, Vec<Option<Value>>> = HashMap::new();
        for r in rows {
            all.entry(r.get(0)).or_default().push(r.get(1));
        }
        Ok(all)
    }

    fn changed(&self) -> Option<watch::Receiver<u64>> {
        Some(self.changed.subscribe())
    }

    fn describe(&self) -> String {
        format!("postgres {}", self.url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::rustls;

    /// A fake server that records how the client starts: the SSLRequest, then (over TLS when
    /// it said yes) the startup message.
    async fn fake_server(tls: Option<tokio_rustls::TlsAcceptor>) -> (u16, tokio::task::JoinHandle<(bool, Vec<u8>)>) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut s, _) = l.accept().await.unwrap();
            let mut head = [0u8; 8];
            s.read_exact(&mut head).await.unwrap();
            let ssl_request = head == [0, 0, 0, 8, 0x04, 0xd2, 0x16, 0x2f];
            if !ssl_request {
                return (false, head.to_vec());
            }
            match tls {
                Some(a) => {
                    s.write_all(b"S").await.unwrap();
                    let Ok(mut t) = a.accept(s).await else { return (true, Vec::new()) };
                    let mut startup = vec![0u8; 256];
                    let n = t.read(&mut startup).await.unwrap_or(0);
                    startup.truncate(n);
                    (true, startup)
                }
                None => {
                    s.write_all(b"N").await.unwrap();
                    let mut startup = vec![0u8; 256];
                    let n = s.read(&mut startup).await.unwrap_or(0);
                    startup.truncate(n);
                    (true, startup)
                }
            }
        });
        (port, task)
    }

    fn ca_and_acceptor(dir: &Path) -> (std::path::PathBuf, tokio_rustls::TlsAcceptor) {
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = ca.self_signed(&ca_key).unwrap();
        let issuer = rcgen::Issuer::new(rcgen::CertificateParams::new(Vec::<String>::new()).unwrap(), &ca_key);
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap().signed_by(&key, &issuer).unwrap();
        let ca_file = dir.join("ca.pem");
        std::fs::write(&ca_file, ca.pem()).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let server = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.der().clone()], rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap())
            .unwrap();
        (ca_file, tokio_rustls::TlsAcceptor::from(Arc::new(server)))
    }

    fn sent_user(startup: &[u8]) -> bool {
        startup.windows(14).any(|w| w == b"user\0rollmeta\0")
    }

    /// A connection that died without a word is given up, and the next call opens another.
    #[tokio::test]
    async fn a_store_that_does_not_answer_is_asked_over_another_connection() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config: tokio_postgres::Config = format!("postgres://u@{}/meta?sslmode=disable", l.local_addr().unwrap()).parse().unwrap();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = connections.clone();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = l.accept().await.unwrap();
                n.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    // Lets everybody in, takes LISTEN, and answers nothing else.
                    let len = s.read_u32().await.unwrap() as usize;
                    s.read_exact(&mut vec![0; len - 4]).await.unwrap();
                    s.write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I").await.unwrap();
                    while let Ok(what) = s.read_u8().await {
                        let len = s.read_u32().await.unwrap() as usize;
                        s.read_exact(&mut vec![0; len - 4]).await.unwrap();
                        if what == b'Q' {
                            s.write_all(b"C\0\0\0\x0bLISTEN\0Z\0\0\0\x05I").await.unwrap();
                        }
                    }
                });
            }
        });
        let (changed, _) = watch::channel(0);
        let client = open(&config, None, &changed).await.unwrap();
        let meta = PgMeta { client: Mutex::new(client), hangs: AtomicBool::new(false), changed, config, tls: None, url: "test".into() };
        for connection in 1..=2 {
            // Asked in real time, so that the connection is there; only the waiting is skipped.
            let mut asked = Box::pin(meta.get("queue", "jobs"));
            let _ = tokio::time::timeout(Duration::from_millis(300), &mut asked).await;
            assert_eq!(connections.load(Ordering::SeqCst), connection);
            tokio::time::pause();
            let e = asked.await.unwrap_err();
            tokio::time::resume();
            assert!(e.to_string().contains("didn't answer within 10 s"), "{e:#}");
        }
    }

    #[tokio::test]
    async fn tls_follows_sslmode_and_verifies_the_server() {
        let dir = std::env::temp_dir().join(format!("roll-pgmeta-{}", mq_core::rand_u64()));
        std::fs::create_dir_all(&dir).unwrap();
        let (ca, acceptor) = ca_and_acceptor(&dir);
        let url = |port: u16, mode: &str| format!("postgres://rollmeta:pw@localhost:{port}/meta?sslmode={mode}&connect_timeout=2");

        // require + trusted CA: the startup message travels inside TLS.
        let (port, server) = fake_server(Some(acceptor.clone())).await;
        let _ = PgMeta::connect_with(&url(port, "require"), Some(&ca)).await;
        let (asked, startup) = server.await.unwrap();
        assert!(asked && sent_user(&startup), "startup over TLS: {startup:?}");

        // A managed Postgres URL (PlanetScale, Neon): verify-full, the CA named in the URL.
        let (port, server) = fake_server(Some(acceptor.clone())).await;
        let _ = PgMeta::connect_with(&format!("{}&sslrootcert={}", url(port, "verify-full"), ca.display()), None).await;
        let (asked, startup) = server.await.unwrap();
        assert!(asked && sent_user(&startup), "verify-full with sslrootcert: {startup:?}");

        // An untrusted server certificate is refused before anything is sent.
        let (port, server) = fake_server(Some(acceptor)).await;
        assert!(PgMeta::connect_with(&url(port, "require"), None).await.is_err());
        let (asked, startup) = server.await.unwrap();
        assert!(asked && startup.is_empty(), "nothing sent to an unverified server");

        // prefer falls back to plain text when the server has no TLS (roll postgres locally).
        let (port, server) = fake_server(None).await;
        let _ = PgMeta::connect_with(&url(port, "prefer"), Some(&ca)).await;
        let (asked, startup) = server.await.unwrap();
        assert!(asked && sent_user(&startup));

        // disable never asks.
        let (port, server) = fake_server(None).await;
        let _ = PgMeta::connect_with(&url(port, "disable"), None).await;
        let (asked, _) = server.await.unwrap();
        assert!(!asked);
        let _ = std::fs::remove_dir_all(dir);
    }
}
