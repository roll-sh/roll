//! `roll db …` against a stand-in for Postgres's routes.

use serde_json::json;
use std::process::Command;

/// Where the project's superuser doesn't sign in from outside (roll's hosted fleet), `roll db url`
/// prints the branch's own role's URL, making the role first.
#[tokio::test(flavor = "multi_thread")]
async fn db_url_is_the_branch_role_where_tenants_hold_no_superuser() {
    let project = json!([{ "id": "prj_a", "name": "shop", "tenant_superuser": false, "branches": [{ "id": "br_a", "name": "main",
        "connection_uri": "postgres://pg.example:5432/main?sslmode=require", "app_connection_uri": null }] }]);
    let app = axum::Router::new()
        .route("/v1/projects", axum::routing::get(move || async move { axum::Json(project) }))
        .route("/v1/projects/prj_a/branches/br_a/app-role", axum::routing::post(|| async { axum::Json(json!({ "app_connection_uri": "postgres://br_a:pw@pg.example:5432/main?sslmode=require" })) }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let out = tokio::task::spawn_blocking(move || {
        Command::new(env!("CARGO_BIN_EXE_roll")).env_clear().env("ROLL_API_URL", api).env("ROLL_ADMIN_TOKEN", "t").args(["db", "url", "shop", "main"]).output().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "postgres://br_a:pw@pg.example:5432/main?sslmode=require", "{}", String::from_utf8_lossy(&out.stderr));
}
