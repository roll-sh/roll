//! An engine on a directory, and its answers as text.
#![allow(dead_code)]

use async_trait::async_trait;
use kv_store::{Store, StoreOptions};
use mysql_engine::{Access, ClientOptions, Column, Directory, Done, Engine, Login, Options, Room, Session, Sink, Work, WorkOptions};
use mysql_types::{Result, Value, Zone, value};
use pg_storage::{Objects, StorageConfig};
use std::sync::Arc;
use std::time::Duration;
use tenant_log::{Log, LogConfig};

pub struct Server {
    pub engine: Arc<Engine>,
    pub store: Arc<Store>,
    directory: Option<Arc<dyn Directory>>,
    pub work: Arc<Work>,
    pub log: Arc<Log>,
    options: StoreOptions,
    room: Option<Arc<dyn Room>>,
    _dir: Arc<tempfile::TempDir>,
}

pub const TENANT: &str = "mysql/my-test";

/// A node's log on the storage there is. Nothing is gained here by letting commits wait for each other.
async fn node(name: &str, dir: &std::path::Path) -> Arc<Log> {
    let objects = Objects::new(&StorageConfig::Local(dir.into())).unwrap();
    Log::start(name, objects, LogConfig { min_gap: Duration::ZERO, ..LogConfig::default() }).await.unwrap()
}

impl Server {
    pub async fn start() -> Server {
        Server::with(|_| {}).await
    }

    /// With so much to work in. The files go where the store's are.
    pub async fn with(options: impl FnOnce(&mut WorkOptions)) -> Server {
        Server::on(options, StoreOptions::default()).await
    }

    pub async fn on(options: impl FnOnce(&mut WorkOptions), store: StoreOptions) -> Server {
        let s = Server::bare(options, store, None, None).await;
        s.connect(None).await.run("CREATE DATABASE test").await;
        s
    }

    /// With a control plane, and no database in it.
    pub async fn start_with(directory: Option<Arc<dyn Directory>>) -> Server {
        Server::bare(|_| {}, StoreOptions::default(), directory, None).await
    }

    /// Its memory is counted there.
    #[allow(dead_code)]
    pub async fn within(room: Arc<dyn Room>) -> Server {
        let s = Server::bare(|_| {}, StoreOptions::default(), None, Some(room)).await;
        s.connect(None).await.run("CREATE DATABASE test").await;
        s
    }

    async fn bare(options: impl FnOnce(&mut WorkOptions), store: StoreOptions, directory: Option<Arc<dyn Directory>>, room: Option<Arc<dyn Room>>) -> Server {
        Server::opened(options, store, directory, room, tempfile::tempdir().unwrap(), true).await
    }

    async fn opened(options: impl FnOnce(&mut WorkOptions), mut store: StoreOptions, directory: Option<Arc<dyn Directory>>, room: Option<Arc<dyn Room>>, dir: tempfile::TempDir, new: bool) -> Server {
        let dir = Arc::new(dir);
        let spill = dir.path().join("spill");
        std::fs::create_dir(&spill).unwrap();
        let mut o = WorkOptions::new(spill);
        store.spill_dir.get_or_insert_with(|| dir.path().join("changes"));
        options(&mut o);
        let work = Work::new(o).unwrap();
        let log = node("test", dir.path()).await;
        let options = store.clone();
        let store = Store::new(log.clone(), store).unwrap();
        if new {
            store.create(TENANT, Duration::from_secs(3600)).await.unwrap();
        }
        let engine = Engine::open(Options { store: store.clone(), tenant: TENANT.into(), work: work.clone(), directory: directory.clone(), sleepers: None, room: room.clone() }).await.unwrap();
        Server { engine, store, directory, work, log, options, room, _dir: dir }
    }

    /// Its database, opened once more.
    pub async fn open(&self) -> Result<Arc<Engine>> {
        Engine::open(Options { store: self.store.clone(), tenant: TENANT.into(), work: self.work.clone(), directory: self.directory.clone(), sleepers: None, room: self.room.clone() }).await
    }

    /// Every object there is, and a server on just those.
    pub async fn objects(&self) -> Vec<(String, Vec<u8>)> {
        let objects = Objects::new(&StorageConfig::Local(self._dir.path().into())).unwrap();
        let mut all = Vec::new();
        for (key, _) in objects.list("dblog/").await.unwrap() {
            let bytes = objects.get(&key).await.unwrap().unwrap().to_vec();
            all.push((key, bytes));
        }
        all.sort();
        all
    }

    pub async fn of(all: Vec<(String, Vec<u8>)>) -> Server {
        let dir = tempfile::tempdir().unwrap();
        let objects = Objects::new(&StorageConfig::Local(dir.path().into())).unwrap();
        for (key, bytes) in all {
            objects.put(&key, bytes.into()).await.unwrap();
        }
        Server::opened(|_| {}, StoreOptions::default(), None, None, dir, false).await
    }

