//! The Tasks servers of a fleet, beside the default one: what each is called and whether it's
//! protected. The cell's log has their data and knows them by id alone, and only its leader has it
//! open. This list is in the system database (SQLite on a node alone), so every node can read it.
//!
//! - **The data decides.** A server exists while the log has it. The leader puts the list right by
//!   that when the cell opens and after every delete ([`Servers::settle`]): what the log has and
//!   the list doesn't is written down, what the list has and the log doesn't is taken off it. So a
//!   list that's behind (a crash, a leader of the version before, which knows no list) costs a
//!   name, and nothing here ever deletes data because the list doesn't know it.
//! - **Ids.** A new one is `tsk_…`. One made at `/_roll/tenants` has the name somebody chose as its
//!   id: `a-z`, `0-9` and `-`, so never a `tsk_…`.
// A refusal here is the answer itself (an axum `Response`), carried up with `?`.
#![allow(clippy::result_large_err)]

use crate::store::log::DEFAULT_TENANT;
use crate::tenants::{Cell, error, internal, unauthorized};
use axum::extract::{Path, Request, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use code_sql::{Db, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use tracing::{info, warn};

/// The longest name.
const MAX_NAME: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Server {
    pub id: String,
    /// What people call it. Two may have the same one.
    pub name: String,
    /// Whether what it holds is the kind only an admin should change.
    pub protected: bool,
    /// Where its API is: `/t/<id>/v1/tasks`, or `/v1/tasks` for the default one.
    pub path: String,
    /// Milliseconds. `None`: it wasn't made through this list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS tasks_servers (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, protected INTEGER NOT NULL, created_at INTEGER
);
"#;
const COLS: &str = "id, name, protected, created_at";

fn server(r: &Row) -> code_sql::Result<Server> {
    let id: String = r.get(0)?;
    Ok(Server { path: format!("/t/{id}/v1/tasks"), id, name: r.get(1)?, protected: r.get(2)?, created_at: r.get(3)? })
}

/// Told of one that's gone.
pub type OnDeleted = Box<dyn Fn(&str) + Send + Sync>;

pub struct Servers {
    db: Db,
    on_deleted: OnceLock<OnDeleted>,
    /// One at a time: a server is in the list a moment before its data is there, and
    /// [`Servers::settle`] must not take it for one that's gone.
    changing: tokio::sync::Mutex<()>,
}

impl Servers {
    pub fn open(db: Db) -> anyhow::Result<Self> {
        db.ensure_schema(SCHEMA)?;
        Ok(Self { db, on_deleted: OnceLock::new(), changing: tokio::sync::Mutex::new(()) })
    }

    /// In a SQLite file of its own (a node alone; in tests with `ROLL_CODE_TEST_DATABASE` set, a
    /// fresh Postgres schema).
    pub fn sqlite(path: &std::path::Path) -> anyhow::Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Self::open(Db::open_or_test(&code_sql::Target::Sqlite(path.to_path_buf()), "tasks")?)
    }

    /// Call `f(id)` for each one that's gone.
    pub fn on_deleted(&self, f: OnDeleted) {
        let _ = self.on_deleted.set(f);
    }

    pub fn get(&self, id: &str) -> code_sql::Result<Option<Server>> {
        self.db.query_row(&format!("SELECT {COLS} FROM tasks_servers WHERE id = ?1"), [id], server).optional()
    }

    pub fn list(&self) -> code_sql::Result<Vec<Server>> {
        self.db.query(&format!("SELECT {COLS} FROM tasks_servers ORDER BY created_at IS NOT NULL, created_at, id"), (), server)
    }

    fn insert(&self, name: &str, protected: bool) -> code_sql::Result<Server> {
        let (id, now) = (crate::ids::new_id("tsk"), self.db.now_ms()?);
        self.db.execute(&format!("INSERT INTO tasks_servers ({COLS}) VALUES (?1, ?2, ?3, ?4)"), params![id, name, protected, now])?;
        Ok(Server { path: format!("/t/{id}/v1/tasks"), id, name: name.into(), protected, created_at: Some(now) })
    }

    /// Change its name, its protection or both. `None`: there's none.
    fn change(&self, id: &str, name: Option<&str>, protected: Option<bool>) -> code_sql::Result<Option<Server>> {
        self.db.execute("UPDATE tasks_servers SET name = COALESCE(?2, name), protected = COALESCE(?3, protected) WHERE id = ?1", params![id, name, protected])?;
        self.get(id)
    }

    /// Write down one that's there already, called by its id. Protected: only the operator has
    /// reached it so far.
    fn adopt(&self, id: &str) -> code_sql::Result<()> {
        self.db.execute("INSERT INTO tasks_servers (id, name, protected) VALUES (?1, ?1, 1) ON CONFLICT DO NOTHING", [id]).map(|_| ())
    }

    fn forget(&self, id: &str) -> code_sql::Result<()> {
        self.db.execute("DELETE FROM tasks_servers WHERE id = ?1", [id]).map(|_| ())
    }

    /// Put the list right by what the cell has, as its leader. It never touches the data.
    pub(crate) async fn settle(self: &Arc<Self>, cell: &Cell) -> anyhow::Result<()> {
        let _one = self.changing.lock().await;
        let here = cell.stored();
        self.sql(move |s| {
            let listed: Vec<String> = s.list()?.into_iter().map(|s| s.id).collect();
            for id in here.iter().filter(|id| *id != DEFAULT_TENANT && !listed.contains(id)) {
                info!(server = id, "tasks: a server that wasn't in the list is now");
                s.adopt(id)?;
            }
            for id in listed.iter().filter(|id| !here.contains(id)) {
                s.forget(id)?;
                if let Some(f) = s.on_deleted.get() {
                    f(id);
                }
            }
            Ok(())
        })
        .await
    }

    async fn sql<T: Send + 'static>(self: &Arc<Self>, f: impl FnOnce(&Servers) -> code_sql::Result<T> + Send + 'static) -> anyhow::Result<T> {
        let s = self.clone();
        Ok(tokio::task::spawn_blocking(move || f(&s)).await??)
    }
}

