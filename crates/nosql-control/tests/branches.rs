//! Branches, reset, restore and expiry end to end with real CQL clients: data visibility and
//! isolation, inherited credentials and names, schema-only and read-only branches, the stable
//! preview endpoint, and the schema diff.

mod common;

use common::*;
use nosql_proto::code;
use reqwest::Method;
use serde_json::{Value, json};
use std::future::Future;
use std::task::Poll;
use std::time::Duration;

async fn parent(e: &Env, name: &str, dialect: &str) -> (Value, nosql_proto::client::Client) {
    let db = e.post("/v1/nosql/databases", json!({"name": name, "dialect": dialect, "datacenter": "us-east-1", "cluster_name": "prod"})).await;
    let c = e.connect(&db).await;
    keyspace(&c, "app").await;
    exec(&c, "INSERT INTO app.t (k, v) VALUES (1, 'parent-1')").await;
    exec(&c, "INSERT INTO app.t (k, v) VALUES (2, 'parent-2')").await;
    exec(&c, "CREATE ROLE reader WITH PASSWORD = 'readerpw' AND LOGIN = true").await;
    exec(&c, "GRANT SELECT ON KEYSPACE app TO reader").await;
    (db, c)
}

/// Polls `f` until it has waited more than `n` times, then drops it, as the request of a client
/// that hung up is. True: it ended before that.
async fn cut_off<F: Future>(f: F, n: usize) -> bool {
    let mut f = std::pin::pin!(f);
    let mut left = n;
    std::future::poll_fn(|cx| match f.as_mut().poll(cx) {
        Poll::Ready(_) => Poll::Ready(true),
        Poll::Pending if left == 0 => Poll::Ready(false),
        Poll::Pending => {
            left -= 1;
            Poll::Pending
        }
    })
    .await
}

/// A client that comes while a database is restored, reset or deleted gets the state that was asked
/// for, and so does everybody after it: never the old one, a row that was to be left out, or a new
/// empty database under a deleted one's id. A branch's own password is the only one, all along.
#[tokio::test]
async fn a_client_waiting_during_a_change_gets_the_new_state() {
    for what in ["restored", "reset", "reset, structure only", "deleted"] {
        let e = env().await;
        let (mut db, c) = parent(&e, "prod", "scylla").await;
        drop(c);
        let parents = db["credentials"]["password"].as_str().unwrap().to_string();
        let (reset, structure) = (what.starts_with("reset"), what.ends_with("only"));
        if reset {
            let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr", "schema_only": structure})).await;
            db = e.post(&format!("/v1/nosql/databases/{}/password", id(&br)), json!({})).await;
        }
        let of = id(&db);
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let at = nosql_control::control::now();
        tokio::time::sleep(Duration::from_millis(1100)).await;
        exec(&e.connect(&db).await, "INSERT INTO app.t (k, v) VALUES (3, 'discarded')").await;

        // A request that's still running holds the eviction up until the next clients are there.
        let running = e.control.lease(&e.control.get(&of).unwrap()).await.unwrap();
        let loaded = e.control.node.get_loaded(&of).unwrap();
        let change = tokio::spawn({
            let (control, of) = (e.control.clone(), of.clone());
            async move {
                match what {
                    "restored" => control.restore(&of, at).await.map(drop),
                    "deleted" => control.delete(&of).await,
                    _ => control.reset(&of, None).await.map(drop),
                }
            }
        });
        while !loaded.is_closed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let change_and_clients = async {
            let stranger = async { reset && e.connect_as(db["credentials"]["username"].as_str().unwrap(), &parents).await.is_ok() };
            let client = async {
                let c = e.try_connect(&db).await.ok()?;
                let seen = texts(&c, "SELECT v FROM app.t").await;
                exec(&c, "INSERT INTO app.t (k, v) VALUES (4, 'written after')").await;
                Some(seen)
            };
            let end = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                drop((running, loaded));
            };
            let (stranger, seen, _) = tokio::join!(stranger, client, end);
            change.await.unwrap().unwrap();
            assert!(!stranger, "{what}: the parent's password opened it");
            seen
        };
        let seen = tokio::time::timeout(Duration::from_secs(20), change_and_clients).await.expect("waits for ever");
        if what == "deleted" {
            assert_eq!(seen, None, "a deleted database let a client in");
            assert!(e.control.node.get_loaded(&of).is_none());
            assert!(nosql_storage::manifest::read_manifest(e.control.objects(), &of).await.unwrap().is_none(), "it's there again");
            continue;
        }
        let mut want: Vec<&str> = if structure { vec![] } else { vec!["parent-1", "parent-2"] };
        assert_eq!(seen.expect("refused"), want, "{what}");
        want.push("written after");
        for _ in 0..2 {
            assert_eq!(texts(&e.connect(&db).await, "SELECT v FROM app.t").await, want, "{what}");
            e.post(&format!("/v1/nosql/databases/{of}/unload"), json!({})).await;
        }
    }
}

/// A reset that fails leaves the branch as it was, also to a server that knows only what's stored, as
/// after one that stopped in the middle of it. The next one is through, and leaves no way back.
#[cfg(unix)]
#[tokio::test]
async fn a_reset_that_fails_leaves_the_branch_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    for structure in [false, true] {
        let e = env().await;
        let (db, c) = parent(&e, "prod", "scylla").await;
        let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return }; // It takes files' rights away.
        let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr", "schema_only": structure})).await;
        let br = e.post(&format!("/v1/nosql/databases/{}/password", id(&br)), json!({})).await;
        exec(&e.connect(&br).await, "INSERT INTO app.t (k, v) VALUES (3, 'own')").await;
        e.post(&format!("/v1/nosql/databases/{}/unload", id(&db)), json!({})).await;
        drop(c);
        // Keeps the reset from noticing before it has begun.
        let c = e.connect(&db).await;
        e.patch(&format!("/v1/nosql/databases/{}", id(&db)), json!({"masking": {"app.t.w": "mask_null()"}})).await;
        let manifest = root.join("nosql/db").join(id(&db)).join("manifest.json");
        let mode = |m: u32| std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o000);
        if std::fs::read(&manifest).is_ok() {
            return; // Root reads everything.
        }
        let failed = e.control.reset(&id(&br), None).await;
        mode(0o644);
        assert!(failed.is_err());
        assert_eq!(e.control.get(&id(&br)).unwrap().masking["app.t.w"], "mask_null()", "hidden before the rows were to come");
        drop(c);

        let e = e.next_server().await;
        let parents = if structure { vec![] } else { vec!["parent-1", "parent-2"] };
        let was = [vec!["own"], parents.clone()].concat();
        let c = e.try_connect(&br).await.expect("its own password doesn't open it any more");
        assert_eq!(texts(&c, "SELECT v FROM app.t").await, was, "structure only: {structure}");
        drop(c);

        e.control.reset(&id(&br), None).await.unwrap();
        let states = e.control.objects().list(&format!("nosql/db/{}/manifests/", id(&br))).await.unwrap();
        assert_eq!(states.len(), 1, "{states:?}");
        assert_eq!(texts(&e.connect(&br).await, "SELECT v FROM app.t").await, parents, "structure only: {structure}");
    }
}