    /// The node is gone, wherever it was in its work: another has the database now.
    pub async fn dies(&self) -> Server {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let log = node(&format!("after-{n}"), self._dir.path()).await;
        // From here on nothing of the old node's is stored. Without it, whichever of the two writes first goes on.
        log.fence(TENANT).await.unwrap();
        let options = StoreOptions { spill_dir: Some(self._dir.path().join(format!("changes-{n}"))), ..self.options.clone() };
        let store = Store::new(log.clone(), options.clone()).unwrap();
        let engine = Engine::open(Options { store: store.clone(), tenant: TENANT.into(), work: self.work.clone(), directory: self.directory.clone(), sleepers: None, room: self.room.clone() }).await.unwrap();
        Server { engine, store, directory: self.directory.clone(), work: self.work.clone(), log, options, room: self.room.clone(), _dir: self._dir.clone() }
    }

    /// What the database takes in object storage once it is unloaded, with nothing kept of its history.
    pub async fn stored_bytes(self) -> (Server, u64) {
        self.log.set_retention(TENANT, Duration::ZERO).await.unwrap();
        self.engine.close().await.unwrap();
        let bytes = self.log.stored_bytes(TENANT).await.unwrap().0;
        let engine = Engine::open(Options { store: self.store.clone(), tenant: TENANT.into(), work: self.work.clone(), directory: self.directory.clone(), sleepers: None, room: self.room.clone() }).await.unwrap();
        (Server { engine, ..self }, bytes)
    }

    /// The database unloaded and loaded again.
    pub async fn restart(self) -> Server {
        self.engine.close().await.unwrap();
        let work = self.work;
        let engine = Engine::open(Options { store: self.store.clone(), tenant: TENANT.into(), work: work.clone(), directory: self.directory.clone(), sleepers: None, room: self.room.clone() }).await.unwrap();
        Server { engine, store: self.store, directory: self.directory, work, log: self.log, options: self.options, room: self.room, _dir: self._dir }
    }

    pub async fn connect(&self, database: Option<&str>) -> Client {
        self.connect_as(database, Access::Full).await
    }

    pub async fn connect_as(&self, database: Option<&str>, access: Access) -> Client {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
        let login = Login {
            connection_id: NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            user: "app".into(),
            host: "localhost".into(),
            access,
            database: database.map(Into::into),
            collation: 255,
            options: ClientOptions { multi_statements: true, ..ClientOptions::default() },
            ..Login::default()
        };
        Client(self.engine.connect(login).await.unwrap())
    }
}

pub struct Client(pub Session);

impl Client {
    /// Every answer of a text, one line each: rows as `a|b`, a change as `ok 2` (and `id 5`), an
    /// error as `1062 Duplicate entry …`.
    pub async fn run(&mut self, sql: &str) -> String {
        let mut sink = Text::default();
        // The server spawns its connections.
        fn sent<F: Future + Send>(f: F) -> F {
            f
        }
        if let Err(e) = sent(self.0.execute(sql.as_bytes(), &mut sink)).await {
            sink.lines.push(format!("{} {}", e.code, e.message));
        }
        sink.lines.join("\n")
    }

    /// The names of the columns a query answers.
    pub async fn columns(&mut self, sql: &str) -> Vec<Column> {
        let mut sink = Text::default();
        self.0.execute(sql.as_bytes(), &mut sink).await.unwrap();
        sink.columns
    }
}

#[derive(Default)]
pub struct Text {
    pub lines: Vec<String>,
    pub columns: Vec<Column>,
}

#[async_trait]
impl Sink for Text {
    async fn columns(&mut self, columns: &[Column]) -> Result<()> {
        self.columns = columns.to_vec();
        Ok(())
    }

    async fn rows(&mut self, rows: &[Vec<Value>]) -> Result<()> {
        for r in rows {
            assert_eq!(r.len(), self.columns.len(), "a value for every column");
            let text = r.iter().zip(&self.columns).map(|(v, c)| match value::text(v, &c.ty, &Zone::utc()) {
                Some(b) => String::from_utf8_lossy(&b).into_owned(),
                None => "NULL".into(),
            });
            self.lines.push(text.collect::<Vec<_>>().join("|"));
        }
        Ok(())
    }

    async fn done(&mut self, done: &Done) -> Result<()> {
        if self.columns.is_empty() {
            let id = if done.last_insert_id > 0 { format!(" id {}", done.last_insert_id) } else { String::new() };
            self.lines.push(format!("ok {}{id}", done.affected_rows));
        }
        self.columns.clear();
        Ok(())
    }
}
