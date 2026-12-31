//! roll mysql's control plane (docs/mysql/README.md; the HTTP contract is
//! docs/mysql/http-api.md): which databases there are ([`tenant_control`]), who may connect to
//! them ([`users`]) and `/v1/mysql` ([`api`]). Running SQL is the [`Engine`]'s ([`engine`]), and
//! connections reach it through [`cluster::Front`].

pub mod api;
pub mod cluster;
mod console;
pub mod engine;
#[cfg(test)]
mod formats;
pub mod held;
pub mod sql;
pub mod users;

use serde_json::{Value, json};
use sql::{Answer, Query};
use std::sync::Arc;
use std::time::Duration;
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
    /// Room for a query of database `id`'s, nothing taken yet.
    fn room_for(&self, id: &str) -> held::Room;
    /// `room`: what the query takes already. It comes back with the answer, which it counts too.
    fn run_in<'a>(&'a self, d: &'a Database, q: Query, room: held::Room) -> Fut<'a, Result<(Answer, held::Room)>>;
    /// For roll itself.
    fn run<'a>(&'a self, d: &'a Database, q: Query) -> Fut<'a, Result<Answer>> {
        Box::pin(async move { Ok(self.run_in(d, q, self.room_for(&d.id)).await?.0) })
    }
    /// End the connections of a user that was changed or deleted: they are what it was. Those on this node.
    fn end_user<'a>(&'a self, login: &'a Login) -> Fut<'a, ()>;
    /// The users made through the API are others now: the database learns it if it is open.
    fn users_changed<'a>(&'a self, id: &'a str) -> Fut<'a, ()>;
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
        let end = async move {
            for l in opened {
                me.end_everywhere(&l).await;
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn(end)),
            Err(_) => tracing::error!(db = of.join(", "), "a leaked password was replaced, and the connections it opened may go on: revoked outside the server"),
        }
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