/// A change that fails leaves what was there, and a deletion that began a database nobody can open,
/// on any server and after a restart, until roll is through with it: never an empty one, or files no
/// database owns.
#[cfg(unix)]
#[tokio::test]
async fn a_change_that_fails_opens_nothing_that_wasnt_asked_for() {
    use std::os::unix::fs::PermissionsExt;
    let e = env().await;
    let (db, c) = parent(&e, "prod", "scylla").await;
    let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return }; // It takes files' rights away.
    let dir = |of: &str| root.join("nosql/db").join(of);
    let mode = |p: &std::path::Path, m: u32| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
    let kept = || std::fs::read_dir(root.join("nosql/db")).unwrap().filter(|d| d.as_ref().unwrap().path().join("manifest.json").exists()).count();
    let branches = format!("/v1/nosql/databases/{}/branches", id(&db));

    // Two branches of one name: the one that comes second leaves nothing.
    let ask = |name: &str| nosql_control::control::BranchReq { name: name.into(), ..Default::default() };
    let of = id(&db);
    let (a, b) = tokio::join!(e.control.branch(&of, ask("same")), e.control.branch(&of, ask("same")));
    assert!(a.is_ok() != b.is_ok(), "{a:?} {b:?}");
    assert_eq!(kept(), 2);

    // A deletion that can't delete an archive.
    let br = e.post(&branches, json!({"name": "pr"})).await;
    drop(c);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let archive = e.control.restore(&id(&br), nosql_control::control::now() - 1).await.unwrap();
    mode(&dir(&archive), 0o555);
    let failed = e.control.delete(&id(&br)).await;
    mode(&dir(&archive), 0o755);
    assert!(failed.is_err());
    assert_eq!(texts(&e.connect(&br).await, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);

    // One that stops once it has begun: nobody opens it, here or on a server that starts now, it
    // takes no change, and roll goes on with it.
    let path = format!("/v1/nosql/databases/{}", id(&br));
    e.control.node.evict(&id(&br)).await.unwrap();
    mode(&dir(&id(&br)), 0o555);
    let failed = e.control.delete(&id(&br)).await;
    assert!(failed.is_err());
    let restarted = nosql_control::Control::with_catalog(e.control.cfg.clone(), e.control.objects().clone(), e.control.store.clone()).await.unwrap();
    for c in [&e.control, &restarted] {
        let d = c.get(&id(&br)).unwrap();
        assert!(c.view(&d)["closed"].as_str().is_some_and(|why| why.starts_with("deleting")), "{}", c.view(&d));
        assert!(c.lease(&d).await.is_err());
    }
    drop(restarted);
    assert!(e.try_connect(&br).await.is_err());
    for (method, what, body) in [
        (Method::PATCH, "", json!({ "idle_timeout": 9 })),
        (Method::POST, "/reset", json!({})),
        (Method::POST, "/password", json!({})),
        (Method::POST, "/branches", json!({ "name": "of-it" })),
        (Method::POST, "/restore", json!({ "at": nosql_control::control::now() })),
        (Method::POST, "/imports", json!({ "from": "file:///nowhere" })),
    ] {
        let (status, why) = e.call(method, &format!("{path}{what}"), Some(body)).await;
        assert_eq!(status, 409, "{what}: {why}");
    }
    mode(&dir(&id(&br)), 0o755);
    assert_eq!(e.control.expire_now().await.unwrap(), 1);
    assert_eq!(e.call(Method::GET, &path, None).await.0, 404);
    assert!(e.try_connect(&br).await.is_err());
    assert_eq!(kept(), 2);
}

/// While a release goes out, a server from before knows nothing of a deletion that stopped, and opens the
/// database: with its rows if no file was gone yet, or as an empty one. What's written there is kept, and
/// the database with it, until somebody deletes it again.
#[cfg(unix)]
#[tokio::test]
async fn a_deletion_that_stopped_takes_nothing_written_since() {
    use std::os::unix::fs::PermissionsExt;
    for gone in [false, true] {
        let e = env().await;
        let (db, c) = parent(&e, "app", "scylla").await;
        drop(c);
        let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return }; // It takes files' rights away.
        let (of, store) = (id(&db), &e.control.store);
        let dir = root.join("nosql/db").join(&of);
        let mode = |m: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
        e.control.node.evict(&of).await.unwrap();
        mode(0o555);
        if e.control.delete(&of).await.is_ok() {
            return; // Root deletes everywhere.
        }
        mode(0o755);
        if gone {
            std::fs::remove_file(dir.join("manifest.json")).unwrap();
        }

        // The server from before, which doesn't see the mark.
        let mark = e.control.get(&of).unwrap().deleting;
        assert!(mark.is_some());
        store.set_deleting(&of, None).unwrap();
        let c = e.connect(&db).await;
        if gone {
            keyspace(&c, "app").await;
        }
        exec(&c, "INSERT INTO app.t (k, v) VALUES (7, 'since')").await;
        drop(c);
        e.control.node.evict(&of).await.unwrap();
        store.set_deleting(&of, mark.as_deref()).unwrap();

        assert_eq!(e.control.expire_now().await.unwrap(), 0);
        let rows = if gone { vec!["since"] } else { vec!["parent-1", "parent-2", "since"] };
        assert_eq!(texts(&e.connect(&db).await, "SELECT v FROM app.t").await, rows, "a file was gone: {gone}");
        assert_eq!(e.control.expire_now().await.unwrap(), 0);
        e.control.delete(&of).await.unwrap();
        assert!(e.control.get(&of).is_err());
    }
}

/// A server for one database starts while that one's deletion hasn't finished, and goes on with it.
/// The next one makes it new.
#[cfg(unix)]
#[tokio::test]
async fn a_server_for_one_database_starts_while_its_deletion_isnt_done() {
    use std::os::unix::fs::PermissionsExt;
    let e = env_with(|c| c.single = Some("app".into())).await;
    let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return }; // It takes files' rights away.
    let old = e.control.single_id.clone().unwrap();
    let dir = root.join("nosql/db").join(&old);
    let mode = |m: u32| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(m)).unwrap();
    let start = async || nosql_control::Control::with_catalog(e.control.cfg.clone(), e.control.objects().clone(), e.control.store.clone()).await;
    e.control.node.evict(&old).await.unwrap();
    mode(0o555);
    if e.control.delete(&old).await.is_ok() {
        return; // Root deletes everywhere.
    }
    mode(0o755);
    // It stopped after the first file.
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    let next = start().await.expect("the server doesn't start");
    assert!(next.lease(&next.get(&old).unwrap()).await.is_err());
    assert_eq!(next.expire_now().await.unwrap(), 1);
    drop(next);

    let next = start().await.unwrap();
    let new = next.single_id.clone().unwrap();
    assert_ne!(new, old);
    assert!(next.lease(&next.get(&new).unwrap()).await.is_ok());
}

