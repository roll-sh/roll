//! `/v1/mysql` (docs/mysql/http-api.md), beside what [`tenant_control::api::routes`] serves.

use crate::sql::{Answer, Params as SqlParams, Query, Rows, Statement, Value as Sql};
use crate::users::{Access, Login, MAX_USERS, NewUser, User, Users, no_such};
use crate::{Address, Mysql, SCHEMA, USER};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tenant_control::api::{Body, ChangedNothing, Params, on_owner, project_of, routes, view, whole, with};
use tenant_control::sql::MAX_STATEMENTS;
use tenant_control::{Database, Error, HISTORY_DAYS, MAX_HISTORY_DAYS, PRICES, RECOVER_DAYS, Result, Settings};

/// A query's body: its statements and their values.
const MAX_QUERY_BYTES: usize = 8 << 20;
/// A schema's tables.
const MAX_TABLES: usize = 1000;
/// What their CREATE statements may take together; those after it are left out.
const MAX_DDL_BYTES: usize = 8 << 20;

type Me = State<Arc<Mysql>>;

pub fn router(s: Arc<Mysql>) -> Router {
    let one = "/v1/mysql/databases/{id}";
    // These act on the database where it is open, so they run on its owner.
    let owned = Router::new()
        .route(&format!("{one}/query"), post(query).layer(DefaultBodyLimit::max(MAX_QUERY_BYTES)))
        .route(&format!("{one}/schema"), get(schema))
        .route(&format!("{one}/users"), post(create_user))
        .route(&format!("{one}/users/{{user}}"), delete(delete_user))
        .route(&format!("{one}/users/{{user}}/password"), post(new_password))
        .route_layer(axum::middleware::from_fn_with_state(s.control.clone(), on_owner));
    Router::new()
        .route("/v1/mysql", get(info))
        .route("/v1/mysql/databases", post(create))
        .route(&format!("{one}/branches"), post(branch))
        .route(&format!("{one}/users"), get(users))
        .merge(owned)
        .with_state(s.clone())
        .merge(routes(s))
}

async fn info(State(s): Me) -> Json<Value> {
    let mut engine = s.engine.info();
    let tls = match &s.address {
        Address::Domain(_) => true,
        Address::Shared { tls, .. } => *tls,
    };
    Json(json!({
        "mysql_version": engine["mysql_version"].take(),
        "region": s.control.region(),
        "tls": tls,
        "defaults": { "history_days": HISTORY_DAYS, "schema": SCHEMA },
        "limits": with(engine["limits"].take(), json!({ "max_history_days": MAX_HISTORY_DAYS, "recover_days": RECOVER_DAYS, "max_users": MAX_USERS })),
        "pricing": PRICES,
    }))
}

/// Where a node hears from another that a user's connections are to end.
pub(crate) const END_USER: &str = "/internal/mysql/end-user";

pub(crate) fn end_user(login: &Login) -> axum::extract::Request {
    let body = serde_json::to_vec(login).expect("a login is JSON");
    axum::http::Request::post(END_USER).extension(roll_cluster::Own).header("content-type", "application/json").body(body.into()).expect("a path of ours")
}

/// The internal API's part, for requests signed by a node of the cluster.
pub fn internal_router(s: Arc<Mysql>) -> Router {
    let end = async |State(s): Me, axum::Json(login): axum::Json<Login>| s.engine.end_user(&login).await;
    let r = Router::new().route(END_USER, post(end)).with_state(s.clone());
    match s.control.cluster() {
        Some(c) => r.layer(axum::middleware::from_fn_with_state(c.clone(), roll_cluster::require_signed)),
        None => r,
    }
}

/// `201` with the database, and its first user.
fn made(s: &Mysql, d: &Database) -> Result<Response> {
    let user = s.users.create(&d.id, USER, Access::Full)?;
    Ok((StatusCode::CREATED, Json(with(view(s, d), json!({ "user": user })))).into_response())
}

async fn create(State(s): Me, headers: axum::http::HeaderMap, Body(mut settings): Body<Settings>) -> Result<Response> {
    settings.project = project_of(&headers);
    let d = s.control.create(settings).await?;
    made(&s, &d)
}

