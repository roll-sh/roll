//! A preview's database from Neon's branch API (docs/previews.md, "A database that isn't
//! roll's"), against a mock of Neon's API v2: no test calls the real Neon.

mod common;

use axum::extract::{Path, Query, State as AxState};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use common::*;
use parking_lot::Mutex;
use roll_previews::ports::ChangeInfo;
use roll_previews::{Kind, ResourceState};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

const KEY: &str = "napi_previews_secret_0123456789";
const REFERENCE: &str = "roll://development/NEON_API_KEY";

/// Neon's branches as the mock keeps them: id → (name, parent id).
#[derive(Default)]
struct Neon {
    branches: Mutex<Vec<(String, String, String)>>,
    made: std::sync::atomic::AtomicUsize,
    deleted: Mutex<Vec<String>>,
}

type N = AxState<Arc<Neon>>;

fn authed(h: &HeaderMap) -> Result<(), (StatusCode, axum::Json<Value>)> {
    if h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {KEY}")) {
        Ok(())
    } else {
        Err((StatusCode::UNAUTHORIZED, axum::Json(json!({ "code": "", "message": "authentication required" }))))
    }
}

fn branch_json(id: &str, name: &str, parent: &str) -> Value {
    json!({ "id": id, "name": name, "parent_id": parent, "default": false, "created_at": "2026-12-18T10:00:00Z" })
}

async fn create(AxState(n): N, Path(project): Path<String>, h: HeaderMap, axum::Json(body): axum::Json<Value>) -> Result<(StatusCode, axum::Json<Value>), (StatusCode, axum::Json<Value>)> {
    authed(&h)?;
    assert_eq!(project, "wispy-pond-1");
    assert_eq!(body["endpoints"], json!([{ "type": "read_write" }]), "{body}");
    let i = n.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let id = format!("br-made-{i}");
    let name = body["branch"]["name"].as_str().unwrap().to_string();
    let parent = body["branch"]["parent_id"].as_str().unwrap_or("br-default").to_string();
    n.branches.lock().push((id.clone(), name.clone(), parent.clone()));
    let uri = format!("postgresql://neondb_owner:npg_pass{i}@ep-{i}.eu-central-1.aws.neon.tech/neondb?sslmode=require");
    Ok((StatusCode::CREATED, axum::Json(json!({ "branch": branch_json(&id, &name, &parent), "endpoints": [{ "id": format!("ep-{i}") }], "connection_uris": [{ "connection_uri": uri }], "operations": [] }))))
}

async fn list(AxState(n): N, h: HeaderMap, Query(q): Query<std::collections::HashMap<String, String>>) -> Result<axum::Json<Value>, (StatusCode, axum::Json<Value>)> {
    authed(&h)?;
    let search = q.get("search").cloned().unwrap_or_default();
    let all: Vec<Value> = n.branches.lock().iter().filter(|(_, name, _)| name.contains(&search)).map(|(id, name, parent)| branch_json(id, name, parent)).collect();
    Ok(axum::Json(json!({ "branches": all })))
}

async fn one(AxState(n): N, Path((_, id)): Path<(String, String)>, h: HeaderMap) -> Result<axum::Json<Value>, (StatusCode, axum::Json<Value>)> {
    authed(&h)?;
    let b = n.branches.lock().iter().find(|(i, _, _)| *i == id).cloned();
    match b {
        Some((id, name, parent)) => Ok(axum::Json(json!({ "branch": branch_json(&id, &name, &parent) }))),
        None => Err((StatusCode::NOT_FOUND, axum::Json(json!({ "message": "not found" })))),
    }
}

async fn delete(AxState(n): N, Path((_, id)): Path<(String, String)>, h: HeaderMap) -> Result<axum::Json<Value>, (StatusCode, axum::Json<Value>)> {
    authed(&h)?;
    n.branches.lock().retain(|(i, _, _)| *i != id);
    n.deleted.lock().push(id);
    Ok(axum::Json(json!({ "operations": [] })))
}