/// Whoever asks for a reset hangs up, whenever: the branch is as it was or as it was to be, never
/// without its tables, and a structure-only one never with its parent's rows.
#[tokio::test]
async fn a_reset_cut_off_anywhere_is_done_or_not_begun() {
    let e = env().await;
    let (db, c) = parent(&e, "prod", "cassandra").await;
    drop(c);
    let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr", "schema_only": true})).await;
    let mut wrong = Vec::new();
    for w in 0.. {
        exec(&e.connect(&br).await, "INSERT INTO app.t (k, v) VALUES (3, 'own')").await;
        let ended = cut_off(e.control.reset(&id(&br), None), w).await;
        let next = async { e.try_connect(&br).await?.query("SELECT v FROM app.t", Default::default()).await };
        match tokio::time::timeout(Duration::from_secs(10), next).await {
            Ok(Ok(nosql_proto::ResultBody::Rows(r))) if r.is_empty() || (r.len() == 1 && !ended && text(&r.to_vec()[0][0]) == "own") => {}
            Ok(r) => wrong.push(format!("cut at wait {w}: {r:?}")),
            Err(_) => wrong.push(format!("cut at wait {w}: the next client waits for ever")),
        }
        if ended {
            break;
        }
        if !wrong.is_empty() {
            e.control.reset(&id(&br), None).await.unwrap();
        }
    }
    assert!(wrong.is_empty(), "
{}", wrong.join("
"));
}

#[tokio::test]
async fn branches_are_isolated_and_inherit() {
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let (db, pc) = parent(&e, &format!("prod-{dialect}"), dialect).await;
        let pid = id(&db);
        let br = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "pr-1"})).await;
        let bid = id(&br);
        assert_ne!(bid, pid);
        assert_eq!(br["parent_id"], pid.as_str());
        assert!(br["parent_at"].as_i64().is_some());
        assert_eq!((br["dialect"].as_str(), br["datacenter"].as_str(), br["cluster_name"].as_str()), (Some(dialect), Some("us-east-1"), Some("prod")));
        // Same credentials: the superuser's password and the parent's own roles.
        assert_eq!(br["credentials"]["password"], db["credentials"]["password"]);
        let bc = e.connect(&br).await;
        let reader = e.connect_as(&format!("reader@{bid}"), "readerpw").await.unwrap();
        assert_eq!(texts(&reader, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
        let (c, _) = server_code(reader.query("INSERT INTO app.t (k, v) VALUES (9, 'x')", Default::default()).await.unwrap_err());
        assert_eq!(c, code::UNAUTHORIZED, "grants come along");
        let local = q(&bc, "SELECT data_center, cluster_name FROM system.local").await;
        assert_eq!((text(&local[0][0]), text(&local[0][1])), ("us-east-1".into(), "prod".into()));

        // Isolation both ways.
        exec(&bc, "INSERT INTO app.t (k, v) VALUES (3, 'branch-3')").await;
        exec(&bc, "DELETE FROM app.t WHERE k = 1").await;
        exec(&pc, "INSERT INTO app.t (k, v) VALUES (4, 'parent-4')").await;
        assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["branch-3", "parent-2"], "{dialect}");
        assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["parent-1", "parent-2", "parent-4"], "{dialect}");

        // Both survive scale to zero.
        drop((bc, pc));
        e.post(&format!("/v1/nosql/databases/{bid}/unload"), json!({})).await;
        e.post(&format!("/v1/nosql/databases/{pid}/unload"), json!({})).await;
        let bc = e.connect(&br).await;
        let pc = e.connect(&db).await;
        assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["branch-3", "parent-2"]);
        assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["parent-1", "parent-2", "parent-4"]);

        // Reset: the parent's latest state, same id, endpoint and credentials.
        let rotated = e.post(&format!("/v1/nosql/databases/{bid}/password"), json!({})).await;
        let reset = e.post(&format!("/v1/nosql/databases/{bid}/reset"), json!({})).await;
        assert_eq!(reset["id"], bid.as_str());
        assert_eq!(reset["endpoints"], br["endpoints"]);
        assert_eq!(reset["credentials"], rotated["credentials"], "the branch keeps its own (rotated) password");
        assert!(bc.query("SELECT * FROM app.t", Default::default()).await.is_err(), "reset disconnects clients");
        let bc = e.connect(&reset).await;
        assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["parent-1", "parent-2", "parent-4"]);
        let (c, _) = server_code(e.try_connect(&br).await.unwrap_err());
        assert_eq!(c, code::BAD_CREDENTIALS, "the parent's password doesn't open the rotated branch");
        exec(&bc, "INSERT INTO app.t (k, v) VALUES (5, 'branch-5')").await;
        assert_eq!(texts(&pc, "SELECT v FROM app.t").await.len(), 3);
        drop((bc, pc));

        e.call(Method::DELETE, &format!("/v1/nosql/databases/{bid}"), None).await;
        e.call(Method::DELETE, &format!("/v1/nosql/databases/{pid}"), None).await;
    }
}

#[tokio::test]
async fn points_in_time() {
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "scylla").await;
    let pid = id(&db);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let t1 = nosql_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    exec(&pc, "INSERT INTO app.t (k, v) VALUES (1, 'changed')").await;
    exec(&pc, "INSERT INTO app.t (k, v) VALUES (3, 'later')").await;

    // A branch at t1.
    let br = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "at-t1", "at": t1})).await;
    assert_eq!(br["parent_at"], t1);
    let bc = e.connect(&br).await;
    assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
    // Reset to a point in time, and then to the latest state.
    exec(&bc, "INSERT INTO app.t (k, v) VALUES (7, 'mine')").await;
    drop(bc);
    let r = e.post(&format!("/v1/nosql/databases/{}/reset", id(&br)), json!({"at": t1})).await;
    assert_eq!(r["parent_at"], t1);
    let bc = e.connect(&br).await;
    assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
    drop(bc);
    e.post(&format!("/v1/nosql/databases/{}/reset", id(&br)), json!({})).await;
    let bc = e.connect(&br).await;
    assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["changed", "later", "parent-2"]);
    drop(bc);

    // Restore in place to t1; the replaced state is archived and can be branched back.
    let r = e.post(&format!("/v1/nosql/databases/{pid}/restore"), json!({"at": t1})).await;
    assert_eq!(r["restored_to"], t1);
    let archived = r["archived"].as_str().unwrap().to_string();
    assert!(archived.starts_with(&format!("{pid}.")), "{archived}");
    assert!(pc.query("SELECT * FROM app.t", Default::default()).await.is_err(), "restore disconnects clients");
    let pc = e.connect(&db).await;
    assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
    exec(&pc, "INSERT INTO app.t (k, v) VALUES (8, 'after-restore')").await;
    assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["after-restore", "parent-1", "parent-2"]);
    drop(pc);

    // Garbage collection expires archives once outside the restore window.
    e.patch(&format!("/v1/nosql/databases/{pid}"), json!({"history_retention": 0})).await;
    let (archives, _) = e.control.collect_garbage(Duration::from_secs(3600)).await.unwrap();
    assert_eq!(archives, 1);
    let pc = e.connect(&db).await;
    assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["after-restore", "parent-1", "parent-2"]);
}

#[tokio::test]
async fn schema_only_read_only_and_expiry() {
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "cassandra").await;
    let pid = id(&db);
    exec(&pc, "CREATE TYPE app.addr (street text, zip int)").await;
    exec(&pc, "CREATE TABLE app.people (id int PRIMARY KEY, home frozen<addr>, tags set<text>)").await;
    exec(&pc, "INSERT INTO app.people (id, home, tags) VALUES (1, {street: 'Main', zip: 1}, {'a'})").await;

    // Schema and roles, no rows; it stays empty after a reload and a reset.
    let so = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "schema", "schema_only": true})).await;
    assert_eq!(so["schema_only"], true);
    let sc = e.connect(&so).await;
    assert!(q(&sc, "SELECT * FROM app.t").await.is_empty());
    assert!(q(&sc, "SELECT * FROM app.people").await.is_empty());
    exec(&sc, "INSERT INTO app.people (id, home) VALUES (2, {street: 'B', zip: 2})").await;
    let reader = e.connect_as(&format!("reader@{}", id(&so)), "readerpw").await.unwrap();
    assert!(q(&reader, "SELECT * FROM app.t").await.is_empty());
    drop((sc, reader));
    e.post(&format!("/v1/nosql/databases/{}/unload", id(&so)), json!({})).await;
    let sc = e.connect(&so).await;
    assert_eq!(q(&sc, "SELECT * FROM app.people").await.len(), 1);
    drop(sc);
    e.post(&format!("/v1/nosql/databases/{}/reset", id(&so)), json!({})).await;
    let sc = e.connect(&so).await;
    assert!(q(&sc, "SELECT * FROM app.people").await.is_empty(), "reset keeps it schema-only");
    assert!(q(&sc, "SELECT * FROM app.t").await.is_empty());
    drop(sc);

    // Read-only: reads work, writes and schema changes are refused.
    let ro = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "debug", "read_only": true})).await;
    assert_eq!(ro["read_only"], true);
    let rc = e.connect(&ro).await;
    assert_eq!(texts(&rc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
    for stmt in ["INSERT INTO app.t (k, v) VALUES (5, 'x')", "TRUNCATE app.t", "CREATE TABLE app.x (k int PRIMARY KEY)"] {
        let (c, m) = server_code(rc.query(stmt, Default::default()).await.unwrap_err());
        assert_eq!((c, m.as_str()), (code::UNAUTHORIZED, "This database is read-only"), "{stmt}");
    }
    // Read-only and schema-only together, and its password can still rotate.
    let both = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "both", "read_only": true, "schema_only": true})).await;
    let bc = e.connect(&both).await;
    assert!(q(&bc, "SELECT * FROM app.t").await.is_empty());
    let rotated = e.post(&format!("/v1/nosql/databases/{}/password", id(&both)), json!({})).await;
    e.connect(&rotated).await;
    assert!(e.try_connect(&both).await.is_err());

    // Expiry deletes the branch (and only it).
    let now = nosql_control::control::now();
    let exp = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "short", "expires_at": now + 2})).await;
    assert_eq!(exp["expires_at"], now + 2);
    assert_eq!(e.control.expire_now().await.unwrap(), 0);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(e.control.expire_now().await.unwrap(), 1);
    let (s, _) = e.call(Method::GET, &format!("/v1/nosql/databases/{}", id(&exp)), None).await;
    assert_eq!(s, 404);
    e.get(&format!("/v1/nosql/databases/{pid}")).await;
    assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
}