#[derive(Deserialize)]
struct BranchBody {
    name: Option<String>,
    at_ms: Option<i64>,
}

async fn branch(State(s): Me, Path(id): Path<String>, Body(b): Body<BranchBody>) -> Result<Response> {
    let d = s.control.branch(&id, b.name, b.at_ms).await?;
    made(&s, &d)
}

async fn users(State(s): Me, Path(id): Path<String>) -> Result<Json<Vec<User>>> {
    s.control.catalog.live(&id)?;
    Ok(Json(s.users.list(&id)?))
}

#[derive(Deserialize)]
struct UserBody {
    name: String,
    #[serde(default)]
    access: Access,
}

async fn create_user(State(s): Me, Path(id): Path<String>, Body(b): Body<UserBody>) -> Result<(StatusCode, Json<NewUser>)> {
    Users::check_name(&b.name)?;
    // A role, or in a branch a user that its parent made in SQL, is an account of the database's alone.
    if !s.users.knows(&id, &b.name)? {
        let asked = Statement { sql: "SELECT COUNT(*) FROM information_schema.USER_ATTRIBUTES WHERE USER = ?".into(), params: SqlParams::Values(vec![Sql::Text(b.name.clone())]) };
        let there = accounts(&s, &id, asked).await?;
        if there.results.first().and_then(|r| r.rows.first()?.first()).is_some_and(|n| *n != Sql::Integer(0)) {
            return Err(Error::conflict("exists", format!("the database has a user or a role {} already, made in SQL: DROP USER or DROP ROLE frees the name", b.name)));
        }
    }
    let new = s.users.create(&id, &b.name, b.access)?;
    s.engine.users_changed(&id).await;
    Ok((StatusCode::CREATED, Json(new)))
}

/// The answer is a credential: a grant needs `reveal` beside the `admin` the gate asked for, which
/// it says through `Capable`.
async fn new_password(State(s): Me, Path((id, user)): Path<(String, String)>, ext: axum::http::Extensions) -> Result<Json<NewUser>> {
    let reveals = ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Reveal));
    if roll_auth::Grant::on(&ext).is_some() && !reveals {
        return Err(Error::Forbidden(format!("a new password for {user} is a credential: it needs reveal allowed on the database as well as admin")));
    }
    let login = s.users.login(&id, &user)?;
    // (Whoever came in with the old one goes, also if nobody waits for the new one.)
    whole(async move {
        let new = async {
            if !s.users.is_of_sql(&id, &user)? {
                return s.users.rotate(&id, &user);
            }
            // (By the database: it knows when the password was set, and that it hasn't expired.)
            let password = crate::users::new_password();
            match of_account(&s, &id, &user, |who| format!("ALTER USER {who} IDENTIFIED BY '{password}'")).await? {
                true => s.users.with(&id, &user, password),
                false => Err(no_such(&user)),
            }
        };
        ending(&s, &login, new.await).await.map(Json)
    })
    .await
}

async fn delete_user(State(s): Me, Path((id, user)): Path<(String, String)>) -> Result<Json<Value>> {
    let login = s.users.login(&id, &user)?;
    whole(async move {
        let gone = async {
            if s.users.is_of_sql(&id, &user)? {
                of_account(&s, &id, &user, |who| format!("DROP USER {who}")).await?;
                return s.users.forget_login(&id, &user);
            }
            s.users.delete(&id, &user)?;
            s.engine.users_changed(&id).await;
            Ok(())
        };
        ending(&s, &login, gone.await).await?;
        Ok(Json(json!({ "deleted": user })))
    })
    .await
}

/// A user was changed, or nobody knows whether they were: whoever came in as them goes. (If they are the same still, they log in again.)
async fn ending<T>(s: &Mysql, login: &Login, changed: Result<T>) -> Result<T> {
    if matches!(changed, Ok(_) | Err(Error::Uncertain(_) | Error::Internal(_))) {
        s.engine.end_user(login).await;
    }
    changed
}

