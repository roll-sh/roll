//! roll sqlite and roll mysql in rolld (docs/databases/README.md): their control planes, their
//! data planes' listeners, and the one log of this node that both write through.
//!
//! On a node of its own the catalogs are SQLite files under `--home`. On a cluster backend they are
//! in the shared system database (schemas `sqlite` and `mysql`), each database is served by the
//! holder of its lease, and every listener gets a request there.

use crate::Args;
use crate::products::{Product, Products};
use mysql_control::Mysql;
use pg_storage::StorageConfig;
use roll_workspace::{Kind, Workspace};
use sqlite_control::Sqlite;
use std::path::Path;
use std::sync::Arc;
use tenant_control::{Catalog, Control, Usage};
use tenant_log::{Log, LogConfig};
use tokio::net::TcpListener;

pub struct Databases {
    log: Arc<Log>,
    pub sqlite: Option<Arc<Sqlite>>,
    pub mysql: Option<Arc<Mysql>>,
    /// rolld's own port of the data API, bound at start, until it's served.
    pub sqlite_listener: Option<TcpListener>,
}

/// A product's catalog: a file of this node's, or a schema of the cluster's system database.
fn catalog(args: &Args, home: &Path, clustered: bool, product: tenant_control::Product) -> anyhow::Result<Catalog> {
    let db = if clustered {
        let url = args.code.cluster.system_database.clone().or_else(|| args.code.code_database.clone()).filter(|u| !u.is_empty());
        let Some(url) = url else {
            anyhow::bail!("roll {} in a cluster needs the system database (ROLL_SYSTEM_DATABASE): every node must see the same catalog", product.name);
        };
        code_sql::Db::connect(&url, product.name, code_sql::PgOptions { max_connections: args.db_budget()?.databases, ca: args.code.code_db_ca.clone(), ..Default::default() })?
    } else {
        code_sql::Db::open_sqlite(&home.join(format!("{}.db", product.name)), code_sql::SqliteOptions::default())?
    };
    Ok(Catalog::open(db, product)?)
}

impl Databases {
    /// `None` with both products off: then there is no log either.
    pub async fn start(args: &Args, home: &Path, storage: &StorageConfig, cluster: &Arc<roll_cluster::Cluster>, on: Products) -> anyhow::Result<Option<Databases>> {
        if !on.on(Product::Sqlite) && !on.on(Product::Mysql) {
            return Ok(None);
        }
        let clustered = cluster.backend_name() != "memory";
        anyhow::ensure!(!clustered || !matches!(storage, StorageConfig::Local(_)), "roll sqlite and roll mysql in a cluster need S3 (--s3-bucket): the other nodes can't read a local directory");
        let home = home.join("databases");
        std::fs::create_dir_all(&home)?;
        let node = if clustered { cluster.node_id().to_string() } else { args.node.clone() };
        let log = Log::start(&node, pg_storage::Objects::new(storage)?, LogConfig::default()).await?;
        let domain = |product: &str| args.edge.enabled.then(|| args.edge.hostnames().product_domain(product));
        let region = if args.edge.enabled { args.edge.region.as_str() } else { "local" };

        let mut sqlite_listener = None;
        let sqlite = if on.on(Product::Sqlite) {
            let catalog = catalog(args, &home, clustered, sqlite_control::PRODUCT)?;
            let cache = home.join("sqlite-cache");
            let store = sqlite_store::Store::start(log.clone(), sqlite_store::StoreConfig { disk: Some((cache, args.sqlite_cache_mb << 20)), ..Default::default() })?;
            let worker = sqlite_worker::Config::new(sqlite_worker::Program::this()?);
            let address = match domain("sqlite") {
                Some(d) => sqlite_control::Address::Domain(d),
                None => sqlite_control::Address::Shared(format!("http://{}:{}", args.public_host, args.sqlite.port())),
            };
            sqlite_listener = Some(crate::listen::bind(args.sqlite)?);
            Some(Sqlite::new(catalog, store, worker, sqlite_control::engine::IDLE, region, address)?)
        } else {
            None
        };
        let mysql = if on.on(Product::Mysql) {
            let catalog = catalog(args, &home, clustered, mysql_control::PRODUCT)?;
            let usage = Usage::new(catalog.clone());
            let engine = mysql_control::engine::Engine::start(log.clone(), usage.clone())?;
            let address = match domain("mysql") {
                Some(d) => mysql_control::Address::Domain(d),
                None => mysql_control::Address::Shared { host: args.public_host.clone(), port: args.mysql.port(), tls: false },
            };
            Some(Mysql::new(catalog, usage, log.clone(), engine, region, address)?)
        } else {
            None
        };
        let me = Databases { log, sqlite, mysql, sqlite_listener };
        if clustered {
            me.controls().iter().for_each(|(_, c)| c.join(cluster.clone()));
        }
        tenant_control::spawn_housekeeping(me.controls().into_iter().map(|(_, c)| c).collect());
        Ok(Some(me))
    }