/// Everything a table's rows could be read through: itself, a view, an index, a change log.
const READS: [&str; 5] =
    ["SELECT * FROM app.t", "SELECT * FROM app.orders", "SELECT * FROM app.orders WHERE who = 'ada'", "SELECT * FROM app.by_who", "SELECT * FROM app.orders_scylla_cdc_log"];

/// Reads everything of the branch `name`, if it exists, and looks through every state kept of it.
async fn no_rows(e: &Env, name: &str) {
    let list = e.get("/v1/nosql/databases").await;
    let Some(d) = list.as_array().unwrap().iter().find(|d| d["name"] == name) else { return };
    let d = e.get(&format!("/v1/nosql/databases/{}", id(d))).await;
    let c = e.connect(&d).await;
    for read in READS {
        if let Ok(nosql_proto::ResultBody::Rows(r)) = c.query(read, Default::default()).await {
            assert!(r.to_vec().is_empty(), "{name} has rows: {read}");
        }
    }
    drop(c);
    let lease = e.control.lease(&e.control.get(&id(&d)).unwrap()).await.unwrap();
    let schema = lease.db().schema();
    let tables: Vec<_> = schema.keyspaces.values().filter(|k| !k.is_builtin()).flat_map(|k| k.tables.values()).map(|t| t.table_id()).collect();
    drop(lease);
    let parent = format!("nosql/db/{}/", d["parent_id"].as_str().unwrap());
    let objects = e.control.objects();
    for (_, key) in nosql_storage::manifest::list_versions(objects, &id(&d)).await.unwrap() {
        let m = nosql_storage::manifest::read_json(objects, &key).await.unwrap().unwrap();
        for t in tables.iter().filter_map(|t| m.tables.get(t)) {
            assert!(t.base_done && t.sstables.iter().all(|s| !s.key.starts_with(&parent)), "{name} can be put back to a state with rows: {key}");
        }
    }
}

/// A structure-only branch never holds a row of its parent's: not in a table, a view, an index or a
/// change log, not in a state it can be put back to, not after a reset, and not when whoever asked
/// for it hung up halfway.
#[tokio::test]
async fn a_structure_only_branch_never_holds_a_row() {
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "scylla").await;
    exec(&pc, "CREATE TABLE app.orders (id int PRIMARY KEY, who text) WITH cdc = {'enabled': true}").await;
    exec(&pc, "CREATE INDEX ON app.orders (who)").await;
    exec(&pc, "CREATE MATERIALIZED VIEW app.by_who AS SELECT * FROM app.orders WHERE who IS NOT NULL AND id IS NOT NULL PRIMARY KEY (who, id)").await;
    exec(&pc, "INSERT INTO app.orders (id, who) VALUES (1, 'ada')").await;
    // In SSTables, and some in the log only.
    e.control.flush(&id(&db)).await.unwrap();
    exec(&pc, "INSERT INTO app.orders (id, who) VALUES (2, 'ada')").await;
    for read in READS {
        assert!(!q(&pc, read).await.is_empty(), "the parent has rows: {read}");
    }
    let path = format!("/v1/nosql/databases/{}/branches", id(&db));
    let started = std::time::Instant::now();
    let whole = e.post(&path, json!({"name": "whole", "schema_only": true})).await;
    let took = started.elapsed().max(Duration::from_millis(20));
    no_rows(&e, "whole").await;
    let reset = format!("/v1/nosql/databases/{}/reset", id(&whole));
    e.post(&reset, json!({})).await;
    let c = e.connect(&whole).await;
    assert!(q(&c, "SELECT * FROM app.orders").await.is_empty(), "the tables are there after a reset");
    drop(c);
    no_rows(&e, "whole").await;
    for i in 1..=8u32 {
        let _ = tokio::time::timeout(took * i / 8, e.call(Method::POST, &reset, Some(json!({})))).await;
        no_rows(&e, "whole").await;
    }
    // Made again, given up on at every stage. Whatever is there then is without rows.
    for i in 1..=8u32 {
        let _ = tokio::time::timeout(took * i / 8, e.call(Method::POST, &path, Some(json!({"name": format!("cut-{i}"), "schema_only": true})))).await;
        no_rows(&e, &format!("cut-{i}")).await;
    }
}

/// A structure-only branch from before they were made empty was a whole copy first and emptied
/// then. It can't be put back to, or branched from, the time between; later times work.
#[tokio::test]
async fn an_older_structure_only_branch_never_goes_back_to_its_parents_rows() {
    let second = || tokio::time::sleep(Duration::from_millis(1100));
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "scylla").await;
    drop(pc);
    let (br, between) = made_the_old_way(&e, &id(&db)).await;
    let bid = id(&br);

    let (restore, branches) = (format!("/v1/nosql/databases/{bid}/restore"), format!("/v1/nosql/databases/{bid}/branches"));
    let refused = |what: &'static str, (status, body): (u16, Value)| {
        assert_eq!(status, 400, "{what}: {body}");
        body["error"].as_str().unwrap().to_string()
    };
    let why = refused("restored asleep", e.call(Method::POST, &restore, Some(json!({"at": between}))).await);
    let earliest: i64 = why.rsplit("earliest is ").next().unwrap().trim_end_matches(')').parse().expect(&why);
    assert!(earliest > between, "{why}");
    // What it holds can be saved while it sleeps (a preview's restore point).
    second().await;
    let saved = e.post(&branches, json!({"name": "saved", "at": earliest})).await;
    assert!(q(&e.connect(&saved).await, "SELECT * FROM app.t").await.is_empty());
    let bc = e.connect(&br).await;
    assert_eq!(refused("restored once opened", e.call(Method::POST, &restore, Some(json!({"at": between}))).await), why);
    second().await;
    exec(&bc, "INSERT INTO app.t (k, v) VALUES (7, 'own')").await;
    refused("restored awake", e.call(Method::POST, &restore, Some(json!({"at": between}))).await);
    refused("branched", e.call(Method::POST, &branches, Some(json!({"name": "a", "at": between}))).await);
    let child = e.post(&branches, json!({"name": "child"})).await;
    refused("a branch of it reset", e.call(Method::POST, &format!("/v1/nosql/databases/{}/reset", id(&child)), Some(json!({"at": between}))).await);
    assert_eq!(texts(&e.connect(&child).await, "SELECT v FROM app.t").await, ["own"], "a refused reset leaves it as it was");

    // A later time works, and so does what was saved asleep, now that it was opened.
    second().await;
    let later = nosql_control::control::now();
    second().await;
    exec(&bc, "DELETE FROM app.t WHERE k = 7").await;
    let own = e.post(&branches, json!({"name": "later", "at": later})).await;
    assert_eq!(texts(&e.connect(&own).await, "SELECT v FROM app.t").await, ["own"]);
    exec(&bc, "INSERT INTO app.t (k, v) VALUES (8, 'own')").await;
    drop(bc);
    e.post(&restore, json!({"at": earliest})).await;
    assert!(q(&e.connect(&br).await, "SELECT * FROM app.t").await.is_empty());
}