/// Run a statement about accounts, as roll.
async fn accounts(s: &Mysql, id: &str, statement: Statement) -> Result<Answer> {
    let d = s.control.catalog.live(id)?;
    s.engine.run(&d, Query { statements: vec![statement], read_only: false, accounts: true, schema: None, own: true }).await
}

/// The same about the account of `user` (`name@host`). False: the database has none, and its login is gone now.
async fn of_account(s: &Mysql, id: &str, user: &str, sql: impl FnOnce(String) -> String) -> Result<bool> {
    let (name, host) = user.rsplit_once('@').unwrap_or((user, "%"));
    match accounts(s, id, Statement::new(sql(format!("{}@{}", quoted(name), quoted(host))))).await {
        Ok(_) => Ok(true),
        Err(Error::Sql { extra, .. }) if extra["errno"] == 1396 => {
            s.users.forget_login(id, user)?;
            Ok(false)
        }
        Err(e) => Err(e),
    }
}

/// SQL makes users too, with passwords the caller chose, who stay when the caller's token is gone: that
/// takes `admin`, as it does on the users' own routes. The gate says through `Capable` who has it, and the
/// engine holds everybody else's session to it.
async fn query(State(s): Me, Path(id): Path<String>, ext: axum::http::Extensions, body: axum::body::Body) -> Result<Response> {
    let d = s.control.catalog.live(&id)?;
    let mut room = s.engine.room_for(&id);
    let mut q = room.query(body, MAX_QUERY_BYTES).await?;
    q.accounts = roll_auth::Grant::on(&ext).is_none() || ext.get::<roll_auth::Capable>().is_some_and(|c| c.has(roll_auth::scope::Action::Admin));
    q.schema.get_or_insert_with(|| SCHEMA.to_string());
    let (answer, room) = s.engine.run_in(&d, q, room).await?;
    let changed_nothing = answer.changed_nothing;
    let mut r = room.answer(answer);
    if changed_nothing {
        r.extensions_mut().insert(ChangedNothing);
    }
    Ok(r)
}

#[derive(Deserialize)]
struct SchemaQuery {
    schema: Option<String>,
}

