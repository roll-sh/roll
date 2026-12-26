//! One tenant's database server, loaded.

use crate::api::{Access, Asleep, Killer, Login};
use crate::catalog::store::Catalog;
use crate::error::from_store;
use crate::exec::work::Work;
use crate::names::Names;
use crate::session::Session;
use kv_store::{Db, Store};
use mysql_types::Result;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// What an engine is opened with.
#[derive(Clone)]
pub struct Options {
    /// The node's: every database shares its caches and limits.
    pub store: Arc<Store>,
    /// The tenant in the log: `mysql/<id>`. It exists already ([`Store::create`]).
    pub tenant: String,
    /// The node's too: what all statements work in.
    pub work: Arc<Work>,
}

pub struct Engine {
    pub(crate) work: Arc<Work>,
    tenant: String,
    pub(crate) db: Db,
    pub(crate) catalog: Catalog,
    pub(crate) names: Arc<Names>,
    /// GET_LOCK's names, which have nothing to do with tables'.
    pub(crate) user_locks: Arc<Names>,
    /// The connected sessions, for KILL and the process list.
    sessions: Mutex<HashMap<u32, Killer>>,
    opened: std::time::Instant,
}

impl Engine {
    /// Load a tenant. Little is read: the store's manifest, and the catalog when a statement needs it.
    pub async fn open(options: Options) -> Result<Arc<Engine>> {
        let db = options.store.open(&options.tenant).await.map_err(from_store)?;
        let catalog = Catalog::new(db.clone());
        Ok(Arc::new(Engine { work: options.work, tenant: options.tenant, db, catalog, names: Arc::default(), user_locks: Arc::default(), sessions: Mutex::default(), opened: std::time::Instant::now() }))
    }

    /// Seconds since it was loaded.
    pub(crate) fn uptime(&self) -> u64 {
        self.opened.elapsed().as_secs()
    }

    pub fn tenant(&self) -> &str {
        &self.tenant
    }

    /// A new session of a user whose password was checked. 1049 and 1044 for a database that isn't
    /// there or isn't the user's.
    pub async fn connect(self: &Arc<Self>, login: Login) -> Result<Session> {
        Session::start(self.clone(), login).await
    }

    /// A session that slept goes on where it was. What it had that is gone since (its database, a
    /// prepared statement's table) is an error when it is used, as in a session that stayed awake.
    /// `access` is what the user has now: it may have changed since the login.
    pub async fn wake(self: &Arc<Self>, mut asleep: Asleep, access: Access) -> Result<Session> {
        asleep.login.access = access;
        Session::wake(self.clone(), asleep).await
    }

    /// The connections with a session here, awake.
    pub fn connections(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    /// The killer of a connection (`COM_PROCESS_KILL` goes through [`Session::execute`]'s KILL,
    /// which checks privileges; this is for the server's own shutdown).
    pub fn killer(&self, connection_id: u32) -> Option<Killer> {
        self.sessions.lock().unwrap().get(&connection_id).cloned()
    }

    /// Store everything and let go. Sessions must have ended or gone to sleep; statements of one
    /// that didn't fail from here on.
    pub async fn close(&self) -> Result<()> {
        self.db.close().await.map_err(from_store)
    }

    /// Resolves once another node took the database over: let this engine go.
    pub async fn gone(&self) {
        self.db.gone().await
    }

    pub(crate) fn enter(&self, connection_id: u32, killer: Killer) {
        self.sessions.lock().unwrap().insert(connection_id, killer);
    }

    /// A session ended. Its id may have another session by now (`COM_RESET_CONNECTION`).
    pub(crate) fn leave(&self, connection_id: u32, killer: &Killer) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.get(&connection_id).is_some_and(|k| k.is(killer)) {
            sessions.remove(&connection_id);
        }
    }
}
