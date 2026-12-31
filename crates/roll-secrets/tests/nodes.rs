//! Two nodes on one database (the system database's `secrets` schema shared by a fleet): every
//! read-then-write is one transaction, so racing writers never lose a change or share a number.
//! On SQLite by default; `ROLL_CODE_TEST_DATABASE=postgres://…` runs it on Postgres.

use roll_secrets::access::Grants;
use roll_secrets::clouds::{CloudTokens, Clouds};
use roll_secrets::links::{Field, Link, LinkProvider, Links, Mode};
use roll_secrets::{Action, Batch, Caller, Import, Keyring, Op, Options, Scope, Secrets};
use std::sync::Arc;

mod common;
use common::{fresh_secrets_db, scratch};


fn node(dir: &std::path::Path, ws: Arc<roll_workspace::Workspace>) -> Arc<Secrets> {
    node_with(dir, ws, Default::default(), None)
}

fn secrets_db(dir: &std::path::Path) -> code_sql::Db {
    let file = dir.join("secrets.db");
    // The first node's open makes it; the others open what's there.
    if !file.exists() {
        fresh_secrets_db(&file);
    }
    code_sql::Db::open_or_test(&code_sql::Target::Sqlite(file), "secrets").unwrap()
}

fn node_with(dir: &std::path::Path, ws: Arc<roll_workspace::Workspace>, links: Links, clouds: Option<Clouds>) -> Arc<Secrets> {
    node_keyed(dir, ws, links, clouds, Keyring::new(&"k".repeat(32), None).unwrap())
}

fn node_keyed(dir: &std::path::Path, ws: Arc<roll_workspace::Workspace>, links: Links, clouds: Option<Clouds>, keys: Keyring) -> Arc<Secrets> {
    let opts = Options { keyring: Ok(keys), key_source: roll_secrets::KeySource::Env, links, syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, clouds, workloads: None, gateways: None };
    Arc::new(Secrets::new(secrets_db(dir), ws, opts).unwrap())
}

/// A node with roll's issuer on (rolld has a public URL); no cloud is ever asked for a token.
fn issuing_node(dir: &std::path::Path, ws: Arc<roll_workspace::Workspace>) -> Arc<Secrets> {
    node_with(dir, ws, Default::default(), Some(Clouds { issuer: "https://roll.test/v1/secrets/oidc".into(), tokens: Arc::new(NoClouds) }))
}

struct NoClouds;

impl CloudTokens for NoClouds {
    fn gcp(&self, _: &str, _: &str, _: &roll_secrets::Value, _: u32) -> Result<(roll_secrets::Value, i64), String> {
        Err("no clouds here".into())
    }
    fn azure(&self, _: &str, _: &str, _: &str, _: &roll_secrets::Value) -> Result<(roll_secrets::Value, i64), String> {
        Err("no clouds here".into())
    }
}

/// A token's kid, and whether that kid's key in `jwks` signed it.
fn checked(jwks: &serde_json::Value, token: &str) -> (String, bool) {
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let header: serde_json::Value = serde_json::from_slice(&b64(parts[0])).unwrap();
    let signed = jwks["keys"].as_array().unwrap().iter().filter(|k| k["kid"] == header["kid"]).any(|k| {
        let public = roll_crypto::ring::signature::RsaPublicKeyComponents { n: b64(k["n"].as_str().unwrap()), e: b64(k["e"].as_str().unwrap()) };
        public.verify(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, format!("{}.{}", parts[0], parts[1]).as_bytes(), &b64(parts[2])).is_ok()
    });
    (header["kid"].as_str().unwrap().to_string(), signed)
}

fn kids(jwks: &serde_json::Value) -> Vec<String> {
    jwks["keys"].as_array().unwrap().iter().map(|k| k["kid"].as_str().unwrap().to_string()).collect()
}

/// A bucket whose URL carries a password that only changes when roll rotates it.
#[derive(Debug, Default)]
struct Bucket(std::sync::Mutex<u32>);

impl LinkProvider for Bucket {
    fn kind(&self) -> &str {
        "bucket"
    }
    fn fields(&self) -> &[Field] {
        &[Field { field: "url", label: "URL", modes: &[Mode::Live], secret: true, suggest: "BUCKET_URL", credential: None }]
    }
    fn read(&self, r#ref: &str, _: &str, _: &Link) -> roll_secrets::Result<roll_secrets::Value> {
        Ok(roll_secrets::Value::new(format!("s3://{ref}?pw={}", self.0.lock().unwrap())))
    }
}

/// Everything but reading one environment.
#[derive(Debug)]
struct AllBut(&'static str);

impl Grants for AllBut {
    fn allows(&self, _: Action, at: &Scope<'_>) -> bool {
        at.env != Some(self.0)
    }
    fn limits_keys(&self) -> bool {
        false
    }
}

fn set(key: &str, value: &str) -> Op {
    Op::Set { key: key.into(), value: Some(value.into()), comment: None, tags: None, kind: None, link: None, path: None, expires_at: None, if_version: None }
}

/// A node of this version starts beside those of the one before, while they write leases: it waits until it may add its columns, who
/// writes meanwhile hardly waits behind it, and what the others write is as before. (Only Postgres locks so.)
#[test]
fn leases_get_their_columns_while_nodes_of_the_version_before_write_them() {
    if std::env::var("ROLL_CODE_TEST_DATABASE").is_err() {
        return;
    }
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    drop(node(dir.path(), ws.clone()));
    let db = secrets_db(dir.path());
    let new = ["claimed_until", "revoke_failures"];
    for column in new {
        db.write(|c| c.execute(&format!("ALTER TABLE leases DROP COLUMN {column}"), ())).unwrap();
        assert!(!db.has_column("leases", column).unwrap());
    }
    // As the version before says it.
    let lease = |c: &code_sql::Conn<'_>, id: &str| {
        c.execute(
            "INSERT INTO leases (id, project_id, env_id, key, path, kind, link, handle, consumer, issued_at, expires_at, revoked_at, issued_by, homed) VALUES (?, ?, ?, ?, ?, 'dynamic', ?, ?, ?, ?, ?, NULL, ?, ?)",
            code_sql::params![id, "prj", "env", "KEY", "/", "{}", "{}", "app", 1, i64::MAX, "operator", 0],
        )
    };
    let (long, starts) = (std::time::Duration::from_secs(3), std::time::Instant::now());
    std::thread::scope(|s| {
        s.spawn(|| {
            db.write(|c| {
                lease(c, "long")?;
                std::thread::sleep(long);
                Ok::<_, code_sql::Error>(())
            })
            .unwrap()
        });
        std::thread::sleep(long / 10);
        let started = s.spawn(|| drop(node(dir.path(), ws.clone())));
        let (mut slowest, mut n) = (std::time::Duration::ZERO, 0);
        while !started.is_finished() {
            let began = std::time::Instant::now();
            db.write(|c| lease(c, &format!("short-{n}"))).unwrap();
            (slowest, n) = (slowest.max(began.elapsed()), n + 1);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        started.join().unwrap();
        println!("COLUMNS after {:.1?}; {n} writes meanwhile, the slowest took {slowest:.1?}", starts.elapsed());
        assert!(starts.elapsed() >= long, "it can't have had its lock before");
        assert!(slowest < long / 2, "a write waited {slowest:?} behind it");
        assert!(new.iter().all(|c| db.has_column("leases", c).unwrap()));
        db.write(|c| lease(c, "after")).unwrap();
        let there: i64 = db.query_row("SELECT COUNT(*) FROM leases WHERE claimed_until IS NULL AND revoke_failures IS NULL", (), |r| r.get(0)).unwrap();
        assert_eq!(there, n + 2);
    });
}

#[test]
fn two_nodes_racing_on_one_environment_lose_no_change_and_share_no_number() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (a, b) = (node(dir.path(), ws.clone()), node(dir.path(), ws));

    // Both nodes touch the project first at once: one data key and one set of environments.
    // Each writes 20 changes to one key and one key of its own, while four readers on each read
    // values ten times (each read audited, the readers' rows written together).
    let writers: Vec<_> = [("a", a.clone()), ("b", b.clone())]
        .into_iter()
        .map(|(name, s)| {
            let project = project.clone();
            std::thread::spawn(move || {
                let caller = Caller::operator();
                for i in 0..20 {
                    let ops = vec![set("SHARED", &format!("{name}{i}")), set(&format!("ONLY_{}", name.to_uppercase()), &i.to_string())];
                    s.batch(&project, "production", Batch { path: None, message: None, ops, if_seq: None, confirm: None }, &caller).unwrap();
                }
            })
        })
        .collect();
    let readers: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .flat_map(|s| std::iter::repeat_n(s, 4))
        .map(|s| {
            let project = project.clone();
            std::thread::spawn(move || {
                // Until the writers' first touch makes the environments, there's nothing to read.
                let mut read = 0;
                while read < 10 {
                    match s.values(&project, "production", "/", true, None, &Caller::operator()) {
                        Ok(_) => read += 1,
                        Err(roll_secrets::Error::NotFound(_)) => std::thread::yield_now(),
                        Err(e) => panic!("{e}"),
                    }
                }
            })
        })
        .collect();
    for w in writers.into_iter().chain(readers) {
        w.join().unwrap();
    }

    let caller = Caller::operator();
    let envs = a.environments(&project, &caller).unwrap();
    assert_eq!(envs.iter().map(|e| e.slug.as_str()).collect::<Vec<_>>(), ["development", "staging", "production"]);
    // 40 changes numbered 1..=40, every one kept, and both nodes read the same values.
    let changes = b.changes(&project, "production", None, Some(100), &caller).unwrap();
    let mut seqs: Vec<i64> = changes.iter().map(|c| c.seq).collect();
    seqs.sort();
    assert_eq!(seqs, (1..=40).collect::<Vec<_>>());
    let versions = a.versions(&project, "production", "/", "SHARED", None, &caller).unwrap();
    assert_eq!(versions.len(), 40);
    let (va, vb) = (a.values(&project, "production", "/", true, None, &caller).unwrap(), b.values(&project, "production", "/", true, None, &caller).unwrap());
    let show = |v: &roll_secrets::Values| v.values.iter().map(|(k, x)| format!("{k}={}", x.expose())).collect::<Vec<_>>();
    assert_eq!(show(&va), show(&vb));
    assert_eq!((va.values["ONLY_A"].expose(), va.values["ONLY_B"].expose()), ("19", "19"));
    // Their audit rows form one chain: every number once, each row after the one before it, and
    // a row for every read.
    let chain = b.verify_audit(&project, Default::default(), &caller).unwrap();
    assert!(chain.ok && chain.from == Some(1) && chain.rows >= 122, "{chain:?}");
    let reads = a.audit(&project, roll_secrets::AuditFilter { action: Some("secrets.export".into()), limit: Some(1000), ..Default::default() }, &caller).unwrap();
    assert_eq!(reads.len(), 82);
}