/// The tables, read with SQL like anyone's: information_schema, and SHOW CREATE for each.
async fn schema(State(s): Me, Path(id): Path<String>, Params(q): Params<SchemaQuery>) -> Result<Json<Value>> {
    const OURS: &str = "NOT IN ('information_schema', 'mysql', 'performance_schema', 'sys')";
    let d = s.control.catalog.live(&id)?;
    let ask = |sql: String| Statement { sql, params: SqlParams::Values(q.schema.iter().cloned().map(Sql::Text).collect()) };
    // Every query is of the same schemas: the one asked for, or all but MySQL's own.
    let of = |column: &str| if q.schema.is_some() { format!("{column} = ? AND {column} {OURS}") } else { format!("{column} {OURS}") };
    let first = vec![
        Statement::new(format!("SELECT schema_name FROM information_schema.schemata WHERE schema_name {OURS} ORDER BY schema_name")),
        ask(format!("SELECT table_schema, table_name, table_type, table_comment FROM information_schema.tables WHERE {} ORDER BY table_schema, table_name LIMIT {}", of("table_schema"), MAX_TABLES + 1)),
        ask(format!(
            "SELECT table_schema, table_name, column_name, column_type, is_nullable, column_default, extra, column_key, column_comment
             FROM information_schema.columns WHERE {} ORDER BY table_schema, table_name, ordinal_position",
            of("table_schema")
        )),
        ask(format!(
            "SELECT table_schema, table_name, index_name, non_unique, index_type, column_name
             FROM information_schema.statistics WHERE {} ORDER BY table_schema, table_name, index_name <> 'PRIMARY', index_name, seq_in_index",
            of("table_schema")
        )),
        ask(format!(
            "SELECT k.table_schema, k.table_name, k.constraint_name, k.column_name, k.referenced_table_schema, k.referenced_table_name, k.referenced_column_name, r.update_rule, r.delete_rule
             FROM information_schema.key_column_usage k JOIN information_schema.referential_constraints r
               ON r.constraint_schema = k.constraint_schema AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name
             WHERE k.referenced_table_name IS NOT NULL AND {} ORDER BY k.table_schema, k.table_name, k.constraint_name, k.ordinal_position",
            of("k.table_schema")
        )),
    ];
    let mut r = s.engine.run(&d, Query::reading(first)).await?.results.into_iter();
    let mut next = || r.next().unwrap_or_default();
    let (schemas, mut tables, columns, indexes, keys) = (next(), next(), next(), next(), next());
    let truncated = tables.rows.len() > MAX_TABLES || [&columns, &indexes, &keys].iter().any(|r| r.truncated);
    tables.rows.truncate(MAX_TABLES);

    let mut ddl: Vec<Sql> = Vec::with_capacity(tables.rows.len());
    let mut truncated = truncated;
    for part in tables.rows.chunks(MAX_STATEMENTS) {
        if ddl.iter().map(|d| text(d).len()).sum::<usize>() > MAX_DDL_BYTES {
            truncated = true;
            ddl.resize(tables.rows.len(), Sql::Null);
            break;
        }
        let show = part.iter().map(|t| Statement::new(format!("SHOW CREATE TABLE {}.{}", quoted(&text(&t[0])), quoted(&text(&t[1]))))).collect();
        ddl.extend(s.engine.run(&d, Query::reading(show)).await?.results.into_iter().map(|r| r.rows.into_iter().next().and_then(|r| r.into_iter().nth(1)).unwrap_or(Sql::Null)));
    }

    let (mut columns, mut indexes, mut keys) = (grouped(columns), grouped(indexes), grouped(keys));
    let list: Vec<Value> = tables
        .rows
        .iter()
        .zip(ddl)
        .map(|(t, sql)| {
            let name = (text(&t[0]), text(&t[1]));
            json!({
                "schema": name.0,
                "name": name.1,
                "kind": if text(&t[2]).ends_with("VIEW") { "view" } else { "table" },
                "sql": text(&sql),
                "comment": t[3],
                "columns": columns.remove(&name).unwrap_or_default().iter().map(|c| json!({
                    "name": c[2], "type": c[3], "nullable": text(&c[4]) == "YES", "default": c[5], "extra": c[6], "key": c[7], "comment": c[8],
                })).collect::<Vec<_>>(),
                "indexes": parts(indexes.remove(&name).unwrap_or_default()).iter().map(|rows| json!({
                    "name": rows[0][2], "unique": rows[0][3] == Sql::Integer(0), "type": rows[0][4],
                    "columns": rows.iter().map(|r| &r[5]).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
                "foreign_keys": parts(keys.remove(&name).unwrap_or_default()).iter().map(|rows| json!({
                    "name": rows[0][2], "schema": rows[0][4], "table": rows[0][5], "on_update": rows[0][7], "on_delete": rows[0][8],
                    "columns": rows.iter().map(|r| &r[3]).collect::<Vec<_>>(), "references": rows.iter().map(|r| &r[6]).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let schemas: Vec<&Sql> = schemas.rows.iter().map(|r| &r[0]).collect();
    Ok(Json(json!({ "schemas": schemas, "tables": list, "truncated": truncated })))
}

type Row = Vec<Sql>;

/// (Backticks quote whatever the session's sql_mode says.)
fn quoted(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn text(v: &Sql) -> String {
    match v {
        Sql::Text(t) => t.clone(),
        _ => String::new(),
    }
}

/// Rows by the table their first two columns name, in their order.
fn grouped(rows: Rows) -> HashMap<(String, String), Vec<Row>> {
    let mut by: HashMap<(String, String), Vec<Row>> = HashMap::new();
    for r in rows.rows {
        by.entry((text(&r[0]), text(&r[1]))).or_default().push(r);
    }
    by
}

/// A table's rows cut where the third column (an index's or a key's name) changes.
fn parts(rows: Vec<Row>) -> Vec<Vec<Row>> {
    let mut out: Vec<Vec<Row>> = Vec::new();
    for r in rows {
        match out.last_mut() {
            Some(last) if last[0][2] == r[2] => last.push(r),
            _ => out.push(vec![r]),
        }
    }
    out
}