/// Neon's API on a loopback port: its base URL and what it holds.
async fn neon() -> (String, Arc<Neon>) {
    let n = Arc::new(Neon::default());
    let app = axum::Router::new()
        .route("/api/v2/projects/{project}/branches", get(list).post(create))
        .route("/api/v2/projects/{project}/branches/{id}", get(one).delete(delete))
        .with_state(n.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/api/v2"), n)
}

/// roll secrets as previews see it: the operator may reveal the development environment, and the
/// Neon key reads only as them. Every read is recorded (as which resource, whether untrusted).
/// The rules named in `unheld` are those whose lasting approval roll secrets no longer holds.
#[derive(Default)]
struct Secrets {
    reads: Mutex<Vec<(roll_workspace::Kind, bool)>>,
    unheld: Mutex<Vec<String>>,
}

impl roll_previews::ports::Reveal for Secrets {
    fn may_reveal(&self, who: &roll_previews::ports::Asker<'_>, _: &str, env: &str, _: &str) -> bool {
        who.operator && env == "development"
    }
    fn place(&self, reference: &str) -> Result<(String, String), String> {
        let rest = reference.strip_prefix("roll://").ok_or("not one")?;
        Ok((rest.split('/').next().unwrap_or_default().to_string(), "/".into()))
    }
    fn still(&self, _: &str, _: (roll_workspace::Kind, &str), _: bool, _: &str, maker: &str) -> Result<(), String> {
        if maker == "operator" { Ok(()) } else { Err(format!("{maker} may not")) }
    }
    fn read(&self, _: &str, (kind, _): (roll_workspace::Kind, &str), untrusted: bool, reference: &str, maker: &str) -> Result<String, String> {
        self.reads.lock().push((kind, untrusted));
        match (reference, maker) {
            (REFERENCE, "operator") => Ok(KEY.into()),
            _ => Err(format!("{maker} may not read {reference}")),
        }
    }
    fn keep_lasting(&self, _: &roll_previews::ports::Asker<'_>, _: &str, _: &[roll_previews::ports::Reads], _: &[roll_previews::ports::Reads]) -> roll_previews::Result<Vec<Value>> {
        Ok(Vec::new())
    }
    fn unheld(&self, _: &str, reads: &[roll_previews::ports::Reads]) -> Result<Vec<String>, String> {
        let unheld = self.unheld.lock();
        Ok(reads.iter().filter(|r| unheld.contains(&r.rule)).map(|r| format!("{}: {} asks for approved reveals", r.rule, r.env)).collect())
    }
    fn asks_approval(&self, _: &str, _: &str) -> Result<bool, String> {
        Ok(false)
    }
}

fn database() -> Value {
    json!({ "provider": "neon", "project": "wispy-pond-1", "parent": "br-main-1", "key": REFERENCE })
}

/// The project's rules changed through the API as the operator (who may reveal the key): its
/// status and answer.
async fn put_rules(e: &Env, patch: Value) -> (u16, String) {
    let router = roll_previews::api::router(e.engine.clone());
    let mut req = axum::http::Request::put(format!("/v1/previews/projects/{}/settings", e.project)).header("content-type", "application/json").body(axum::body::Body::from(patch.to_string())).unwrap();
    req.extensions_mut().insert(roll_auth::Operator);
    let resp = router.oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let body = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

async fn neon_env() -> (Env, Arc<Neon>, Arc<Secrets>) {
    let e = env(json!({ "enabled": true }));
    let (base, n) = neon().await;
    let _ = e.engine.neon.set(roll_previews::neon::Api::new(Some(&base)).unwrap());
    let secrets = Arc::new(Secrets::default());
    let _ = e.engine.reveal.set(secrets.clone());
    let (status, body) = put_rules(&e, json!({ "database": database() })).await;
    assert_eq!(status, 200, "{body}");
    (e, n, secrets)
}

/// A preview gets a branch of the project's Neon project, made with the project's own key read
/// from roll secrets, and its services get the branch's connection string as `DATABASE_URL` (roll's
/// own Postgres beside it is suffixed). The key goes nowhere a preview's words go: not its
/// services' environment, its activity, its record or the previews database. When the change
/// lands, the branch is deleted with the preview.
#[tokio::test]
async fn a_preview_gets_a_neon_branch_that_goes_with_it() {
    let (e, n, secrets) = neon_env().await;
    e.code.open(change("chg_1", 7));
    e.engine.pass().await.unwrap();
    e.engine.pass().await.unwrap();
    let p = e.engine.store.row_by_change("chg_1").unwrap().unwrap();
    let neon = e.engine.store.resources(&p.id).unwrap().into_iter().find(|r| r.kind == Kind::Neon).expect("a Neon resource");
    assert_eq!((neon.parent.as_str(), neon.state, neon.r#ref.as_deref()), ("wispy-pond-1/br-main-1", ResourceState::Ready, Some("br-made-0")));
    let name = format!("roll-{}", roll_previews::branch_name(&p.id));
    assert_eq!(*n.branches.lock(), vec![("br-made-0".to_string(), name, "br-main-1".to_string())]);

    let vars = e.apps.vars.lock()[&(p.id.clone(), "web".to_string())].clone();
    let var = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    assert_eq!(var("DATABASE_URL").as_deref(), Some("postgresql://neondb_owner:npg_pass0@ep-0.eu-central-1.aws.neon.tech/neondb?sslmode=require"));
    assert_eq!((var("PGHOST").as_deref(), var("PGSSLMODE").as_deref()), (Some("ep-0.eu-central-1.aws.neon.tech"), Some("require")));
    assert!(var("DATABASE_URL_PRJ_DB").is_some(), "roll's own Postgres beside it is suffixed: {vars:?}");

    // The key: read as the preview's repo, and nowhere after.
    assert!(secrets.reads.lock().iter().all(|(k, _)| *k == roll_workspace::Kind::Repo));
    assert!(!vars.iter().any(|(_, v)| v.contains(KEY)), "not in its services' environment");
    let said: Vec<String> = e.engine.store.activity(&p.id).unwrap().into_iter().map(|a| a.message).collect();
    assert!(said.iter().any(|m| m.contains("branched neon:wispy-pond-1/br-main-1")), "{said:?}");
    assert!(!said.iter().any(|m| m.contains(KEY)), "not in its activity");
    let record = serde_json::to_string(&e.engine.store.preview(&p.id).unwrap()).unwrap();
    assert!(!record.contains(KEY) && !record.contains("npg_pass0"), "not on its record");
    assert!(!e.at_rest().contains(KEY), "not in the previews database");

    // The change lands: the Neon branch goes with the preview, its parent stays.
    e.code.edit("chg_1", |c| c.open = false);
    e.engine.pass().await.unwrap();
    e.engine.pass().await.unwrap();
    assert!(e.engine.store.row(&p.id).is_err(), "the preview is gone");
    assert!(n.branches.lock().is_empty());
    assert_eq!(*n.deleted.lock(), vec!["br-made-0".to_string()]);
}

/// A rules' Neon key whose writer can't read it now fails the branching saying why, without the
/// key; a rule moved to another Neon project deletes the old branch with the key it was made with.
#[tokio::test]
async fn a_neon_branch_is_deleted_with_its_own_key_when_the_rules_move_on() {
    let (e, n, _) = neon_env().await;
    e.code.open(change("chg_1", 7));
    e.engine.pass().await.unwrap();
    let p = e.engine.store.row_by_change("chg_1").unwrap().unwrap();
    assert_eq!(n.branches.lock().len(), 1);
    // The rules drop Neon: the branch made with the old rules' key goes.
    let (status, body) = put_rules(&e, json!({ "database": null })).await;
    assert_eq!(status, 200, "{body}");
    e.engine.pass().await.unwrap();
    assert!(n.branches.lock().is_empty(), "deleted with the key it was made with");
    assert!(!e.engine.store.resources(&p.id).unwrap().iter().any(|r| r.kind == Kind::Neon));
    // A key written by someone who can't read it: the branching fails, saying so.
    let mut s = e.engine.store.settings(&e.project).unwrap();
    s.database = serde_json::from_value(database()).unwrap();
    e.engine.store.put_settings(&e.project, &s).unwrap();
    e.engine.store.set_env_refs(&e.project, &roll_previews::settings::references(&s), "usr_gone").unwrap();
    e.engine.refresh(&p.id).unwrap();
    e.engine.pass().await.unwrap();
    let row = e.engine.store.row(&p.id).unwrap();
    let error = row.error.unwrap_or_default();
    assert!(error.contains("database.key: usr_gone may not read"), "{error}");
    assert!(!error.contains(KEY));
    assert!(n.branches.lock().is_empty());
}

/// Masks can't run on a Neon branch: a mask rule together with Neon is refused, saying so.
#[tokio::test]
async fn a_mask_rule_with_a_neon_database_is_refused() {
    let (e, _, _) = neon_env().await;
    let mask = json!({ "public.users.email": "email" });
    for key in ["postgres:prj_db", "neon:wispy-pond-1/br-main-1"] {
        let (status, body) = put_rules(&e, json!({ "masking": { key: mask } })).await;
        assert_eq!(status, 400, "{key}: {body}");
        assert!(body.contains("masks can't run on a Neon branch"), "{body}");
    }
    // …and the other way round: Neon over masks already there.
    let (status, _) = put_rules(&e, json!({ "database": null, "masking": { "postgres:prj_db": mask } })).await;
    assert_eq!(status, 200);
    let (status, body) = put_rules(&e, json!({ "database": database() })).await;
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("masks can't run on a Neon branch"), "{body}");
    // A key written out rather than named in roll secrets is refused too.
    let (status, body) = put_rules(&e, json!({ "masking": {}, "database": { "provider": "neon", "project": "wispy-pond-1", "key": KEY } })).await;
    assert_eq!(status, 400);
    assert!(body.contains("roll://ENV/KEY") && !body.contains(KEY), "{body}");
}

/// A fork's preview follows roll's branches' rule (`data_forks`): by default its data is
/// structure-only, which a Neon branch can't be, so it gets none (and the project's key isn't
/// read for it); with `same` it gets a branch as the project's own previews do, its key read as
/// untrusted.
#[tokio::test]
async fn a_forks_preview_follows_the_fork_rule_for_neon() {
    let (e, n, secrets) = neon_env().await;
    e.code.open(ChangeInfo { trusted: false, approved: true, ..change("chg_fk", 5) });
    e.engine.pass().await.unwrap();
    e.engine.pass().await.unwrap();
    let fork = e.engine.store.row_by_change("chg_fk").unwrap().unwrap();
    assert!(!e.engine.store.resources(&fork.id).unwrap().iter().any(|r| r.kind == Kind::Neon), "no Neon branch for a fork by default");
    assert!(n.branches.lock().is_empty() && secrets.reads.lock().is_empty(), "nor the key read for it");
    let (status, body) = put_rules(&e, json!({ "data_forks": "same" })).await;
    assert_eq!(status, 200, "{body}");
    e.engine.pass().await.unwrap();
    e.engine.pass().await.unwrap();
    assert!(e.engine.store.resources(&fork.id).unwrap().iter().any(|r| r.kind == Kind::Neon && r.state == ResourceState::Ready));
    assert_eq!(n.branches.lock().len(), 1);
    assert!(secrets.reads.lock().iter().all(|(_, untrusted)| *untrusted), "read for a fork's preview as untrusted");
}

/// The Neon key is read as trusted only as #2987's rule says a trusted preview's secrets are
/// (docs/previews.md, "Secrets"): with production allowed and a trusted change, a key whose
/// environment asks for approved reveals and whose rule (`database: key`) no longer holds its
/// lasting approval in roll secrets is read as untrusted; held, as trusted.
#[tokio::test]
async fn a_neon_key_without_its_lasting_approval_is_read_untrusted() {
    async fn reads(unheld: &[&str]) -> (Vec<bool>, Vec<String>) {
        let (e, n, secrets) = neon_env().await;
        // The key's environment isn't the base: it's one of the rules' reads of another environment.
        let mut s = e.engine.store.settings(&e.project).unwrap();
        (s.secrets.base, s.secrets.allow_production) = ("production".into(), true);
        e.engine.store.put_settings(&e.project, &s).unwrap();
        *secrets.unheld.lock() = unheld.iter().map(|r| r.to_string()).collect();
        e.code.open(change("chg_1", 7));
        e.engine.pass().await.unwrap();
        e.engine.pass().await.unwrap();
        let p = e.engine.store.row_by_change("chg_1").unwrap().unwrap();
        assert!(p.trusted, "a trusted change's preview");
        assert_eq!(n.branches.lock().len(), 1, "branched either way");
        let said = e.engine.store.activity(&p.id).unwrap().into_iter().map(|a| a.message).collect();
        (secrets.reads.lock().iter().map(|(_, untrusted)| *untrusted).collect(), said)
    }
    let (untrusted, said) = reads(&["database: key"]).await;
    assert!(!untrusted.is_empty() && untrusted.iter().all(|u| *u), "no lasting approval for the key's rule: read untrusted ({untrusted:?})");
    assert!(said.iter().any(|m| m.contains("resolve as untrusted") && m.contains("database: key")), "{said:?}");
    let (untrusted, _) = reads(&[]).await;
    assert!(!untrusted.is_empty() && untrusted.iter().all(|u| !*u), "held: read trusted ({untrusted:?})");
}

/// roll never deletes a Neon branch it didn't make: the branch it recorded, once Neon says it's
/// named otherwise or is a branch of another parent, stays, and the preview's teardown says roll
/// refused. Once it's the preview's own again, it goes with the preview.
#[tokio::test]
async fn a_neon_branch_that_isnt_the_previews_is_never_deleted() {
    let (e, n, _) = neon_env().await;
    e.code.open(change("chg_1", 7));
    e.engine.pass().await.unwrap();
    e.engine.pass().await.unwrap();
    let p = e.engine.store.row_by_change("chg_1").unwrap().unwrap();
    let ours = n.branches.lock()[0].clone();
    assert_eq!(ours.0, "br-made-0");
    e.code.edit("chg_1", |c| c.open = false);
    let refused = |set: (String, String)| {
        *n.branches.lock() = vec![(ours.0.clone(), set.0.clone(), set.1.clone())];
        let (e, n) = (&e, &n);
        let id = p.id.clone();
        async move {
            for _ in 0..2 {
                e.engine.store.update(&id, |row| row.next_at = 0).ok();
                e.engine.pass().await.unwrap();
            }
            assert!(n.deleted.lock().is_empty() && n.branches.lock().len() == 1, "{set:?}: the branch stays");
            e.engine.store.row(&id).expect("the preview waits").error.unwrap_or_default()
        }
    };
    // Renamed in Neon since: someone else's branch now.
    let error = refused(("production-copy".into(), ours.2.clone())).await;
    assert!(error.contains("refusing to delete the Neon branch br-made-0") && error.contains("production-copy"), "{error}");
    // The preview's name, but under another parent.
    let error = refused((ours.1.clone(), "br-other-9".into())).await;
    assert!(error.contains("refusing to delete the Neon branch br-made-0: it isn't a branch of br-main-1"), "{error}");
    // Its own again: it goes with the preview.
    *n.branches.lock() = vec![ours.clone()];
    for _ in 0..2 {
        e.engine.store.update(&p.id, |row| row.next_at = 0).ok();
        e.engine.pass().await.unwrap();
    }
    assert!(e.engine.store.row(&p.id).is_err(), "the preview is gone");
    assert_eq!(*n.deleted.lock(), vec![ours.0.clone()]);
}