/// A fleet moving to a new deployment key one node at a time (docs/secrets.md, "Key rotation"):
/// once every node has it as `ROLL_SECRET_KEY_NEXT`, a node already moved (new key, the old one
/// as previous) and one not yet (old key, the new one as next) read each other's writes, and the
/// audit chain stays intact whichever of them MACed its head last.
#[test]
fn nodes_on_either_side_of_a_rolling_key_rotation_read_each_others_writes() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    // The old key is the one the store was made with.
    let (old, new) = ("k".repeat(32), "fake-new-deployment-key-0123456789".to_string());
    let keyed = |keyring: Keyring| node_keyed(dir.path(), ws.clone(), Default::default(), None, keyring);
    let staying = keyed(Keyring::new(&old, None).unwrap().with_next(Some(&new)).unwrap());
    let moved = keyed(Keyring::new(&new, Some(&old)).unwrap());
    let op = Caller::operator();
    // A project first touched (its data key sealed) on each side; each written on both nodes, in turn.
    for (name, first, then) in [("shop", &moved, &staying), ("blog", &staying, &moved)] {
        let project = ws.create("", name, "", None).unwrap().id;
        for (n, s) in [first, then, first, then].into_iter().enumerate() {
            s.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("API_KEY", &format!("fake-{n}"))], if_seq: None, confirm: None }, &op).unwrap();
        }
        for s in [&moved, &staying] {
            assert_eq!(s.values(&project, "production", "/", true, None, &op).unwrap().values["API_KEY"].expose(), "fake-3");
            let chain = s.verify_audit(&project, Default::default(), &op).unwrap();
            assert!(chain.ok, "{chain:?}");
        }
    }
}

#[test]
fn a_digest_one_node_keeps_moves_at_once_with_what_another_node_changes() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    ws.place(roll_workspace::Scope::All, &project, roll_workspace::Kind::Bucket, "assets", 0.0, 0.0).unwrap();
    let bucket = Arc::new(Bucket::default());
    let mut links = Links::default();
    links.register(bucket.clone());
    let (a, b) = (node_with(dir.path(), ws.clone(), links.clone(), None), node_with(dir.path(), ws, links, None));
    let op = Caller::operator();
    let write = |s: &Secrets, env: &str, ops: Vec<Op>| drop(s.batch(&project, env, Batch { path: None, message: None, ops, if_seq: None, confirm: None }, &op).unwrap());
    let live = Op::Set { key: "BUCKET_URL".into(), value: None, comment: None, tags: None, kind: None, link: Some(Some(Link { kind: "bucket".into(), r#ref: "assets".into(), field: "url".into(), mode: Mode::Live, options: Default::default() })), path: None, expires_at: None, if_version: None };
    write(&b, "production", vec![set("API", "1"), live]);
    write(&b, "staging", vec![set("SHARED", "x")]);
    let digest = |c: &Caller| a.digest(&project, "production", "/", c).unwrap();
    let mut last = digest(&op);
    assert_eq!(digest(&op), last, "unchanged, the same");
    let moved = |why: &str, last: &mut String| {
        let now = digest(&op);
        assert_ne!(&now, last, "{why} moves it");
        *last = now;
    };
    write(&b, "production", vec![set("API", "2")]);
    moved("a write on another node", &mut last);
    b.set_imports(&project, "production", "/", vec![Import { environment: "staging".into(), path: "/".into(), project: None }], &op).unwrap();
    moved("an import", &mut last);
    write(&b, "staging", vec![set("SHARED", "y")]);
    moved("a write to what it imports", &mut last);
    // roll rotating the bucket's credential on the other node, though this node read the
    // product's answer a moment ago (and would keep it for seconds).
    *bucket.0.lock().unwrap() += 1;
    b.source_changed("bucket", "assets").unwrap();
    moved("a rotation", &mut last);
    // The same caller, now unable to read staging, doesn't get the digest it had.
    let mut narrowed = Caller::operator();
    narrowed.grants = Arc::new(AllBut("staging"));
    assert_ne!(digest(&narrowed), last, "what the caller may read is part of it");
    assert_eq!(digest(&op), last);
}

#[test]
fn two_nodes_rotating_the_issuers_key_publish_one_key_and_never_sign_with_a_pulled_one() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (a, b) = (issuing_node(dir.path(), ws.clone()), issuing_node(dir.path(), ws));
    // The test's own handle on the nodes' database: there's no clock to move, so a key's time is
    // moved instead (`signs_from`, on the database's clock).
    let db = secrets_db(dir.path());
    a.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("A", "1")], if_seq: None, confirm: None }, &Caller::operator()).unwrap();
    let sign = |s: &Secrets| s.issue(roll_secrets::Subject::App { project: project.clone(), service: "svc_web".into(), env: "production".into() }, "roll", std::time::Duration::from_secs(600)).unwrap();
    // (kid, signs_from, retired_at), oldest first.
    let keys = || -> Vec<(String, i64, Option<i64>)> { db.read(|c| c.query("SELECT kid, COALESCE(signs_from, created_at), retired_at FROM oidc_keys ORDER BY created_at, kid", (), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))).unwrap() };
    let at = |kid: &str, signs_from: i64| assert_eq!(db.write(|c| c.execute("UPDATE oidc_keys SET signs_from = ? WHERE kid = ?", code_sql::params![signs_from, kid])).unwrap(), 1);
    let jwks = a.oidc_jwks().unwrap();
    let mut signing = checked(&jwks, &sign(&b)).0;
    assert_eq!(keys().len(), 1, "both nodes started on one key");

    // A scheduled rotation comes due (90 days less the two the next key is published ahead), and
    // both nodes sweep at once, twice each, while both keep signing. Three times over.
    for round in 1..=3 {
        at(&signing, db.now_ms().unwrap() - 88 * 86_400_000 - 1000);
        let before = keys();
        let start = std::sync::Barrier::new(4);
        let racing = AtomicBool::new(true);
        let tokens: Vec<String> = std::thread::scope(|t| {
            let sweepers: Vec<_> = [&a, &b, &a, &b]
                .into_iter()
                .map(|s| {
                    let start = &start;
                    t.spawn(move || {
                        start.wait();
                        s.sweep().unwrap();
                    })
                })
                .collect();
            let signers: Vec<_> = [&a, &b]
                .into_iter()
                .map(|s| {
                    let (racing, sign) = (&racing, &sign);
                    t.spawn(move || {
                        let mut tokens = vec![sign(s)];
                        while racing.load(Ordering::SeqCst) {
                            tokens.push(sign(s));
                        }
                        tokens
                    })
                })
                .collect();
            for s in sweepers {
                s.join().unwrap();
            }
            racing.store(false, Ordering::SeqCst);
            signers.into_iter().flat_map(|s| s.join().unwrap()).collect()
        });
        let after = keys();
        let new: Vec<&(String, i64, Option<i64>)> = after.iter().filter(|k| !before.iter().any(|b| b.0 == k.0)).collect();
        assert_eq!(new.len(), 1, "round {round}: one key published, not one per node or sweep: {after:?}");
        let now = db.now_ms().unwrap();
        assert!(new[0].1 > now && new[0].2.is_none(), "round {round}: the new key waits to sign: {after:?}");
        assert_eq!(after.iter().filter(|k| k.2.is_none() && k.1 > now).count(), 1, "round {round}: one key waiting");
        let (ja, jb) = (a.oidc_jwks().unwrap(), b.oidc_jwks().unwrap());
        assert_eq!(ja, jb, "round {round}: both nodes publish the same keys");
        assert!(kids(&ja).contains(&new[0].0), "round {round}: the next key is published before it signs");
        // Every token from either node during the race came from the one key signing before it.
        for token in &tokens {
            assert_eq!(checked(&ja, token), (signing.clone(), true), "round {round}: {} tokens", tokens.len());
        }
        // Its time comes: both nodes sign with it, and only it.
        let next = new[0].0.clone();
        at(&next, db.now_ms().unwrap() - 1000);
        let jwks = b.oidc_jwks().unwrap();
        for (node, s) in [("a", &a), ("b", &b)] {
            assert_eq!(checked(&jwks, &sign(s)), (next.clone(), true), "round {round}: node {node} signs with the new key");
        }
        signing = next;
    }

    // An emergency on A pulls the signing key while B keeps signing. Before each token, B looks at
    // the database: once A's write has committed, B's next tokens are never the pulled key's.
    let pulled = signing;
    let count = keys().len();
    let committed = || db.read(|c| c.query_row("SELECT pulled_at FROM oidc_keys WHERE kid = ?", [pulled.as_str()], |r| r.get::<_, Option<i64>>(0))).unwrap().is_some();
    let b_signing = std::sync::Barrier::new(2);
    let (during, after, rotated) = std::thread::scope(|t| {
        let signer = t.spawn(|| {
            let (mut during, mut after) = (vec![sign(&b)], vec![]);
            b_signing.wait();
            while after.len() < 20 {
                if committed() {
                    after.push(sign(&b));
                } else {
                    during.push(sign(&b));
                }
            }
            (during, after)
        });
        b_signing.wait();
        let rotated = a.rotate_issuer(Some(&pulled), &Caller::operator()).unwrap();
        let (during, after) = signer.join().unwrap();
        (during, after, rotated)
    });
    let new = rotated["kid"].as_str().unwrap().to_string();
    assert_ne!(new, pulled);
    assert_eq!(keys().len(), count + 1, "one new key");
    let jwks = b.oidc_jwks().unwrap();
    assert_eq!(jwks, a.oidc_jwks().unwrap());
    assert!(!kids(&jwks).contains(&pulled) && kids(&jwks).contains(&new), "{jwks}");
    // B signed with the pulled key while A was rotating, and never after A's write committed: each
    // later token is the new key's and verifies against the published JWKS.
    assert_eq!(checked(&jwks, &during[0]), (pulled.clone(), false), "B was signing (with the pulled key) when A started");
    for token in &after {
        assert_eq!(checked(&jwks, token), (new.clone(), true), "{} tokens during, {} after", during.len(), after.len());
    }
    assert_eq!(checked(&jwks, &sign(&a)), (new.clone(), true));
}