/// A structure-only branch of `parent` as it was made then: all of the parent's, and emptied by a
/// server that knew no mark. And a second in between, when it had the parent's rows.
async fn made_the_old_way(e: &Env, parent: &str) -> (Value, i64) {
    let second = || tokio::time::sleep(Duration::from_millis(1100));
    let br = e.post(&format!("/v1/nosql/databases/{parent}/branches"), json!({"name": "old", "schema_only": true})).await;
    let bid = id(&br);
    let storage = e.control.storage.clone();
    storage.delete_database(&bid).await.unwrap();
    storage.branch(parent, &bid, None).await.unwrap();
    second().await;
    let between = nosql_control::control::now();
    second().await;
    let opened = storage.open(&bid, Default::default()).await.unwrap();
    let engine = nosql_engine::Database::open(nosql_engine::DbConfig::new(bid.clone(), nosql_types::Dialect::Scylla), opened).await.unwrap();
    engine.store().truncate(engine.schema().keyspaces["app"].tables["t"].table_id()).await.unwrap();
    drop(engine);
    storage.unload(&bid).await.unwrap();
    (br, between)
}

/// Servers before the reset in one write deleted the branch's states one by one, and then made the new
/// one. Wherever one stopped, what's left is no way back to the parent's rows, and another reset makes
/// it whole.
#[tokio::test]
async fn a_reset_whose_server_died_leaves_no_way_back_to_the_parents_rows() {
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "scylla").await;
    drop(pc);
    let (br, between) = made_the_old_way(&e, &id(&db)).await;
    let (path, objects) = (format!("/v1/nosql/databases/{}", id(&br)), e.control.objects());
    let mut states = Vec::new();
    for (key, _) in objects.list(&format!("nosql/db/{}/", id(&br))).await.unwrap() {
        if key.ends_with("/manifest.json") || key.contains("/manifests/") {
            states.push((key.clone(), objects.get(&key).await.unwrap().unwrap()));
        }
    }
    states.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(states.len() > 2 && states[0].0.ends_with("/manifest.json"), "{:?}", states.iter().map(|s| &s.0).collect::<Vec<_>>());
    for gone in 0..=states.len() {
        e.post(&format!("{path}/unload"), json!({})).await;
        e.control.storage.delete_database(&id(&br)).await.unwrap();
        for (key, state) in &states[gone..] {
            objects.put(key, state.clone()).await.unwrap();
        }
        for opened in [false, true] {
            let when = format!("{gone} of {} deleted, opened since: {opened}", states.len());
            if opened && let Ok(nosql_proto::ResultBody::Rows(r)) = e.connect(&br).await.query("SELECT v FROM app.t", Default::default()).await {
                assert!(r.is_empty(), "{when}");
            }
            for (what, body) in [("restore", json!({"at": between})), ("branches", json!({"name": format!("cut-{gone}-{opened}"), "at": between}))] {
                let (status, body) = e.call(Method::POST, &format!("{path}/{what}"), Some(body)).await;
                assert_eq!(status, 400, "{when}, {what}: {body}");
            }
        }
    }
    e.post(&format!("{path}/reset"), json!({})).await;
    assert!(q(&e.connect(&br).await, "SELECT v FROM app.t").await.is_empty());
    no_rows(&e, "old").await;
}

/// `d`'s superuser gets in with `new`, and with none of `old`.
async fn opens_only_with(e: &Env, d: &Value, new: &str, old: &[&str], what: &str) {
    let user = d["credentials"]["username"].as_str().unwrap();
    if let Err(err) = e.connect_as(user, new).await {
        panic!("{what}: the password of now doesn't open it: {err:?}");
    }
    for p in old {
        let Err(err) = e.connect_as(user, p).await else { panic!("{what}: an old password opens it") };
        assert_eq!(server_code(err).0, code::BAD_CREDENTIALS, "{what}");
    }
}

/// Tries `password` over and over, for as long as it's polled.
async fn keeps_out(e: &Env, user: &str, password: &str) {
    loop {
        assert!(e.connect_as(user, password).await.is_err(), "the old password got in while it was put back");
    }
}

/// A database whose password leaked and was changed.
struct Changed {
    db: Value,
    path: String,
    leaked: String,
    /// The one roll shows now.
    shown: String,
    /// When the leaked one was still the password.
    before: i64,
}

async fn leaked_and_changed(e: &Env, dialect: &str) -> Changed {
    let second = || tokio::time::sleep(Duration::from_millis(1100));
    let (db, pc) = parent(e, &format!("prod-{dialect}"), dialect).await;
    let path = format!("/v1/nosql/databases/{}", id(&db));
    let leaked = db["credentials"]["password"].as_str().unwrap().to_string();
    second().await;
    let before = nosql_control::control::now();
    second().await;
    exec(&pc, "INSERT INTO app.t (k, v) VALUES (3, 'later')").await;
    drop(pc);
    let shown = new_password(e, &path).await;
    opens_only_with(e, &db, &shown, &[&leaked], "changed").await;
    Changed { db, path, leaked, shown, before }
}

async fn new_password(e: &Env, path: &str) -> String {
    e.post(&format!("{path}/password"), json!({})).await["credentials"]["password"].as_str().unwrap().to_string()
}

