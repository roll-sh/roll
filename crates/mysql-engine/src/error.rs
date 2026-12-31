//! Other crates' errors as a client sees them.

use mysql_types::Error;
use tenant_log::{for_the_log, is_damage, is_newer};

const STORAGE: &str = "Got error 168 - 'Unknown (generic) error from engine' from storage engine";

pub fn from_store(e: kv_store::Error) -> Error {
    use kv_store::Error as E;
    match e {
        E::LockWaitTimeout => Error::new(1205, e.to_string()),
        E::Deadlock => Error::new(1213, e.to_string()),
        E::NoWait => Error::new(3572, e.to_string()),
        E::TooManyLocks => Error::new(1206, e.to_string()),
        E::Statement(e) => e.downcast::<Error>().map_or_else(|e| Error::new(1105, e.to_string()), |e| *e),
        E::NoMemory(full) => crate::kept::no_memory(full),
        E::NotCommitted(_) | E::Behind => Error::new(1041, e.to_string()),
        E::TooLarge(_) => Error::new(1197, e.to_string()),
        E::NoRoom => Error::new(1021, e.to_string()),
        E::Full => is_full(""),
        // The transaction was idle for too long.
        E::Ended(_) => Error::new(4031, "The client was disconnected by the server because of inactivity. See wait_timeout and interactive_timeout for configuring this behavior."),
        E::Finished => Error::new(1105, e.to_string()),
        E::Busy(_) => Error::new(1205, e.to_string()),
        // Of a COMMIT nobody knows here whether it was stored: never say that it failed.
        E::Gone(_) | E::Log(_) => Error::new(1053, "Server shutdown in progress: the database is moving, and what was just being committed may or may not be stored"),
        // What storage says names objects and hosts: that's for our log, not for a client.
        E::Storage(e) => {
            tracing::warn!(error = for_the_log(&e), "mysql: a statement ends with 1030: storage failed under it");
            Error::new(1030, STORAGE)
        }
    }
}

/// The database may not get any larger ([`crate::Engine::may_grow`]).
pub fn is_full(table: &str) -> Error {
    Error::new(1114, format!("The table '{table}' is full"))
}

/// The same from the store, which knows no names, of a statement that writes `table`.
pub fn full_of(table: &str) -> impl Fn(Error) -> Error + '_ {
    move |e| if e.code == 1114 && e.message == is_full("").message { is_full(table) } else { e }
}

/// Of a COMMIT. One that was killed while it waited says that nothing is left of its transaction: whoever sent it again would hear
/// that it's done.
pub fn of_commit(e: kv_store::Error) -> Error {
    let ended = matches!(e, kv_store::Error::Statement(_));
    let mut e = from_store(e);
    if ended {
        e.message.push_str(". The transaction was rolled back");
    }
    e
}

/// A database couldn't be opened: nothing was committed that anybody could wait for. Why is in the log.
pub fn unopened(tenant: &str, e: kv_store::Error) -> Error {
    use kv_store::Error as E;
    let (E::Storage(why) | E::Log(tenant_log::Error::Storage(why))) = &e else { return from_store(e) };
    match is_damage(why) {
        false if is_newer(why) => tracing::warn!(tenant, error = for_the_log(why), "mysql: a database isn't opened on this node: a newer release wrote what is stored of it"),
        true => tracing::error!(tenant, error = for_the_log(why), "mysql: a database can't be opened, and it isn't that storage is away: what is stored of it is damaged"),
        false => tracing::warn!(tenant, error = for_the_log(why), "mysql: a database can't be opened: storage failed"),
    }
    Error::new(1030, STORAGE)
}

pub fn from_parser(e: mysql_parser::ParseError) -> Error {
    Error::new(e.code, e.message)
}

/// The same for a client's own text: two errors name a function with the current database, which the
/// parser doesn't know.
pub fn from_parser_in(e: mysql_parser::ParseError, database: Option<&str>) -> Error {
    let mut e = from_parser(e);
    if let (1320 | 1630, Some(d), Some(at)) = (e.code, database, e.message.find("FUNCTION ")) {
        let at = at + "FUNCTION ".len();
        let name = e.message[at..].split(' ').next().unwrap_or_default();
        if !name.contains('.') {
            e.message.insert_str(at, &format!("{d}."));
        }
    }
    e
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A statement that finds no room for what it reads begins again: that goes by this code.
    #[test]
    fn who_is_refused_the_room_to_read_gets_that_error() {
        let refused = Error::new(1041, "Out of memory: x");
        assert_eq!(from_store(kv_store::Error::Statement(refused.clone().into())), refused);
    }

    #[test]
    fn a_commit_that_is_killed_says_that_nothing_is_left() {
        let killed = Error::new(1317, "Query execution was interrupted");
        assert_eq!(of_commit(kv_store::Error::Statement(killed.into())), Error::new(1317, "Query execution was interrupted. The transaction was rolled back"));
    }
}
