//! One tenant's database server, loaded.

use crate::access::account::{Accounts, Directory};
use crate::api::{Access, Asleep, Killer, Login};
use crate::catalog::Schema;
use crate::kept::Room;
use crate::processes::{Processes, Sleepers};
use crate::status::Status;
use crate::catalog::store::Catalog;
use crate::error::from_store;
use crate::exec::work::Work;
use crate::names::Names;
use crate::session::Session;
use kv_store::{Db, Store};
use mysql_types::{Collation, Error, Result};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// What an engine is opened with.
#[derive(Clone)]
pub struct Options {
    /// The node's: every database shares its caches and limits.
    pub store: Arc<Store>,
    /// The tenant in the log: `mysql/<id>`. It exists already ([`Store::create`]).
    pub tenant: String,
    /// The control plane's side of the database's users. Without one there are no passwords for users
    /// made in SQL, and the logins that come are all its own ([`Access::Full`], [`Access::ReadOnly`]).
    pub directory: Option<Arc<dyn Directory>>,
    /// The node's too: the disk statements work on, and what one of them may have.
    pub work: Arc<Work>,
    /// Its connections that sleep, for the process list and KILL. `None`: there are none.
    pub sleepers: Option<Arc<dyn Sleepers>>,
    /// Where the memory of its sessions and statements is counted; without it they may keep what they
    /// like.
    pub room: Option<Arc<dyn Room>>,
}

pub struct Engine {
    pub(crate) work: Arc<Work>,
    tenant: String,
    pub(crate) db: Db,
    pub(crate) catalog: Catalog,
    pub(crate) accounts: Accounts,
    pub(crate) names: Arc<Names>,
    /// Tables of which an ALTER TABLE makes something while they change.
    pub(crate) watched: crate::online::Watched,
    /// Nothing may make it larger: [`Engine::may_grow`].
    full: std::sync::atomic::AtomicBool,
    /// [`Engine::may_write`] said no.
    closed: std::sync::atomic::AtomicBool,
    /// [`Engine::sweep_soon`] was called.
    sweeps: std::sync::atomic::AtomicBool,
    sweeping: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// GET_LOCK's names, which have nothing to do with tables'.
    pub(crate) user_locks: Arc<Names>,
    pub(crate) processes: Processes,
    pub(crate) room: Option<Arc<dyn Room>>,
    /// Its function calls that take long.
    pub(crate) turns: Arc<crate::exec::turns::Turns>,
    /// What its statements hold of the memory.
    pub(crate) held: crate::exec::place::All,
    pub(crate) status: Status,
}

impl Engine {
    /// Whether anybody in this database waits for a lock now: of a row, a table or a name, or one that GET_LOCK gives.
    pub(crate) fn has_lock_waits(&self) -> bool {
        self.db.has_lock_waits() || self.names.has_waits() || self.user_locks.has_waits()
    }

    /// Make a tenant that holds one empty schema. Its history is kept for `retention`.
    pub async fn create(options: &Options, schema: &str, retention: Duration) -> Result<()> {
        options.store.create(&options.tenant, retention).await.map_err(from_store)?;
        let db = options.store.open(&options.tenant).await.map_err(from_store)?;
        let catalog = Catalog::new(db.clone(), None);
        let mut change = catalog.change()?;
        change.put_schema(Schema { name: schema.into(), collation: Collation::DEFAULT.id(), read_only: false }).await?;
        change.commit().await?;
        db.close().await.map_err(from_store)
    }

    /// Load a tenant. Little is read: the store's manifest, and the catalog when a statement needs it.
    pub async fn open(options: Options) -> Result<Arc<Engine>> {
        Self::open_claiming(options, false).await
    }

    /// The same. `claim`: whoever had it may still have it open ([`Store::open_claiming`]).
    pub async fn open_claiming(options: Options, claim: bool) -> Result<Arc<Engine>> {
        // What a statement takes while it is bound is bounded by what the allocator counted: without that by nothing.
        if !thread_heap::counts() {
            return Err(mysql_types::Error::new(1105, "Unknown error: roll mysql needs the program's allocator to be a thread_heap::Counting"));
        }
        let db = options.store.open_claiming(&options.tenant, claim).await.map_err(|e| crate::error::unopened(&options.tenant, e))?;
        if let Some(room) = options.room.clone() {
            db.counts_in(move || room.hold());
        }
        let catalog = Catalog::new(db.clone(), options.room.clone());
        let accounts = Accounts::new(db.clone(), options.directory);
        Ok(Arc::new(Engine {
            work: options.work, tenant: options.tenant, db, catalog, accounts,
            names: Arc::new(Names::new("Waiting for table metadata lock")),
            watched: Default::default(),
            full: Default::default(),
            closed: Default::default(),
            sweeps: Default::default(),
            sweeping: Default::default(),
            user_locks: Arc::new(Names::new("User lock")),
            processes: Processes::new(options.sleepers),
            room: options.room,
            turns: Arc::default(),
            held: Default::default(),
            status: Status::default(),
        }))
    }

    /// Tell `f` what every transaction of the database did, as it ends. Set once.
    pub fn meter(&self, f: impl Fn(kv_store::Used) + Send + Sync + 'static) {
        self.db.meter(f)
    }

