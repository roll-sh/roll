//! One connection: its database, variables, prepared statements and transaction.

use crate::api::{Asleep, Awake, Killer, Login, Param, Prepared, Sink, Status};
use crate::engine::Engine;
use mysql_types::{Error, Result};
use std::collections::BTreeMap;
use std::sync::Arc;

pub struct Session {
    engine: Arc<Engine>,
    login: Login,
    database: Option<String>,
    killer: Killer,
    status: Status,
    prepared: BTreeMap<u32, Statement>,
    next_statement: u32,
}

/// A prepared statement: its text, and the name when SQL's PREPARE made it.
struct Statement {
    name: Option<String>,
    text: String,
}

impl Session {
    pub(crate) async fn start(engine: Arc<Engine>, login: Login) -> Result<Session> {
        let killer = Killer::default();
        engine.enter(login.connection_id, killer.clone());
        Ok(Session {
            engine,
            database: login.database.clone(),
            login,
            killer,
            status: Status { autocommit: true, ..Status::default() },
            prepared: BTreeMap::new(),
            next_statement: 1,
        })
    }

    pub(crate) async fn wake(engine: Arc<Engine>, asleep: Asleep) -> Result<Session> {
        let mut s = Session::start(engine, asleep.login).await?;
        s.database = asleep.database;
        s.prepared = asleep.prepared.into_iter().map(|(id, name, text)| (id, Statement { name, text })).collect();
        s.next_statement = asleep.next_statement;
        Ok(s)
    }

    /// `COM_QUERY`. `sql` is in `character_set_client`. Several statements run in turn when the
    /// client may send them; the first error ends the text and is returned (what ran before it
    /// stays done). Dropping the future cancels the statement and rolls it back.
    pub async fn execute(&mut self, sql: &[u8], _sink: &mut dyn Sink) -> Result<()> {
        self.killer.begin();
        let _ = sql;
        Err(Error::unsupported("statements"))
    }

    /// `COM_STMT_PREPARE`.
    pub async fn prepare(&mut self, _sql: &[u8]) -> Result<Prepared> {
        self.killer.begin();
        Err(Error::unsupported("PREPARE"))
    }

    /// `COM_STMT_EXECUTE`. 1243 for an id that isn't there, 1210 for a wrong number of parameters.
    /// A cursor is the server's: it keeps the rows or stops reading them.
    pub async fn execute_prepared(&mut self, id: u32, _params: Vec<Param>, _sink: &mut dyn Sink) -> Result<()> {
        self.killer.begin();
        Err(unknown_statement(id, "mysqld_stmt_execute"))
    }

    /// `COM_STMT_CLOSE`: no answer, and no error for an id that isn't there.
    pub fn close_prepared(&mut self, id: u32) {
        self.prepared.remove(&id);
    }

    /// `COM_INIT_DB`, and `USE`.
    pub async fn use_database(&mut self, name: &str) -> Result<()> {
        self.database = Some(name.to_string());
        Ok(())
    }

    /// The current database, for session tracking and the process list.
    pub fn database(&self) -> Option<&str> {
        self.database.as_deref()
    }

    /// `COM_RESET_CONNECTION`: as if just connected, without another login.
    pub async fn reset(&mut self) -> Result<()> {
        self.prepared.clear();
        self.database = self.login.database.clone();
        self.status = Status { autocommit: true, ..Status::default() };
        Ok(())
    }

    /// `COM_SET_OPTION`: several statements in one text, or not.
    pub fn set_multi_statements(&mut self, on: bool) {
        self.login.options.multi_statements = on;
    }

    /// `COM_CHANGE_USER`, once the new user's password was checked. The connection id stays.
    pub async fn change_user(&mut self, login: Login) -> Result<()> {
        self.login = Login { connection_id: self.login.connection_id, ..login };
        self.reset().await
    }

    /// Ends this session's statement from another task.
    pub fn killer(&self) -> Killer {
        self.killer.clone()
    }

    pub fn status(&self) -> Status {
        self.status
    }

    pub fn login(&self) -> &Login {
        &self.login
    }

    /// A session variable as text (`wait_timeout`, `net_write_timeout`, `max_allowed_packet`,
    /// `character_set_results`…), or `None` for one there isn't.
    pub fn variable(&self, _name: &str) -> Option<String> {
        None
    }

    /// Let the database go, if nothing holds it ([`Session::awake`]): the small value that
    /// [`Engine::wake`] makes a session of again. The session back otherwise.
    pub fn sleep(self) -> Result<Asleep, Box<(Awake, Session)>> {
        if let Some(why) = self.awake() {
            return Err(Box::new((why, self)));
        }
        self.engine.leave(self.login.connection_id);
        Ok(Asleep {
            login: self.login.clone(),
            database: self.database.clone(),
            variables: BTreeMap::new(),
            user_variables: Vec::new(),
            prepared: self.prepared.iter().map(|(id, s)| (*id, s.name.clone(), s.text.clone())).collect(),
            next_statement: self.next_statement,
            last_insert_id: 0,
            found_rows: 0,
            row_count: 0,
        })
    }

    /// Why it can't sleep now.
    pub fn awake(&self) -> Option<Awake> {
        self.status.in_transaction.then_some(Awake::Transaction)
    }

    /// The connection closed: roll back, let locks and temporary tables go.
    pub async fn end(self) {
        self.engine.leave(self.login.connection_id);
    }
}

fn unknown_statement(id: u32, by: &str) -> Error {
    Error::new(1243, format!("Unknown prepared statement handler ({id}) given to {by}"))
}