/// Two nodes sweeping a deleted project past its window at once: its log is closed once (one last
/// row, one digest after it), and once the sinks' grace is over it's purged once, with neither
/// node failing.
#[test]
fn two_nodes_sweeping_a_deleted_project_close_its_log_once_and_purge_it_once() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (a, b) = (node(dir.path(), ws.clone()), node(dir.path(), ws.clone()));
    let caller = Caller::operator();
    a.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("K", "v")], if_seq: None, confirm: None }, &caller).unwrap();
    // A sink that never takes anything (nothing delivers here, so it's written as create_sink
    // writes one): the purge waits for it.
    let db = secrets_db(dir.path());
    let p = project.clone();
    db.write(move |c| {
        c.execute(
            "INSERT INTO audit_sinks (id, project_id, url, secret, cursor, status, error, delivered_at, running_until, retry_at, created_at, created_by, format, token, decoys)
             VALUES ('snk_never', ?, 'https://siem.example/roll', ?, 0, 'new', NULL, NULL, 0, 0, 0, 'operator', 'roll', NULL, 1)",
            code_sql::params![p, vec![0u8]],
        )
    })
    .unwrap();
    ws.delete(roll_workspace::Scope::All, &project, &axum::http::Request::new(()).into_parts().0).unwrap();
    a.forget_project(&project, &caller).unwrap();
    let p = project.clone();
    db.write(move |c| c.execute("UPDATE projects SET purge_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let race = || {
        let both: Vec<_> = [a.clone(), b.clone()]
            .into_iter()
            .map(|s| {
                std::thread::spawn(move || {
                    for _ in 0..3 {
                        s.sweep().unwrap();
                    }
                })
            })
            .collect();
        for h in both {
            h.join().unwrap();
        }
    };
    race();
    let p = project.clone();
    let actions: Vec<String> = db.read(move |c| c.query("SELECT action FROM audit WHERE project_id = ? ORDER BY seq", [p.as_str()], |r| r.get(0))).unwrap();
    assert_eq!(actions.iter().filter(|a| *a == "project.purge").count(), 1, "{actions:?}");
    assert_eq!(actions[actions.len() - 2..], ["project.purge", "audit.digest"], "the log ends at one digest");

    // The grace over: purged, once.
    let p = project.clone();
    db.write(move |c| c.execute("UPDATE projects SET closed_at = 1 WHERE project_id = ?", [p.as_str()])).unwrap();
    race();
    for t in ["audit", "audit_heads", "secrets", "audit_sinks", "projects"] {
        let (sql, p) = (format!("SELECT COUNT(*) FROM {t} WHERE project_id = ?"), project.clone());
        assert_eq!(db.read(move |c| c.query_row(&sql, [p.as_str()], |r| r.get::<_, i64>(0))).unwrap(), 0, "{t}");
    }
}

#[test]
fn two_nodes_writing_events_never_leave_a_gap_a_follower_has_passed() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (a, b) = (node(dir.path(), ws.clone()), node(dir.path(), ws));
    let value = "sk_live_eventsrace0123456789";
    let caller = Caller::operator();
    a.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("STRIPE_KEY", value)], if_seq: None, confirm: None }, &caller).unwrap();

    // On each node, scans (group-committed reads: `scan.finding`), policy changes (writes:
    // `production.unprotected` each time it goes) and plain changes (rows with no event) race,
    // while a follower on each node reads the feed after its cursor.
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let writers: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .flat_map(|s| [(s.clone(), 0), (s.clone(), 1), (s.clone(), 2), (s, 3)])
        .map(|(s, role)| {
            let project = project.clone();
            std::thread::spawn(move || {
                let caller = Caller::operator();
                for i in 0..15 {
                    match role {
                        0 | 1 => drop(s.scan(&project, &[value.to_string()], &caller).unwrap()),
                        2 => {
                            let p = |protected: bool| serde_json::from_value::<roll_secrets::Policy>(serde_json::json!({ "protected": protected })).unwrap();
                            s.set_policy(&project, "production", p(true), &caller).unwrap();
                            s.set_policy(&project, "production", p(false), &caller).unwrap();
                        }
                        _ => drop(s.batch(&project, "staging", Batch { path: None, message: None, ops: vec![set("N", &i.to_string())], if_seq: None, confirm: None }, &caller).unwrap()),
                    }
                }
            })
        })
        .collect();
    // One follower of `scan.finding` only: its short pages jump to the head, past rows it left out.
    let follow = |s: Arc<Secrets>, done: Arc<std::sync::atomic::AtomicBool>, project: String, kinds: Option<&'static str>| {
        std::thread::spawn(move || {
            let (mut seen, mut after) = (Vec::new(), 0);
            loop {
                let last = done.load(std::sync::atomic::Ordering::SeqCst);
                let q = roll_secrets::EventsQuery { after: Some(after), limit: Some(7), kinds: kinds.map(String::from), ..Default::default() };
                let page = s.events(&project, q, &Caller::operator()).unwrap();
                seen.extend(page.events.iter().map(|e| e.seq));
                after = page.next;
                if last && page.events.is_empty() {
                    return seen;
                }
            }
        })
    };
    let followers = [follow(a.clone(), done.clone(), project.clone(), None), follow(b.clone(), done.clone(), project.clone(), None)];
    let scans = follow(b.clone(), done.clone(), project.clone(), Some("scan.finding"));
    for w in writers {
        w.join().unwrap();
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);

    // Everything, read once at the end: 60 scans, and an unprotection each time production went
    // from protected to not (how often depends on how the two nodes' changes interleaved).
    let page = a.events(&project, roll_secrets::EventsQuery { limit: Some(500), ..Default::default() }, &caller).unwrap();
    assert_eq!(page.events.iter().filter(|e| e.kind == "scan.finding").count(), 60);
    assert!(page.events.iter().any(|e| e.kind == "production.unprotected"));
    let all: Vec<i64> = page.events.iter().map(|e| e.seq).collect();
    // A follower never moved past an event that committed later: it saw every one, in order.
    for f in followers {
        assert_eq!(f.join().unwrap(), all);
    }
    let all_scans: Vec<i64> = page.events.iter().filter(|e| e.kind == "scan.finding").map(|e| e.seq).collect();
    assert_eq!(scans.join().unwrap(), all_scans);
    assert!(b.verify_audit(&project, Default::default(), &caller).unwrap().ok);
}

/// On Postgres a row's id is given out before its write commits, so another project's later row can
/// be there first. A machine's read from a new address, recorded that way, is still told, once.
#[test]
fn a_read_recorded_beside_another_projects_later_one_is_alerted() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let (shop, blog) = (ws.create("", "shop", "", None).unwrap().id, ws.create("", "blog", "", None).unwrap().id);
    let (a, b) = (node(dir.path(), ws.clone()), node(dir.path(), ws));
    let db = secrets_db(dir.path());
    if db.pg_schema().is_none() {
        eprintln!("skipped: SQLite has one writer");
        return;
    }
    for p in [&shop, &blog] {
        a.batch(p, "production", Batch { path: None, message: None, ops: vec![set("API_KEY", "fake-value")], if_seq: None, confirm: None }, &Caller::operator()).unwrap();
    }
    let read = |s: &Secrets, project: &str, ip: &str| {
        let mut ci = Caller::consumer("token:tok_ci");
        ci.ip = Some(ip.into());
        s.reveal(project, "production", "/", "API_KEY", true, &ci).unwrap();
    };
    let told = || a.audit(&shop, roll_secrets::AuditFilter { action: Some("secrets.alert".into()), ..Default::default() }, &Caller::operator()).unwrap();
    // As if the last sweep's mark were half a minute old.
    let later = || db.write(|c| c.execute("UPDATE alert_cursor SET audit_id = audit_id - 31000 WHERE name = 'mark_at'", ())).unwrap();
    b.sweep_local().unwrap();
    read(&a, &shop, "10.0.0.1");
    b.sweep_local().unwrap();
    later();

    // The row's key is held, so the read from another address has its id and waits to commit.
    let (held, holding) = std::sync::mpsc::channel::<i64>();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (db2, project) = (db.clone(), shop.clone());
    let holder = std::thread::spawn(move || {
        db2.write(|c| {
            c.execute("INSERT INTO audit_key_rows (project_id, key, row_seq) SELECT project_id, 'API_KEY', seq + 1 FROM audit_heads WHERE project_id = ?", [&project])?;
            held.send(c.query_row("SELECT CAST(pg_backend_pid() AS BIGINT)", (), |r| r.get(0))?).unwrap();
            wait.recv().unwrap();
            Err::<(), _>(code_sql::Error::Other("let go".into()))
        })
    });
    let pid = holding.recv().unwrap();
    std::thread::scope(|t| {
        let first = t.spawn(|| read(&a, &shop, "203.0.113.7"));
        let waits = || db.read(|c| c.query_row("SELECT COUNT(*) FROM pg_stat_activity WHERE CAST(? AS INTEGER) = ANY(pg_blocking_pids(pid))", [pid], |r| r.get::<_, i64>(0))).unwrap();
        for n in 0.. {
            if waits() > 0 {
                break;
            }
            assert!(n < 500, "the first read never waited");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // The other project's read, a later id, is there and swept before the first one ends.
        read(&b, &blog, "10.0.0.1");
        b.sweep_local().unwrap();
        assert!(!first.is_finished() && told().is_empty());
        go.send(()).unwrap();
        first.join().unwrap();
    });
    assert!(holder.join().unwrap().is_err());
    let newest: i64 = db.read(|c| c.query_row("SELECT MAX(id) FROM audit", (), |r| r.get(0))).unwrap();
    b.sweep_local().unwrap();
    assert_eq!(told().len(), 1, "the read from 203.0.113.7: {:?}", told());
    for _ in 0..3 {
        later();
        b.sweep_local().unwrap();
    }
    assert_eq!(told().len(), 1, "once");
    let cursor: i64 = db.read(|c| c.query_row("SELECT audit_id FROM alert_cursor WHERE name = 'reads'", (), |r| r.get(0))).unwrap();
    assert!(cursor >= newest, "the sweep moves on: {cursor} of {newest}");
}

