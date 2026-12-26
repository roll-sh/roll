//! One tenant's database server, loaded.

use crate::api::{Access, Asleep, Killer, Login};
use crate::session::Session;
use mysql_types::Result;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tenant_log::Log;

/// What an engine is opened with.
#[derive(Clone)]
pub struct Options {
    pub log: Arc<Log>,
    /// The tenant in the log: `mysql/<id>`. It exists already.
    pub tenant: String,
}

pub struct Engine {
    options: Options,
    /// The connected sessions, for KILL and the process list.
    sessions: Mutex<HashMap<u32, Killer>>,
}

impl Engine {
    /// Load a tenant. Little is read: the store's manifest, and the catalog when a statement needs it.
    pub async fn open(options: Options) -> Result<Arc<Engine>> {
        Ok(Arc::new(Engine { options, sessions: Mutex::default() }))
    }

    pub fn tenant(&self) -> &str {
        &self.options.tenant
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
        Ok(())
    }

    pub(crate) fn enter(&self, connection_id: u32, killer: Killer) {
        self.sessions.lock().unwrap().insert(connection_id, killer);
    }

    pub(crate) fn leave(&self, connection_id: u32) {
        self.sessions.lock().unwrap().remove(&connection_id);
    }
}
