//! roll mysql's connections: authentication, sessions, sleeping databases
//! (docs/databases/README.md).
//!
//! - **Any node accepts a connection** ([`Node::accept`]): it greets the client, speaks TLS, finds
//!   the database (the TLS server name, or a user given as `app.<id>`) and checks the password
//!   against the catalog. A wrong one never reaches a database, nor wakes it.
//! - **The owner serves it** ([`Node::serve`]). A node that isn't the database's owner gives the
//!   connection back with a [`Resume`]: everything the owner needs to go on with it, so that the
//!   client sees one connection.
//! - **Sessions sleep.** Applications keep pools of idle connections for days. After
//!   [`Config::sleep_after`] without a command a session with nothing open becomes a small value
//!   ([`Session::sleep`]) and its buffers go; once no session of a database is awake it unloads
//!   ([`Config::unload_after`]). The next command wakes both. `COM_PING`, and the `SELECT 1` pools
//!   ask instead, are answered asleep.
//! - **The engine** is behind [`Engine`], [`Database`] and [`Session`], which [`Mysql`] implements
//!   with `mysql-engine`; what it answers it writes to [`Results`], whose [`Results::room`] waits for
//!   a slow reader.

mod conn;
pub mod engine;
#[cfg(test)]
mod formats;
mod io;
mod local;
mod login;
mod logins;
mod mysql;
mod node;
mod peers;
mod results;
mod resume;
mod scratch;
mod socket;
mod together;
mod told;
mod brake;

pub use conn::End;
pub use engine::{Database, Engine, Field, Prepared, Sent, Session, Settings, SqlError, Start};
pub use io::{Io, Stream};
pub use local::{LocalUsers, managed_login};
pub use login::identify;
pub use mysql::{Directories, Mysql, Served, fits};
pub use node::{Catalog, Config, Known, Lease, Node, OpenError, Owner, Refused, Tenure, prepare_socket, tls_acceptor};
pub use peers::{Asleep, Connections};
pub use results::{Gone, Results};
pub use resume::Resume;
pub use socket::{Heard, Link, Socket, has_closed, has_unread};
pub use told::{Told, Worst, told_so_far, worst_since_last};