/// Restoring brings rows and roles back, but no password of the superuser that was changed since:
/// whoever it was changed for would be in again, and the one roll shows wouldn't open it.
#[tokio::test]
async fn a_restore_never_brings_an_old_password_back() {
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let Changed { db, path, leaked, shown, before } = leaked_and_changed(&e, dialect).await;
        let user = db["credentials"]["username"].as_str().unwrap();
        let (restore, body) = (format!("{path}/restore"), json!({"at": before}));

        // Somebody keeps trying the leaked one all the way through.
        tokio::select! {
            () = keeps_out(&e, user, &leaked) => {}
            _ = async {
                e.post(&restore, body.clone()).await;
                opens_only_with(&e, &db, &shown, &[&leaked], "a restore to before").await;
            } => {}
        }
        let c = e.connect_as(user, &shown).await.unwrap();
        assert_eq!(texts(&c, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
        // Other roles are as they were then.
        e.connect_as(&format!("reader@{}", id(&db)), "readerpw").await.unwrap();

        // Changed in CQL, which roll doesn't know: neither of the others comes back.
        if dialect == "cassandra" {
            // It lets a role's password change every five seconds only.
            tokio::time::sleep(Duration::from_millis(5100)).await;
        }
        let role = db["credentials"]["role"].as_str().unwrap();
        exec(&c, &format!("ALTER ROLE {role} WITH PASSWORD = 'my-own'")).await;
        drop(c);
        e.post(&restore, body.clone()).await;
        opens_only_with(&e, &db, "my-own", &[&leaked, &shown], "a restore after ALTER ROLE").await;

        // Two at once, and a new password in the middle of it: it's the one that opens it, also when
        // one of them calls the database by its name.
        let by_name = format!("/v1/nosql/databases/prod-{dialect}/restore");
        let (_, _, newer) = tokio::join!(e.post(&restore, body.clone()), e.post(&by_name, body.clone()), new_password(&e, &path));
        opens_only_with(&e, &db, &newer, &[&leaked, &shown, "my-own"], "two restores and a new password at once").await;

        // Whoever asked hangs up somewhere in between.
        let started = std::time::Instant::now();
        e.post(&restore, body.clone()).await;
        let took = started.elapsed().max(Duration::from_millis(20));
        for i in 1..=6u32 {
            let _ = tokio::time::timeout(took * i / 6, e.call(Method::POST, &restore, Some(body.clone()))).await;
            for _ in 0..5 {
                assert!(e.connect_as(user, &leaked).await.is_err(), "hung up at {i}/6: the old password opens it");
                tokio::time::sleep(took / 5).await;
            }
        }
        opens_only_with(&e, &db, &newer, &[&leaked, &shown, "my-own"], "after all that").await;
    }
}

/// The same for a branch made from an earlier time, and one reset to it.
#[tokio::test]
async fn a_branch_from_earlier_opens_with_the_password_of_now() {
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let c = leaked_and_changed(&e, dialect).await;
        let br = e.post(&format!("{}/branches", c.path), json!({"name": "then", "at": c.before})).await;
        assert_eq!(br["credentials"]["password"], c.shown);
        opens_only_with(&e, &br, &c.shown, &[&c.leaked], "a branch from before").await;
        assert_eq!(texts(&e.connect(&br).await, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
        // One without its parent's rows has the roles too.
        let bare = e.post(&format!("{}/branches", c.path), json!({"name": "bare", "at": c.before, "schema_only": true})).await;
        opens_only_with(&e, &bare, &c.shown, &[&c.leaked], "a structure-only branch from before").await;

        let path = format!("/v1/nosql/databases/{}", id(&br));
        e.post(&format!("{path}/reset"), json!({"at": c.before})).await;
        opens_only_with(&e, &br, &c.shown, &[&c.leaked], "a reset to before").await;
        // One with a password of its own keeps that.
        let own = new_password(&e, &path).await;
        for body in [json!({"at": c.before}), json!({})] {
            e.post(&format!("{path}/reset"), body.clone()).await;
            opens_only_with(&e, &br, &own, &[&c.leaked, &c.shown], &format!("a reset of one with its own password, {body}")).await;
        }
    }
}

/// After a reset that failed, the next one gives the branch what opened it before, not an older one
/// that roll shows; or the new one, if somebody made one since.
#[cfg(unix)]
#[tokio::test]
async fn a_reset_after_one_that_failed_brings_no_old_password_back() {
    use std::os::unix::fs::PermissionsExt;
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let (db, pc) = parent(&e, "prod", dialect).await;
        let Some(root) = e.control.objects().description.strip_prefix("file://").map(std::path::PathBuf::from) else { return }; // It takes files' rights away.
        let manifest = root.join("nosql/db").join(id(&db)).join("manifest.json");
        let mode = |m: u32| std::fs::set_permissions(&manifest, std::fs::Permissions::from_mode(m)).unwrap();
        let parents = db["credentials"]["password"].as_str().unwrap();
        let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr"})).await;
        let path = format!("/v1/nosql/databases/{}", id(&br));
        let shown = new_password(&e, &path).await;
        let (user, role) = (br["credentials"]["username"].as_str().unwrap(), br["credentials"]["role"].as_str().unwrap());
        if dialect == "cassandra" {
            // It lets a role's password change every five seconds only.
            tokio::time::sleep(Duration::from_millis(5100)).await;
        }
        exec(&e.connect_as(user, &shown).await.unwrap(), &format!("ALTER ROLE {role} WITH PASSWORD = 'my-own'")).await;
        e.post(&format!("/v1/nosql/databases/{}/unload", id(&db)), json!({})).await;
        drop(pc);
        // Keeps the reset from noticing before it has begun.
        let _open = e.connect(&db).await;
        let fails = async || {
            mode(0o000);
            let unreadable = std::fs::read(&manifest).is_err();
            let failed = unreadable && e.control.reset(&id(&br), None).await.is_err();
            mode(0o644);
            assert!(failed || !unreadable, "a reset without its parent went through");
            failed
        };
        if !fails().await {
            return; // Root reads everything.
        }
        e.control.reset(&id(&br), None).await.unwrap();
        opens_only_with(&e, &br, "my-own", &[&shown, parents], "reset again after one that failed").await;

        assert!(fails().await);
        // Asked for by the branch's name, it's the same branch.
        let newer = new_password(&e, "/v1/nosql/databases/pr").await;
        assert_ne!(newer, shown);
        e.control.reset(&id(&br), None).await.unwrap();
        opens_only_with(&e, &br, &newer, &["my-own", &shown, parents], "a new password after one that failed").await;
    }
}

/// It's stored with the state: asleep and awake again, and when the server dies right after putting
/// it back, or while it's opened for the first time.
#[tokio::test]
async fn the_password_of_now_outlives_the_server_that_put_it_back() {
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let c = leaked_and_changed(&e, dialect).await;
        let path = format!("{}/restore", c.path);
        let restore = || e.post(&path, json!({"at": c.before}));
        restore().await;
        e.connect_as(c.db["credentials"]["username"].as_str().unwrap(), &c.shown).await.unwrap();
        e.post(&format!("{}/unload", c.path), json!({})).await;
        opens_only_with(&e, &c.db, &c.shown, &[&c.leaked], "asleep and awake again").await;

        restore().await;
        assert!(e.control.node.get_loaded(&id(&c.db)).is_none(), "it isn't open yet");
        drop(e.control.storage.open(&id(&c.db), Default::default()).await.unwrap());
        assert!(e.control.storage.abandon(&id(&c.db)).await);
        opens_only_with(&e, &c.db, &c.shown, &[&c.leaked], "a server that died in between").await;
    }
}

#[tokio::test]
async fn schema_diff() {
    let e = env().await;
    let (db, pc) = parent(&e, "prod", "cassandra").await;
    exec(&pc, "CREATE TABLE app.gone (k int PRIMARY KEY)").await;
    exec(&pc, "CREATE TYPE app.addr (street text)").await;
    let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "mig"})).await;
    let path = format!("/v1/nosql/databases/{}/diff", id(&br));
    let empty = e.get(&path).await;
    assert_eq!(empty["diff"], "", "{empty}");
    assert_eq!(empty["parent_id"], id(&db).as_str());

    let bc = e.connect(&br).await;
    exec(&bc, "ALTER TABLE app.t ADD extra int").await;
    exec(&bc, "ALTER TABLE app.t WITH comment = 'migrated' AND gc_grace_seconds = 3600").await;
    exec(&bc, "CREATE TABLE app.events (id timeuuid, day text, body text, PRIMARY KEY (day, id)) WITH CLUSTERING ORDER BY (id DESC)").await;
    exec(&bc, "DROP TABLE app.gone").await;
    exec(&bc, "ALTER TYPE app.addr ADD zip int").await;
    exec(&bc, "CREATE KEYSPACE audit2 WITH replication = {'class': 'SimpleStrategy', 'replication_factor': 1}").await;
    let d = e.get(&path).await;
    let st: Vec<String> = d["statements"].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect();
    let has = |needle: &str| st.iter().any(|s| s.contains(needle));
    assert!(has("CREATE KEYSPACE audit2"), "{st:#?}");
    assert!(has("CREATE TABLE app.events"), "{st:#?}");
    assert!(st.contains(&"ALTER TABLE app.t ADD extra int;".to_string()), "{st:#?}");
    assert!(st.iter().any(|s| s.starts_with("ALTER TABLE app.t WITH") && s.contains("comment = 'migrated'") && s.contains("gc_grace_seconds = 3600")), "{st:#?}");
    assert!(st.contains(&"ALTER TYPE app.addr ADD zip int;".to_string()), "{st:#?}");
    assert!(st.contains(&"DROP TABLE app.gone;".to_string()), "{st:#?}");
    // Creations come first, drops last.
    let first_drop = st.iter().position(|s| s.starts_with("DROP")).unwrap();
    assert!(st.iter().take(first_drop).all(|s| !s.starts_with("DROP")));
    assert!(st[first_drop..].iter().all(|s| s.starts_with("DROP")));
    assert_eq!(d["diff"].as_str().unwrap(), st.iter().map(|s| format!("{s}\n")).collect::<Vec<_>>().join("\n"));

    // Without DESCRIBE output the statements are generated from the schema.
    let schema_of = |name: &'static str| {
        let c = e.control.clone();
        async move { c.lease(&c.get(name).unwrap()).await.unwrap().db().schema() }
    };
    let generated = nosql_control::diff::schema_diff(&*schema_of("prod").await, &*schema_of("mig").await, &Default::default(), nosql_types::Dialect::Cassandra);
    let has = |needle: &str| generated.iter().any(|s| s.contains(needle));
    assert!(has("CREATE KEYSPACE audit2 WITH replication = {'class': 'org.apache.cassandra.locator.SimpleStrategy', 'replication_factor': '1'}") || has("CREATE KEYSPACE audit2 WITH replication = {'class': 'SimpleStrategy'"), "{generated:#?}");
    assert!(has("CREATE TABLE app.events (\n    day text,\n    id timeuuid,\n    body text,\n    PRIMARY KEY (day, id)\n) WITH CLUSTERING ORDER BY (id DESC);"), "{generated:#?}");
    assert!(generated.contains(&"ALTER TABLE app.t ADD extra int;".to_string()));
    assert!(generated.contains(&"DROP TABLE app.gone;".to_string()));

    // The branch dropping a keyspace, and the parent creating one after the branch was taken,
    // both read as DROPs (the diff turns the parent's current schema into the branch's).
    exec(&bc, "DROP KEYSPACE audit2").await;
    exec(&pc, "CREATE KEYSPACE only_parent WITH replication = {'class': 'SimpleStrategy', 'replication_factor': 1}").await;
    let d = e.get(&path).await;
    assert!(d["statements"].as_array().unwrap().iter().any(|s| s == "DROP KEYSPACE only_parent;"), "{d}");
}

