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
use users::{Login, Users};

pub const PRODUCT: Product = Product { name: "mysql", id_prefix: "my-" };
/// What a new database holds: one of MySQL's own databases, and a user with full access.
pub const SCHEMA: &str = "app";
pub const USER: &str = "app";

/// Runs SQL on databases. It opens a database on its first use and lets it go soon after its last;
/// it counts what they did in the [`Usage`] it was made with. Its methods are called on the
/// database's owner only.
pub trait Engine: tenant_control::Engine {
    fn run<'a>(&'a self, d: &'a Database, q: Query) -> Fut<'a, Result<Answer>>;
    /// End the connections of a user that was changed or deleted: they are what it was. Those on this node.
    fn end_user<'a>(&'a self, login: &'a Login) -> Fut<'a, ()>;
    /// The users made through the API are others now: the database learns it if it is open.
    fn users_changed<'a>(&'a self, id: &'a str) -> Fut<'a, ()>;
    /// Drop a user that was made in SQL (`name@host`), as DROP USER does, with its account and its login.
    fn drop_user<'a>(&'a self, d: &'a Database, user: &'a str) -> Fut<'a, Result<()>> {
        let drop = format!("DROP USER {}", quoted(user));
        Box::pin(async move { self.run(d, about_accounts(drop)).await.map(|_| ()) })
    }
    /// Give a user that was made in SQL a password (one of roll's: nothing in it needs escaping).
    fn change_password<'a>(&'a self, d: &'a Database, user: &'a str, password: &'a str) -> Fut<'a, Result<()>> {
        let change = format!("ALTER USER {} IDENTIFIED BY '{password}'", quoted(user));
        Box::pin(async move { self.run(d, about_accounts(change)).await.map(|_| ()) })
    }
    /// What [`api`]'s info says of it: `mysql_version` and `limits`.
    fn info(&self) -> Value;
}

/// `name@host`, for SQL. (Backticks quote whatever the session's sql_mode says.)
fn quoted(user: &str) -> String {
    let (name, host) = user.rsplit_once('@').unwrap_or((user, "%"));
    let quoted = |s: &str| format!("`{}`", s.replace('`', "``"));
    format!("{}@{}", quoted(name), quoted(host))
}

fn about_accounts(sql: String) -> Query {
    Query { statements: vec![sql::Statement::new(sql)], read_only: false, accounts: true, schema: None }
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

    /// A password was found where anyone reads it: nobody logs in with it any more, and who came in with it
    /// goes, on whichever node they are. Answers which databases it opened.
    pub fn revoke_leaked(self: &Arc<Self>, password: &str) -> Result<Option<String>> {
        let opened = self.users.revoke_leaked(password)?;
        if opened.is_empty() {
            return Ok(None);
        }
        let mut of: Vec<_> = opened.iter().map(|l| l.db.clone()).collect();
        of.dedup();
        let me = self.clone();
        tokio::spawn(async move {
            for l in opened {
                me.end_everywhere(&l).await;
            }
        });
        Ok(Some(of.join(", ")))
    }

    /// End a user's connections where their sessions are awake: on the node that serves the database. One
    /// that is asleep, or moves meanwhile, shows its password again when it wakes. No lease is taken for it.
    async fn end_everywhere(&self, login: &Login) {
        self.engine.end_user(login).await;
        let Some(cluster) = self.control.cluster() else { return };
        let key = tenant_control::lease_key(PRODUCT, &login.db);
        for attempt in 0..8 {
            let (c, k) = (cluster.clone(), key.clone());
            match tokio::task::spawn_blocking(move || c.lease_record(&k)).await {
                Ok(Ok(None)) => return,
                Ok(Ok(Some((node, _)))) if node == cluster.node_id() => return self.engine.end_user(login).await,
                Ok(Ok(Some((node, _)))) => {
                    if let Some(node) = cluster.nodes().into_iter().find(|n| n.id == node)
                        && cluster.forward(&node, api::end_user(login), 0).await.status().is_success()
                    {
                        return;
                    }
                }
                Ok(Err(e)) => tracing::warn!(db = login.db, error = %e, "whose a database is couldn't be read"),
                Err(_) => {}
            }
            tokio::time::sleep(Duration::from_millis(100 << attempt)).await;
        }
        tracing::error!(db = login.db, user = login.user, "a leaked password was replaced, and the connections it opened may go on: the database's node didn't answer");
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
