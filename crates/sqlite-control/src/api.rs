//! `/v1/sqlite` (docs/sqlite/http-api.md), beside what [`tenant_control::api::routes`] serves.

use crate::tokens::{NewToken, NewTokenBody, Token};
use crate::{Address, Sqlite};
use axum::extract::{DefaultBodyLimit, Path, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlite_server::{DumpFormat, Query, QueryError, Statement};
use sqlite_worker::{Answer, PAGE, Value as Sql, store::MAX_PAGES};
use std::collections::HashMap;
use std::sync::Arc;
use tenant_control::api::{Body, Params, Raw, on_owner, project_of, routes, view};
use tenant_control::{Database, Error, HISTORY_DAYS, MAX_HISTORY_DAYS, PRICES, RECOVER_DAYS, Result, Settings};

/// A query's body: its statements and their values.
const MAX_QUERY_BYTES: usize = 8 << 20;
/// A schema's tables.
const MAX_TABLES: usize = 1000;

type Me = State<Arc<Sqlite>>;

pub fn router(s: Arc<Sqlite>) -> Router {
    let one = "/v1/sqlite/databases/{id}";
    // These open the database, so they run on its owner.
    let owned = Router::new()
        .route(&format!("{one}/query"), post(query).layer(DefaultBodyLimit::max(MAX_QUERY_BYTES)))
        .route(&format!("{one}/schema"), get(schema))
        .route(&format!("{one}/dump"), get(dump))
        // Streamed: the largest database bounds it.
        .route(&format!("{one}/import"), post(import).layer(DefaultBodyLimit::disable()))
        .route_layer(axum::middleware::from_fn_with_state(s.control.clone(), on_owner))
        // Before anything of a body is read, here or at the owner.
        .route_layer(axum::middleware::from_fn_with_state(s.clone(), counted));
    Router::new()
        .route("/v1/sqlite", get(info))
        .route("/v1/sqlite/databases", post(create))
        .route(&format!("{one}/branches"), post(branch))
        .route(&format!("{one}/tokens"), get(tokens).post(create_token))
        .route(&format!("{one}/tokens/{{token}}"), delete(revoke_token))
        .merge(owned)
        .with_state(s.clone())
        .merge(routes(s))
}

async fn info(State(s): Me) -> Json<Value> {
    Json(json!({
        "sqlite_version": sqlite_worker::sqlite_version(),
        "extensions": sqlite_worker::EXTENSIONS,
        "region": s.control.region(),
        "tls": match &s.address { Address::Domain(_) => true, Address::Shared(url) => url.starts_with("https") },
        "defaults": { "history_days": HISTORY_DAYS },
        "limits": {
            "max_history_days": MAX_HISTORY_DAYS,
            "recover_days": RECOVER_DAYS,
            "max_database_bytes": MAX_PAGES as u64 * PAGE as u64,
            "max_answer_bytes": s.engine.cfg.answer_bytes,
            "max_statement_ms": s.engine.cfg.statement_time.as_millis() as u64,
        },
        "pricing": PRICES,
    }))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct CreateBody {
    #[serde(flatten)]
    settings: Settings,
    #[serde(default = "yes")]
    token: bool,
}

/// `201` with the database, and its first token.
fn made(s: &Sqlite, d: &Database, token: bool) -> Result<Response> {
    let mut v = view(s, d);
    if token {
        v["auth"] = json!(s.tokens().create(&d.id, NewTokenBody { name: Some("first".into()), ..Default::default() })?);
    }
    Ok((StatusCode::CREATED, Json(v)).into_response())
}

async fn create(State(s): Me, headers: axum::http::HeaderMap, Body(mut b): Body<CreateBody>) -> Result<Response> {
    b.settings.project = project_of(&headers);
    let d = s.control.create(b.settings).await?;
    made(&s, &d, b.token)
}

#[derive(Deserialize)]
struct BranchBody {
    name: Option<String>,
    at_ms: Option<i64>,
    #[serde(default = "yes")]
    token: bool,
}

async fn branch(State(s): Me, Path(id): Path<String>, Body(b): Body<BranchBody>) -> Result<Response> {
    let d = s.control.branch(&id, b.name, b.at_ms).await?;
    made(&s, &d, b.token)
}

async fn tokens(State(s): Me, Path(id): Path<String>) -> Result<Json<Vec<Token>>> {
    s.control.catalog.live(&id)?;
    Ok(Json(s.tokens().list(&id)?))
}

async fn create_token(State(s): Me, Path(id): Path<String>, Body(b): Body<NewTokenBody>) -> Result<(StatusCode, Json<NewToken>)> {
    Ok((StatusCode::CREATED, Json(s.tokens().create(&id, b)?)))
}

async fn revoke_token(State(s): Me, Path((id, token)): Path<(String, String)>) -> Result<Json<Value>> {
    s.tokens().revoke(&id, &token)?;
    Ok(Json(json!({ "revoked": token })))
}

/// Middleware: requests that use a database count for whoever pays for it, as the data API's do.
async fn counted(State(s): Me, Path(p): Path<HashMap<String, String>>, req: Request, next: Next) -> Response {
    let id = p.get("id").cloned().unwrap_or_default();
    s.counted(&id, MAX_QUERY_BYTES, req, |req| next.run(req)).await
}

async fn query(State(s): Me, Path(id): Path<String>, Raw(body): Raw) -> Result<Response> {
    let d = s.control.catalog.live(&id)?;
    let (q, _read) = match s.server.read_query(&s.engine.who(&id), &body) {
        Ok(q) => q,
        Err(refused) => return Ok(refused.into_response()),
    };
    drop(body);
    let db = s.engine.db(&d.id).await?;
    Ok(match sqlite_server::query(&db, q, &s.engine.cfg).await {
        Ok(answer) => answer.into_response(),
        Err(e) => e.into_response(),
    })
}

#[derive(Deserialize)]
struct DumpQuery {
    format: Option<DumpFormat>,
}

async fn dump(State(s): Me, Path(id): Path<String>, Params(q): Params<DumpQuery>) -> Result<Response> {
    let d = s.control.catalog.live(&id)?;
    let format = q.format.unwrap_or_default();
    let db = s.engine.db(&d.id).await?;
    let mut r = sqlite_server::dump(&db, format).await.into_response();
    // A name is letters, digits, `-` and `_`.
    let name = format!("attachment; filename=\"{}.{}\"", d.name, if format == DumpFormat::Sql { "sql" } else { "db" });
    if r.status().is_success() && let Ok(v) = HeaderValue::from_str(&name) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

/// SQL text can drop tables, which a caller who may only write can't (docs/permissions.md): the
/// gate says through `Capable` whether it also may delete. A file only goes into an empty database.
async fn import(State(s): Me, Path(id): Path<String>, req: Request) -> Result<Response> {
    let d = s.control.catalog.live(&id)?;
    let kind = req.headers().get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
    let file = matches!(kind.split(';').next().unwrap_or_default().trim(), "application/vnd.sqlite3" | "application/x-sqlite3" | "application/octet-stream");
    let ext = req.extensions();
    let deletes = ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Delete));
    if !file && roll_auth::Grant::on(ext).is_some() && !deletes {
        return Err(Error::Forbidden("SQL can drop tables, so importing it needs delete allowed on the database as well as write; a SQLite file needs only write".into()));
    }
    let db = s.engine.db(&d.id).await?;
    Ok(match sqlite_server::import(&db, &kind, req.into_body(), &s.engine.cfg).await {
        Ok(size) => Json(json!({ "size_bytes": size })).into_response(),
        Err(refused) => refused.into_response(),
    })
}

/// The tables, read with SQL like anyone's. SQLite's own tables and those a virtual table keeps
/// its data in are left out.
async fn schema(State(s): Me, Path(id): Path<String>) -> Result<Response> {
    let d = s.control.catalog.live(&id)?;
    let db = s.engine.db(&d.id).await?;
    let read = async |statements: Vec<String>| {
        let statements = statements.into_iter().map(|sql| Statement { sql, params: Default::default() }).collect();
        let a = sqlite_server::query(&db, Query { statements, transaction: true, read_only: true }, &s.engine.cfg).await?;
        Ok::<_, QueryError>(a.results)
    };
    let tables = format!(
        "SELECT s.name, CASE WHEN s.type = 'view' THEN 'view' WHEN l.type = 'virtual' THEN 'virtual' ELSE 'table' END AS kind, s.sql
         FROM sqlite_schema s JOIN pragma_table_list l ON l.schema = 'main' AND l.name = s.name
         WHERE s.type IN ('table', 'view') AND l.type <> 'shadow' AND s.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
         ORDER BY s.name LIMIT {}",
        MAX_TABLES + 1
    );
    let columns = |views: &str| {
        format!(
            "SELECT t.name, c.name, c.type, c.\"notnull\", c.dflt_value, c.pk, c.hidden FROM ({tables}) t, pragma_table_xinfo(t.name) c
             WHERE t.kind {views} 'view' AND c.hidden <> 1 ORDER BY t.name, c.cid"
        )
    };
    let main = vec![
        tables.clone(),
        columns("<>"),
        format!(
            "SELECT t.name, i.name, i.\"unique\", i.partial, c.name, s.sql
             FROM ({tables}) t, pragma_index_list(t.name) i, pragma_index_info(i.name) c LEFT JOIN sqlite_schema s ON s.type = 'index' AND s.name = i.name
             WHERE t.kind = 'table' ORDER BY t.name, i.seq DESC, c.seqno"
        ),
        format!(
            "SELECT t.name, f.id, f.\"from\", f.\"table\", f.\"to\", f.on_update, f.on_delete FROM ({tables}) t, pragma_foreign_key_list(t.name) f
             WHERE t.kind = 'table' ORDER BY t.name, f.id DESC, f.seq"
        ),
        format!("SELECT name, tbl_name, sql FROM sqlite_schema WHERE type = 'trigger' ORDER BY name LIMIT {MAX_TABLES}"),
    ];
    let results: [Answer; 5] = match read(main).await.map(TryInto::try_into) {
        Ok(Ok(results)) => results,
        Ok(Err(_)) => return Err(Error::Internal(anyhow::anyhow!("the schema's queries answered something else"))),
        Err(e) => return Ok(e.into_response()),
    };
    let truncated = results.iter().any(|r| r.ran.truncated);
    let [found, table_columns, indexes, keys, triggers] = results.map(|r| r.rows);
    // A view over a table that is gone has no columns to tell: it is no reason to show nothing.
    let view_columns = read(vec![columns("=")]).await.ok().and_then(|r| r.into_iter().next()).map(|r| r.rows).unwrap_or_default();
    let truncated = truncated || found.len() > MAX_TABLES;

    let mut columns = grouped(table_columns);
    columns.extend(grouped(view_columns));
    let (mut indexes, mut keys) = (grouped(indexes), grouped(keys));
    let list: Vec<Value> = found
        .iter()
        .take(MAX_TABLES)
        .map(|t| {
            let name = text(&t[0]);
            json!({
                "name": name,
                "kind": plain(&t[1]),
                "sql": plain(&t[2]),
                "columns": columns.remove(&name).unwrap_or_default().iter().map(|c| json!({
                    "name": plain(&c[1]), "type": plain(&c[2]), "not_null": truth(&c[3]), "default": plain(&c[4]), "primary_key": plain(&c[5]), "generated": matches!(c[6], Sql::Integer(2 | 3)),
                })).collect::<Vec<_>>(),
                "indexes": parts(indexes.remove(&name).unwrap_or_default()).iter().map(|rows| json!({
                    "name": plain(&rows[0][1]), "unique": truth(&rows[0][2]), "partial": truth(&rows[0][3]), "sql": plain(&rows[0][5]),
                    "columns": rows.iter().map(|r| plain(&r[4])).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "foreign_keys": parts(keys.remove(&name).unwrap_or_default()).iter().map(|rows| json!({
                    "table": plain(&rows[0][3]), "on_update": plain(&rows[0][5]), "on_delete": plain(&rows[0][6]),
                    "columns": rows.iter().map(|r| plain(&r[2])).collect::<Vec<_>>(), "references": rows.iter().map(|r| plain(&r[4])).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let triggers: Vec<Value> = triggers.iter().map(|t| json!({ "name": plain(&t[0]), "table": plain(&t[1]), "sql": plain(&t[2]) })).collect();
    Ok(Json(json!({ "tables": list, "triggers": triggers, "truncated": truncated })).into_response())
}

type Row = Vec<Sql>;

/// What a schema's own rows hold, as JSON.
fn plain(v: &Sql) -> Value {
    match v {
        Sql::Text(t) => json!(t),
        Sql::Integer(i) => json!(i),
        _ => Value::Null,
    }
}

fn text(v: &Sql) -> String {
    match v {
        Sql::Text(t) => t.clone(),
        _ => String::new(),
    }
}

fn truth(v: &Sql) -> bool {
    matches!(v, Sql::Integer(i) if *i != 0)
}

/// Rows by the table their first column names, in their order.
fn grouped(rows: Vec<Row>) -> HashMap<String, Vec<Row>> {
    let mut by: HashMap<String, Vec<Row>> = HashMap::new();
    for r in rows {
        by.entry(text(&r[0])).or_default().push(r);
    }
    by
}

/// A table's rows cut where the second column (an index's name, a key's number) changes.
fn parts(rows: Vec<Row>) -> Vec<Vec<Row>> {
    let mut out: Vec<Vec<Row>> = Vec::new();
    for r in rows {
        match out.last_mut() {
            Some(last) if last[0][1] == r[1] => last.push(r),
            _ => out.push(vec![r]),
        }
    }
    out
}