    fn controls(&self) -> Vec<(Kind, Arc<Control>)> {
        let sqlite = self.sqlite.iter().map(|s| (Kind::Sqlite, s.control.clone()));
        sqlite.chain(self.mysql.iter().map(|m| (Kind::Mysql, m.control.clone()))).collect()
    }

    /// Branches are at home in their parents' projects, and a purged database leaves its own.
    pub fn at_home_in(&self, workspace: &Arc<Workspace>) {
        for (kind, control) in self.controls() {
            let follow = branch_follows(workspace.clone(), kind);
            control.on_branch(Box::new(move |parent, branch| follow(&parent.id, &branch.id)));
            let ws = workspace.clone();
            control.on_purged(Box::new(move |id| {
                if let Err(e) = ws.forget_resource(kind, id) {
                    tracing::warn!(id, error = %e, "taking a purged database off its project failed");
                }
            }));
        }
    }

    /// Tokens and passwords found where anyone reads them stop working.
    pub fn revoke_leaked(&self, access: &roll_access::Access) {
        fn said(what: &str, r: tenant_control::Result<Option<String>>) -> Option<String> {
            match r {
                Ok(db) => db.map(|db| format!("{what} of {db}")),
                Err(e) => {
                    tracing::error!(error = %e, "revoking a leaked credential failed");
                    None
                }
            }
        }
        if let Some(s) = self.sqlite.clone() {
            access.on_leaked(roll_auth::credentials::SQLITE_TOKEN_PREFIX, move |secret, _| said("a roll sqlite token", s.tokens().revoke_leaked(secret)));
        }
        if let Some(m) = self.mysql.clone() {
            access.on_leaked(roll_auth::credentials::MYSQL_PASSWORD_PREFIX, move |secret, _| said("a roll mysql user's password", m.users.revoke_leaked(secret)));
        }
    }

    /// `/v1/sqlite` and `/v1/mysql`.
    pub fn routes(&self) -> axum::Router {
        let mut r = axum::Router::new();
        if let Some(s) = &self.sqlite {
            r = r.merge(sqlite_control::api::router(s.clone()));
        }
        if let Some(m) = &self.mysql {
            r = r.merge(mysql_control::api::router(m.clone()));
        }
        r
    }

    /// roll sqlite's data API, for any database.
    pub fn sqlite_data(&self) -> Option<axum::Router> {
        self.sqlite.clone().map(sqlite_control::data::router)
    }

    /// What other nodes forward here (their databases are open on this one).
    pub fn internal(&self, router: axum::Router) -> axum::Router {
        match &self.sqlite {
            Some(s) if s.control.cluster().is_some() => router.merge(sqlite_control::data::internal_router(s.clone())),
            _ => router,
        }
    }

    pub async fn shutdown(&self) -> anyhow::Result<()> {
        for (_, c) in self.controls() {
            c.shutdown().await;
        }
        self.log.flush().await?;
        Ok(())
    }
}

/// Puts a branch at home in its parent's workspace project: a copy of the project's data is the
/// project's (docs/members.md, "The canvas rule"). Its home only, not the canvas: previews and
/// environments with data of their own make branches all day, and the home is what people's rules
/// read. An error undoes the branch.
pub fn branch_follows(ws: Arc<Workspace>, kind: Kind) -> impl Fn(&str, &str) -> Result<(), String> + Send + Sync {
    move |parent, branch| {
        let home = || -> roll_workspace::Result<()> {
            let Some(project) = ws.home_of(kind, parent)? else { return Ok(()) };
            ws.set_home(&roll_workspace::Actor::operator(), &project, kind, branch, true)?;
            match ws.home_of(kind, branch)? {
                Some(p) if p == project => Ok(()),
                other => Err(roll_workspace::Error::Conflict(format!("its home is {other:?}, not {project}"))),
            }
        };
        match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
            Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(home),
            _ => home(),
        }
        .map_err(|e| e.to_string())
    }
}