/// The deployment key rotated one node at a time, as a fleet deploys: a node still on the old key
/// never breaks a head the new key MACed (its write fails with 503 and leaves the head as it was)
/// and makes no signing key of its own; restarted with the new key and the old one as previous, it
/// writes on and the log verifies.
#[test]
fn a_rolling_key_rotation_never_breaks_a_head_or_makes_keys_on_a_node_left_behind() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (old, new) = ("k".repeat(32), "n".repeat(32));
    let keyed = |current: &str, previous: Option<&str>| node_keyed(dir.path(), ws.clone(), Default::default(), None, Keyring::new(current, previous).unwrap());
    let caller = Caller::operator();
    let write = |s: &Secrets, v: &str| s.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("K", v)], if_seq: None, confirm: None }, &caller);
    let behind = keyed(&old, None);
    write(&behind, "fake-1").unwrap();
    let db = secrets_db(dir.path());
    let signing_keys = || db.read(|c| c.query_row("SELECT (SELECT COUNT(*) FROM audit_keys) + (SELECT COUNT(*) FROM oidc_keys)", (), |r| r.get::<_, i64>(0))).unwrap();
    let before = signing_keys();
    // The first node restarted signs the log: its head is MACed under the new key, the project's
    // data key still sealed by the old one.
    let ahead = keyed(&new, Some(&old));
    ahead.sweep_audit_chain(i64::MAX / 2).unwrap();
    let e = write(&behind, "fake-2").unwrap_err();
    assert!(matches!(e, roll_secrets::Error::Unavailable(_)), "{e}");
    let later = db.now_ms().unwrap() + 2 * 3_600_000;
    assert!(behind.sweep_audit_chain_at(i64::MAX / 2, later).is_err(), "no digest key of its own");
    assert_eq!(signing_keys(), before);
    let caught_up = keyed(&new, Some(&old));
    write(&caught_up, "fake-3").unwrap();
    let chain = caught_up.verify_audit(&project, Default::default(), &caller).unwrap();
    assert!(chain.ok, "{chain:?}");
    assert_eq!(signing_keys(), before);
}

/// After a rotation the sweepers reseal every data key, a project nobody reads and a deleted
/// one's in its window too, each claimed by one node: health says `all` without a read, and a node
/// with only the new key reads them.
/// Two nodes' sweepers re-encrypting one project after its data key rotated (docs/secrets.md,
/// "Rotating a project's data key"), while a third thread writes: one node holds the claim at a
/// time, a write made meanwhile keeps its value, everything reads afterwards, and the older key is
/// destroyed once.
#[test]
fn two_sweepers_re_encrypt_a_rotated_project_once_and_lose_no_concurrent_write() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let (a, b) = (node(dir.path(), ws.clone()), node(dir.path(), ws));
    let op = Caller::operator();
    // 1,500 fake keys, so a round is several batches.
    for chunk in 0..3 {
        let ops = (0..500).map(|i| set(&format!("K{}", chunk * 500 + i), &format!("fake-{chunk}-{i}"))).collect();
        a.batch(&project, "production", Batch { path: None, message: None, ops, if_seq: None, confirm: None }, &op).unwrap();
    }
    for s in [&a, &b] {
        s.set_rekey_grace_ms(0);
    }
    b.rotate_data_key(&project, &op).unwrap();
    let writer = {
        let (b, project) = (b.clone(), project.clone());
        std::thread::spawn(move || {
            for i in 0..30 {
                b.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("K7", &format!("fake-new-{i}"))], if_seq: None, confirm: None }, &Caller::operator()).unwrap();
            }
        })
    };
    let sweepers: Vec<_> = [a.clone(), b.clone()]
        .into_iter()
        .map(|s| {
            let project = project.clone();
            std::thread::spawn(move || {
                for _ in 0..50 {
                    s.sweep().unwrap();
                    if s.data_keys(&project, &Caller::operator()).unwrap().older.is_empty() {
                        return;
                    }
                }
            })
        })
        .collect();
    writer.join().unwrap();
    for h in sweepers {
        h.join().unwrap();
    }
    // A round that began while the writer wrote saw its rows change: the next one finds all done.
    for _ in 0..3 {
        a.sweep().unwrap();
    }
    let keys = a.data_keys(&project, &op).unwrap();
    assert_eq!((keys.current, keys.older.len(), keys.left), (1, 0, 0), "{keys:?}");
    for s in [&a, &b] {
        let v = s.values(&project, "production", "/", true, None, &op).unwrap();
        assert_eq!((v.values.len(), v.values["K7"].expose(), v.values["K1499"].expose()), (1500, "fake-new-29", "fake-2-499"));
    }
    assert_eq!(a.versions(&project, "production", "/", "K7", None, &op).unwrap().len(), 31);
    let destroyed = a.audit(&project, roll_secrets::AuditFilter { action: Some("project.data_key".into()), limit: Some(10), ..Default::default() }, &op).unwrap();
    assert_eq!(destroyed.iter().filter(|r| r.summary.starts_with("destroyed")).count(), 1, "{destroyed:?}");
    assert!(b.verify_audit(&project, Default::default(), &op).unwrap().ok);
}

#[test]
fn the_sweepers_reseal_data_keys_nobody_reads_after_a_rotation() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let (kept, gone) = (ws.create("", "shop", "", None).unwrap().id, ws.create("", "old", "", None).unwrap().id);
    let (old, new) = ("k".repeat(32), "n".repeat(32));
    let keyed = |current: &str, previous: Option<&str>| node_keyed(dir.path(), ws.clone(), Default::default(), None, Keyring::new(current, previous).unwrap());
    let caller = Caller::operator();
    let before = keyed(&old, None);
    for p in [&kept, &gone] {
        before.batch(p, "production", Batch { path: None, message: None, ops: vec![set("K", "fake-value")], if_seq: None, confirm: None }, &caller).unwrap();
    }
    ws.delete(roll_workspace::Scope::All, &gone, &axum::http::Request::new(()).into_parts().0).unwrap();
    before.forget_project(&gone, &caller).unwrap();
    let (a, b) = (keyed(&new, Some(&old)), keyed(&new, Some(&old)));
    assert_ne!(a.health().unwrap()["resealed"], "all");
    let both: Vec<_> = [a.clone(), b].into_iter().map(|s| std::thread::spawn(move || s.sweep().unwrap())).collect();
    for h in both {
        h.join().unwrap();
    }
    assert_eq!(a.health().unwrap()["resealed"], "all");
    let after = keyed(&new, None);
    assert_eq!(after.values(&kept, "production", "/", true, None, &caller).unwrap().values["K"].expose(), "fake-value");
    let p = gone.clone();
    let sealed: String = secrets_db(dir.path()).read(move |c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    assert!(Keyring::new(&new, None).unwrap().open_dek(&gone, &sealed).is_ok(), "the deleted project's key too");
}

/// A fake platform whose first push says it started, then waits to be let go; it counts pushes.
#[derive(Default)]
struct Slow {
    held: std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
    pushes: std::sync::atomic::AtomicUsize,
}

impl roll_secrets::SyncTarget for Slow {
    fn kind(&self) -> &str {
        "slow"
    }
    fn label(&self) -> &str {
        "Slow"
    }
    fn fields(&self) -> &[roll_secrets::SyncField] {
        &[]
    }
    fn check(&self, _: &str, _: &roll_secrets::syncs::Resources, _: &serde_json::Value) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn push(&self, _: &serde_json::Value, _: &roll_secrets::Push<'_>) -> roll_secrets::Result<()> {
        self.pushes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some((started, go)) = self.held.lock().unwrap().take() {
            started.send(()).unwrap();
            go.recv().unwrap();
        }
        Ok(())
    }
}

/// A push that takes longer than its hold renews it while it runs (the 75th review, 2.4), so
/// another node never takes the sync over and pushes it at the same time; once it's done, the
/// other node pushes what changed meanwhile.
#[test]
fn a_long_push_keeps_its_hold_against_another_node() {
    let dir = scratch();
    let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
    let project = ws.create("", "shop", "", None).unwrap().id;
    let slow = Arc::new(Slow::default());
    let node = |ws: Arc<roll_workspace::Workspace>| {
        let mut syncs = roll_secrets::Syncs::default();
        syncs.register(slow.clone());
        let opts = Options { keyring: Ok(Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs, open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, clouds: None, workloads: None, gateways: None };
        let s = Arc::new(Secrets::new(secrets_db(dir.path()), ws, opts).unwrap());
        s.set_sync_hold_ms(300);
        s
    };
    let (a, b) = (node(ws.clone()), node(ws));
    let caller = Caller::operator();
    let write = |s: &Secrets, v: &str| s.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("A", v)], if_seq: None, confirm: None }, &caller).unwrap();
    write(&a, "fake-1");
    let new = roll_secrets::NewSync { environment: "production".into(), path: None, kind: "slow".into(), target: serde_json::json!({}), keys: None, prefix: None, template: None, keep_removed: false };
    a.create_sync(&project, new, &caller).unwrap();
    let (started, wait) = std::sync::mpsc::channel();
    let (go, held) = std::sync::mpsc::channel();
    *slow.held.lock().unwrap() = Some((started, held));
    let pusher = std::thread::spawn({
        let a = a.clone();
        move || a.sweep_due_syncs().unwrap()
    });
    wait.recv().unwrap();
    // Several holds pass while it pushes, and a change marks the sync due on the other node.
    std::thread::sleep(std::time::Duration::from_millis(1200));
    write(&b, "fake-2");
    assert_eq!(b.sweep_due_syncs().unwrap(), (0, 0), "still held: not pushed twice at once");
    assert_eq!(slow.pushes.load(std::sync::atomic::Ordering::SeqCst), 1);
    go.send(()).unwrap();
    // Then the change goes out once, from whichever node gets to it first.
    let (pushed, failed) = pusher.join().unwrap();
    let (more, failed_b) = b.sweep_due_syncs().unwrap();
    assert_eq!((pushed + more, failed + failed_b), (2, 0));
    assert_eq!(slow.pushes.load(std::sync::atomic::Ordering::SeqCst), 2, "never overtaken: no push sent again");
    let listed = b.list_syncs(&project, &caller).unwrap();
    assert_eq!((listed[0].status.as_str(), listed[0].error.as_deref()), ("ok", None));
}