#[derive(Clone)]
struct Api {
    cell: Arc<Cell>,
    servers: Arc<Servers>,
}

impl Api {
    /// Before anything is answered from the list: a server whose data is here and that the list
    /// doesn't know yet (the cell has just opened, or putting it right failed) would look deleted.
    async fn caught_up(&self) -> anyhow::Result<()> {
        let listed = self.servers.sql(|s| s.list()).await?;
        if self.cell.stored().iter().any(|id| id != DEFAULT_TENANT && !listed.iter().any(|s| s.id == *id)) {
            self.servers.settle(&self.cell).await?;
        }
        Ok(())
    }
}

/// `/v1/tasks/servers`, on the cell's leader, for whoever `/_roll/tenants` is for: the node's
/// admin. A server's own API key opens its API, never this.
pub(crate) fn router(cell: Arc<Cell>, servers: Arc<Servers>) -> Router {
    Router::new()
        .route("/v1/tasks/servers", get(list).post(create))
        .route("/v1/tasks/servers/{id}", get(one).patch(change).delete(delete))
        .layer(axum::middleware::from_fn_with_state(cell.clone(), only_admins))
        .with_state(Api { cell, servers })
}

/// Whether a request may have deleted a server, or made one that isn't in the list: the list is
/// put right after it.
pub(crate) fn unsettles(method: &Method, path: &str) -> bool {
    (method == Method::DELETE && path.starts_with("/v1/tasks/servers/")) || (method != Method::GET && path.starts_with("/_roll/tenants"))
}

async fn only_admins(State(cell): State<Arc<Cell>>, req: Request, next: axum::middleware::Next) -> Response {
    if !cell.is_admin(req.headers(), roll_auth::Operator::on(req.extensions())) {
        return unauthorized();
    }
    next.run(req).await
}

fn default_one() -> Server {
    Server { id: DEFAULT_TENANT.into(), name: DEFAULT_TENANT.into(), protected: true, path: "/v1/tasks".into(), created_at: None }
}

fn none(id: &str) -> Response {
    error(StatusCode::NOT_FOUND, format!("there's no Tasks server {id}"))
}

/// A name as it's kept, or why it can't be one.
fn valid_name(name: &str) -> Result<&str, Response> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME || name.chars().any(char::is_control) {
        return Err(error(StatusCode::BAD_REQUEST, format!("a name is 1 to {MAX_NAME} characters")));
    }
    Ok(name)
}

async fn list(State(a): State<Api>) -> Response {
    if let Err(e) = a.caught_up().await {
        return internal(e);
    }
    match a.servers.sql(|s| s.list()).await {
        Ok(all) => Json(std::iter::once(default_one()).chain(all).collect::<Vec<_>>()).into_response(),
        Err(e) => internal(e),
    }
}

async fn one(State(a): State<Api>, Path(id): Path<String>) -> Response {
    if id == DEFAULT_TENANT {
        return Json(default_one()).into_response();
    }
    if let Err(e) = a.caught_up().await {
        return internal(e);
    }
    let asked = id.clone();
    match a.servers.sql(move |s| s.get(&asked)).await {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => none(&id),
        Err(e) => internal(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct New {
    name: String,
    #[serde(default)]
    protected: bool,
}

async fn create(State(a): State<Api>, Json(b): Json<New>) -> Response {
    let name = match valid_name(&b.name) {
        Ok(n) => n.to_string(),
        Err(r) => return r,
    };
    let _one = a.servers.changing.lock().await;
    let s = match a.servers.sql(move |l| l.insert(&name, b.protected)).await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    if let Err(e) = a.cell.add(&s.id).await {
        // Nobody was given it. Should this fail too, the list is put right when the cell opens next.
        let id = s.id.clone();
        if let Err(e) = a.servers.sql(move |l| l.forget(&id)).await {
            warn!(server = s.id, error = %e, "tasks: taking a server that wasn't made off the list failed");
        }
        return internal(e);
    }
    info!(server = s.id, name = s.name, "tasks: server made");
    (StatusCode::CREATED, Json(s)).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    name: Option<String>,
    protected: Option<bool>,
}

async fn change(State(a): State<Api>, Path(id): Path<String>, Json(b): Json<Change>) -> Response {
    if id == DEFAULT_TENANT {
        return error(StatusCode::BAD_REQUEST, "the default Tasks server is the operator's: it has no name or protection to change");
    }
    let name = match b.name.as_deref().map(valid_name).transpose() {
        Ok(n) => n.map(str::to_string),
        Err(r) => return r,
    };
    if let Err(e) = a.caught_up().await {
        return internal(e);
    }
    let asked = id.clone();
    match a.servers.sql(move |s| s.change(&asked, name.as_deref(), b.protected)).await {
        Ok(Some(s)) => Json(s).into_response(),
        Ok(None) => none(&id),
        Err(e) => internal(e),
    }
}

/// Its data goes; the list follows ([`unsettles`]).
async fn delete(State(a): State<Api>, Path(id): Path<String>) -> Response {
    if id == DEFAULT_TENANT {
        return error(StatusCode::BAD_REQUEST, "the default Tasks server can't be deleted");
    }
    match a.cell.delete(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => none(&id),
        Err(e) => internal(e),
    }
}
