//! roll sqlite's control plane (docs/sqlite/README.md; the HTTP contract is
//! docs/sqlite/http-api.md): which databases there are ([`tenant_control`]), who may connect to
//! them ([`tokens`]), `/v1/sqlite` ([`api`]), the databases open on this node ([`engine`]), and the
//! way to the data API for every request that names a database ([`data`]).

pub mod api;
pub mod data;
pub mod engine;
#[cfg(test)]
mod formats;
pub mod tokens;

use engine::Engine;
use serde_json::{Value, json};
use sqlite_server::Takes;
use axum::extract::Request;
use axum::response::Response;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;
use tenant_control::{Catalog, Control, Database, Product, Result, Usage};
use tokens::Tokens;

pub const PRODUCT: Product = Product { name: "sqlite", id_prefix: "sq-" };

/// Where clients reach the data API.
#[derive(Clone, Debug)]
pub enum Address {
    /// Behind roll cloud's edge: each database at `<id>.<domain>`, over TLS.
    Domain(String),
    /// Every database at one address (`http://127.0.0.1:56390`); the token names it.
    Shared(String),
}

impl Address {
    /// The database that a request's host names, behind the edge.
    pub(crate) fn names(&self, host: Option<&str>) -> Option<String> {
        let (Address::Domain(domain), Some(host)) = (self, host) else { return None };
        let host = host.rsplit_once(':').map_or(host, |(h, _)| h).to_ascii_lowercase();
        host.strip_suffix(domain.as_str())?.strip_suffix('.').filter(|id| !id.contains('.')).map(str::to_string)
    }
}

pub struct Sqlite {
    pub control: Arc<Control>,
    pub engine: Arc<Engine>,
    address: Address,
    /// The data API, one for this node whichever way a request comes in: rolld's own port, the edge, or
    /// another node. They share its budgets, and the streams that wait for their client's next request.
    server: Arc<sqlite_server::Server>,
}

impl Sqlite {
    /// `store` is on the log both products share; `worker` says how SQLite's processes start,
    /// `idle` how long a database stays open after its last request ([`engine::IDLE`]), and `sockets` how many WebSockets there may be.
    pub fn new(catalog: Catalog, store: Arc<sqlite_store::Store>, worker: sqlite_worker::Config, idle: Duration, region: &str, address: Address, sockets: sqlite_worker::Share) -> Result<Arc<Self>> {
        let usage = Usage::new(catalog.clone());
        let engine = Engine::start(store.clone(), worker, usage.clone(), catalog.clone(), idle, sockets)?;
        let control = Control::new(catalog, store.log().clone(), usage, engine.clone(), region);
        engine.counts_for(&control);
        let server = engine.server(&address);
        Ok(Arc::new(Self { control, engine, address, server }))
    }

    /// `run` a request for database `id`, counted for whoever pays for it: its place among those served at a
    /// time, and its body, which is here before it runs and has at most `most` bytes. An import's isn't: it
    /// may take as long as a whole database does.
    pub(crate) async fn counted<F: Future<Output = Response>>(&self, id: &str, most: usize, req: Request, run: impl FnOnce(Request) -> F) -> Response {
        // (A stream doesn't say how long it is, so nobody on its way keeps it to send it again.)
        let takes = if req.uri().path().ends_with("/import") { Takes::Stream } else { Takes::Whole(most) };
        self.server.intake().enter(&self.engine.who(id), takes, req, run).await
    }

    /// Before rolld stops: every WebSocket is closed, once what it runs is answered, and no new one is taken.
    pub async fn drain(&self) {
        self.server.close_sockets().await
    }

    pub fn tokens(&self) -> &Tokens {
        &self.engine.tokens
    }
}

impl tenant_control::api::Product for Sqlite {
    fn control(&self) -> &Arc<Control> {
        &self.control
    }

    fn connection(&self, d: &Database) -> Value {
        match &self.address {
            Address::Domain(domain) => json!({ "url": format!("libsql://{}.{domain}", d.id), "http_url": format!("https://{}.{domain}", d.id) }),
            Address::Shared(url) => json!({ "url": url, "http_url": url }),
        }
    }

    fn detail(&self, d: &Database) -> Result<Value> {
        Ok(json!({ "tokens": self.tokens().count(&d.id)? }))
    }
}