/// Every (method, pattern) `router` serves, from its `Debug` (axum lists no routes otherwise; as
/// rolld's auth.rs reads them): `allow_header: Bytes(b"GET,HEAD")` per route id, and the path map.
fn routes_of(router: &axum::Router) -> Vec<(String, String)> {
    let text = format!("{router:?}");
    let routes = text.split("fallback_router:").next().unwrap_or_default();
    let (routes, paths) = routes.split_once("node: Node { paths:").unwrap_or((routes, ""));
    let mut allow: Vec<(String, Vec<String>)> = Vec::new();
    let mut rest = routes;
    while let Some(i) = rest.find("RouteId(") {
        rest = &rest[i + "RouteId(".len()..];
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let entry = rest.find("RouteId(").map_or(rest, |j| &rest[..j]);
        let methods = entry.split_once("allow_header: Bytes(b\"").and_then(|(_, a)| a.split_once('"')).map(|(a, _)| a.split(',').filter(|m| *m != "HEAD" && !m.is_empty()).map(str::to_string).collect()).unwrap_or_default();
        allow.push((id, methods));
    }
    let mut out = Vec::new();
    let mut rest = paths;
    while let Some(i) = rest.find("RouteId(") {
        rest = &rest[i + "RouteId(".len()..];
        let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Some(after) = rest.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("): \"") else { continue };
        let Some(end) = after.find('"') else { break };
        let path = &after[..end];
        if path.starts_with('/') && !path.contains("__private__") {
            let methods = allow.iter().find(|(a, _)| *a == id).map(|(_, m)| m.clone()).unwrap_or_default();
            assert!(!methods.is_empty(), "no methods read for {path}");
            out.extend(methods.into_iter().map(|m| (m, path.to_string())));
        }
    }
    out.sort();
    out.dedup();
    out
}

#[test]
fn every_secrets_route_says_where_it_is_served() {
    let dir = scratch();
    let ws = Arc::new(roll_workspace::Workspace::new(code_sql::Db::open(&code_sql::Target::Sqlite(dir.path().join("workspace.db"))).unwrap()).unwrap());
    let routes = routes_of(&roll_secrets::router(node(dir.path(), ws)));
    assert!(routes.len() > 200, "the router's routes were read: {}", routes.len());
    let rows: Vec<(String, String)> = roll_secrets::region::ROUTES.iter().map(|(m, p, _)| (m.to_string(), p.to_string())).collect();
    let missing: Vec<String> = routes.iter().filter(|r| !rows.contains(r)).map(|(m, p)| format!("    (\"{m}\", \"{p}\", Home),")).collect();
    assert!(missing.is_empty(), "routes with no row in roll_secrets::region::ROUTES (say where a read region answers each):\n{}", missing.join("\n"));
    let stale: Vec<&(String, String)> = rows.iter().filter(|r| !routes.contains(r)).collect();
    assert!(stale.is_empty(), "rows for routes the router doesn't serve: {stale:?}");
    let mut seen = std::collections::HashSet::new();
    assert!(rows.iter().all(|r| seen.insert(r)), "a route has two rows");
}

/// A frozen replica of `dir`'s secrets database, taken now (5, "Phase 1"): SQLite's backup API
/// into `replica.db`, so a test picks where the replica stops; [`replicate`] moves it on. On
/// Postgres, the home's own schema on a read-only handle: a replica that never lags.
fn replica_of(dir: &std::path::Path) -> (code_sql::Db, bool) {
    if let Ok(url) = std::env::var(code_sql::TEST_DATABASE_ENV).map(|u| u.trim().to_string()).and_then(|u| if u.is_empty() { Err(std::env::VarError::NotPresent) } else { Ok(u) }) {
        let schema = std::fs::read_to_string(dir.join("secrets.db.pg-schema")).unwrap();
        return (code_sql::Db::connect_read_only(&url, schema.trim(), code_sql::PgOptions { max_connections: 4, ..Default::default() }).unwrap(), false);
    }
    replicate(dir);
    (code_sql::Db::open_sqlite_read_only(&dir.join("replica.db"), code_sql::SqliteOptions::default()).unwrap(), true)
}

/// The replica catches up with the home (SQLite; on Postgres it always has).
fn replicate(dir: &std::path::Path) {
    if std::env::var(code_sql::TEST_DATABASE_ENV).is_ok_and(|u| !u.trim().is_empty()) {
        return;
    }
    let from = rusqlite::Connection::open(dir.join("secrets.db")).unwrap();
    let mut to = rusqlite::Connection::open(dir.join("replica.db")).unwrap();
    to.busy_timeout(std::time::Duration::from_secs(5)).unwrap();
    rusqlite::backup::Backup::new(&from, &mut to).unwrap().run_to_completion(1024, std::time::Duration::ZERO, None).unwrap();
}

/// The home as a read region reaches it here: its router in process, behind a fault switch.
struct LinkToHome {
    router: axum::Router,
    secrets: Arc<Secrets>,
    down: std::sync::atomic::AtomicBool,
    forwarded: std::sync::atomic::AtomicUsize,
    /// What each forward's `authorization` and `x-roll-region-*` headers were as the home got them.
    seen: std::sync::Mutex<Vec<(Option<String>, bool)>>,
}

#[async_trait::async_trait]
impl roll_region::Home for LinkToHome {
    async fn forward(&self, req: axum::http::Request<bytes::Bytes>, _client: Option<String>) -> Result<axum::response::Response, String> {
        use std::sync::atomic::Ordering;
        use tower::ServiceExt;
        if self.down.load(Ordering::SeqCst) {
            return Err("the link to the home is down (the test's fault switch)".into());
        }
        self.forwarded.fetch_add(1, Ordering::SeqCst);
        let (parts, body) = req.into_parts();
        let auth = parts.headers.get("authorization").map(|v| v.to_str().unwrap().to_string());
        self.seen.lock().unwrap().push((auth, roll_region::carries(&parts.headers)));
        self.router.clone().oneshot(axum::http::Request::from_parts(parts, axum::body::Body::from(body))).await.map_err(|e| match e {})
    }

    /// As rolld's home answers it: the marks kept, and how far each run is merged.
    async fn beacon(&self, marks: &[roll_region::spool::Mark]) -> Result<roll_region::Beacon, String> {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("the link to the home is down (the test's fault switch)".into());
        }
        let (s, marks) = (self.secrets.clone(), marks.to_vec());
        let (seq, merged) = tokio::task::spawn_blocking(move || {
            let seq = s.beacon()?;
            let mut merged = Vec::new();
            for m in marks.into_iter().filter(|m| m.product == roll_secrets::region::SPOOL_PRODUCT) {
                s.note_spool_mark("us-west-2", &m.node, m.batch)?;
                merged.push(roll_region::spool::Mark { batch: s.spool_merged("us-west-2", &m.node)?, ..m });
            }
            Ok::<_, roll_secrets::Error>((seq, merged))
        })
        .await
        .unwrap()
        .map_err(|e| e.to_string())?;
        Ok(roll_region::Beacon { seq, merged: Some(merged) })
    }
}

/// A clock the test moves on, from now.
fn test_clock() -> (roll_region::Clock, Arc<std::sync::atomic::AtomicU64>) {
    let (start, offset) = (std::time::Instant::now(), Arc::new(std::sync::atomic::AtomicU64::new(0)));
    let o = offset.clone();
    (Arc::new(move || start + std::time::Duration::from_millis(o.load(std::sync::atomic::Ordering::SeqCst))), offset)
}

/// A home and a read region on a frozen replica of its database, the region's router served as
/// rolld serves it there.
struct Regions {
    dir: tempfile::TempDir,
    ws: Arc<roll_workspace::Workspace>,
    project: String,
    home: Arc<Secrets>,
    /// The region's spool, when it has one (phase 2).
    spool: Option<Arc<dyn roll_region::spool::Store>>,
    link: Arc<LinkToHome>,
    region: Arc<roll_region::Region>,
    app: axum::Router,
    frozen: bool,
    clock: Arc<std::sync::atomic::AtomicU64>,
}

/// The spool keys of the tests' deployment key (`common::keyring`'s).
fn spool_keys() -> roll_region::spool::SpoolKeys {
    roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new("k".repeat(32).into(), None, None).unwrap())
}

impl Regions {
    async fn new() -> Regions {
        Regions::with(None).await
    }

    /// A read region whose node spools its reads' audit rows to `store` (phase 2).
    async fn spooled(store: Arc<dyn roll_region::spool::Store>) -> Regions {
        Regions::with(Some(store)).await
    }