/// A new database's first manifest is a numbered version (written by storage when it opens
/// without one): a point-in-time branch between creation and the first flush finds its empty
/// state.
#[tokio::test]
async fn branch_between_creation_and_the_first_flush() {
    let e = env().await;
    let db = e.post("/v1/nosql/databases", json!({"name": "young"})).await;
    let pid = id(&db);
    let created = db["created_at"].as_i64().expect("created_at");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let c = e.connect(&db).await;
    keyspace(&c, "app").await;
    exec(&c, "INSERT INTO app.t (k, v) VALUES (1, 'later')").await;
    e.post(&format!("/v1/nosql/databases/{pid}/flush"), json!({})).await;
    let br = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "at-birth", "at": created})).await;
    let bc = e.connect(&br).await;
    assert!(q(&bc, "SELECT keyspace_name FROM system_schema.keyspaces WHERE keyspace_name = 'app'").await.is_empty(), "the state at creation");
    // And now: everything.
    let now = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "now"})).await;
    assert_eq!(texts(&e.connect(&now).await, "SELECT v FROM app.t").await, ["later"]);
}

/// The platform masking policy (`PATCH masking`) applies at once to every role, the superuser
/// included, in both dialects; branches inherit it and can drop it.
#[tokio::test]
async fn masking_policy_applies_live_and_branches_inherit() {
    for dialect in ["scylla", "cassandra"] {
        let e = env().await;
        let (db, pc) = parent(&e, &format!("masked-{dialect}"), dialect).await;
        let pid = id(&db);
        let reader = e.connect_as(&format!("reader@{pid}"), "readerpw").await.unwrap();
        e.patch(&format!("/v1/nosql/databases/{pid}"), json!({"masking": {"app.t.v": "mask_inner(1, 0)"}})).await;
        assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["p*******", "p*******"], "{dialect}");
        assert_eq!(texts(&reader, "SELECT v FROM app.t").await, ["p*******", "p*******"], "{dialect}");
        let br = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "pr-masked"})).await;
        let bid = id(&br);
        let bc = e.connect(&br).await;
        assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["p*******", "p*******"], "{dialect}");
        e.patch(&format!("/v1/nosql/databases/{bid}"), json!({"masking": {}})).await;
        assert_eq!(texts(&bc, "SELECT v FROM app.t").await, ["parent-1", "parent-2"], "{dialect}");
        assert_eq!(texts(&pc, "SELECT v FROM app.t").await, ["p*******", "p*******"], "{dialect}");
        let (s, _) = e.call(Method::PATCH, &format!("/v1/nosql/databases/{pid}"), Some(json!({"masking": {"app.t.v": "upper(v)"}}))).await;
        assert_eq!(s, 400);
    }
}

/// A column that's hidden while a branch is reset or made is hidden in it afterwards, over CQL and
/// in what's stored, also after its next sleep; a new name and read-only outlive a reset too.
#[tokio::test]
async fn a_column_hidden_while_a_branch_is_reset_or_made_stays_hidden() {
    let e = env().await;
    let (db, c) = parent(&e, "prod", "scylla").await;
    drop(c);
    let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr"})).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let at = nosql_control::control::now();
    tokio::time::sleep(Duration::from_millis(1100)).await;

    for reset in [true, false] {
        // Both wait for a database to close, which a request that's still running holds up: the
        // reset for the branch, a branch from earlier for its parent, whose login it asks for.
        let of = if reset { id(&br) } else { id(&db) };
        let running = e.control.lease(&e.control.get(&of).unwrap()).await.unwrap();
        let loaded = e.control.node.get_loaded(&of).unwrap();
        let change = tokio::spawn({
            let (control, of, loaded) = (e.control.clone(), of.clone(), loaded.clone());
            async move {
                if reset {
                    return control.reset(&of, None).await.unwrap().0;
                }
                let sleep = tokio::spawn({
                    let (control, of) = (control.clone(), of.clone());
                    async move { control.unload(&of).await.unwrap() }
                });
                while !loaded.is_closed() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                drop(loaded);
                let made = control.branch(&of, serde_json::from_value(json!({"name": "pr-2", "at": at})).unwrap()).await.unwrap();
                sleep.await.unwrap();
                made
            }
        });
        while !loaded.is_closed() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // By then it has read the row, and waits.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!change.is_finished());
        let mut hide = json!({"masking": {"app.t.v": "mask_inner(1, 0)"}});
        if reset {
            hide["name"] = json!("renamed");
            hide["read_only"] = json!(true);
        }
        let end = async {
            while e.control.get(&of).unwrap().masking.is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            drop((running, loaded));
        };
        let path = format!("/v1/nosql/databases/{of}");
        let both = async { tokio::join!(e.patch(&path, hide), end, change).2.unwrap() };
        let d = tokio::time::timeout(Duration::from_secs(20), both).await.expect("waits for ever");

        assert_eq!(d.masking["app.t.v"], "mask_inner(1, 0)", "answered, reset: {reset}");
        if reset {
            assert!(d.parent_at.unwrap() >= at, "it's of the moment it was reset");
        }
        let shown = e.get(&format!("/v1/nosql/databases/{}", d.id)).await;
        for _ in 0..2 {
            let now = e.control.get(&d.id).unwrap();
            assert_eq!((now.masking.len(), now.read_only, now.name == "renamed"), (1, reset, reset), "reset: {reset}");
            assert_eq!(texts(&e.connect(&shown).await, "SELECT v FROM app.t").await, ["p*******", "p*******"], "reset: {reset}");
            e.post(&format!("/v1/nosql/databases/{}/unload", d.id), json!({})).await;
        }
    }
}

/// A reset brings the parent's rows of now, so what the parent hides by now is hidden with them,
/// beside what the branch hid itself, also after a sleep.
#[tokio::test]
async fn a_reset_hides_what_the_parent_hides_by_now() {
    let e = env().await;
    let (db, c) = parent(&e, "prod", "scylla").await;
    exec(&c, "CREATE TABLE app.p (k int PRIMARY KEY, a text, b text, c text, d text, e text, f text)").await;
    let (path, branches) = (format!("/v1/nosql/databases/{}", id(&db)), format!("/v1/nosql/databases/{}/branches", id(&db)));
    let br = e.post(&branches, json!({"name": "pr"})).await;
    let of = format!("/v1/nosql/databases/{}", id(&br));
    e.patch(&of, json!({"masking": {"app.p.b": "mask_inner(2, 0)", "app.p.c": "mask_null()", "app.p.d": "mask_inner(1, 0)", "app.p.f": "mask_inner(1, 1)"}})).await;
    e.patch(&path, json!({"masking": {"app.p.a": "mask_inner(1, 0)", "app.p.b": "mask_inner(1, 0)", "app.p.c": "mask_inner(1, 0)", "app.p.f": "mask_outer(1, 1)"}})).await;
    exec(&c, "INSERT INTO app.p (k, a, b, c, d, e, f) VALUES (1, 'anna', 'bela', 'cili', 'dora', 'emma', 'fanni')").await;
    drop(c);

    let r = e.post(&format!("{of}/reset"), json!({})).await;
    assert_eq!(r["masks_added"], json!(["app.p.a", "app.p.b", "app.p.f"]));
    let want = json!({"app.p.a": "mask_inner(1, 0)", "app.p.b": "mask_inner(1, 0)", "app.p.c": "mask_null()", "app.p.d": "mask_inner(1, 0)", "app.p.f": "mask_default()"});
    assert_eq!(r["masking"], want);
    for _ in 0..2 {
        let seen: Vec<_> = q(&e.connect(&br).await, "SELECT a, b, c, d, e, f FROM app.p").await[0].iter().map(text).collect();
        assert_eq!(seen, ["a***", "b***", "", "d***", "emma", "****"]);
        e.post(&format!("{of}/unload"), json!({})).await;
    }
    assert_eq!(e.post(&format!("{of}/reset"), json!({})).await["masks_added"], json!([]));
}

