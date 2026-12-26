//! roll mysql's control plane (docs/mysql/README.md; the HTTP contract is
//! docs/mysql/http-api.md): which databases there are ([`tenant_control`]), who may connect to
//! them ([`users`]) and `/v1/mysql` ([`api`]). Running SQL is the [`Engine`]'s ([`engine`]), and
//! connections reach it through [`cluster::Front`].

pub mod api;
pub mod cluster;
mod console;
pub mod engine;
pub mod sql;
pub mod users;

use serde_json::{Value, json};
use sql::{Answer, Query};
use std::sync::Arc;
use tenant_control::{Catalog, Control, Database, Fut, Product, Result, Usage};
use tenant_log::Log;
use users::Users;

pub const PRODUCT: Product = Product { name: "mysql", id_prefix: "my-" };
/// What a new database holds: one of MySQL's own databases, and a user with full access.
pub const SCHEMA: &str = "app";
pub const USER: &str = "app";

/// Runs SQL on databases. It opens a database on its first use and lets it go soon after its last;
/// it counts what they did in the [`Usage`] it was made with. Its methods are called on the
/// database's owner only.
pub trait Engine: tenant_control::Engine {
    fn run<'a>(&'a self, d: &'a Database, q: Query) -> Fut<'a, Result<Answer>>;
    /// End the connections of a user that was changed or deleted: they are what it was.
    fn end_user<'a>(&'a self, id: &'a str, user: &'a str) -> Fut<'a, ()>;
    /// The users made through the API are others now: the database learns it if it is open.
    fn users_changed<'a>(&'a self, id: &'a str) -> Fut<'a, ()>;
    /// Drop a user that was made in SQL (`name@host`), as DROP USER does, with its account and its login.
    fn drop_user<'a>(&'a self, d: &'a Database, user: &'a str) -> Fut<'a, Result<()>> {
        Box::pin(async move {
            let (name, host) = user.rsplit_once('@').unwrap_or((user, "%"));
            // (Backticks quote whatever the session's sql_mode says.)
            let quoted = |s: &str| format!("`{}`", s.replace('`', "``"));
            let drop = sql::Statement::new(format!("DROP USER {}@{}", quoted(name), quoted(host)));
            self.run(d, Query { statements: vec![drop], read_only: false, accounts: true, schema: None }).await?;
            Ok(())
        })
    }
    /// What [`api`]'s info says of it: `mysql_version` and `limits`.
    fn info(&self) -> Value;
}

/// Where clients connect.
#[derive(Clone, Debug)]
pub enum Address {
    /// Behind roll cloud's edge: each database at `<id>.<domain>:3306`, over TLS, whose server name
    /// names it.
    Domain(String),
    /// Every database at one address; the user's name names it (`app.my-…`).
    Shared { host: String, port: u16, tls: bool },
}

impl Address {
    /// What a client gives as the user.
    pub fn login(&self, id: &str, user: &str) -> String {
        match self {
            Address::Domain(_) => user.to_string(),
            Address::Shared { .. } => format!("{user}.{id}"),
        }
    }

    fn host(&self, id: &str) -> (String, u16, bool) {
        match self {
            Address::Domain(domain) => (format!("{id}.{domain}"), 3306, true),
            Address::Shared { host, port, tls } => (host.clone(), *port, *tls),
        }
    }

    /// `mysql://…`. Nothing in it needs escaping: names and passwords are letters, digits, `-`, `_`.
    pub fn url(&self, id: &str, user: &str, password: &str) -> String {
        let (host, port, _) = self.host(id);
        format!("mysql://{}:{password}@{host}:{port}/{SCHEMA}", self.login(id, user))
    }
}

pub struct Mysql {
    pub control: Arc<Control>,
    pub users: Users,
    engine: Arc<dyn Engine>,
    address: Address,
}

impl Mysql {
    /// `engine` is made with the catalog's [`Usage`], as it counts in it.
    pub fn new(catalog: Catalog, usage: Arc<Usage>, log: Arc<Log>, engine: Arc<dyn Engine>, region: &str, address: Address) -> Result<Arc<Self>> {
        let users = Users::open(catalog.clone(), address.clone())?;
        let control = Control::new(catalog, log, usage, engine.clone(), region);
        Ok(Arc::new(Self { control, users, engine, address }))
    }
}

impl tenant_control::api::Product for Mysql {
    fn control(&self) -> &Arc<Control> {
        &self.control
    }

    fn connection(&self, d: &Database) -> Value {
        let (host, port, tls) = self.address.host(&d.id);
        json!({ "connection": { "host": host, "port": port, "tls": tls, "schema": SCHEMA } })
    }

    fn detail(&self, d: &Database) -> Result<Value> {
        Ok(json!({ "users": self.users.list(&d.id)? }))
    }
}