    /// Whether statements may make the database larger, from now on: they may until this says otherwise. While they
    /// may not, INSERT, REPLACE, UPDATE, LOAD DATA, CREATE TABLE … SELECT and an ALTER that writes rows or entries
    /// are error 1114. Reading goes on, and so does all that makes room. Nothing of it is stored.
    pub fn may_grow(&self, yes: bool) {
        self.full.store(!yes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether statements may write at all, from now on: they may until this says otherwise. While they may not, all that
    /// change rows, definitions or accounts are error 1290, but for those of a transaction that had written before,
    /// which goes on to its end, and of temporary tables' rows. Reading goes on, and so does the engine's own work,
    /// which makes room. Nothing of it is stored.
    pub fn may_write(&self, yes: bool) {
        self.closed.store(!yes, std::sync::atomic::Ordering::Relaxed);
    }

    /// 1290 while nothing may be written.
    pub(crate) fn is_open(&self) -> Result<()> {
        match self.closed.load(std::sync::atomic::Ordering::Relaxed) {
            true => Err(Error::new(1290, "This account's databases store too much with their history, so nothing can be written for now: keep a shorter history, delete a database for good, or change the plan")),
            false => Ok(()),
        }
    }

    /// 1114 for a statement that would write more of this table.
    pub(crate) fn has_room(&self, table: &str) -> Result<()> {
        if self.full.load(std::sync::atomic::Ordering::Relaxed) { Err(Error::new(1114, format!("The table '{table}' is full"))) } else { Ok(()) }
    }

    /// What an earlier life of the engine left behind goes, beside the first session's work.
    fn sweep_soon(self: &Arc<Self>) {
        if self.sweeps.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        let engine = self.clone();
        // An error is no session's: the next to make something tries again, or the engine's next life.
        let task = tokio::spawn(async move { drop(engine.catalog.sweep().await) });
        *self.sweeping.lock().unwrap() = Some(task);
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// A new session of a user whose password was checked. 1049 and 1044 for a database that isn't
    /// there or isn't the user's.
    pub async fn connect(self: &Arc<Self>, login: Login) -> Result<Session> {
        self.sweep_soon();
        self.processes.started.fetch_add(1, Ordering::Relaxed);
        Session::start(self.clone(), login).await
    }

    /// A session that slept goes on where it was. What it had that is gone since (its database, a
    /// prepared statement's table) is an error when it is used, as in a session that stayed awake.
    /// `access` is what the user has now: it may have changed since the login.
    pub async fn wake(self: &Arc<Self>, mut asleep: Asleep, access: Access) -> Result<Session> {
        self.sweep_soon();
        asleep.login.access = access;
        Session::wake(self.clone(), asleep).await
    }

    /// The control plane's users changed (one was made or deleted): they are read again. Sessions of
    /// one that is gone end with their next statement; `mysql-server` closes those asleep.
    pub fn users_changed(&self) {
        self.accounts.forget();
    }

    /// The connections with a session here, awake.
    pub fn connections(&self) -> usize {
        self.processes.awake()
    }

    /// The killer of a connection (`COM_PROCESS_KILL` goes through [`Session::execute`]'s KILL,
    /// which checks privileges; this is for the server's own shutdown).
    pub fn killer(&self, connection_id: u32) -> Option<Killer> {
        self.processes.killer(connection_id)
    }

    /// Store everything and let go. Sessions must have ended or gone to sleep; statements of one
    /// that didn't fail from here on.
    pub async fn close(&self) -> Result<()> {
        // What it hasn't swept yet the next life does: the notes are still there.
        let sweeping = self.sweeping.lock().unwrap().take();
        if let Some(task) = sweeping {
            task.abort();
            let _ = task.await;
        }
        self.db.close().await.map_err(from_store)
    }

    /// What it stores, once it was closed ([`kv_store::Db::stored_bytes`]).
    pub fn stored_bytes(&self) -> Option<(u64, u64)> {
        self.db.stored_bytes()
    }

    /// What it needs of its own making by now, with so much history ([`kv_store::Db::own_now`]).
    pub fn own_now(&self, history: std::time::Duration) -> Option<u64> {
        self.db.own_now(history)
    }

    /// How far back it is to go at most ([`kv_store::Db::keeps`]).
    pub fn keeps(&self, history: std::time::Duration) {
        self.db.keeps(history);
    }

    /// About what it stores while it is open ([`kv_store::Db::size_now`]).
    pub fn size_now(&self) -> u64 {
        self.db.size_now()
    }

    /// How many tables and views, routines and compiled bodies are in memory: for tests.
    #[doc(hidden)]
    pub fn kept(&self) -> (usize, usize, usize) {
        self.catalog.kept.kept()
    }

    /// What is stored, as it is: for tests. (Opened a second time, this engine would lose it.)
    #[doc(hidden)]
    pub fn stored(&self) -> &kv_store::Db {
        &self.db
    }

    /// Resolves once another node took the database over: let this engine go.
    pub async fn gone(&self) {
        self.db.gone().await
    }
}