/// `mask_hash` saved as a mask before it was refused (its digest tells a value to whoever hashes
/// a guess) hides its column as `mask_default()` does, on the database and on a branch of it, and
/// is shown as that. A new one is refused, naming what to use.
#[tokio::test]
async fn a_mask_saved_as_a_hash_hides_the_value() {
    let e = env().await;
    let (db, pc) = parent(&e, "hashed", "cassandra").await;
    let pid = id(&db);
    exec(&pc, "CREATE TABLE app.b (k int PRIMARY KEY, v blob)").await;
    exec(&pc, "INSERT INTO app.b (k, v) VALUES (1, 0x68656c6c6f)").await;
    drop(pc);
    e.post(&format!("/v1/nosql/databases/{pid}/unload"), json!({})).await;
    // As an older server stored it.
    let store = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(e.home.path().join("nosql.db")), "nosql_control").unwrap();
    let set = store.write(|c| c.execute("UPDATE nosql_databases SET masking = ? WHERE id = ?", code_sql::params![r#"{"app.b.v":"mask_hash('SHA-256')"}"#, pid.as_str()])).unwrap();
    assert_eq!(set, 1);
    let br = e.post(&format!("/v1/nosql/databases/{pid}/branches"), json!({"name": "pr-hashed"})).await;
    for d in [&db, &br] {
        assert_eq!(texts(&e.connect(d).await, "SELECT v FROM app.b").await, [""], "neither the value nor its digest");
        assert_eq!(e.get(&format!("/v1/nosql/databases/{}", id(d))).await["masking"], json!({"app.b.v": "mask_default()"}));
    }
    // Changing something else keeps it; a new one is refused.
    e.patch(&format!("/v1/nosql/databases/{pid}"), json!({"idle_timeout": 60})).await;
    let (s, said) = e.call(Method::PATCH, &format!("/v1/nosql/databases/{pid}"), Some(json!({"masking": {"app.b.v": "mask_hash()"}}))).await;
    assert!(s == 400 && said.to_string().contains("Use mask_default() or mask_null()"), "{s} {said}");
}

/// A password that's changed while its branch is reset is the one that opens it afterwards, and a
/// setting changed meanwhile stays: neither puts the other's back.
#[tokio::test]
async fn a_change_during_a_reset_stays() {
    let e = env().await;
    let (db, c) = parent(&e, "prod", "scylla").await;
    drop(c);
    let br = e.post(&format!("/v1/nosql/databases/{}/branches", id(&db)), json!({"name": "pr"})).await;
    let path = format!("/v1/nosql/databases/{}", id(&br));
    let (who, password) = (id(&br), format!("{path}/password"));
    for _ in 0..5 {
        let old = e.get(&path).await;
        let (reset, _, _) = tokio::join!(e.control.reset(&who, None), e.post(&password, json!({})), async {
            tokio::time::sleep(Duration::from_millis(5)).await;
            e.patch(&path, json!({"idle_timeout": 77})).await
        });
        reset.unwrap();
        let now = e.get(&path).await;
        assert_ne!(now["credentials"]["password"], old["credentials"]["password"]);
        assert_eq!(now["idle_timeout"], 77);
        assert!(e.try_connect(&old).await.is_err(), "the password from before opens it");
        assert_eq!(texts(&e.connect(&now).await, "SELECT v FROM app.t").await, ["parent-1", "parent-2"]);
    }
}

/// A branch with logins of its own shares none with its parent, whatever is done to it after: a
/// reset, a branch of it, or going back to before it had them brings the parent's roles along, and
/// not their passwords. One that was made without gets them later.
#[tokio::test]
async fn a_branch_can_have_its_own_logins() {
    for dialect in ["scylla", "cassandra"] {
        for later in [false, true] {
            let e = env().await;
            let (db, pc) = parent(&e, "prod", dialect).await;
            let (pid, theirs) = (id(&db), db["credentials"]["password"].as_str().unwrap());
            let path = |v: &Value| format!("/v1/nosql/databases/{}", id(v));
            let ctx = |when: &str| format!("{dialect}, {when}, given later: {later}");
            let mut br = e.post(&format!("{}/branches", path(&db)), json!({ "name": "pr-1", "own_logins": !later })).await;
            let mut before = nosql_control::control::now();
            if later {
                assert_eq!((&br["own_logins_at"], &br["credentials"]["password"]), (&Value::Null, &json!(theirs)));
                let connected = e.connect(&br).await;
                tokio::time::sleep(Duration::from_millis(1100)).await;
                before = nosql_control::control::now();
                tokio::time::sleep(Duration::from_millis(1100)).await;
                br = e.post(&format!("{}/password", path(&br)), json!({ "own_logins": true })).await;
                assert!(connected.query("SELECT * FROM app.t", Default::default()).await.is_err(), "whoever was on it signs in again");
            }
            assert!(br["own_logins_at"].is_i64(), "{br}");
            // None of the parent's opens `v`, and its own does.
            let holds = async |v: &Value, when: &str| {
                assert_ne!(v["credentials"]["password"], db["credentials"]["password"], "{}", ctx(when));
                let c = e.connect(v).await;
                assert_eq!(texts(&c, "SELECT v FROM app.t").await, ["parent-1", "parent-2"], "{}", ctx(when));
                for (user, password) in [(v["credentials"]["username"].as_str().unwrap().to_string(), theirs), (format!("reader@{}", id(v)), "readerpw")] {
                    let refused = e.connect_as(&user, password).await.err().unwrap_or_else(|| panic!("{}: the parent's {user} got in", ctx(when)));
                    assert_eq!(server_code(refused).0, code::BAD_CREDENTIALS);
                }
                c
            };
            let c = holds(&br, "made").await;
            // A role that's given a password there gets in, with the grants that came along.
            exec(&c, "ALTER ROLE reader WITH PASSWORD = 'another'").await;
            assert_eq!(texts(&e.connect_as(&format!("reader@{}", id(&br)), "another").await.unwrap(), "SELECT v FROM app.t").await.len(), 2);
            drop(c);
            if later {
                // From before it had them: a branch of it, and itself put back.
                holds(&e.post(&format!("{}/branches", path(&br)), json!({ "name": "early", "at": before })).await, "a branch from before").await;
                e.post(&format!("{}/restore", path(&br)), json!({ "at": before })).await;
                holds(&br, "put back").await;
                // One that shares its logins and is reset to before it had them: it keeps its password.
                let kid = e.post(&format!("{}/branches", path(&br)), json!({ "name": "kid" })).await;
                assert_eq!((&kid["own_logins_at"], &kid["credentials"]["password"]), (&Value::Null, &br["credentials"]["password"]));
                e.post(&format!("{}/reset", path(&kid)), json!({ "at": before })).await;
                holds(&kid, "reset to before").await;
            }
            e.post(&format!("{}/reset", path(&br)), json!({})).await;
            holds(&br, "reset").await;
            // The parent never noticed, and nothing gives it logins of its own.
            assert_eq!(texts(&pc, "SELECT v FROM app.t").await.len(), 2);
            assert!(e.connect_as(&format!("reader@{pid}"), "readerpw").await.is_ok());
            assert_eq!(e.call(Method::POST, &format!("{}/password", path(&db)), Some(json!({ "own_logins": true }))).await.0, 400);
        }
    }
}