    async fn with(spool: Option<Arc<dyn roll_region::spool::Store>>) -> Regions {
        let dir = scratch();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        let project = ws.create("", "shop", "", None).unwrap().id;
        let home = node(dir.path(), ws.clone());
        home.batch(&project, "production", Batch { path: None, message: None, ops: vec![set("DB_URL", "postgres://a")], if_seq: None, confirm: None }, &Caller::operator()).unwrap();
        assert_eq!(home.beacon_beat().unwrap(), 1);
        let (replica, frozen) = replica_of(dir.path());
        let opts = Options { keyring: Ok(common::keyring()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, clouds: None, workloads: None, gateways: None };
        let reader = Arc::new(Secrets::new(replica, ws.clone(), opts).unwrap());
        assert!(reader.read_only() && !home.read_only());
        let mut writers = Vec::new();
        if let Some(store) = &spool {
            let w = Arc::new(roll_region::spool::Writer::start(store.clone(), spool_keys(), roll_secrets::region::SPOOL_PRODUCT, "us-west-2", "node-1").unwrap());
            reader.set_spool(w.clone());
            writers.push(w);
        }
        // The home as rolld serves it with regions: each write's answer carries the seq of the
        // beat after it, read (only `secrets:beacon` beats: here, the test).
        let h = home.clone();
        let router = roll_region::stamp(roll_secrets::router(home.clone()), Arc::new(move || h.beacon().map_err(|e| e.to_string())), roll_secrets::region::stamp);
        let link = Arc::new(LinkToHome { router, secrets: home.clone(), down: Default::default(), forwarded: Default::default(), seen: Default::default() });
        let (clock, offset) = test_clock();
        let r = reader.clone();
        let replica: roll_region::Replica = Arc::new(move || r.beacon().map_err(|e| e.to_string()));
        let region = Arc::new(roll_region::Region::new("us-west-2", link.clone(), replica).clock(clock).spools(writers));
        region.poll().await;
        let app = roll_region::layer(roll_secrets::router(reader), region.clone(), roll_secrets::region::served);
        Regions { dir, ws, project, home, spool, link, region, app, frozen, clock: offset }
    }

    /// The home merges the region's spool, as its `secrets:spool-merge:us-west-2` singleton does.
    fn merge(&self) -> roll_region::spool::Merged {
        let reader = roll_region::spool::Reader { store: self.spool.clone().expect("a spool"), keys: spool_keys(), product: roll_secrets::region::SPOOL_PRODUCT.into(), region: "us-west-2".into() };
        self.home.merge_spool(&reader).unwrap()
    }

    /// The home's rows of `action`, oldest first.
    fn rows(&self, action: &str) -> Vec<roll_secrets::AuditEntry> {
        let mut rows = self.home.audit(&self.project, roll_secrets::AuditFilter { action: Some(action.into()), limit: Some(10_000), ..Default::default() }, &Caller::operator()).unwrap();
        rows.reverse();
        rows
    }

    async fn send(&self, method: &str, path: &str, body: Option<serde_json::Value>, headers: &[(&str, &str)]) -> (u16, axum::http::HeaderMap, serde_json::Value) {
        use tower::ServiceExt;
        let mut req = axum::http::Request::builder().method(method).uri(format!("/v1/secrets/projects/{}{path}", self.project)).header("content-type", "application/json");
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let r = self.app.clone().oneshot(req.body(axum::body::Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap()).await.unwrap();
        let (status, headers) = (r.status().as_u16(), r.headers().clone());
        let bytes = http_body_util::BodyExt::collect(r.into_body()).await.unwrap().to_bytes();
        (status, headers, serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::Value::String(String::from_utf8_lossy(&bytes).into_owned())))
    }

    fn forwarded(&self) -> usize {
        self.link.forwarded.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn at(&self, ms: u64) {
        self.clock.store(ms, std::sync::atomic::Ordering::SeqCst);
    }
}

fn keys_in(v: &serde_json::Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|s| s["key"].as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_region_lists_from_its_replica_and_forwards_a_write() {
    let r = Regions::new().await;
    const LIST: &str = "/environments/production/secrets";
    // Metadata from the replica, saying where it stands; the home isn't asked.
    let (status, headers, list) = r.send("GET", LIST, None, &[]).await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(keys_in(&list), ["DB_URL"]);
    assert_eq!((headers["x-roll-seq"].to_str().unwrap(), headers["x-roll-region"].to_str().unwrap(), headers["x-roll-stale-ms"].to_str().unwrap()), ("1", "us-west-2", "0"));
    assert_eq!(r.forwarded(), 0);
    // A write goes to the home as it came: the caller's credential unchanged, for the home's own
    // gate to decide (rolld's; this home is the bare router, open to the operator), and no hop
    // header the client made up.
    let (_, headers, v) = r.send("PUT", "/environments/production/secrets/API_KEY", Some(serde_json::json!({ "value": "sk_live_1" })), &[("authorization", "Bearer rlt_the-callers-own"), ("x-roll-region-from", "made-up")]).await;
    assert_eq!(r.forwarded(), 1);
    assert_eq!(r.link.seen.lock().unwrap().last().cloned(), Some((Some("Bearer rlt_the-callers-own".to_string()), false)));
    assert!(headers.get("x-roll-region").is_none(), "the home's answer, not the region's: {v}");
    let (status, headers, v) = r.send("PUT", "/environments/production/secrets/API_KEY", Some(serde_json::json!({ "value": "sk_live_1" })), &[]).await;
    assert_eq!((status, r.forwarded()), (200, 2), "{v}");
    assert_eq!(headers["x-roll-seq"].to_str().unwrap(), (r.home.beacon().unwrap() + 1).to_string(), "the seq of the home's next beat after the write");
    assert!(r.home.secrets(&r.project, "production", "/", &Caller::operator()).unwrap().iter().any(|s| s.key == "API_KEY"), "written at the home");
    // The replica shows it once it has replayed it, and says so.
    let (_, headers, list) = r.send("GET", LIST, None, &[]).await;
    if r.frozen {
        assert_eq!((keys_in(&list), headers["x-roll-seq"].to_str().unwrap()), (vec!["DB_URL".to_string()], "1"), "a frozen replica");
    }
    let seq = r.home.beacon_beat().unwrap().to_string();
    replicate(r.dir.path());
    r.region.poll().await;
    let (_, headers, list) = r.send("GET", LIST, None, &[]).await;
    assert_eq!((keys_in(&list), headers["x-roll-seq"].to_str().unwrap()), (vec!["API_KEY".to_string(), "DB_URL".to_string()], seq.as_str()));
    assert_eq!(r.forwarded(), 2, "listed from the replica");
    // With no spool, no value is served from the replica: a reveal and the values go home (their
    // reads can't be audited here), and so does a digest (a live link's fingerprint is the home's).
    for path in ["/environments/production/secrets/DB_URL/value", "/environments/production/values", "/environments/production/digest"] {
        let before = r.forwarded();
        let (status, headers, v) = r.send("GET", path, None, &[]).await;
        assert_eq!((status, r.forwarded()), (200, before + 1), "{path}: {v}");
        assert!(headers.get("x-roll-region").is_none(), "{path} answered by the home");
    }
}

/// Read-your-writes (docs/secrets/multi-region.md, 4.8): a write's answer carries the `seq` of the
/// home's next beat after it, and a read that sends it back as `X-Roll-Min-Seq` is never answered
/// from a replica short of it: the region waits a moment for its replica, then asks the home.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_with_its_writes_seq_never_reads_a_replica_without_the_write() {
    let r = Regions::new().await;
    const LIST: &str = "/environments/production/secrets";
    let both = vec!["API_KEY".to_string(), "DB_URL".to_string()];
    let (status, headers, v) = r.send("PUT", "/environments/production/secrets/API_KEY", Some(serde_json::json!({ "value": "sk_live_1" })), &[]).await;
    assert_eq!(status, 200, "{v}");
    let seq = headers["x-roll-seq"].to_str().unwrap().to_string();
    assert_eq!(seq, (r.home.beacon().unwrap() + 1).to_string(), "the next beat's");
    let after = [("x-roll-min-seq", seq.as_str())];
    let before = r.forwarded();
    // A read at the home says where the beacon is: no write, so no beat ahead.
    let at_home = {
        use tower::ServiceExt;
        let req = axum::http::Request::get(format!("/v1/secrets/projects/{}{LIST}", r.project)).body(axum::body::Body::empty()).unwrap();
        r.link.router.clone().oneshot(req).await.unwrap()
    };
    // Where it was as last read (a read may carry one up to 100 ms old): at least where the write
    // read it, never past where it is.
    let read: u64 = at_home.headers()["x-roll-seq"].to_str().unwrap().parse().unwrap();
    assert_eq!(at_home.status().as_u16(), 200);
    assert!((seq.parse::<u64>().unwrap() - 1..=r.home.beacon().unwrap()).contains(&read), "a home read's seq: {read}");
    if r.frozen {
        // Without it, the replica's older list is an answer; with it, the replica doesn't reach it
        // within the wait, so the home answers.
        assert_eq!(keys_in(&r.send("GET", LIST, None, &[]).await.2), ["DB_URL"]);
        let (status, headers, list) = r.send("GET", LIST, None, &after).await;
        assert_eq!((status, r.forwarded(), keys_in(&list)), (200, before + 1, both.clone()));
        assert!(headers.get("x-roll-region").is_none(), "the home's answer");
        // The replica catches up while the read waits: answered here. On a busy machine it may take
        // longer than a read waits, and the home answers, as it should: then with a newer write.
        let mut here = None;
        for n in 2..22 {
            let v = serde_json::json!({ "value": format!("sk_live_{n}") });
            let (status, headers, v) = r.send("PUT", "/environments/production/secrets/API_KEY", Some(v), &[]).await;
            assert_eq!(status, 200, "{v}");
            let seq = headers["x-roll-seq"].to_str().unwrap().to_string();
            r.home.beacon_beat().unwrap();
            let dir = r.dir.path().to_path_buf();
            let catch_up = tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                tokio::task::spawn_blocking(move || replicate(&dir)).await.unwrap();
            });
            let before = r.forwarded();
            let (status, headers, list) = r.send("GET", LIST, None, &[("x-roll-min-seq", seq.as_str())]).await;
            catch_up.await.unwrap();
            let local = headers.get("x-roll-region").is_some();
            assert_eq!((status, r.forwarded(), keys_in(&list)), (200, before + usize::from(!local), both.clone()));
            if local {
                here = Some((seq, headers));
                break;
            }
        }
        let (seq, headers) = here.expect("a read that waited was answered from the replica");
        assert_eq!(headers["x-roll-region"].to_str().unwrap(), "us-west-2");
        assert!(headers["x-roll-seq"].to_str().unwrap().parse::<u64>().unwrap() >= seq.parse::<u64>().unwrap());
    } else {
        // The next beat, which a live replica has at once.
        r.home.beacon_beat().unwrap();
        let (status, headers, list) = r.send("GET", LIST, None, &after).await;
        assert_eq!((status, r.forwarded(), keys_in(&list), headers["x-roll-region"].to_str().unwrap()), (200, before, both.clone(), "us-west-2"));
    }
    // A seq the home hasn't given goes home at once, without the wait; one that isn't a seq is refused.
    let (started, before) = (std::time::Instant::now(), r.forwarded());
    let (status, _, list) = r.send("GET", LIST, None, &[("x-roll-min-seq", "18446744073709551615")]).await;
    assert_eq!((status, r.forwarded(), keys_in(&list)), (200, before + 1, both));
    assert!(started.elapsed() < roll_region::MIN_SEQ_WAIT, "no wait for a seq from the future");
    for bad in ["-1", "0x10", "18446744073709551616", ""] {
        let (status, _, v) = r.send("GET", LIST, None, &[("x-roll-min-seq", bad)]).await;
        assert_eq!((status, v["code"].as_str()), (400, Some("bad_min_seq")), "{bad:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_region_that_cannot_reach_the_home_stops_serving_within_ten_seconds() {
    use std::sync::atomic::Ordering;
    let r = Regions::new().await;
    const LIST: &str = "/environments/production/secrets";
    assert_eq!(r.send("GET", LIST, None, &[]).await.0, 200);
    // The link to the home goes down (the fault switch): forwards fail at once, as 503s a client
    // moves on from; reads go on from the replica while its last confirmation is under 10 s old.
    r.link.down.store(true, Ordering::SeqCst);
    r.at(5_000);
    r.region.poll().await;
    let (status, _, v) = r.send("PUT", "/environments/production/secrets/API_KEY", Some(serde_json::json!({ "value": "x" })), &[]).await;
    assert_eq!((status, v["code"].as_str()), (503, Some("home_unreachable")), "{v}");
    r.at(9_999);
    assert_eq!(r.send("GET", LIST, None, &[]).await.0, 200, "fresh until 10 s after the last confirmation was asked");
    r.at(10_000);
    let (status, _, v) = r.send("GET", LIST, None, &[]).await;
    assert_eq!((status, v["code"].as_str()), (503, Some("region_isolated")), "{v}");
    // The home answers again: serving again from the next poll.
    r.link.down.store(false, Ordering::SeqCst);
    r.region.poll().await;
    assert_eq!(r.send("GET", LIST, None, &[]).await.0, 200);
}

/// The region's spooled batches, by number: (number, path). A read's two rows (when its keys were
/// last read, then its audit row) may fall into two of them: the writer closes one 50 ms after its
/// first row.
fn batches(spool: &std::path::Path) -> Vec<(u64, std::path::PathBuf)> {
    let region = spool.join("secrets/spool/us-west-2");
    let mut out = Vec::new();
    let Ok(nodes) = std::fs::read_dir(&region) else { return out };
    for node in nodes {
        for b in std::fs::read_dir(node.unwrap().path()).unwrap() {
            let path = b.unwrap().path();
            if let Some(n) = path.file_name().and_then(|n| n.to_str()).and_then(|n| n.parse::<u64>().ok()) {
                out.push((n, path));
            }
        }
    }
    out.sort();
    out
}

/// Phase 2 (docs/secrets/multi-region.md, 5): a read region answers reveals and an export of
/// values from its replica, each audited through its spool; the home merges the spool onto the
/// project's one chain (v3 rows that name the region, among its own), signs it, and the chain
/// verifies online and as an export walked offline (the code `roll secrets audit verify --file`
/// runs; `roll-cli/tests/secrets.rs` runs the CLI on such an export).
#[tokio::test(flavor = "multi_thread")]
async fn a_read_regions_reveals_land_on_the_one_chain_and_verify() {
    let spool = scratch();
    let r = Regions::spooled(Arc::new(roll_region::spool::Dir::new(spool.path()).unwrap())).await;
    for path in ["/environments/production/secrets/DB_URL/value", "/environments/production/values", "/environments/production/values?format=dotenv"] {
        let (status, headers, v) = r.send("GET", path, None, &[]).await;
        assert_eq!(status, 200, "{path}: {v}");
        assert_eq!(headers.get("x-roll-region").map(|h| h.to_str().unwrap()), Some("us-west-2"), "{path} answered in the region: {v}");
        assert!(v.to_string().contains("postgres://a"), "{path}: {v}");
    }
    assert_eq!(r.forwarded(), 0, "nothing went home");
    assert!(batches(spool.path()).len() >= 3, "each read answered once its batch was stored");
    // Spooled, not yet the home's: the chain has the write's rows only.
    let before = r.rows("secrets.");
    assert!(before.iter().all(|e| e.region.is_none()) && !before.iter().any(|e| e.action == "secrets.reveal"));
    let m = r.merge();
    assert!(m.batches >= 3, "{}", m.batches);
    assert_eq!((m.rows, m.breaks.len()), (6, 0), "each read's audit row and its keys' last read");
    assert_eq!(r.merge().rows, 0, "a merge that runs again appends nothing");
    let merged: Vec<_> = r.rows("secrets.").into_iter().filter(|e| e.region.is_some()).collect();
    let actions: Vec<&str> = merged.iter().map(|e| e.action.as_str()).collect();
    assert_eq!(actions, ["secrets.reveal", "secrets.export", "secrets.export"], "{merged:?}");
    assert!(merged.iter().all(|e| e.region.as_deref() == Some("us-west-2") && e.keys == ["DB_URL"] && e.actor == "operator"), "{merged:?}");
    // The home goes on writing after them, then signs: one chain, which verifies.
    r.home.batch(&r.project, "production", Batch { path: None, message: None, ops: vec![set("API_KEY", "sk_1")], if_seq: None, confirm: None }, &Caller::operator()).unwrap();
    r.home.sweep_audit_chain(i64::MAX / 2).unwrap();
    let v = r.home.verify_audit(&r.project, Default::default(), &Caller::operator()).unwrap();
    assert!(v.ok && v.broken.is_none(), "{v:?}");
    assert!(v.rows >= 6 && v.through == v.head.map(|h| h - 1), "the digest covers the region's rows: {v:?}");
    // The export, walked offline with the saved digest keys.
    let mut export = r.home.audit(&r.project, roll_secrets::AuditFilter { limit: Some(10_000), ..Default::default() }, &Caller::operator()).unwrap();
    export.sort_by_key(|e| e.seq);
    let keys = roll_secrets::chain::Keys::from_jwks(&[serde_json::to_value(r.home.audit_jwks().unwrap()).unwrap()]);
    let lines: Vec<String> = export.iter().map(|e| serde_json::to_string(e).unwrap()).collect();
    let walk = |lines: &[String]| {
        let mut w = roll_secrets::chain::Walk::new(&r.project, true);
        for l in lines {
            w.push(&roll_secrets::chain::AuditEntry::from_export(l).unwrap(), &keys);
        }
        w.finish()
    };
    assert!(walk(&lines).ok, "{:?}", walk(&lines));
    assert!(lines.iter().any(|l| l.contains(r#""region":"us-west-2""#)) && lines.iter().any(|l| !l.contains("region")), "v1 and v3 rows in one export");
    // The region is hashed: a row moved to another region doesn't verify.
    let moved: Vec<String> = lines.iter().map(|l| l.replacen(r#""region":"us-west-2""#, r#""region":"eu-west-1""#, 1)).collect();
    assert_eq!(walk(&moved).broken.map(|b| b.reason), Some("edited".to_string()));
}

/// A spooled batch changed after it was written (its MAC), one missing between two that are there,
/// and one copied into another's place are each reported (health, and a row in the project's chain)
/// and never appended; the node's next good batch still is, and the chain verifies.
#[tokio::test(flavor = "multi_thread")]
async fn a_spool_batch_edited_or_missing_is_reported_and_never_appended() {
    let spool = scratch();
    let r = Regions::spooled(Arc::new(roll_region::spool::Dir::new(spool.path()).unwrap())).await;
    const REVEAL: &str = "/environments/production/secrets/DB_URL/value";
    assert_eq!(r.send("GET", REVEAL, None, &[]).await.0, 200);
    let first = r.merge().batches;
    assert!(first >= 1, "the first read merged: the node's cursor names the project");
    for _ in 0..4 {
        assert_eq!(r.send("GET", REVEAL, None, &[]).await.0, 200);
    }
    let b = batches(spool.path());
    let last = b.len() as u64;
    assert!(b.iter().map(|(n, _)| *n).eq(1..=last), "{b:?}");
    // The batches with the four later reveals' rows: the first edited (its MAC no longer checks),
    // the second deleted, the third replaced by a copy of batch 1.
    let revealed: Vec<_> = b.iter().skip(first as usize).filter(|(_, path)| std::fs::read_to_string(path).unwrap().contains("revealed DB_URL")).collect();
    let [edited, missing, replayed, _] = revealed[..] else { panic!("each reveal's row in a batch of its own: {b:?}") };
    let was = std::fs::read_to_string(&edited.1).unwrap();
    std::fs::write(&edited.1, was.replace("revealed DB_URL", "revealed nothing")).unwrap();
    std::fs::remove_file(&missing.1).unwrap();
    std::fs::copy(&b[0].1, &replayed.1).unwrap();
    let m = r.merge();
    let whys: Vec<(u64, &str)> = m.breaks.iter().map(|b| (b.batch, b.why.as_str())).collect();
    assert_eq!(whys, [(edited.0, "edited"), (missing.0, "missing"), (replayed.0, "replayed")]);
    assert_eq!(m.batches, last - first - 3, "the others still merge, and only they");
    let again = r.merge();
    assert_eq!((again.batches, again.breaks.len()), (0, 0), "reported once, appended never");
    let reveals = r.rows("secrets.reveal");
    assert_eq!(reveals.len(), 2, "the first and the last: {reveals:?}");
    assert!(!r.rows("secrets.").iter().any(|e| e.summary.contains("nothing")), "the edited row never landed");
    let gaps = r.rows("audit.spool_gap");
    assert_eq!(gaps.len(), 3, "a row for each break in the project's chain: {gaps:?}");
    assert!(gaps.iter().all(|g| g.region.as_deref() == Some("us-west-2") && g.summary.contains("never appended")), "{gaps:?}");
    let health = r.home.health().unwrap();
    let broken = health["region"]["spool"]["spool_broken"].as_array().cloned().unwrap_or_default();
    assert_eq!(broken.len(), 3, "{health}");
    assert_eq!(health["region"]["spool"]["regions"]["us-west-2"]["nodes"][0]["batch"], last, "{health}");
    r.home.sweep_audit_chain(i64::MAX / 2).unwrap();
    let v = r.home.verify_audit(&r.project, Default::default(), &Caller::operator()).unwrap();
    assert!(v.ok, "the breaks are rows on the chain, not breaks in it: {v:?}");
}

/// A read's two rows may fall into two batches, the first with nothing but when its keys were last
/// read. A break right after such a batch, or right before one, still has its row in the chain of
/// the project the keys are in.
#[tokio::test(flavor = "multi_thread")]
async fn a_break_beside_a_batch_with_no_audit_row_is_in_its_projects_chain() {
    let spool = scratch();
    let r = Regions::spooled(Arc::new(roll_region::spool::Dir::new(spool.path()).unwrap())).await;
    for (node, edited) in [("after-one", 2), ("before-one", 1)] {
        let w = roll_region::spool::Writer::start(r.spool.clone().unwrap(), spool_keys(), roll_secrets::region::SPOOL_PRODUCT, "us-west-2", node).unwrap();
        for _ in 0..2 {
            let read = serde_json::json!({ "kind": "read", "project": r.project, "rows": [], "by": "usr_root", "at": 1 });
            w.submit_wait(read, std::time::Duration::from_secs(10)).unwrap();
        }
        let run = w.node();
        let (_, path) = batches(spool.path()).into_iter().find(|(n, path)| *n == edited && path.parent().unwrap().ends_with(&run)).unwrap();
        let was = std::fs::read_to_string(&path).unwrap();
        assert!(was.contains("usr_root"));
        std::fs::write(&path, was.replace("usr_root", "usr_lee")).unwrap();
        let m = r.merge();
        assert_eq!((m.batches, m.breaks.len(), m.breaks[0].batch), (1, 1, edited), "{node}");
        let gaps: Vec<_> = r.rows("audit.spool_gap").into_iter().filter(|g| g.summary.contains(&run)).collect();
        assert_eq!(gaps.len(), 1, "{node}: {gaps:?}");
        assert_eq!(r.merge().breaks.len(), 0, "told once");
    }
    assert_eq!(r.rows("audit.spool_gap").len(), 2);
}

/// A node's newest batches deleted, with nothing after them: the home kept the node's high-water
/// mark from its beacon ask, so the merge reports them missing, and the project's chain says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_nodes_newest_batches_deleted_after_the_home_heard_of_them_are_missing() {
    let spool = scratch();
    let r = Regions::spooled(Arc::new(roll_region::spool::Dir::new(spool.path()).unwrap())).await;
    const REVEAL: &str = "/environments/production/secrets/DB_URL/value";
    assert_eq!(r.send("GET", REVEAL, None, &[]).await.0, 200);
    let first = r.merge().batches;
    for _ in 0..2 {
        assert_eq!(r.send("GET", REVEAL, None, &[]).await.0, 200);
    }
    // The node's next beacon ask tells the home what it stored since; then all of that goes.
    r.region.poll().await;
    let b = batches(spool.path());
    let last = b.len() as u64;
    assert!(last >= first + 2 && b.iter().map(|(n, _)| *n).eq(1..=last), "{b:?}");
    for (_, path) in &b[first as usize..] {
        std::fs::remove_file(path).unwrap();
    }
    let m = r.merge();
    let whys: Vec<(u64, u64, &str)> = m.breaks.iter().map(|b| (b.batch, b.through, b.why.as_str())).collect();
    assert_eq!(whys, [(first + 1, last, "missing")]);
    assert_eq!(r.merge().breaks.len(), 0, "reported once");
    let gaps = r.rows("audit.spool_gap");
    assert!(gaps.len() == 1 && gaps[0].summary.contains(&format!("batches {}–{last}", first + 1)), "{gaps:?}");
}

/// A store the test holds shut: a put waits until it's opened, or fails while it's down.
struct Held {
    dir: roll_region::spool::Dir,
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
    down: std::sync::atomic::AtomicBool,
}

impl roll_region::spool::Store for Held {
    fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("the spool's store is down (the test's fault switch)".into());
        }
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
        drop(open);
        self.dir.put_new(key, bytes)
    }
    fn get(&self, key: &str, max: usize) -> Result<roll_region::spool::Fetched, String> {
        self.dir.get(key, max)
    }
    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        self.dir.list(prefix)
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.dir.delete(key)
    }
}

/// In a read region a reveal answers only once the batch holding its audit row is stored in the
/// spool (the design's `audit_required`, always on there); a spool that can't be written refuses
/// the reveal with a 503, which a client takes to another region.
#[tokio::test(flavor = "multi_thread")]
async fn audit_required_answers_only_once_the_batch_is_stored() {
    let spool = scratch();
    let held = Arc::new(Held { dir: roll_region::spool::Dir::new(spool.path()).unwrap(), open: false.into(), opened: Default::default(), down: false.into() });
    let r = Arc::new(Regions::spooled(held.clone()).await);
    const REVEAL: &str = "/environments/production/secrets/DB_URL/value";
    let asked = {
        let r = r.clone();
        tokio::spawn(async move { r.send("GET", REVEAL, None, &[]).await })
    };
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(!asked.is_finished(), "the reveal waits for its batch");
    assert!(batches(spool.path()).is_empty());
    *held.open.lock().unwrap() = true;
    held.opened.notify_all();
    let (status, _, v) = asked.await.unwrap();
    assert_eq!(status, 200, "{v}");
    assert!(batches(spool.path()).iter().any(|(_, path)| std::fs::read_to_string(path).unwrap().contains("revealed DB_URL")), "answered with its row stored");
    assert_eq!(v["value"], "postgres://a");
    held.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let (status, _, v) = r.send("GET", REVEAL, None, &[]).await;
    assert_eq!(status, 503, "{v}");
    assert!(v.get("value").is_none() && !v.to_string().contains("postgres://a"), "no value without its audit row: {v}");
    assert_eq!(r.forwarded(), 0, "refused here, not answered at the home behind the region's back");
    assert_eq!(r.rows("secrets.reveal").len(), 0);
    r.merge();
    assert_eq!(r.rows("secrets.reveal").len(), 1, "only the answered read's row");
}

/// A region's store the test cuts off: its next `n` reads of a batch fail (`u32::MAX`: every one);
/// listing still answers.
struct Dark {
    dir: roll_region::spool::Dir,
    fail_gets: std::sync::atomic::AtomicU32,
}

impl roll_region::spool::Store for Dark {
    fn put_new(&self, key: &str, bytes: &[u8]) -> Result<bool, String> {
        self.dir.put_new(key, bytes)
    }
    fn get(&self, key: &str, max: usize) -> Result<roll_region::spool::Fetched, String> {
        use std::sync::atomic::Ordering::SeqCst;
        let n = self.fail_gets.load(SeqCst);
        if n > 0 {
            if n != u32::MAX {
                self.fail_gets.store(n - 1, SeqCst);
            }
            return Err("the region's store is unreachable (the test's fault switch)".into());
        }
        self.dir.get(key, max)
    }
    fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        self.dir.list(prefix)
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.dir.delete(key)
    }
}

/// After a deployment key rotation, `"resealed": "all"` waits until the read region's spool has
/// merged what was MACed under the old key and its node writes under the new one (dropping the
/// previous key earlier would make that batch a break, and its read's audit row would never land);
/// health says what waits. A region gone for good is retired by the operator, only once its merges
/// have failed for the window: its waiting batch is reported as a gap, and it no longer holds the
/// reseal back.
#[tokio::test(flavor = "multi_thread")]
async fn a_key_rotation_waits_for_a_read_regions_spool_to_drain_and_a_retired_region_is_a_gap() {
    use std::sync::atomic::Ordering::SeqCst;
    let spool = scratch();
    let store = Arc::new(Dark { dir: roll_region::spool::Dir::new(spool.path()).unwrap(), fail_gets: 0.into() });
    let r = Regions::spooled(store.clone()).await;
    // A reveal in the region, its rows MACed under the old key; then the home rotates.
    assert_eq!(r.send("GET", "/environments/production/secrets/DB_URL/value", None, &[]).await.0, 200);
    let waits = batches(spool.path()).len();
    let (old, new) = ("k".repeat(32), "n".repeat(32));
    let home = node_keyed(r.dir.path(), r.ws.clone(), Default::default(), None, Keyring::new(&new, Some(&old)).unwrap());
    home.set_spool_regions(vec!["us-west-2".into()]);
    home.set_spool_window_ms(2_000);
    home.sweep().unwrap();
    let new_keys = roll_region::spool::SpoolKeys::derive(&roll_keyring::DeploymentKeys::new(new.clone().into(), Some(old.clone().into()), None).unwrap());
    let reader = roll_region::spool::Reader { store: store.clone(), keys: new_keys.clone(), product: roll_secrets::region::SPOOL_PRODUCT.into(), region: "us-west-2".into() };
    let region = |h: &serde_json::Value| h["region"]["spool"]["regions"]["us-west-2"].clone();
    // The project's log as the rotated home reads it (the old one's key no longer opens it).
    let rows = |action: &str| home.audit(&r.project, roll_secrets::AuditFilter { action: Some(action.into()), limit: Some(100), ..Default::default() }, &Caller::operator()).unwrap();
    let h = home.health().unwrap();
    assert_ne!(h["resealed"], "all", "every data key is resealed, but the region's spool never merged: {h}");
    // A merge that stops: health says what waits, and under which key.
    store.fail_gets.store(1, SeqCst);
    assert!(home.merge_spool(&reader).is_err());
    let h = home.health().unwrap();
    let w = region(&h);
    assert_eq!((h["resealed"] != "all", &w["waiting"]["batches"], &w["waiting"]["not_current"], &w["drained"]), (true, &waits.into(), &waits.into(), &false.into()), "{h}");
    assert!(w["waiting"]["oldest_at"].is_i64() && h["region"]["spool"]["drained_since"].is_null(), "{h}");
    // Merged, but the region's node may still write under the old key.
    assert_eq!(home.merge_spool(&reader).unwrap().batches as usize, waits);
    assert_eq!(rows("secrets.reveal").len(), 1);
    let h = home.health().unwrap();
    assert_ne!(h["resealed"], "all", "{h}");
    assert_eq!(region(&h)["old_key_nodes"].as_array().map(Vec::len), Some(1), "{h}");
    // It restarts onto the new key: drained.
    let moved = roll_region::spool::Writer::start(store.clone(), new_keys, roll_secrets::region::SPOOL_PRODUCT, "us-west-2", "node-1").unwrap();
    let read = || serde_json::json!({ "kind": "read", "project": r.project, "rows": [], "by": "operator", "at": 0 });
    moved.submit_wait(read(), std::time::Duration::from_secs(10)).unwrap();
    assert_eq!(home.merge_spool(&reader).unwrap().batches, 1);
    let h = home.health().unwrap();
    assert_eq!(h["resealed"], "all", "{h}");
    assert!(h["region"]["spool"]["drained_since"].is_string(), "{h}");
    // The region goes dark with a batch waiting: not "all" again, and retired only once its
    // merges have failed for the window.
    moved.submit_wait(read(), std::time::Duration::from_secs(10)).unwrap();
    store.fail_gets.store(u32::MAX, SeqCst);
    assert!(home.merge_spool(&reader).is_err());
    assert_ne!(home.health().unwrap()["resealed"], "all");
    let op = Caller::operator();
    assert!(matches!(home.retire_region("us-west-2", &op), Err(roll_secrets::Error::Conflict(..))), "its merges failed only just now");
    tokio::time::sleep(std::time::Duration::from_millis(2_200)).await;
    assert!(home.merge_spool(&reader).is_err());
    let out = home.retire_region("us-west-2", &op).unwrap();
    assert_eq!(out["gap"], serde_json::json!([{ "node": moved.node(), "batch": 2, "through": 2 }]), "{out}");
    let h = home.health().unwrap();
    assert_eq!(h["resealed"], "all", "{h}");
    let broken = h["region"]["spool"]["spool_broken"].as_array().cloned().unwrap_or_default();
    assert!(broken.iter().any(|b| b["why"] == "retired" && b["batch"] == 2), "{h}");
    let retired = rows("audit.spool_retire");
    assert!(retired.len() == 1 && retired[0].summary.contains("batch 2"), "{retired:?}");
    // It comes back after all: the batch merges.
    store.fail_gets.store(0, SeqCst);
    assert_eq!(home.merge_spool(&reader).unwrap().batches, 1);
}
