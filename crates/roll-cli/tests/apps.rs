//! `roll apps …` end to end: roll apps (its fake runtime, no Docker) and the workspace API run in
//! process, and the real `roll` binary talks to them through `ROLL_API_URL`.

use apps_control::integrations::{NoSecrets, NoTls, StaticDns};
use apps_control::runtime::fake::Fake;
use apps_control::store::{Sealer, Store};
use apps_control::{Apps, AppsConfig, Deps};
use serde_json::Value;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

/// One Postgres database to link, `main`; nothing else (as a node with no data products).
struct OneDb;

#[async_trait::async_trait]
impl apps_control::integrations::Resources for OneDb {
    async fn link_vars(&self, kind: apps_control::model::LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        match (kind.as_str(), r#ref) {
            ("postgres", "main") => Ok(vec![("DATABASE_URL".into(), "postgres://app:link-pw@db.roll.test:5432/main".into())]),
            _ => anyhow::bail!("roll {} isn't on this node", kind.as_str()),
        }
    }
}

struct T {
    api: String,
    work: tempfile::TempDir,
    _data: tempfile::TempDir,
}

async fn start() -> T {
    start_with(false).await
}

/// Roll's registry for the test's roll apps: roll packages' router on the same address, its fake
/// owners (acme alone), and the pulls and push logins rolld's glue makes.
struct Registry {
    pk: Arc<packages_control::Packages>,
    owners: Arc<packages_control::fake::FakeOwners>,
    creds: Arc<packages_control::fake::FakeCredentials>,
    acme: String,
    host: String,
    url: String,
}

#[async_trait::async_trait]
impl apps_control::integrations::Packages for Registry {
    fn host(&self) -> &str {
        &self.host
    }

    async fn pull(&self, _project: &str, _service: &str, image: &str) -> anyhow::Result<Option<apps_control::integrations::Pull>> {
        let Some(rest) = image.strip_prefix(&format!("{}/", self.host)) else { return Ok(None) };
        let (full, reference) = rest.split_once('@').unwrap_or((rest, "latest"));
        let (digest, _) = self.pk.resolve_image(full, reference).ok_or_else(|| anyhow::anyhow!("{image} isn't in roll's registry"))?;
        Ok(Some(apps_control::integrations::Pull { pinned: format!("{}/{full}@{digest}", self.host), login: None }))
    }

    async fn push_login(&self, _project: &str, service: &str, actor: Option<&str>) -> anyhow::Result<Result<apps_control::integrations::PushLogin, String>> {
        let full = format!("acme/apps/{service}");
        let handle = actor.map_or_else(|| format!("apps-push:{service}"), |a| format!("apps-push:{service}:{a}"));
        let who = packages_control::Subject::App { service: service.into(), push: true };
        self.owners.allow(&packages_control::fake::subject_key(&who), &self.acme, packages_control::Perm::Write);
        self.creds.add_handle(&handle, packages_control::Caller { subject: who, grant: None, handle: Some(handle.clone()), internal: false });
        let password = self.pk.mint_app_push_token(service, &full, actor)?;
        let login = apps_control::runtime::RegistryLogin { server: self.host.clone(), username: "roll-apps".into(), password };
        Ok(Ok(apps_control::integrations::PushLogin { repository: format!("{}/{full}", self.host), url: self.url.clone(), expires_in: 300, login }))
    }
}

async fn start_with(registry: bool) -> T {
    start_behind(registry, |router, _, _, _| router).await
}

/// [`start_with`], its routes behind what `gate` puts in front of them (given the workspace, roll
/// apps and the data directory).
async fn start_behind(registry: bool, gate: impl FnOnce(axum::Router, Arc<roll_workspace::Workspace>, Arc<Apps>, &std::path::Path) -> axum::Router) -> T {
    let data = tempfile::tempdir().unwrap();
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", l.local_addr().unwrap());
    let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(data.path().join("ws.db")), Default::default()).unwrap());
    ws.create("", "acme", "", None).unwrap();
    let db = code_sql::Db::open_sqlite(&data.path().join("apps.db"), code_sql::SqliteOptions { readers: 2, cache_kib: 1024 }).unwrap();
    let store = Store::new(db, Sealer::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    let cluster = roll_cluster::Cluster::join(Box::new(roll_cluster::Memory::solo()), roll_cluster::ClusterConfig::new("n1", "http://127.0.0.1:1", b"0123456789abcdef".to_vec())).unwrap();
    let fake = Fake::new();
    let mut cfg = AppsConfig::new(data.path().to_path_buf());
    cfg.live.probe_every = Duration::from_millis(2);
    let deps = Deps {
        runtime: fake.clone(),
        builder: fake,
        sources: None,
        secrets: Arc::new(NoSecrets),
        resources: Arc::new(OneDb),
        resolver: Arc::new(StaticDns::default()),
        tls: Arc::new(NoTls),
        objects: None,
        cluster,
        workspace: Some(ws.clone()),
    };
    let apps = Apps::new(cfg, store, deps);
    apps.start();
    let mut router = apps_control::api::router(apps.clone()).merge(roll_workspace::router(ws.clone()));
    if registry {
        let owners = Arc::new(packages_control::fake::FakeOwners::new());
        let creds = Arc::new(packages_control::fake::FakeCredentials::new());
        let acme = owners.add_owner("acme", "org");
        // An open daemon, as the apps API here is: no credential is the operator's.
        creds.open(true);
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(data.path().join("packages.db")), "packages").unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(data.path().join("objects"))).unwrap();
        let pk = packages_control::Packages::open(packages_control::Config::new(&api, "https://roll.test"), db, objects, owners.clone(), creds.clone()).unwrap();
        router = router.merge(pk.router());
        let host = api.trim_start_matches("http://").to_string();
        apps.set_packages(Arc::new(Registry { pk, owners, creds, acme, host, url: api.clone() }));
    }
    let router = gate(router, ws, apps, data.path());
    tokio::spawn(async move { axum::serve(l, router).await.unwrap() });
    T { api, work: tempfile::tempdir().unwrap(), _data: data }
}

impl T {
    /// `roll apps <args>`: its exit code, stdout and stderr.
    async fn run(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
            .arg("apps")
            .args(args)
            .current_dir(self.work.path())
            .env("ROLL_API_URL", &self.api)
            .env_remove("ROLL_API_KEY")
            // A credential of roll's in the caller's shell, which `exec`'s command never gets.
            .env("ROLL_FAKE_TOKEN", "fake-inherited-token")
            // pnpm's global virtual store puts a resolver hook in its scripts' NODE_OPTIONS.
            .env_remove("NODE_OPTIONS")
            .stdin(Stdio::null())
            .output()
            .await
            .unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `roll apps <args>` with `input` on its stdin.
    async fn run_stdin(&self, args: &[&str], input: &str) -> (Option<i32>, String, String) {
        use tokio::io::AsyncWriteExt;
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).arg("apps").args(args).current_dir(self.work.path()).env("ROLL_API_URL", &self.api).env_remove("ROLL_API_KEY").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).await.unwrap();
        drop(stdin);
        let out = child.wait_with_output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `roll apps <args>` from a directory under the work directory.
    async fn run_in(&self, sub: &str, args: &[&str]) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).arg("apps").args(args).current_dir(self.work.path().join(sub)).env("ROLL_API_URL", &self.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    /// `roll up` in the work directory.
    async fn run_up(&self) -> (Option<i32>, String, String) {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).arg("up").current_dir(self.work.path()).env("ROLL_API_URL", &self.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    async fn ok(&self, args: &[&str]) -> String {
        let (code, out, err) = self.run(args).await;
        assert_eq!(code, Some(0), "roll apps {args:?}: {err}\n{out}");
        out
    }

    async fn json(&self, args: &[&str]) -> Value {
        let mut all = vec!["--json"];
        all.extend_from_slice(args);
        serde_json::from_str(&self.ok(&all).await).unwrap_or_else(|e| panic!("{e}: {args:?}"))
    }
}

/// The one person of [`a_projects_owner_makes_its_services_and_databases`]: bo, who isn't roll's
/// admin.
struct Bo;

impl Bo {
    fn signed_in(user: &str) -> Option<roll_auth::SignedIn> {
        (user == "usr_bo").then(|| roll_auth::SignedIn { user: "usr_bo".into(), handle: "bo".into(), admin: false, code_owner: None, fresh_until: 0, session: String::new() })
    }
}

impl roll_auth::Sessions for Bo {
    fn cookie(&self) -> &str {
        "roll_session"
    }
    fn resolve<'a>(&'a self, _token: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::Session>, String>> {
        Box::pin(async { Ok(None) })
    }
    fn person<'a>(&'a self, user: &'a str) -> roll_auth::BoxFuture<'a, Result<Option<roll_auth::SignedIn>, String>> {
        Box::pin(async move { Ok(Bo::signed_in(user)) })
    }
    fn person_now(&self, user: &str) -> Result<Option<roll_auth::SignedIn>, String> {
        Ok(Bo::signed_in(user))
    }
}

impl roll_workspace::People for Bo {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        Bo::signed_in(user).map(|p| roll_workspace::Person { handle: p.handle, email: Some("bo@acme.test".into()), admin: false })
    }
}

/// Whether an upload's sender would still be let in once all of it is there (`crates/rolld/src/stay.rs`).
struct StillIn(Arc<roll_access::Access>);

impl roll_auth::stay::StillIn for StillIn {
    fn still_in<'a>(&'a self, _: &'a roll_auth::stay::Question) -> roll_auth::BoxFuture<'a, Result<roll_auth::stay::Said<'a>, String>> {
        Box::pin(async { Ok(roll_auth::stay::Said::Answer(roll_auth::stay::LetIn::Yes)) })
    }
    fn still_lets_in<'a>(&'a self, r: &'a roll_auth::stay::LongRequest, at: i64) -> roll_auth::BoxFuture<'a, Result<roll_auth::stay::Still, String>> {
        use roll_auth::stay::{Rules, Still, Who};
        Box::pin(async move {
            let Who::Token { id, secret, .. } = &r.q.who else { return Ok(Still::CantSay) };
            let req = roll_access::decide::GateRequest { method: r.method.as_str(), path: &r.path, headers: &r.headers, body: None, raw: None, agent: r.agent };
            Ok(match self.0.still_lets_in(id, secret.as_ref(), r.q.on_a_yes, r.q.ip, req, at).await.map_err(|e| e.to_string())? {
                roll_access::Still::Yes(rules) => Still::Yes(rules.map(|r| Rules { scope: r.scope, within: r.within })),
                roll_access::Still::No => Still::NotThis,
                roll_access::Still::Gone => Still::Gone,
            })
        })
    }
}

/// Somebody who isn't roll's admin works from the CLI in a project they own, behind rolld's gate
/// (docs/members.md): `roll up`, `roll apps function` and `roll up --all` make its services, and
/// the databases its roll.toml declares are at home in it. With a token of theirs for that project,
/// and with one whose rules name everything. Neither makes anything in a project they aren't in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_owner_makes_its_services_and_databases() {
    let mut made = None;
    let t = start_behind(false, |router, ws, apps, data| {
        ws.set_people(Arc::new(Bo));
        let shop = ws.create("usr_bo", "shop", "", None).unwrap().id;
        let theirs = ws.create("usr_ada", "theirs", "", None).unwrap().id;
        // What rolld tells the gate about roll apps (`crates/rolld/src/access.rs`).
        let mut resolvers = roll_access::Resolvers { workspace: Some(Arc::new(roll_access::WorkspaceResolver(ws.clone()))), ..Default::default() };
        let a = apps.clone();
        resolvers.project_fn("apps", move |id: &str| Ok(a.store.service_any(id).ok().map(|(s, _)| s.project)));
        let a = apps.clone();
        resolvers.protected_fn("apps", move |id: &str, env: &str| a.env_protected(id, env));
        resolvers.protected_whole_read("apps", move |id: &str| apps.read_service_protected(id));
        let config = roll_access::Config { locked: true, ..Default::default() };
        let access = roll_access::Access::open(&code_sql::Target::Sqlite(data.join("access.db")), Default::default(), config, resolvers).unwrap();
        let _ = access.people.set(Arc::new(Bo));
        let _ = access.workspace.set(ws.clone());
        let token = |name: &str, resources: Value| {
            let rules = serde_json::json!([{ "product": "*", "resources": resources, "actions": { "read": "allow", "write": "allow", "reveal": "allow", "deploy": "allow", "admin": "allow" } }]);
            let new = roll_access::store::NewGrant { name: name.into(), rules: serde_json::from_value(rules).unwrap(), ..Default::default() };
            access.store.create(&new, roll_auth::GrantKind::Token, "usr_bo", None, Some("usr_bo")).unwrap().1
        };
        let tokens = [token("shop", serde_json::json!([{ "project": shop }])), token("everything", serde_json::json!("*"))];
        let rules = ["/v1/workspace", "/v1/apps/services", "/v1/apps/projects", "/v1/redis"].map(|route| roll_auth::Rule { route, access: roll_auth::Access::User("their projects") }).to_vec();
        let gate = roll_auth::Gate::with_sessions(Some(roll_auth::AdminToken::new("operator-token-0123456789abcdef-0123").unwrap()), rules, Arc::new(Bo), roll_auth::Origins::Local, "http://localhost:3000");
        let stays = roll_auth::stay::Stays::new(Arc::new(StillIn(access.clone())), roll_auth::stay::EVERY);
        gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access)));
        // A stand-in for Redis' routes: each database it makes has an id of its own.
        let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let redis = axum::Router::new().route(
            "/v1/redis/databases",
            axum::routing::get(|| async { axum::Json(serde_json::json!([])) }).post(move |axum::Json(b): axum::Json<Value>| async move {
                let id = format!("rds_{}", n.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
                (axum::http::StatusCode::CREATED, axum::Json(serde_json::json!({ "id": id, "name": b["name"] })))
            }),
        );
        made = Some((ws, shop, theirs, tokens));
        router.merge(redis).layer(axum::middleware::from_fn_with_state(stays, roll_auth::stay::watch)).layer(axum::middleware::from_fn_with_state(gate, roll_auth::check))
    })
    .await;
    let (ws, shop, theirs, tokens) = made.unwrap();
    let roll = |token: &str, dir: &str, args: &[&str]| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(args).current_dir(t.work.path().join(dir)).env("ROLL_API_URL", &t.api).env("ROLL_TOKEN", token).env_remove("ROLL_ADMIN_TOKEN").env_remove("ROLL_API_KEY").stdin(Stdio::null());
        async move {
            let out = c.output().await.unwrap();
            (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
        }
    };
    for (i, token) in tokens.iter().enumerate() {
        let dir = |name: &str| {
            let d = t.work.path().join(format!("{name}-{i}"));
            std::fs::create_dir_all(&d).unwrap();
            d
        };
        std::fs::write(dir("web").join("package.json"), r#"{"scripts":{"start":"node server.js"}}"#).unwrap();
        std::fs::write(dir("fn").join("hello.ts"), "export default () => new Response('hi')\n").unwrap();
        std::fs::write(dir("all").join("roll.toml"), format!("[apps.site-{i}]\nimage = \"nginx:1.27\"\n[databases.cache-{i}]\nkind = \"redis\"\n")).unwrap();
        let hello = format!("hello-{i}");
        for (dir, args) in [("web", vec!["up", "-p", "shop"]), ("fn", vec!["apps", "function", "hello.ts", "--name", &hello, "-p", "shop"]), ("all", vec!["up", "--all", "-p", "shop"])] {
            let (ok, said) = roll(token, &format!("{dir}-{i}"), &args).await;
            assert!(ok, "roll {args:?}: {said}");
        }
        assert_eq!(ws.home_of(roll_workspace::Kind::Redis, &format!("rds_{i}")).unwrap().as_deref(), Some(shop.as_str()), "at home in the project");
        let (ok, said) = roll(token, "", &["apps", "create", "stray", "-p", &theirs, "--image", "nginx:1.27"]).await;
        assert!(!ok && !said.contains("svc_"), "a project they aren't in: {said}");
    }
    // A database by itself: in the project it names, or the one of this directory's app.
    for (n, dir, args) in [(2, "", vec!["redis", "create", "extra", "--project", "shop"]), (3, "web-0", vec!["redis", "create", "beside"])] {
        let (ok, said) = roll(&tokens[0], dir, &args).await;
        assert!(ok, "roll {args:?}: {said}");
        assert_eq!(ws.home_of(roll_workspace::Kind::Redis, &format!("rds_{n}")).unwrap().as_deref(), Some(shop.as_str()), "{said}");
    }
    // The operator's token isn't decided by a project: what it makes there is its members' as well.
    std::fs::create_dir_all(t.work.path().join("ours")).unwrap();
    std::fs::write(t.work.path().join("ours/roll.toml"), "[apps.site-ours]\nimage = \"nginx:1.27\"\n[databases.cache-ours]\nkind = \"redis\"\n").unwrap();
    for (n, dir, args) in [(4, "", vec!["redis", "create", "ours", "--project", "shop"]), (5, "ours", vec!["up", "--all", "-p", "shop"])] {
        let (ok, said) = roll("operator-token-0123456789abcdef-0123", dir, &args).await;
        assert!(ok, "the operator's {args:?}: {said}");
        let made = format!("rds_{n}");
        assert_eq!(ws.home_of(roll_workspace::Kind::Redis, &made).unwrap().as_deref(), Some(shop.as_str()), "{said}");
        assert!(ws.get(roll_workspace::Scope::All, &shop).unwrap().resources.iter().any(|r| r.r#ref == made), "on its canvas: {said}");
    }
    let (ok, said) = roll(&tokens[0], "", &["redis", "create", "nowhere"]).await;
    assert!(!ok && said.contains("--project <name or id>"), "in no project, it says to name one: {said}");
    let (ok, said) = roll(&tokens[1], "", &["redis", "create", "stray", "--project", &theirs]).await;
    assert!(!ok, "a project they aren't in: {said}");
    // A link that came with the repo names no project: whoever wrote it would choose where it goes.
    let web = t.work.path().join("web-0");
    let git = |args: &[&str]| assert!(std::process::Command::new("git").args(args).current_dir(&web).status().unwrap().success(), "git {args:?}");
    git(&["init", "-q"]);
    git(&["add", "-f", ".roll/app.json"]);
    let (ok, said) = roll(&tokens[0], "web-0", &["redis", "create", "astray"]).await;
    assert!(!ok && !said.contains("the project of"), "{said}");
    // Nor one whose folder is a symlink there, which git doesn't know under the file's name.
    std::fs::rename(web.join(".roll"), web.join("theirs")).unwrap();
    std::os::unix::fs::symlink("theirs", web.join(".roll")).unwrap();
    git(&["add", "-A", "-f"]);
    let (ok, said) = roll(&tokens[0], "web-0", &["redis", "create", "astray"]).await;
    assert!(!ok && !said.contains("the project of"), "{said}");
    let (_, list) = roll(&tokens[0], "", &["--json", "apps", "list", "-p", "shop"]).await;
    let names: std::collections::BTreeSet<String> = serde_json::from_str::<Value>(&list).unwrap_or_else(|e| panic!("{e}: {list}")).as_array().unwrap().iter().map(|s| s["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, ["web-0", "hello-0", "site-0", "web-1", "hello-1", "site-1", "site-ours"].map(String::from).into(), "{list}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn variables_and_an_environment_through_the_cli() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // Live first, so what's set next is the next deploy's.
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "web", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Sealed: run with, never shown again, `--reveal` included; the rest reveal as a `.env`
    // `--from-file` reads back exactly (quotes, line breaks).
    let pem = "-----BEGIN-----\nab \"c\"\n-----END-----";
    t.ok(&["vars", "-s", "web", "-p", "acme", "API_KEY=sk-live-123", &format!("PEM={pem}"), "--seal", "API_KEY"]).await;
    // What the next deploy changes, by name; and where it answers.
    let pending = t.ok(&["pending", "-s", "web", "-p", "acme"]).await;
    assert!(pending.contains("+ API_KEY") && pending.contains("+ PEM") && !pending.contains("sk-live"), "{pending}");
    assert!(t.ok(&["open", "--print", "-s", "web", "-p", "acme"]).await.trim().starts_with("http"));
    // A new name that reads as a secret is sealed without being asked; --plain keeps one revealable.
    t.ok(&["vars", "-s", "web", "-p", "acme", "GITHUB_TOKEN=ghp_x", "WEBHOOK_SECRET=w", "--plain", "WEBHOOK_SECRET"]).await;
    let listed = t.ok(&["vars", "-s", "web", "-p", "acme"]).await;
    let line = |n: &str| listed.lines().find(|l| l.starts_with(n)).unwrap_or_default().to_string();
    assert!(line("GITHUB_TOKEN").ends_with("sealed") && !line("WEBHOOK_SECRET").ends_with("sealed"), "{listed}");
    // Set and put live in one go (Heroku's config:set).
    let dep = t.json(&["vars", "-s", "web", "-p", "acme", "MODE=live", "--deploy"]).await;
    assert_eq!(dep["trigger"], "settings", "{dep}");
    let listed = t.ok(&["vars", "-s", "web", "-p", "acme"]).await;
    assert!(listed.lines().any(|l| l.starts_with("API_KEY") && l.ends_with("sealed")) && !listed.contains("sk-live-123"), "{listed}");
    let revealed = t.ok(&["vars", "-s", "web", "-p", "acme", "--reveal"]).await;
    assert!(!revealed.contains("API_KEY") && !revealed.contains("sk-live-123"), "{revealed}");
    std::fs::write(t.work.path().join("back.env"), &revealed).unwrap();
    t.ok(&["env", "-s", "web", "-p", "acme", "-e", "staging"]).await;
    t.ok(&["vars", "-s", "web", "-p", "acme", "-e", "staging", "--from-file", "back.env"]).await;
    let staging = t.ok(&["vars", "-s", "web", "-p", "acme", "-e", "staging", "--reveal"]).await;
    // In single quotes, its line breaks as they are (docs/secrets.md, "Quoting").
    let pem_lines = &format!("PEM='{pem}'\n")[..];
    assert!(revealed.contains(pem_lines) && staging.contains(pem_lines), "read back exactly: {revealed}\n{staging}");
    // Pulled into a file here (`vercel env pull`): only this user's, the sealed ones named.
    let (code, _, err) = t.run(&["vars", "-s", "web", "-p", "acme", "--pull", "pulled.env"]).await;
    assert_eq!(code, Some(0), "{err}");
    let pulled = std::fs::read_to_string(t.work.path().join("pulled.env")).unwrap();
    assert!(pulled.contains(pem_lines) && !pulled.contains("sk-live-123") && pulled.contains("sealed, not here: API_KEY") && err.contains("API_KEY"), "{pulled}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(t.work.path().join("pulled.env")).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

/// `roll apps data copy`: the old database's URL comes on stdin and is kept as a sealed variable
/// (never an argument), the copy's rows and totals are printed as the job's log has them, and
/// the CLI exits as the copy did.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_database_is_copied_in_from_a_url_on_stdin() {
    let t = start().await;
    t.ok(&["create", "api", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "api", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    // Nowhere to look, then nothing to copy into.
    let (code, _, err) = t.run(&["data", "copy", "-s", "api", "-p", "acme"]).await;
    assert!(code != Some(0) && err.contains("--from-var") && err.contains("--from-url"), "{err}");
    let (code, _, err) = t.run(&["data", "copy", "-s", "api", "-p", "acme", "--from-var", "OLD_DATABASE_URL"]).await;
    assert!(code != Some(0) && err.contains("isn't linked to a Postgres database"), "{err}");
    t.ok(&["link", "postgres", "main", "-s", "api", "-p", "acme"]).await;
    let (code, out, err) = t.run_stdin(&["data", "copy", "-s", "api", "-p", "acme", "--from-url"], "postgres://old:s3cr3t-old@93.184.216.34:5432/shop?sslmode=require\n").await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    assert!(out.contains("public.users: 2 rows") && out.contains("copied 2 tables, 7 rows in "), "{out}");
    assert!(err.contains("kept as the sealed variable OLD_DATABASE_URL"), "{err}");
    assert!(!format!("{out}{err}").contains("s3cr3t-old") && !format!("{out}{err}").contains("93.184.216.34"), "no part of the URL is printed: {out}{err}");
    let vars = t.json(&["vars", "-s", "api", "-p", "acme"]).await;
    let kept = vars["vars"].as_array().unwrap().iter().find(|v| v["name"] == "OLD_DATABASE_URL").expect("the variable").clone();
    assert_eq!(kept["sealed"], true, "{kept}");
    // By its name from then on; a variable that isn't there fails before anything runs.
    assert_eq!(t.run(&["data", "copy", "-s", "api", "-p", "acme", "--from-var", "OLD_DATABASE_URL"]).await.0, Some(0));
    let (code, _, err) = t.run(&["data", "copy", "-s", "api", "-p", "acme", "--from-var", "NOPE"]).await;
    assert!(code != Some(0) && err.contains("has no variable NOPE"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn settings_through_the_cli() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // A rename, the health timeout, one alert changed with the others kept, a start command.
    let svc = t.json(&["set", "-s", "web", "-p", "acme", "--name", "site", "--health-timeout", "90", "--alert-p95", "800", "--alert-log", "panic", "--start", "nginx -g 'daemon off;'"]).await;
    assert_eq!(svc["name"], "site", "{svc}");
    assert_eq!(svc["run"]["health_timeout_s"], 90, "{svc}");
    let alerts = &svc["run"]["alerts"];
    assert_eq!((alerts["p95_ms"].as_u64(), alerts["memory_pct"].as_u64(), alerts["log_match"].as_str()), (Some(800), Some(90), Some("panic")), "{svc}");
    // `none` is a text setting's default; an alert left out stays.
    let svc = t.json(&["set", "-s", "site", "-p", "acme", "--start", "none", "--alert-log", "none"]).await;
    assert!(svc["run"].get("start").is_none() && svc["run"]["alerts"].get("log_match").is_none(), "{svc}");
    assert_eq!(svc["run"]["alerts"]["p95_ms"], 800, "{svc}");
    // A route alert, the capacity alert, a floor by the clock, the queue, and any setting as JSON.
    let svc = t.json(&["set", "-s", "site", "-p", "acme", "--alert-route", "post /checkout 5xx>=2%", "--alert-capacity", "20", "--floor", "mon 08:00..fri 18:00=1", "--floor-timezone", "Europe/Berlin", "--queue", "5", "--set", "concurrency=40"]).await;
    let run = &svc["run"];
    assert_eq!(run["alerts"]["routes"], serde_json::json!([{"route": "/checkout", "method": "POST", "error_pct": 2, "p95_ms": 0}]), "{svc}");
    assert_eq!((run["alerts"]["capacity_pct"].as_u64(), run["alerts"]["p95_ms"].as_u64(), run["queue_s"].as_u64(), run["concurrency"].as_u64()), (Some(20), Some(800), Some(5), Some(40)), "{svc}");
    assert_eq!(run["schedule_scale"], serde_json::json!([{"windows": [{"from": "mon 08:00", "to": "fri 18:00"}], "timezone": "Europe/Berlin", "min_instances": 1}]), "{svc}");
    // A copy: the settings and own variables, a sealed one named instead of copied.
    t.ok(&["vars", "-s", "site", "-p", "acme", "MODE=prod", "KEY=sk-1", "--seal", "KEY"]).await;
    let copy = t.json(&["duplicate", "site-copy", "-s", "site", "-p", "acme"]).await;
    assert_eq!((copy["service"]["run"]["health_timeout_s"].as_u64(), &copy["sealed"]), (Some(90), &serde_json::json!(["KEY"])), "{copy}");
    let vars = t.ok(&["vars", "-s", "site-copy", "-p", "acme", "--reveal"]).await;
    assert!(vars.contains("MODE=prod") && !vars.contains("KEY="), "{vars}");
    // A directory linked to a service made elsewhere: no --service, in it or under it.
    t.ok(&["use", "site", "-p", "acme"]).await;
    std::fs::create_dir_all(t.work.path().join("src/lib")).unwrap();
    let here = t.run_in("src/lib", &["--json", "show"]).await;
    assert_eq!((here.0, serde_json::from_str::<serde_json::Value>(&here.1).map(|v| v["name"].clone()).ok()), (Some(0), Some(serde_json::json!("site"))), "{here:?}");
    // What a size costs before it's made, and what its week says (nothing yet).
    let q = t.json(&["quote", "--memory", "1024", "--min", "1"]).await;
    assert!(q["month"]["least"].as_f64().is_some_and(|u| u > 0.0) && q["scales_to_zero"] == false, "{q}");
    assert!(t.json(&["advice", "-s", "site", "-p", "acme"]).await["advice"].as_array().is_some_and(Vec::is_empty));
    // `roll up` doesn't upload to an image service: it says what deploys one.
    let (code, _, err) = t.run_up().await;
    assert!(code != Some(0) && err.contains("roll deploy"), "{err}");
    // A freeze, and a deploy that overrides it; any environment setting as JSON.
    let env = t.json(&["env", "-s", "site", "-p", "acme", "--freeze", "the launch", "--set", r#"heartbeats=[{"name":"backup","every_s":86400}]"#]).await;
    assert_eq!((env["frozen"].as_bool(), env["heartbeats"][0]["name"].as_str()), (Some(true), Some("backup")), "{env}");
    let (code, _, err) = t.run(&["redeploy", "-s", "site", "-p", "acme"]).await;
    assert!(code != Some(0) && err.contains("frozen: the launch") && err.contains("with `--override`"), "the refusal, and by its code the flag: {err}");
    let dep = t.json(&["redeploy", "-s", "site", "-p", "acme", "--override"]).await;
    assert!(dep["id"].as_str().is_some_and(|d| d.starts_with("dep_")), "{dep}");
    let (code, _, err) = t.run(&["env", "-s", "site", "-p", "acme", "--set", "heartbeats"]).await;
    assert!(code != Some(0) && err.contains("FIELD=JSON"), "{err}");
    let env = t.json(&["env", "-s", "site", "-p", "acme", "--unfreeze"]).await;
    assert!(env["frozen"] != true && env["freeze"].is_null(), "{env}");
    // Where it runs and what it connects out from: the list's region column, the environment's
    // lines, a region this deployment doesn't run refused, and the lists.
    let list = t.ok(&["list", "-p", "acme"]).await;
    assert!(list.lines().any(|l| l.trim_start().starts_with("production") && l.split_whitespace().any(|w| w == "local")), "{list}");
    let out = t.ok(&["env", "-s", "site", "-p", "acme", "--region", "local"]).await;
    assert!(out.contains("region: local (its own)") && out.contains("outbound IPs: not configured on this server (ROLL_APPS_EGRESS_IPS)"), "{out}");
    let (code, _, err) = t.run(&["env", "-s", "site", "-p", "acme", "--region", "us-east-1"]).await;
    assert!(code != Some(0) && err.contains("only local runs services here"), "{err}");
    assert!(t.ok(&["regions"]).await.lines().any(|l| l.starts_with("local") && l.contains("This server")));
    assert_eq!(t.json(&["egress-ips"]).await["ips"], serde_json::json!([]));
}

/// `roll apps seed --follow`: a preview's failed seed run again, its job's output printed to its
/// end, and the CLI exiting as the job did (Heroku's `postdeploy` output).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_previews_failed_seed_is_run_again_and_followed() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    let id = t.json(&["set", "-s", "web", "-p", "acme", "--preview-seed", "exit 3"]).await["id"].as_str().unwrap().to_string();
    let (http, pv) = (reqwest::Client::new(), format!("{}/v1/apps/services/{id}/environments/pv-3", t.api));
    assert!(http.put(&pv).json(&serde_json::json!({"ephemeral": true})).send().await.unwrap().status().is_success());
    assert!(http.post(format!("{pv}/deploys")).json(&serde_json::json!({})).send().await.unwrap().status().is_success());
    let mut seed = Value::Null;
    for _ in 0..400 {
        seed = http.get(&pv).send().await.unwrap().json::<Value>().await.unwrap()["preview_seed"].clone();
        if seed["status"] == "failed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(seed["status"], "failed", "{seed}");
    let (code, out, err) = tokio::time::timeout(Duration::from_secs(60), t.run(&["seed", "--follow", "-s", "web", "-p", "acme", "-e", "pv-3"])).await.expect("the seed ran now and its log ended");
    assert_eq!(code, Some(3), "{err}\n{out}");
    assert!(err.contains("it runs now") && out.contains("job ran"), "{err}\n{out}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_tree_is_planned_before_anything_is_made() {
    let t = start().await;
    let app = t.work.path().join("web");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(app.join("package.json"), r#"{"scripts":{"start":"node server.js"}}"#).unwrap();
    let plan = t.json(&["plan", "web"]).await;
    assert_eq!((plan["provider"].as_str(), plan["start"].as_str()), (Some("node"), Some("node server.js")), "{plan}");
    // Its roll.toml `[app]` applied as the environment's deploy would, and a mistake in it said
    // here, before anything is uploaded.
    std::fs::write(app.join("roll.toml"), "[app.environments.production]\nstart = \"node cluster.js\"\n").unwrap();
    let plan = t.json(&["plan", "web"]).await;
    assert_eq!(plan["start"], "node cluster.js", "{plan}");
    assert_eq!(t.json(&["plan", "web", "-e", "staging"]).await["start"], "node server.js");
    std::fs::write(app.join("roll.toml"), "[app.run]\nmin_instaces = 1\n").unwrap();
    let (code, _, err) = t.run(&["plan", "web"]).await;
    // Named by its place, never by what's written there.
    let said = "run's setting 1 (in name order) isn't a run setting roll knows";
    assert!(code != Some(0) && err.contains(said), "{err}");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["up", "web", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains(said), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::remove_file(app.join("roll.toml")).unwrap();
    // A tree nothing builds: said before any project or service is made.
    std::fs::create_dir_all(t.work.path().join("empty")).unwrap();
    std::fs::write(t.work.path().join("empty/notes.txt"), "hi").unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["up", "empty", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("couldn't tell how to build"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(t.json(&["list"]).await, serde_json::json!([]), "nothing made");
}

/// `roll up` from a Git checkout: the deployment names its commit, branch and local changes, and
/// its instances get them as a Git source's do (`ROLL_GIT_*`). The remote, which can carry a
/// credential, is never sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_from_a_git_checkout_carries_its_commit_and_branch() {
    let t = start().await;
    let app = t.work.path().join("web");
    std::fs::create_dir_all(&app).unwrap();
    let git = |args: &[&str]| {
        let o = std::process::Command::new("git").arg("-C").arg(&app).args(args).output().unwrap();
        assert!(o.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    };
    git(&["init", "-q", "-b", "feature/login"]);
    git(&["remote", "add", "origin", "https://bot:ghp_remote_secret@github.com/acme/web.git"]);
    std::fs::write(app.join("package.json"), r#"{"scripts":{"start":"node server.js"}}"#).unwrap();
    std::fs::write(app.join("server.js"), "").unwrap();
    git(&["add", "."]);
    git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "Sign-in page"]);
    let sha = git(&["rev-parse", "HEAD"]);
    std::fs::write(app.join("notes.txt"), "wip").unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["--json", "up", "web", "-p", "acme", "--detach"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let dep: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!((dep["revision"].as_str(), dep["message"].as_str()), (Some(sha.as_str()), Some("Sign-in page (with local changes)")), "{dep}");
    let (id, env) = (dep["service"].as_str().unwrap(), dep["environment"].as_str().unwrap());
    let one: Value = reqwest::get(format!("{}/v1/apps/services/{id}/environments/{env}/deploys/{}", t.api, dep["id"].as_str().unwrap())).await.unwrap().json().await.unwrap();
    assert_eq!(one["git"], serde_json::json!({"branch": "feature/login", "dirty": true}), "{one}");
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "web", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let vars = t.ok(&["vars", "-s", "web", "-p", "acme", "--reveal"]).await;
    for want in [format!("ROLL_GIT_COMMIT={sha}"), "ROLL_GIT_BRANCH=feature/login".into(), "ROLL_GIT_DIRTY=1".into()] {
        assert!(vars.lines().any(|l| l == want), "{want}: {vars}");
    }
    assert!(!vars.contains("ghp_remote_secret") && !vars.contains("ROLL_GIT_URL"), "{vars}");
}

/// An upload roll has no room for just now goes again by itself, and is one deploy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_upload_that_finds_no_room_is_sent_again() {
    use axum::response::IntoResponse;
    let keys: Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let seen = keys.clone();
    let t = start_behind(false, move |router, _, _, _| {
        router.layer(axum::middleware::from_fn(move |req: axum::extract::Request, next: axum::middleware::Next| {
            let seen = seen.clone();
            async move {
                if req.method() == "POST" && req.uri().path().ends_with("/deploys") {
                    let first = {
                        let mut seen = seen.lock().unwrap();
                        seen.push(req.headers()["idempotency-key"].to_str().unwrap().to_string());
                        seen.len() == 1
                    };
                    if first {
                        return (axum::http::StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "1")], "{}").into_response();
                    }
                }
                next.run(req).await
            }
        }))
    })
    .await;
    std::fs::write(t.work.path().join("index.html"), "<h1>hi</h1>").unwrap();
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["up", "-p", "acme", "--detach"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success() && err.contains("trying again in 1 s"), "{err}");
    let keys = keys.lock().unwrap().clone();
    assert!(keys.len() == 2 && keys[0] == keys[1], "{keys:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_projects_services_logs_read_together() {
    let t = start().await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    t.ok(&["create", "api", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    // Each deploy writes its own lines; read together, each is named by its service, oldest first.
    let mut names = std::collections::BTreeSet::new();
    let mut lines = serde_json::json!([]);
    for _ in 0..100 {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["--json", "logs", "--all-services", "-p", "acme"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").output().await.unwrap();
        lines = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&out.stderr)));
        names = lines.as_array().unwrap().iter().filter_map(|l| l["service_name"].as_str().map(str::to_string)).collect();
        if names.len() == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(names, ["api".to_string(), "web".to_string()].into(), "{lines}");
    let ts: Vec<i64> = lines.as_array().unwrap().iter().map(|l| l["t"].as_i64().unwrap()).collect();
    assert!(ts.windows(2).all(|w| w[0] <= w[1]), "merged by time: {ts:?}");
}

/// `roll apps dev` runs a command here with an environment's values in its environment only:
/// their names on stderr, never a value; a linked service's private URL through a local tunnel,
/// or as it is with `--no-tunnels`; the command's exit code roll's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dev_runs_a_command_here_with_the_environments_values() {
    let t = start().await;
    let api = t.json(&["create", "api", "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    t.ok(&["create", "web", "-p", "acme", "--image", "nginx:1.27", "--port", "3000"]).await;
    t.ok(&["link", "service", api["id"].as_str().unwrap(), "-s", "web", "-p", "acme"]).await;
    // Stored sealed at rest, revealable: set. `--seal`ed: never shown again, so named instead.
    // Those that would steer this machine's programs (anyone who may write variables could set
    // them), in any case and whole families (npm's config, git's): named, never set.
    t.ok(&["vars", "-s", "web", "-p", "acme", "MODE=dev-mode-1", "DB_PASSWORD=pw-789", "--plain", "DB_PASSWORD", "API_KEY=sk-live-123", "--seal", "API_KEY", "NODE_OPTIONS=--require=/tmp/evil.js"]).await;
    t.ok(&["vars", "-s", "web", "-p", "acme", "npm_config_node_options=--require=/tmp/evil2.js", "GIT_CONFIG_COUNT=1", "node_options=--require=/tmp/evil3.js"]).await;
    let script = r#"env | grep -iE '^(MODE|DB_PASSWORD|API_KEY|API_URL|PORT|ROLL_DEV|NODE_OPTIONS|NPM_CONFIG_NODE_OPTIONS|GIT_CONFIG_COUNT|ROLL_DEPLOY_SECRET)=' | sort; exit 7"#;
    // roll's own credentials in this shell aren't passed on.
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"))
        .args(["apps", "dev", "web", "-p", "acme", "--no-tunnels", "--", "sh", "-c", script])
        .current_dir(t.work.path())
        .env("ROLL_API_URL", &t.api)
        .env("ROLL_DEPLOY_SECRET", "tok-xyz")
        .env_remove("ROLL_API_KEY")
        .env_remove("PORT")
        // pnpm's global virtual store puts a resolver hook in its scripts' NODE_OPTIONS.
        .env_remove("NODE_OPTIONS")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    let (seen, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(out.status.code(), Some(7), "{err}");
    assert_eq!(seen.lines().collect::<Vec<_>>(), ["API_URL=http://api.production.internal:80", "DB_PASSWORD=pw-789", "MODE=dev-mode-1", "PORT=3000", "ROLL_DEV=1"], "{err}");
    assert!(err.contains("set from web (production): API_PUBLIC_URL, API_URL, DB_PASSWORD, MODE, PORT, ROLL_DEV\n") && err.contains("sealed, never shown again): API_KEY") && err.contains("steer"), "{err}");
    assert!(["NODE_OPTIONS", "npm_config_node_options", "GIT_CONFIG_COUNT", "node_options"].iter().all(|n| err.contains(n)), "each named: {err}");
    assert!(["dev-mode-1", "pw-789", "sk-live-123", "tok-xyz", "/tmp/evil", "tunnel:"].iter().all(|v| !err.contains(v)), "{err}");
    // `--allow` lets one through on purpose (any case), and only that one.
    let (code, out, err) = t.run(&["dev", "web", "-p", "acme", "--no-tunnels", "--allow", "git_config_count", "--", "sh", "-c", "env | grep -iE '^(GIT_CONFIG_COUNT|NODE_OPTIONS)='"]).await;
    assert_eq!((code, out.trim()), (Some(0), "GIT_CONFIG_COUNT=1"), "{err}");
    assert!(err.contains("(--allow): GIT_CONFIG_COUNT"), "{err}");
    // With tunnels: the same URL pointed at one to the linked service, which answers through it.
    for _ in 0..200 {
        if t.json(&["deploys", "-s", "api", "-p", "acme"]).await[0]["status"] == "active" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let script = r#"u=${API_URL#http://}; h=${u%%:*}; p=${u##*:}; p=${p%%/*}; echo "url=$API_URL"; exec 3<>/dev/tcp/$h/$p; printf 'GET /via HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n' >&3; cat <&3"#;
    let (code, out, err) = t.run(&["dev", "web", "-p", "acme", "--", "bash", "-c", script]).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    assert!(out.contains("url=http://127.0.0.1:") && out.contains("HTTP/1.1 200") && out.contains(r#""path":"/via""#), "{out}\n{err}");
    assert!(err.contains("tunnel: 127.0.0.1:") && err.contains("→ api (production)"), "{err}");
}

/// A whole project is promoted (Heroku Pipelines' promote): what each service runs in staging,
/// listed, then each promoted through its own call with that deployment as its `expect`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_is_promoted_whole() {
    let t = start().await;
    for name in ["web", "api"] {
        t.ok(&["create", name, "-p", "acme", "--image", "nginx:1.27", "--port", "80"]).await;
    }
    t.ok(&["env", "-s", "web", "-p", "acme", "-e", "staging", "--all-services"]).await;
    for name in ["web", "api"] {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["--json", "deploy", "-s", name, "-p", "acme", "-e", "staging", "--image", "nginx:1.27"]).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }
    // Live in staging first: what's promoted is what runs there.
    let mut live = Vec::new();
    for _ in 0..200 {
        live.clear();
        for name in ["web", "api"] {
            let d = t.json(&["deploys", "-s", name, "-p", "acme", "-e", "staging"]).await;
            if d[0]["status"] == "active" {
                live.push(d[0]["id"].as_str().unwrap_or_default().to_string());
            }
        }
        if live.len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(live.len(), 2, "staging live for both");
    let out = t.json(&["promote", "-s", "web", "-p", "acme", "--from", "staging", "--all-services"]).await;
    let promoted: Vec<&str> = out.as_array().unwrap().iter().filter_map(|r| r["deployment"]["id"].as_str()).collect();
    assert_eq!(promoted.len(), 2, "{out}");
    for r in out.as_array().unwrap() {
        assert_eq!(r["deployment"]["trigger"], "promote", "{r}");
    }
}

/// `roll apps import --from heroku --app`: a running Heroku app read through Heroku's API (a
/// fake one here) with the Heroku CLI's own login, as roll.toml, notes, and a `.env` file of its
/// config vars that only the user can read. Neither the token nor a value is ever printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_heroku_app_is_imported_through_its_api() {
    use axum::http::{HeaderMap, StatusCode};
    const TOKEN: &str = "HRKU-fake-token-1f2e3d";
    // Heroku's answers, only to its media type and this token.
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        if header("authorization") != format!("Bearer {TOKEN}") || header("accept") != "application/vnd.heroku+json; version=3" {
            return (StatusCode::UNAUTHORIZED, axum::Json(serde_json::json!({ "id": "unauthorized", "message": format!("Invalid credentials provided: {}", header("authorization")) })));
        }
        let body = match uri.path() {
            "/apps/shop" => serde_json::json!({ "name": "shop", "stack": { "name": "heroku-24" }, "region": { "name": "eu" } }),
            "/apps/shop/formation" => serde_json::json!([
                { "type": "worker", "command": "bundle exec sidekiq", "quantity": 1, "size": "Performance-M" },
                { "type": "web", "command": "bundle exec puma -C config/puma.rb", "quantity": 2, "size": "Standard-2X" },
                { "type": "release", "command": "rails db:migrate", "quantity": 0, "size": "Standard-1X" },
            ]),
            "/apps/shop/addons" => serde_json::json!([
                { "name": "postgresql-curved-1", "addon_service": { "name": "heroku-postgresql" }, "plan": { "name": "heroku-postgresql:essential-0" }, "config_vars": ["DATABASE_URL"] },
                { "name": "papertrail-flat-2", "addon_service": { "name": "papertrail" }, "plan": { "name": "papertrail:choklad" }, "config_vars": ["PAPERTRAIL_API_TOKEN"] },
            ]),
            "/apps/shop/domains" => serde_json::json!([
                { "hostname": "shop-1a2b.herokuapp.com", "kind": "heroku" },
                { "hostname": "www.shop.example", "kind": "custom", "cname": "curved-1.herokudns.com" },
            ]),
            "/apps/shop/config-vars" => serde_json::json!({
                "DATABASE_URL": "postgres://u:dbpass-123@ec2.example/d1",
                "PAPERTRAIL_API_TOKEN": "pt-456",
                "HEROKU_APP_NAME": "shop",
                "SECRET_KEY_BASE": "skb-789",
                "RAILS_ENV": "production",
                "MOTD": "it's \"here\"\nnow",
            }),
            "/apps/shop/releases" if header("range") == "version ..; order=desc, max=1" => return (StatusCode::PARTIAL_CONTENT, axum::Json(serde_json::json!([{ "version": 42, "slug": { "id": "slug-1" } }]))),
            "/apps/shop/slugs/slug-1" => serde_json::json!({ "commit": "0123456789abcdef0123456789abcdef01234567" }),
            "/apps/shop/buildpack-installations" => serde_json::json!([{ "ordinal": 0, "buildpack": { "name": "heroku/ruby", "url": "https://buildpack-registry.s3.amazonaws.com/buildpacks/heroku/ruby.tgz" } }]),
            _ => return (StatusCode::NOT_FOUND, axum::Json(serde_json::json!({ "id": "not_found" }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let heroku = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    // The token is the Heroku CLI's login: its netrc entry, in a home of this test's own.
    let work = tempfile::tempdir().unwrap();
    std::fs::write(work.path().join(".netrc"), format!("machine git.heroku.com\n  login me@example.com\n  password not-this-one\nmachine api.heroku.com\n  login me@example.com\n  password {TOKEN}\n")).unwrap();
    let run = |args: &'static [&'static str], key: Option<&'static str>| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "heroku"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("ROLL_HEROKU_API", &heroku).env_remove("ROLL_API_KEY").env_remove("HEROKU_API_KEY").stdin(Stdio::null());
        if let Some(k) = key {
            c.env("HEROKU_API_KEY", k);
        }
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let (code, out, err) = run(&["--app", "shop", "--write", "--vars-out", "old.env"], None).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    // roll.toml: a service per process type, its command, size and instances; the release phase
    // the web one's pre-deploy; Heroku Postgres roll's own, linked.
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    let (web, worker) = (&toml["apps"]["shop-web"], &toml["apps"]["shop-worker"]);
    assert_eq!(toml["apps"].as_table().unwrap().keys().collect::<Vec<_>>(), ["shop-web", "shop-worker"], "{text}");
    assert_eq!((web["type"].as_str(), web["start"].as_str(), web["run"]["pre_deploy"].as_str()), (Some("web"), Some("bundle exec puma -C config/puma.rb"), Some("rails db:migrate")), "{text}");
    assert_eq!((web["run"]["min_instances"].as_integer(), web["run"]["memory_mb"].as_integer(), web["run"]["cpu"].as_float()), (Some(2), Some(1024), Some(1.0)), "{text}");
    assert_eq!((worker["type"].as_str(), worker["start"].as_str(), worker["run"]["memory_mb"].as_integer(), worker["run"].get("pre_deploy")), (Some("worker"), Some("bundle exec sidekiq"), Some(2560), None), "{text}");
    assert_eq!((toml["databases"]["db"]["kind"].as_str(), web["links"][0].as_str(), worker["links"][0].as_str()), (Some("postgres"), Some("db"), Some("db")), "{text}");
    // Built with buildpacks on Heroku: roll detects the build, the note naming Heroku's and the builder.
    assert!(web.get("build").and_then(|b| b.get("builder")).is_none() && worker.get("build").and_then(|b| b.get("builder")).is_none(), "{text}");
    assert!(!text.contains("variables"), "no variable is in roll.toml: {text}");
    // The notes: the add-ons, the domain with its command, Heroku's own variables, what runs.
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["heroku-postgresql", "a roll Postgres database, db"]) && note(&["DATABASE_URL", "left out of the variables", "the link to db"]), "{err}");
    assert!(note(&["papertrail:choklad", "an add-on roll doesn't have"]) && note(&["PAPERTRAIL_API_TOKEN", "left out of the variables"]), "{err}");
    assert!(note(&["HEROKU_APP_NAME", "read ROLL_SERVICE instead"]) && note(&["DYNO", "ROLL_INSTANCE"]), "{err}");
    assert!(note(&["built with buildpacks (heroku/ruby) on the heroku-24 stack", "build.builder = \"buildpacks\""]), "{err}");
    assert!(note(&["roll domains add www.shop.example -s shop-web"]) && !err.contains("herokuapp.com") && note(&["v42", "0123456789abcdef0123456789abcdef01234567"]), "{err}");
    // The variables: in a file only this user can read, without the add-ons' and Heroku's own,
    // and read back by `--from-file`'s rules (quotes, a line break).
    let env = std::fs::read_to_string(work.path().join("old.env")).unwrap();
    let lines: Vec<&str> = env.lines().filter(|l| !l.starts_with('#')).collect();
    assert_eq!(lines, [r#"MOTD="it's \"here\""#, r#"now""#, "RAILS_ENV=production", "SECRET_KEY_BASE=skb-789"], "{env}");
    assert!(!env.contains("dbpass-123") && !env.contains("pt-456"), "{env}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(work.path().join("old.env")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    // Nothing printed, and nothing in roll.toml or the file, holds the token or a value.
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text)] {
        assert!(["HRKU-fake", "dbpass-123", "pt-456", "skb-789", "not-this-one"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
    assert!(!env.contains("HRKU-fake"), "{env}");
    // The file is kept unless `--force` says otherwise, before Heroku is asked anything; without
    // `--vars-out` the config vars aren't read, and roll.toml is printed.
    let (code, out, err) = run(&["--app", "shop", "--vars-out", "old.env"], None).await;
    assert!(code != Some(0) && err.contains("old.env is there already") && err.contains("--force") && out.is_empty(), "{err}");
    let (code, out, err) = run(&["--app", "shop"], None).await;
    assert!(code == Some(0) && out.contains("[apps.shop-web]") && err.contains("the config vars weren't read") && !err.contains("HEROKU_APP_NAME:"), "{err}\n{out}");
    // A token Heroku refuses: what to check, and never the token (Heroku's answer echoes it here).
    let (code, out, err) = run(&["--app", "shop"], Some("HRKU-wrong-token-9z")).await;
    assert!(code != Some(0) && err.contains("401") && err.contains("HEROKU_API_KEY") && err.contains("heroku auth:token"), "{err}");
    assert!(!err.contains("HRKU-") && !out.contains("HRKU-"), "{err}\n{out}");
    // An app Heroku doesn't have, by its name.
    let (code, _, err) = run(&["--app", "nope"], None).await;
    assert!(code != Some(0) && err.contains("404") && err.contains("has no app nope") && err.contains("heroku apps"), "{err}");
}

/// `roll apps import --from render`: every service of a Render environment read through Render's
/// API (a fake one here, paging as Render does) with `RENDER_API_KEY`, as roll.toml, notes, and
/// a `.env` file per service that only the user can read. Neither the key nor a value is ever
/// printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn running_render_services_are_imported_through_its_api() {
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::json;
    const KEY: &str = "rnd_fake-key-4c5b6a";
    const OWNER: &str = "tea-d0tttttttttttttttttt";
    const PROJECT: &str = "prj-d0pppppppppppppppppp";
    const ENV: &str = "evm-d0eeeeeeeeeeeeeeeeee";
    const API: &str = "srv-d0aaaaaaaaaaaaaaaaaa";
    const CRON: &str = "crn-d0cccccccccccccccccc";
    const GROUP: &str = "evg-d0gggggggggggggggggg";
    const DB: &str = "dpg-d0dddddddddddddddddd";
    const DB2: &str = "dpg-d0zzzzzzzzzzzzzzzzzz";
    const QUEUE: &str = "red-d0qqqqqqqqqqqqqqqqqq";
    // A service of another workspace, whose Redis list Render fails to answer.
    const ELSEWHERE: &str = "tea-d0uuuuuuuuuuuuuuuuuu";
    const SOLO: &str = "srv-d0xxxxxxxxxxxxxxxxxx";
    // Render's answers, only to this key.
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        if auth != format!("Bearer {KEY}") {
            return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "message": format!("unauthorized: {auth}") })));
        }
        let query: std::collections::HashMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
        let q = |k: &str| query.get(k).map(String::as_str);
        // A list as Render pages it: `per` items after the cursor, each under `key` with its own.
        let page = |key: &str, items: Vec<Value>, per: usize| {
            assert_eq!(q("limit"), Some("100"), "{uri}");
            let from = q("cursor").map_or(0, |c| c.trim_start_matches('c').parse::<usize>().unwrap());
            Value::Array(items.into_iter().enumerate().skip(from).take(per).map(|(i, item)| json!({ key: item, "cursor": format!("c{}", i + 1) })).collect())
        };
        let api = json!({ "id": API, "name": "api", "type": "web_service", "ownerId": OWNER, "environmentId": ENV, "rootDir": "", "repo": "https://github.com/acme/shop", "suspended": "not_suspended", "serviceDetails": {
            "runtime": "node", "plan": "standard", "region": "frankfurt", "numInstances": 1, "healthCheckPath": "/healthz", "url": "https://api-1a2b.onrender.com",
            "envSpecificDetails": { "buildCommand": "npm ci && npm run build", "startCommand": "node server.js", "preDeployCommand": "npm run migrate" },
            "disk": { "id": "dsk-d0kkkkkkkkkkkkkkkkkk", "name": "data", "sizeGB": 10, "mountPath": "/var/data" },
        } });
        let nightly = json!({ "id": CRON, "name": "nightly", "type": "cron_job", "ownerId": OWNER, "environmentId": ENV, "rootDir": "", "repo": "https://github.com/acme/shop", "suspended": "not_suspended", "serviceDetails": {
            "runtime": "docker", "plan": "starter", "region": "frankfurt", "schedule": "0 3 * * *",
            "envSpecificDetails": { "dockerCommand": "bin/nightly", "dockerContext": ".", "dockerfilePath": "./docker/cron.Dockerfile" },
        } });
        // Another workspace service with the web one's name, outside the environment.
        let other = json!({ "id": "srv-d0bbbbbbbbbbbbbbbbbb", "name": "api", "type": "background_worker", "ownerId": OWNER, "rootDir": "", "serviceDetails": { "runtime": "node", "plan": "starter" } });
        let links = json!([{ "id": API, "name": "api", "type": "web" }, { "id": CRON, "name": "nightly", "type": "cron" }]);
        let path = uri.path();
        let of = |id: &str, rest: &str| path == format!("/services/{id}/{rest}");
        let body = match path {
            "/projects" if q("name") == Some("shop") => page("project", vec![json!({ "id": PROJECT, "name": "shop", "owner": { "id": OWNER, "name": "acme" } })], 100),
            "/environments" if q("projectId") == Some(PROJECT) => page("environment", vec![json!({ "id": ENV, "name": "production" }), json!({ "id": "evm-d0ssssssssssssssssss", "name": "staging" })], 100),
            // The environment's services come a page of one at a time.
            "/services" if q("environmentId") == Some(ENV) && q("includePreviews") == Some("false") => page("service", vec![api, nightly], 1),
            "/services" if q("name") == Some("api") => page("service", vec![api, other], 100),
            _ if path == format!("/services/{API}") => api,
            _ if path == format!("/services/{SOLO}") => json!({ "id": SOLO, "name": "solo", "type": "background_worker", "ownerId": ELSEWHERE, "rootDir": "", "serviceDetails": { "runtime": "node", "plan": "starter" } }),
            "/postgres" | "/key-value" if q("ownerId") == Some(ELSEWHERE) => json!([]),
            "/redis" if q("ownerId") == Some(ELSEWHERE) => return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "message": "try again" }))),
            "/postgres" if q("ownerId") == Some(OWNER) => page("postgres", vec![json!({ "id": DB, "name": "shop-db", "environmentId": ENV }), json!({ "id": DB2, "name": "analytics", "environmentId": ENV })], 100),
            "/key-value" if q("ownerId") == Some(OWNER) => page("keyValue", vec![json!({ "id": "red-d0rrrrrrrrrrrrrrrrrr", "name": "cache", "environmentId": ENV }), json!({ "id": QUEUE, "name": "queue", "environmentId": ENV })], 100),
            // As Render's reference has this list: the groups bare, without cursors or variables.
            // A hundred of them, a full page: whether more follow, nothing says.
            "/env-groups" if q("ownerId") == Some(OWNER) => Value::Array(
                std::iter::once(json!({ "id": GROUP, "name": "shared", "ownerId": OWNER, "serviceLinks": links }))
                    .chain((1..100).map(|i| json!({ "id": format!("evg-d0{i:018}"), "name": format!("other-{i}"), "ownerId": OWNER, "serviceLinks": [] })))
                    .collect(),
            ),
            _ if path == format!("/env-groups/{GROUP}") => json!({ "id": GROUP, "name": "shared", "serviceLinks": links, "secretFiles": [], "envVars": [
                { "key": "SENTRY_DSN", "value": "sentry-dsn-456" },
                { "key": "SECRET_KEY_BASE", "value": "group-skb-000" },
            ] }),
            _ if of(API, "env-vars") => page("envVar", vec![
                json!({ "key": "DATABASE_URL", "value": format!("postgresql://shop:dbpass-123@{DB}-a/shop") }),
                json!({ "key": "SECRET_KEY_BASE", "value": "skb-789" }),
                json!({ "key": "PORT", "value": "10000" }),
                // The same database's host under a name of the app's own, and a second Postgres.
                json!({ "key": "DB_HOST", "value": format!("{DB}-a") }),
                json!({ "key": "ANALYTICS_URL", "value": format!("postgresql://ana:anapass-1@{DB2}-a/analytics") }),
            ], 100),
            _ if of(API, "custom-domains") => page("customDomain", vec![json!({ "name": "shop.example", "domainType": "apex", "redirectForName": "" }), json!({ "name": "www.shop.example", "domainType": "subdomain", "redirectForName": "shop.example" })], 100),
            _ if of(API, "secret-files") => page("secretFile", vec![json!({ "name": "service-account.json", "content": "sa-content-321" })], 100),
            _ if of(CRON, "env-vars") => page("envVar", vec![json!({ "key": "REPORT_TO", "value": "ops-inbox-654" }), json!({ "key": "CELERY_BROKER_URL", "value": format!("redis://{QUEUE}:6379") })], 100),
            _ if of(CRON, "secret-files") => page("secretFile", vec![], 100),
            _ => return (StatusCode::NOT_FOUND, axum::Json(json!({ "message": "not found" }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let render = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    let run = |args: &'static [&'static str], key: Option<&'static str>| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "render"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("ROLL_RENDER_API", &render).env_remove("ROLL_API_KEY").env_remove("RENDER_API_KEY").stdin(Stdio::null());
        if let Some(k) = key {
            c.env("RENDER_API_KEY", k);
        }
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let (code, out, err) = run(&["--project", "shop", "--environment", "production", "--write", "--vars-out", "old.env"], Some(KEY)).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    // roll.toml: both pages' services. The web one with its commands, instance type and disk (so
    // one instance, kept running), linked to the Postgres instance its DATABASE_URL connects to;
    // the cron one with its schedule and Dockerfile, linked to the Key Value instance its broker
    // URL names. The Key Value instance nothing connects to isn't declared.
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    let (api, nightly) = (&toml["apps"]["api"], &toml["apps"]["nightly"]);
    assert_eq!(toml["apps"].as_table().unwrap().keys().collect::<Vec<_>>(), ["api", "nightly"], "{text}");
    assert_eq!((api["type"].as_str(), api["root"].as_str(), api["start"].as_str(), api["run"]["pre_deploy"].as_str(), api["run"]["health_path"].as_str()), (Some("web"), Some("."), Some("node server.js"), Some("npm run migrate"), Some("/healthz")), "{text}");
    assert_eq!((api["run"]["memory_mb"].as_integer(), api["run"]["cpu"].as_float(), api["run"]["volume"]["mount"].as_str(), api["run"]["volume"]["size_gb"].as_integer(), api["run"]["min_instances"].as_integer()), (Some(2048), Some(1.0), Some("/var/data"), Some(10), Some(1)), "{text}");
    assert_eq!((nightly["type"].as_str(), nightly["schedule"].as_str(), nightly["start"].as_str(), nightly["build"]["dockerfile"].as_str(), nightly["run"]["memory_mb"].as_integer()), (Some("cron"), Some("0 3 * * *"), Some("bin/nightly"), Some("docker/cron.Dockerfile"), Some(512)), "{text}");
    assert_eq!(toml["databases"].as_table().unwrap().keys().collect::<Vec<_>>(), ["analytics", "queue", "shop-db"], "{text}");
    assert_eq!((toml["databases"]["shop-db"]["kind"].as_str(), api["links"].as_array().unwrap().len(), api["links"][0].as_str(), nightly["links"][0].as_str()), (Some("postgres"), 1, Some("shop-db"), Some("queue")), "the second Postgres isn't linked: {text}");
    // A linked database under another name than its link's refers to the link's: no value is in roll.toml.
    assert_eq!((api["variables"].as_table().unwrap().len(), api["variables"]["DB_HOST"].as_str(), nightly["variables"]["CELERY_BROKER_URL"].as_str()), (1, Some("${{ PGHOST }}"), Some("${{ REDIS_URL }}")), "{text}");
    // The notes: the database and what's left to its link, the disk's data, the domain pair with
    // its command, the build command, the shared env group, the secret file, Render's own.
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["shop-db", "a roll Postgres database"]) && note(&["api: DATABASE_URL left out of the variables", "the link to shop-db"]) && note(&["cache", "Key Value", "not declared"]), "{err}");
    assert!(note(&["api: its disk (10 GB at /var/data)", "don't move"]) && note(&["roll domains add shop.example --www -s api"]) && !err.contains("add www.shop.example") && !err.contains("onrender.com"), "{err}");
    assert!(note(&["api: its build command (npm ci && npm run build)"]) && note(&["shared", "api, nightly share"]) && note(&["service-account.json", "--as-file"]), "{err}");
    assert!(note(&["api: PORT", "roll sets it"]) && note(&["RENDER_EXTERNAL_URL", "ROLL_PUBLIC_URL"]) && note(&["api: SECRET_KEY_BASE is set more than once"]), "{err}");
    // A database's variable under another name is said, never dropped quietly; the second
    // Postgres with how to link it; the disk's one instance; the list that may be cut off.
    assert!(note(&["api: DB_HOST is shop-db's host", "${{ PGHOST }}"]) && note(&["nightly: CELERY_BROKER_URL is queue's URL", "${{ REDIS_URL }}"]), "{err}");
    assert!(note(&["api: ANALYTICS_URL names analytics", "linked to shop-db already", "roll apps link postgres <analytics's id> --prefix ANALYTICS -s api", "roll db list"]), "{err}");
    assert!(note(&["api: it has a disk", "run.min_instances = 1"]) && note(&["the env groups", "100 of them with no cursor", "may be more"]), "{err}");
    // The variables: a file per service that only this user can read, the service's own and the
    // env group's, without the database's connection and Render's own.
    let vars = |file: &str| {
        let env = std::fs::read_to_string(work.path().join(file)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(work.path().join(file)).unwrap().permissions().mode() & 0o777, 0o600, "{file}");
        }
        let lines: Vec<String> = env.lines().filter(|l| !l.starts_with('#')).map(str::to_string).collect();
        (lines, env)
    };
    let (lines, api_env) = vars("old.api.env");
    assert_eq!(lines, ["SECRET_KEY_BASE=skb-789", "SENTRY_DSN=sentry-dsn-456"], "{api_env}");
    let (lines, cron_env) = vars("old.nightly.env");
    assert_eq!(lines, ["REPORT_TO=ops-inbox-654", "SECRET_KEY_BASE=group-skb-000", "SENTRY_DSN=sentry-dsn-456"], "{cron_env}");
    assert!(!work.path().join("old.env").exists(), "several services: a file each");
    // Nothing printed, and nothing in roll.toml, holds the key or a value; no file holds the key,
    // the database's password or a secret file's content.
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text)] {
        assert!(["rnd_fake", "dbpass-123", "anapass-1", "skb-789", "group-skb-000", "sentry-dsn-456", "ops-inbox-654", "sa-content-321"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
    for env in [&api_env, &cron_env] {
        assert!(["rnd_fake", "dbpass-123", "anapass-1", "sa-content-321"].iter().all(|v| !env.contains(v)), "{env}");
    }
    // A list Render fails to answer (not a 404) fails the import, saying which: read as "none",
    // the service's Redis would be missing without a word.
    let (code, out, err) = run(&["--service", "srv-d0xxxxxxxxxxxxxxxxxx"], Some(KEY)).await;
    assert!(code != Some(0) && out.is_empty() && err.contains("the Redis instances") && err.contains("500"), "{err}");
    // A name two services have is refused with both, each with its id; by its id it's read, and
    // its file is kept unless `--force` says otherwise, before Render is asked anything.
    let (code, out, err) = run(&["--service", "api"], Some(KEY)).await;
    assert!(code != Some(0) && out.is_empty() && err.contains("2 Render services are named api") && err.contains("srv-d0aaaaaaaaaaaaaaaaaa  a web service") && err.contains("srv-d0bbbbbbbbbbbbbbbbbb  a background worker") && err.contains("--service <id>"), "{err}");
    let (code, out, err) = run(&["--service", "srv-d0aaaaaaaaaaaaaaaaaa"], Some(KEY)).await;
    assert!(code == Some(0) && out.contains("[apps.api]") && !out.contains("nightly") && err.contains("the variables weren't written") && !err.contains("skb-789"), "{err}\n{out}");
    let (code, out, err) = run(&["--service", "srv-d0aaaaaaaaaaaaaaaaaa", "--vars-out", "old.api.env"], Some("rnd_not-asked")).await;
    assert!(code != Some(0) && err.contains("old.api.env is there already") && err.contains("--force") && out.is_empty(), "{err}");
    // A key Render refuses: what to check, and never the key (Render's answer echoes it here).
    // Without one, where to make it.
    let (code, out, err) = run(&["--service", "srv-d0aaaaaaaaaaaaaaaaaa"], Some("rnd_wrong-key-9z")).await;
    assert!(code != Some(0) && err.contains("401") && err.contains("RENDER_API_KEY") && err.contains("Account Settings → API Keys"), "{err}");
    assert!(!err.contains("rnd_") && !out.contains("rnd_"), "{err}\n{out}");
    let (code, _, err) = run(&["--service", "api"], None).await;
    assert!(code != Some(0) && err.contains("no Render API key") && err.contains("RENDER_API_KEY") && err.contains("Account Settings → API Keys"), "{err}");
}

/// `roll apps import --from cloudrun`: a Cloud Run service read through the Admin API (a fake one
/// here) with the user's own Google access token, from `GOOGLE_OAUTH_ACCESS_TOKEN` or from
/// `gcloud auth print-access-token`, as roll.toml, notes and a `.env` file only the user can
/// read. The token is never printed, and a Secret Manager variable is only ever named.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_cloud_run_service_is_imported_through_its_api() {
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::json;
    const TOKEN: &str = "ya29.fake-token-7d1e";
    const FROM_GCLOUD: &str = "ya29.from-gcloud-3c9a";
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        if auth != format!("Bearer {TOKEN}") && auth != format!("Bearer {FROM_GCLOUD}") {
            return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": { "message": format!("bad token {auth}") } })));
        }
        let body = match uri.path() {
            "/v2/projects/shop-prod/locations/europe-west1/services/api" => json!({
                "name": "projects/shop-prod/locations/europe-west1/services/api", "uri": "https://api-abc123-ew.a.run.app", "ingress": "INGRESS_TRAFFIC_ALL",
                "template": {
                    "serviceAccount": "api-runner@shop-prod.iam.gserviceaccount.com", "scaling": { "minInstanceCount": 1, "maxInstanceCount": 10 }, "maxInstanceRequestConcurrency": 40, "timeout": "600s",
                    "volumes": [{ "name": "cloudsql", "cloudSqlInstance": { "instances": ["shop-prod:europe-west1:main"] } }],
                    "containers": [{
                        "name": "api", "image": "europe-west1-docker.pkg.dev/shop-prod/images/api:v3", "command": ["node"], "args": ["server.js", "--mode", "prod"],
                        "ports": [{ "name": "http1", "containerPort": 3000 }],
                        "env": [
                            { "name": "LOG_LEVEL", "value": "info" },
                            { "name": "SESSION_SECRET", "value": "sess-val-123" },
                            { "name": "DB_SOCKET", "value": "/cloudsql/shop-prod:europe-west1:main" },
                            { "name": "STRIPE_KEY", "valueSource": { "secretKeyRef": { "secret": "projects/123/secrets/stripe-key", "version": "latest" } } },
                        ],
                        "resources": { "limits": { "cpu": "2", "memory": "1Gi" }, "cpuIdle": true },
                        "volumeMounts": [{ "name": "cloudsql", "mountPath": "/cloudsql" }],
                        "startupProbe": { "httpGet": { "path": "/ready", "port": 3000 }, "periodSeconds": 5, "failureThreshold": 24 },
                    }],
                },
            }),
            // Invoked only by another service's account: not public.
            "/v2/projects/shop-prod/locations/europe-west1/services/api:getIamPolicy" => json!({ "bindings": [{ "role": "roles/run.invoker", "members": ["serviceAccount:web@shop-prod.iam.gserviceaccount.com"] }], "etag": "BwX" }),
            "/apis/domains.cloudrun.com/v1/namespaces/shop-prod/domainmappings" => json!({ "items": [
                { "metadata": { "name": "api.shop.example" }, "spec": { "routeName": "api" } },
                { "metadata": { "name": "admin.shop.example" }, "spec": { "routeName": "admin" } },
            ], "metadata": {} }),
            _ => return (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "message": "not found" } }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    // A gcloud of its own: the token and the project as the real one prints them.
    let bin = work.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("gcloud"), format!("#!/bin/sh\ncase \"$1 $2\" in\n  'auth print-access-token') echo {FROM_GCLOUD} ;;\n  'config get-value') echo shop-prod ;;\n  *) exit 1 ;;\nesac\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("gcloud"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let run = |args: &'static [&'static str], token: Option<&'static str>| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "cloudrun", "--service", "api", "--region", "europe-west1"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("PATH", &path).env("ROLL_CLOUDRUN_API", &api).env_remove("ROLL_API_KEY").env_remove("GOOGLE_OAUTH_ACCESS_TOKEN").stdin(Stdio::null());
        if let Some(t) = token {
            c.env("GOOGLE_OAUTH_ACCESS_TOKEN", t);
        }
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let (code, out, err) = run(&["--project", "shop-prod", "--write", "--vars-out", "old.env"], Some(TOKEN)).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    let (svc, run_) = (&toml["apps"]["api"], &toml["apps"]["api"]["run"]);
    assert_eq!((svc["type"].as_str(), svc["image"].as_str(), svc["port"].as_integer(), svc["start"].as_str()), (Some("web"), Some("europe-west1-docker.pkg.dev/shop-prod/images/api:v3"), Some(3000), Some("node server.js --mode prod")), "{text}");
    assert_eq!((run_["cpu"].as_float(), run_["memory_mb"].as_integer(), run_["min_instances"].as_integer(), run_["max_instances"].as_integer(), run_["concurrency"].as_integer(), run_["timeout_s"].as_integer()), (Some(2.0), Some(1024), Some(1), Some(10), Some(40), Some(600)), "{text}");
    assert_eq!((run_["health_path"].as_str(), run_["health_timeout_s"].as_integer()), (Some("/ready"), Some(120)), "{text}");
    // The notes: the secret by name, Cloud SQL, the socket variable, access, the registry, the
    // service account, its own domain mapping only.
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["api: STRIPE_KEY is the Secret Manager secret stripe-key", "roll secrets import --from gcp --source shop-prod/stripe-key"]), "{err}");
    assert!(note(&["Cloud SQL instance shop-prod:europe-west1:main", "roll apps data copy"]) && note(&["api: DB_SOCKET names a Cloud SQL socket", "left out"]), "{err}");
    assert!(note(&["no allUsers invoker", "run.public = false"]) && note(&["Google's registry", "roll apps registry -s api"]) && note(&["api-runner@shop-prod", "run.oidc_audiences"]), "{err}");
    assert!(note(&["roll domains add api.shop.example -s api"]) && !err.contains("admin.shop.example"), "{err}");
    // The variables: the plain ones only, in a file only this user can read.
    let env = std::fs::read_to_string(work.path().join("old.env")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(work.path().join("old.env")).unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(env.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(), ["LOG_LEVEL=info", "SESSION_SECRET=sess-val-123"], "{env}");
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text), ("old.env", &env)] {
        assert!(!shown.contains("ya29.") && (what == "old.env" || !shown.contains("sess-val-123")), "{what}: {shown}");
    }
    // No token and no project given: gcloud's are used, and its token isn't printed either.
    let (code, out, err) = run(&[], None).await;
    assert!(code == Some(0) && out.contains("[apps.api]") && err.contains("the variables weren't written") && !out.contains("ya29.") && !err.contains("ya29."), "{err}\n{out}");
    // A token Google refuses (its answer echoes it here): what to check, and never the token.
    let (code, out, err) = run(&["--project", "shop-prod"], Some("ya29.wrong-1f")).await;
    assert!(code != Some(0) && err.contains("401") && err.contains("gcloud auth print-access-token") && !err.contains("ya29.") && !out.contains("ya29."), "{err}\n{out}");
}

/// `roll apps import --from fly --app NAME`: a running Fly app read through Fly's Machines API (a
/// fake one here) with a macaroon token, each process group a service with its machines' size,
/// count, port, check and volume, the certificates as domain notes, the secrets by name only, and
/// a `.env` file per service of its machines' variables. The token is never printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_fly_app_is_imported_through_its_api() {
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::json;
    const TOKEN: &str = "FlyV1 fm2_fake-macaroon,fm2_second-part";
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        if auth != TOKEN {
            return (StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": format!("unauthorized: {auth}") })));
        }
        let web = |id: &str, region: &str| json!({ "id": id, "state": "started", "region": region, "updated_at": "2026-11-30T10:00:00Z", "config": {
            "image": "registry.fly.io/shop:deployment-01JABC", "init": { "cmd": ["node", "server.js"] },
            "env": { "LOG": "info", "FLY_PROCESS_GROUP": "app", "PRIMARY_REGION": "ams" },
            "guest": { "cpu_kind": "shared", "cpus": 1, "memory_mb": 1024 },
            "metadata": { "fly_process_group": "app" },
            "mounts": [{ "volume": format!("vol_{region}"), "path": "/data", "name": "data" }],
            "services": [{ "protocol": "tcp", "internal_port": 8080, "autostop": "stop", "autostart": true, "min_machines_running": 1,
                "ports": [{ "port": 443, "handlers": ["tls", "http"] }], "checks": [{ "type": "http", "path": "/healthz", "interval": "15s", "timeout": "2s" }] }],
        } });
        let body = match uri.path() {
            "/apps/shop/machines" => json!([
                web("m-web1", "ams"),
                web("m-web2", "iad"),
                { "id": "m-worker", "state": "stopped", "region": "ams", "config": {
                    "image": "ghcr.io/acme/shop-worker:7", "init": { "cmd": ["node", "worker.js"] },
                    "env": { "LOG": "debug", "QUEUE": "jobs-value-777" },
                    "guest": { "cpu_kind": "performance", "cpus": 2, "memory_mb": 4096 },
                    "metadata": { "fly_process_group": "worker" }, "restart": { "policy": "on-failure", "max_retries": 3 },
                } },
                // The release command's machine: Fly's, not the app's.
                { "id": "m-release", "state": "stopped", "region": "ams", "config": { "image": "registry.fly.io/shop:x", "metadata": { "fly_process_group": "fly_app_release_command" } } },
            ]),
            "/apps/shop/volumes" => json!([{ "id": "vol_ams", "name": "data", "size_gb": 3, "region": "ams" }, { "id": "vol_iad", "name": "data", "size_gb": 3, "region": "iad" }]),
            "/apps/shop/secrets" => json!({ "secrets": [{ "name": "DATABASE_URL", "digest": "digest-of-db-888" }, { "name": "STRIPE_KEY", "digest": "digest-of-stripe-999" }] }),
            "/apps/shop/certificates" => json!({ "certificates": [{ "hostname": "shop.example", "configured": true }] }),
            _ => return (StatusCode::NOT_FOUND, axum::Json(json!({ "error": "not found" }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fly = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    // fly.toml's release command is the web service's pre-deploy: no machine says it.
    std::fs::write(work.path().join("fly.toml"), "app = \"shop\"\n[deploy]\nrelease_command = \"npm run migrate\"\n").unwrap();
    let run = |args: &'static [&'static str], token: Option<&'static str>| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "fly", "--app", "shop"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("ROLL_FLY_API", &fly).env_remove("ROLL_API_KEY").env_remove("FLY_API_TOKEN").stdin(Stdio::null());
        if let Some(t) = token {
            c.env("FLY_API_TOKEN", t);
        }
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let (code, out, err) = run(&["--write", "--vars-out", "old.env"], Some(TOKEN)).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    assert_eq!(toml["apps"].as_table().unwrap().keys().collect::<Vec<_>>(), ["shop-app", "shop-worker"], "{text}");
    // The web group: built from the checkout (Fly's registry is Fly's), its command, port and
    // check, its guest, its volume at the volume's size, autostop's one machine kept running.
    let (web, worker) = (&toml["apps"]["shop-app"], &toml["apps"]["shop-worker"]);
    assert_eq!((web["type"].as_str(), web["root"].as_str(), web["start"].as_str(), web["port"].as_integer(), web["run"]["health_path"].as_str(), web["run"]["health_every_s"].as_integer(), web["run"]["pre_deploy"].as_str()), (Some("web"), Some("."), Some("node server.js"), Some(8080), Some("/healthz"), Some(15), Some("npm run migrate")), "{text}");
    assert_eq!((web["run"]["memory_mb"].as_integer(), web["run"]["cpu"].as_float(), web["run"]["volume"]["mount"].as_str(), web["run"]["volume"]["size_gb"].as_integer(), web["run"]["min_instances"].as_integer()), (Some(1024), Some(1.0), Some("/data"), Some(3), Some(1)), "{text}");
    assert_eq!((worker["type"].as_str(), worker["image"].as_str(), worker["run"]["restart"].as_str(), worker["run"]["restart_tries"].as_integer(), worker["run"]["memory_mb"].as_integer(), worker["run"]["min_instances"].as_integer()), (Some("worker"), Some("ghcr.io/acme/shop-worker:7"), Some("on_failure"), Some(3), Some(4096), Some(1)), "{text}");
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["shop-app: 2 machines on Fly (1 in ams, 1 in iad)"]) && note(&["shop-app: its volume data (3 GB at /data)", "don't move", "roll apps cp"]) && note(&["roll domains add shop.example -s shop-app"]), "{err}");
    assert!(note(&["DATABASE_URL, STRIPE_KEY: Fly's secrets, by name", "--from-file"]) && note(&["shop-app: FLY_PROCESS_GROUP", "Fly's own"]), "{err}");
    // The variables: a file per service, without Fly's own; the secrets aren't in them.
    let vars = |file: &str| std::fs::read_to_string(work.path().join(file)).unwrap();
    let (web_env, worker_env) = (vars("old.shop-app.env"), vars("old.shop-worker.env"));
    assert_eq!(web_env.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(), ["LOG=info"], "{web_env}");
    assert_eq!(worker_env.lines().filter(|l| !l.starts_with('#')).collect::<Vec<_>>(), ["LOG=debug", "QUEUE=jobs-value-777"], "{worker_env}");
    // Nothing printed holds the token, a variable's value or a secret's digest; no file the token.
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text), ("web env", &web_env), ("worker env", &worker_env)] {
        assert!(!shown.contains("fm2_") && !shown.contains("digest-of"), "{what}: {shown}");
    }
    assert!(!out.contains("jobs-value-777") && !err.contains("jobs-value-777") && !text.contains("jobs-value-777"), "{err}");
    // A token Fly refuses (its answer echoes it here): what to check, never the token. None: how to get one.
    let (code, out, err) = run(&[], Some("FlyV1 fm2_wrong-token")).await;
    assert!(code != Some(0) && err.contains("401") && err.contains("FLY_API_TOKEN") && !err.contains("fm2_") && !out.contains("fm2_"), "{err}\n{out}");
    let (code, _, err) = run(&[], None).await;
    assert!(code != Some(0) && err.contains("no Fly API token") && err.contains("fly tokens create readonly"), "{err}");
}

/// `roll apps import --from railway`: a Railway project's environment read through Railway's
/// GraphQL API (a fake one here, paging as Relay does) with an account's token or a project's,
/// each in its own header, as roll.toml, notes, and a `.env` file per service that only the user
/// can read, its references written as roll's. Neither a token nor a value is ever printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_railway_project_is_imported_through_its_api() {
    use axum::http::HeaderMap;
    use serde_json::json;
    const TOKEN: &str = "rwy-fake-account-token-7a8b";
    const PROJECT_TOKEN: &str = "rwy-fake-project-token-3c4d";
    const WORKSPACE: &str = "00000000-0000-4000-8000-000000000000";
    const PROJECT: &str = "11111111-1111-4111-8111-111111111111";
    const ENV: &str = "22222222-2222-4222-8222-222222222222";
    const API: &str = "33333333-3333-4333-8333-333333333333";
    const CRON: &str = "44444444-4444-4444-8444-444444444444";
    const DB: &str = "55555555-5555-4555-8555-555555555555";
    // Railway's answers: to an account's token as a bearer token, or to a project's in its own
    // header. A refusal is a GraphQL error, which echoes what was sent here.
    async fn answer(headers: HeaderMap, axum::Json(body): axum::Json<Value>) -> axum::Json<Value> {
        let header = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let refused = || axum::Json(json!({ "errors": [{ "message": format!("Not Authorized ({} {})", header("authorization"), header("project-access-token")) }] }));
        let project_token = header("project-access-token") == PROJECT_TOKEN && header("authorization").is_empty();
        if header("authorization") != format!("Bearer {TOKEN}") && !project_token {
            return refused();
        }
        let (query, vars) = (body["query"].as_str().unwrap_or(""), &body["variables"]);
        // A connection as Relay pages it: `per` nodes after the cursor, and whether there's more.
        let page = |nodes: Vec<Value>, per: usize| {
            assert_eq!(vars["first"], 100, "{query}");
            let from = vars["after"].as_str().map_or(0, |c| c.trim_start_matches('c').parse::<usize>().unwrap());
            let end = (from + per).min(nodes.len());
            let edges: Vec<Value> = nodes[from..end].iter().map(|n| json!({ "node": n })).collect();
            json!({ "edges": edges, "pageInfo": { "hasNextPage": end < nodes.len(), "endCursor": format!("c{end}") } })
        };
        let instance = |id: &str, name: &str, more: Value| {
            let mut i = json!({
                "serviceId": id, "serviceName": name, "startCommand": null, "buildCommand": null, "rootDirectory": null, "dockerfilePath": null, "railwayConfigFile": null,
                "numReplicas": 1, "cronSchedule": null, "healthcheckPath": null, "healthcheckTimeout": null, "restartPolicyType": "ON_FAILURE", "restartPolicyMaxRetries": 10,
                "sleepApplication": false, "drainingSeconds": null, "region": "europe-west4", "preDeployCommand": null, "watchPatterns": [],
                "source": { "image": null, "repo": "acme/shop" }, "domains": { "serviceDomains": [], "customDomains": [] },
            });
            i.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            i
        };
        let data = if query.contains("projectToken") {
            if !project_token {
                return refused();
            }
            json!({ "projectToken": { "projectId": PROJECT, "environmentId": ENV } })
        } else if query.contains("me {") {
            // A project token has no account to ask about.
            if project_token {
                return refused();
            }
            json!({ "me": { "workspaces": [{ "id": WORKSPACE, "name": "acme" }] } })
        } else if query.contains("projects(") {
            // The workspace has two projects of one name; the token's own listing has neither.
            let twins = [json!({ "id": "66666666-6666-4666-8666-666666666666", "name": "twin" }), json!({ "id": "77777777-7777-4777-8777-777777777777", "name": "twin" })];
            let shop = json!({ "id": PROJECT, "name": "shop" });
            json!({ "projects": page(if vars["workspace"] == WORKSPACE { vec![shop, twins[0].clone(), twins[1].clone()] } else { vec![shop] }, 100) })
        } else if query.contains("serviceInstances(") && vars["id"] == ENV {
            let api = instance(API, "API", json!({
                "startCommand": "node server.js", "buildCommand": "npm ci && npm run build", "rootDirectory": "/services/api", "numReplicas": 2,
                "healthcheckPath": "/healthz", "healthcheckTimeout": 300, "preDeployCommand": ["npm run migrate"],
                "domains": { "serviceDomains": [{ "domain": "api-production-1a2b.up.railway.app", "targetPort": 8080 }], "customDomains": [{ "domain": "api.shop.example", "targetPort": 8080 }] },
            }));
            let postgres = instance(DB, "Postgres", json!({ "source": { "image": "ghcr.io/railwayapp-templates/postgres-ssl:16", "repo": null } }));
            let nightly = instance(CRON, "nightly", json!({ "startCommand": "bin/nightly", "cronSchedule": "0 3 * * *", "dockerfilePath": "docker/cron.Dockerfile", "restartPolicyType": "NEVER" }));
            // The environment's services come two to a page.
            json!({ "environment": { "serviceInstances": page(vec![api, postgres, nightly], 2) } })
        } else if query.contains("volumeInstances(") && vars["id"] == ENV {
            json!({ "environment": { "volumeInstances": page(vec![json!({ "serviceId": API, "mountPath": "/data", "sizeMB": 5000 }), json!({ "serviceId": DB, "mountPath": "/var/lib/postgresql/data", "sizeMB": 50000 })], 100) } })
        } else if query.contains("environments(") && vars["id"] == PROJECT {
            json!({ "project": { "environments": page(vec![json!({ "id": ENV, "name": "production" }), json!({ "id": "88888888-8888-4888-8888-888888888888", "name": "staging" })], 100) } })
        } else if query.contains("project(id") && vars["id"] == PROJECT {
            json!({ "project": { "id": PROJECT, "name": "shop" } })
        } else if query.contains("variables(") && vars["project"] == PROJECT && vars["environment"] == ENV {
            // Unrendered: a reference is answered as it's written.
            assert!(query.contains("unrendered: true"), "{query}");
            json!({ "variables": match vars["service"].as_str() {
                // Two that repeat references 2,000 times each: filled in, a value would be 4 million
                // times CELL.
                None => json!({ "SENTRY_DSN": "sentry-dsn-456", "FILL": "${{shared.ROW}}".repeat(2000), "ROW": "${{shared.CELL}}".repeat(2000), "CELL": "y" }),
                Some(API) => json!({
                    "DATABASE_URL": "${{Postgres.DATABASE_URL}}",
                    "PRISMA_URL": "${{ Postgres.DATABASE_URL }}?connection_limit=5",
                    "PUBLIC_DB": "${{Postgres.DATABASE_PUBLIC_URL}}",
                    "APP_URL": "https://${{RAILWAY_PUBLIC_DOMAIN}}",
                    "SENTRY_DSN": "${{shared.SENTRY_DSN}}",
                    "BOMB": "${{shared.FILL}}",
                    "SECRET_KEY_BASE": "skb-789",
                    "PORT": "8080",
                }),
                Some(CRON) => json!({
                    "REPORT_TO": "ops-inbox-654",
                    "API_ADDRESS": "${{API.RAILWAY_PRIVATE_DOMAIN}}:${{API.PORT}}",
                    "LEGACY_DB": "postgres://shop:dbpass-123@postgres.railway.internal:5432/railway",
                }),
                // The database's own, which nothing should ask for.
                _ => json!({ "POSTGRES_PASSWORD": "dbpass-999" }),
            } })
        } else {
            return axum::Json(json!({ "errors": [{ "message": "Not Found" }] }));
        };
        axum::Json(json!({ "data": data }))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let railway = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().route("/graphql/v2", axum::routing::post(answer))).await.unwrap() });
    let work = tempfile::tempdir().unwrap();
    let run = |args: &'static [&'static str], tokens: &'static [(&'static str, &'static str)]| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import", "--from", "railway"]).args(args).current_dir(work.path()).env("HOME", work.path()).env("ROLL_RAILWAY_API", &railway).env_remove("ROLL_API_KEY").env_remove("RAILWAY_API_TOKEN").env_remove("RAILWAY_TOKEN").stdin(Stdio::null());
        c.envs(tokens.iter().copied());
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let account: &[(&str, &str)] = &[("RAILWAY_API_TOKEN", TOKEN)];
    let (code, out, err) = run(&["--project", "shop", "--write", "--vars-out", "old.env"], account).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    // roll.toml: both pages' services, production's. The web one with its commands, root, health
    // check, port and volume (so one instance, kept up), linked to the Postgres service its variables
    // reference, which is roll's own database; the cron one with its schedule and Dockerfile.
    let text = std::fs::read_to_string(work.path().join("roll.toml")).unwrap();
    let toml: toml::Table = text.parse().unwrap();
    let (api, nightly) = (&toml["apps"]["api"], &toml["apps"]["nightly"]);
    assert_eq!(toml["apps"].as_table().unwrap().keys().collect::<Vec<_>>(), ["api", "nightly"], "{text}");
    assert_eq!((api["type"].as_str(), api["root"].as_str(), api["start"].as_str(), api["port"].as_integer()), (Some("web"), Some("services/api"), Some("node server.js"), Some(8080)), "{text}");
    assert_eq!((api["run"]["pre_deploy"].as_str(), api["run"]["health_path"].as_str(), api["run"]["health_timeout_s"].as_integer()), (Some("npm run migrate"), Some("/healthz"), Some(300)), "{text}");
    assert_eq!((api["run"]["volume"]["mount"].as_str(), api["run"]["volume"]["size_gb"].as_integer(), api["run"].get("min_instances"), api["run"].get("restart")), (Some("/data"), Some(5), Some(&toml::Value::Integer(1)), None), "{text}");
    assert_eq!((nightly["type"].as_str(), nightly["schedule"].as_str(), nightly["start"].as_str(), nightly["build"]["dockerfile"].as_str(), nightly["root"].as_str()), (Some("cron"), Some("0 3 * * *"), Some("bin/nightly"), Some("docker/cron.Dockerfile"), Some(".")), "{text}");
    assert_eq!(toml["databases"].as_table().unwrap().keys().collect::<Vec<_>>(), ["postgres"], "{text}");
    assert_eq!((toml["databases"]["postgres"]["kind"].as_str(), api["links"][0].as_str(), nightly["links"][0].as_str()), (Some("postgres"), Some("postgres"), Some("postgres")), "{text}");
    assert!(!text.contains("variables"), "no variable is in roll.toml: {text}");
    // The notes: the database and what's left to its link, a reference kept under another name,
    // what roll has nothing for, the volume's data, each domain, the build command, the shared
    // variable, Railway's own.
    let note = |has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&["Postgres: a roll Postgres database, postgres", "new and empty"]) && note(&["api: DATABASE_URL left out of the variables", "the link to postgres sets it"]), "{err}");
    assert!(note(&["api: PRISMA_URL is kept", "Postgres.DATABASE_URL is DATABASE_URL, which the link to postgres sets"]) && note(&["api: PUBLIC_DB left out of the variables", "DATABASE_PUBLIC_URL", "has nothing for"]), "{err}");
    assert!(note(&["api: APP_URL left out of the variables", "RAILWAY_PUBLIC_DOMAIN", "ROLL_PUBLIC_URL"]) && note(&["api: PORT", "roll sets it"]), "{err}");
    assert!(note(&["api: it has a volume", "always on", "run.min_instances = 1"]), "{err}");
    assert!(note(&["api: its volume (5 GB at /data)", "don't move"]) && note(&["roll domains add api.shop.example -s api"]) && note(&["api-production-1a2b.up.railway.app", "Railway's own name", "roll domains add <hostname> -s api"]), "{err}");
    assert!(note(&["api: its build command (npm ci && npm run build)"]) && note(&["SENTRY_DSN: a shared variable", "api references"]) && note(&["Railway's region (europe-west4)"]), "{err}");
    assert!(note(&["API: BOMB: with its shared variables filled in it's over 64 KiB", "isn't in the variables"]), "{err}");
    assert!(note(&["nightly: API_ADDRESS is kept", "API.RAILWAY_PRIVATE_DOMAIN is api.ROLL_PRIVATE_HOST"]) && note(&["nightly: LEGACY_DB left out of the variables", "the link to postgres sets DATABASE_URL"]), "{err}");
    // The variables: a file per service that only this user can read. A reference to the
    // database is roll's reference to its link's variable, a shared variable's value is the
    // service's, and another service's are read by its name here.
    let vars = |file: &str| {
        let env = std::fs::read_to_string(work.path().join(file)).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(work.path().join(file)).unwrap().permissions().mode() & 0o777, 0o600, "{file}");
        }
        let lines: Vec<String> = env.lines().filter(|l| !l.starts_with('#')).map(str::to_string).collect();
        (lines, env)
    };
    let (lines, api_env) = vars("old.api.env");
    assert_eq!(lines, ["PRISMA_URL='${{ DATABASE_URL }}?connection_limit=5'", "SECRET_KEY_BASE=skb-789", "SENTRY_DSN=sentry-dsn-456"], "{api_env}");
    let (lines, cron_env) = vars("old.nightly.env");
    assert_eq!(lines, ["API_ADDRESS='${{ api.ROLL_PRIVATE_HOST }}:${{ api.PORT }}'", "REPORT_TO=ops-inbox-654"], "{cron_env}");
    assert!(!work.path().join("old.env").exists(), "several services: a file each");
    // Nothing printed, and nothing in roll.toml, holds a token or a value; no file holds a token
    // or a database's password.
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text)] {
        assert!(["rwy-fake", "dbpass-", "skb-789", "sentry-dsn-456", "ops-inbox-654"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
    for env in [&api_env, &cron_env] {
        assert!(["rwy-fake", "dbpass-"].iter().all(|v| !env.contains(v)), "{env}");
    }
    // A name two projects have is refused with both, each with its id and workspace.
    let (code, out, err) = run(&["--project", "twin"], account).await;
    assert!(code != Some(0) && out.is_empty() && err.contains("2 Railway projects are named twin") && err.contains("66666666-6666-4666-8666-666666666666  in the workspace acme") && err.contains("77777777-7777-4777-8777-777777777777") && err.contains("--project <id>"), "{err}");
    // A project token goes in its own header and reads its own project and environment, which
    // is the one read when none is named; another environment is refused before anything is read.
    let project: &[(&str, &str)] = &[("RAILWAY_TOKEN", PROJECT_TOKEN)];
    let (code, out, err) = run(&["--project", "shop"], project).await;
    assert!(code == Some(0) && out.contains("[apps.api]") && out.contains("[apps.nightly]") && err.contains("the variables weren't written") && !err.contains("skb-789"), "{err}\n{out}");
    let (code, out, err) = run(&["--project", "shop", "--environment", "staging"], project).await;
    assert!(code != Some(0) && out.is_empty() && err.contains("RAILWAY_TOKEN is a token of the environment production") && err.contains("staging"), "{err}");
    // A token Railway refuses: what to check, and never the token (Railway's answer echoes it
    // here). Without one, both variables and where each token is made.
    for wrong in [&[("RAILWAY_API_TOKEN", "rwy-wrong-token-9z")], &[("RAILWAY_TOKEN", "rwy-wrong-token-9z")]] {
        let (code, out, err) = run(&["--project", "shop"], wrong).await;
        assert!(code != Some(0) && err.contains("Not Authorized") && err.contains(wrong[0].0) && err.contains("Settings → Tokens"), "{err}");
        assert!(!err.contains("rwy-") && !out.contains("rwy-"), "{err}\n{out}");
    }
    let (code, _, err) = run(&["--project", "shop"], &[]).await;
    assert!(code != Some(0) && err.contains("no Railway token") && err.contains("RAILWAY_API_TOKEN") && err.contains("RAILWAY_TOKEN to a project token"), "{err}");
}

/// `roll apps import --from vercel` and `--from netlify`: a Vercel project and a Netlify site read
/// through each platform's REST API (one fake serving both here) and the checkout the import runs
/// in, as roll.toml, notes and a `.env` file that only the user can read. A value Vercel keeps to
/// itself is named, never guessed; neither a token nor a value is printed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_vercel_project_and_a_netlify_site_are_imported_through_their_apis() {
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::json;
    const VERCEL: &str = "vcp_fake-token-7d1e";
    const NETLIFY: &str = "nfp_fake-token-2b8a";
    const SITE: &str = "5a1b2c3d-0000-4000-8000-00000000d0c5";
    async fn answer(headers: HeaderMap, uri: axum::http::Uri) -> (StatusCode, axum::Json<Value>) {
        let query: std::collections::HashMap<String, String> = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).into_owned().collect();
        let q = |k: &str| query.get(k).map(String::as_str);
        let path = uri.path();
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_string();
        let token = if path.starts_with("/v") { VERCEL } else { NETLIFY };
        if auth != format!("Bearer {token}") {
            return (StatusCode::FORBIDDEN, axum::Json(json!({ "error": { "message": format!("not authorized: {auth}") } })));
        }
        if path.starts_with("/v") {
            assert_eq!(q("teamId"), Some("team_acme"), "{uri}");
        }
        let body = match path {
            "/v9/projects/shop" => json!({ "id": "prj_shop1", "name": "shop", "framework": "nextjs", "rootDirectory": "web", "buildCommand": "next build", "installCommand": "pnpm install", "outputDirectory": null, "nodeVersion": "22.x",
                "crons": { "enabledAt": 1, "disabledAt": null, "definitions": [{ "host": "shop.vercel.app", "path": "/api/nightly", "schedule": "0 3 * * *" }, { "host": "shop.vercel.app", "path": "/api/hourly", "schedule": "0 * * * *" }] } }),
            // Two pages, the second after `until`.
            "/v9/projects/prj_shop1/domains" if q("until").is_none() => json!({ "domains": [{ "name": "shop.example", "redirect": null }, { "name": "www.shop.example", "redirect": "shop.example" }], "pagination": { "next": 1700000000000_i64 } }),
            "/v9/projects/prj_shop1/domains" if q("until") == Some("1700000000000") => json!({ "domains": [{ "name": "shop.vercel.app", "redirect": null }], "pagination": { "next": null } }),
            "/v10/projects/prj_shop1/env" if q("decrypt") == Some("true") => json!({ "envs": [
                { "key": "DATABASE_URL", "type": "encrypted", "decrypted": true, "value": "postgres://shop:dbpass-123@db.example/shop", "target": ["production", "preview"] },
                { "key": "MODE", "type": "plain", "value": "prod-mode-55", "target": "production" },
                { "key": "STRIPE_SECRET", "type": "sensitive", "target": ["production"] },
                { "key": "PREVIEW_ONLY", "type": "plain", "value": "pv-val-1", "target": ["preview"] },
                { "key": "VERCEL_URL", "type": "system", "value": "", "target": ["production", "preview", "development"] },
            ] }),
            "/sites" if q("name") == Some("docs") => json!([{ "id": SITE, "name": "docs", "account_slug": "acme" }, { "id": "5a1b2c3d-0000-4000-8000-0000000000ff", "name": "docs-old" }]),
            _ if path == format!("/sites/{SITE}") => json!({ "id": SITE, "name": "docs", "url": "https://docs.netlify.app", "custom_domain": "docs.example", "domain_aliases": ["www.docs.example"], "account_id": "acct1",
                "build_settings": { "cmd": "npm run build", "dir": "dist", "base": "", "functions_dir": "netlify/functions" } }),
            "/accounts/acct1/env" if q("site_id") == Some(SITE) => json!([
                { "key": "API_BASE", "is_secret": false, "values": [{ "context": "all", "value": "https://api-base-77" }] },
                { "key": "SIGNING_KEY", "is_secret": true, "values": [{ "context": "production", "value": "sk-secret-88" }] },
                { "key": "NODE_VERSION", "is_secret": false, "values": [{ "context": "all", "value": "20" }] },
            ]),
            _ => return (StatusCode::NOT_FOUND, axum::Json(json!({ "error": { "message": "not found" } }))),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, axum::Router::new().fallback(answer)).await.unwrap() });
    // Each in its checkout: a Next.js app in web/ whose vercel.json declares one cron; a Vite site
    // with a function and a _redirects file.
    let (vercel, netlify) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for (dir, files) in [
        (&vercel, &[("web/package.json", r#"{"dependencies": {"next": "15.1.0"}}"#), ("web/vercel.json", r#"{"crons": [{"path": "/api/nightly", "schedule": "0 3 * * *"}]}"#)][..]),
        (&netlify, &[("package.json", r#"{"dependencies": {"vite": "6.0.0"}}"#), ("netlify.toml", "[build]\ncommand = \"npm run build\"\npublish = \"dist\"\n"), ("netlify/functions/hello.mjs", "export default () => new Response('hi')\n"), ("public/_redirects", "/old /new 301\n")][..]),
    ] {
        for (f, text) in files {
            std::fs::create_dir_all(dir.path().join(f).parent().unwrap()).unwrap();
            std::fs::write(dir.path().join(f), text).unwrap();
        }
    }
    let run = |dir: &std::path::Path, args: &[&str], env: (&str, &str)| {
        let mut c = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll"));
        c.args(["apps", "import"]).args(args).current_dir(dir).env("HOME", dir).env("ROLL_VERCEL_API", &api).env("ROLL_NETLIFY_API", &api).env_remove("ROLL_API_KEY").env_remove("VERCEL_TOKEN").env_remove("NETLIFY_AUTH_TOKEN").env(env.0, env.1).stdin(Stdio::null());
        async move {
            let out = c.output().await.unwrap();
            (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
        }
    };
    let private = |file: &std::path::Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(file).unwrap().permissions().mode() & 0o777, 0o600, "{}", file.display());
        }
        let env = std::fs::read_to_string(file).unwrap();
        (env.lines().filter(|l| !l.starts_with('#')).map(str::to_string).collect::<Vec<_>>(), env)
    };

    // Vercel: a Next.js project is a web service with its root, commands and no output directory;
    // the cron that vercel.json doesn't declare is a schedule (the build reads the file's).
    let (code, out, err) = run(vercel.path(), &["--from", "vercel", "--project", "shop", "--team", "team_acme", "--write", "--vars-out", "old.env"], ("VERCEL_TOKEN", VERCEL)).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    let text = std::fs::read_to_string(vercel.path().join("roll.toml")).unwrap();
    let shop = &text.parse::<toml::Table>().unwrap()["apps"]["shop"];
    assert_eq!((shop["type"].as_str(), shop["root"].as_str(), shop["build"]["build"].as_str(), shop["build"]["install"].as_str(), shop["build"].get("output")), (Some("web"), Some("web"), Some("next build"), Some("pnpm install"), None), "{text}");
    let schedules = shop["run"]["schedules"].as_array().unwrap();
    assert_eq!((schedules.len(), schedules[0]["path"].as_str(), schedules[0]["schedule"].as_str()), (1, Some("/api/hourly"), Some("0 * * * *")), "{text}");
    let note = |err: &str, has: &[&str]| err.lines().any(|l| l.starts_with("# ") && has.iter().all(|h| l.contains(h)));
    assert!(note(&err, &["Next.js: a web service"]) && note(&err, &["vercel.json's crons", "/api/nightly"]) && note(&err, &["roll domains add shop.example --www -s shop"]) && note(&err, &["shop.vercel.app", "doesn't move"]), "both pages of domains: {err}");
    assert!(note(&err, &["STRIPE_SECRET (sensitive on Vercel)", "by hand"]) && note(&err, &["VERCEL_URL", "ROLL_PUBLIC_URL"]) && !err.contains("add www.shop.example"), "{err}");
    let (lines, env) = private(&vercel.path().join("old.env"));
    assert_eq!(lines, ["DATABASE_URL=postgres://shop:dbpass-123@db.example/shop", "MODE=prod-mode-55"], "production's only, no sensitive one: {env}");
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text)] {
        assert!(["vcp_fake", "dbpass-123", "prod-mode-55", "pv-val-1"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
    assert!(!env.contains("vcp_fake"), "{env}");
    // A token Vercel refuses: what to check, never the token (the answer echoes it here).
    let (code, out, err) = run(vercel.path(), &["--from", "vercel", "--project", "shop", "--team", "team_acme"], ("VERCEL_TOKEN", "vcp_wrong-token-9z")).await;
    assert!(code != Some(0) && err.contains("403") && err.contains("--team") && !err.contains("vcp_") && !out.contains("vcp_"), "{err}\n{out}");

    // Netlify: a static site whose netlify.toml publishes dist, with its functions and _redirects
    // noted; a secret's value is never written, and NODE_VERSION is a build setting roll reads
    // from the tree.
    let (code, out, err) = run(netlify.path(), &["--from", "netlify", "--site", "docs", "--write", "--vars-out", "old.env"], ("NETLIFY_AUTH_TOKEN", NETLIFY)).await;
    assert_eq!(code, Some(0), "{err}\n{out}");
    let text = std::fs::read_to_string(netlify.path().join("roll.toml")).unwrap();
    let docs = &text.parse::<toml::Table>().unwrap()["apps"]["docs"];
    assert_eq!((docs["type"].as_str(), docs["root"].as_str(), docs["build"]["build"].as_str(), docs["build"]["output"].as_str()), (Some("web"), Some("."), Some("npm run build"), Some("dist")), "{text}");
    assert!(note(&err, &["a static site", "dist"]) && note(&err, &["netlify/functions/", "roll apps functions -s docs"]) && note(&err, &["public/_redirects"]) && note(&err, &["roll domains add docs.example --www -s docs"]), "{err}");
    assert!(note(&err, &["SIGNING_KEY (secret on Netlify)"]) && note(&err, &["NODE_VERSION", "engines.node"]), "{err}");
    let (lines, env) = private(&netlify.path().join("old.env"));
    assert_eq!(lines, ["API_BASE=https://api-base-77"], "{env}");
    for (what, shown) in [("stdout", &out), ("stderr", &err), ("roll.toml", &text), (".env", &env)] {
        assert!(["nfp_fake", "sk-secret-88"].iter().all(|v| !shown.contains(v)), "{what}: {shown}");
    }
}

/// A `docker save`-shaped OCI layout (`index.json`, `oci-layout`, `blobs/sha256/…`) of a two-layer
/// linux/amd64 image, and its manifest's digest.
fn oci_archive(path: &std::path::Path) -> String {
    use roll_crypto::sha2::Digest as _;
    let hex = |b: &[u8]| format!("{:x}", roll_crypto::sha2::Sha256::digest(b));
    let layers: [&[u8]; 2] = [b"the first layer's bytes", b"the second layer's bytes"];
    let config = serde_json::to_vec(&serde_json::json!({ "architecture": "amd64", "os": "linux", "config": { "Cmd": ["/app"] }, "rootfs": { "type": "layers", "diff_ids": layers.iter().map(|l| format!("sha256:{}", hex(l))).collect::<Vec<_>>() } })).unwrap();
    let desc = |media: &str, b: &[u8]| serde_json::json!({ "mediaType": media, "digest": format!("sha256:{}", hex(b)), "size": b.len() });
    let manifest = serde_json::to_vec(&serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": desc("application/vnd.oci.image.config.v1+json", &config),
        "layers": layers.iter().map(|l| desc("application/vnd.oci.image.layer.v1.tar", l)).collect::<Vec<_>>(),
    }))
    .unwrap();
    let index = serde_json::to_vec(&serde_json::json!({ "schemaVersion": 2, "mediaType": "application/vnd.oci.image.index.v1+json", "manifests": [desc("application/vnd.oci.image.manifest.v1+json", &manifest)] })).unwrap();
    let mut tar = tar::Builder::new(std::fs::File::create(path).unwrap());
    let mut add = |name: &str, b: &[u8]| {
        let mut h = tar::Header::new_ustar();
        h.set_size(b.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, name, b).unwrap();
    };
    // Blobs first and the index last, as `docker save` writes them.
    for b in [&config[..], layers[0], layers[1], &manifest[..]] {
        add(&format!("blobs/sha256/{}", hex(b)), b);
    }
    add("oci-layout", br#"{"imageLayoutVersion":"1.0.0"}"#);
    add("index.json", &index);
    tar.into_inner().unwrap();
    format!("sha256:{}", hex(&manifest))
}

/// `roll deploy --image-file` where the node has roll packages: the image goes to the service's
/// package, its layers gzipped, only what it lacks (pushed again, no layer is sent: the gzip is
/// the same every time), and its digest is deployed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_local_image_goes_through_roll_packages_sending_only_missing_layers() {
    let t = start_with(true).await;
    t.ok(&["create", "web", "-p", "acme", "--port", "80"]).await;
    let archive = t.work.path().join("image.tar");
    oci_archive(&archive);
    let deploy = || async {
        let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_roll")).args(["deploy", "-s", "web", "-p", "acme", "-d", "--image-file"]).arg(&archive).current_dir(t.work.path()).env("ROLL_API_URL", &t.api).env_remove("ROLL_API_KEY").stdin(Stdio::null()).output().await.unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        (serde_json::from_slice::<Value>(&out.stdout).unwrap(), err)
    };
    let (first, said) = deploy().await;
    assert!(said.contains("pushed 2 of 2 layers ("), "{said}");
    let digest = said.split("deployed ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().to_string();
    let host = t.api.trim_start_matches("http://");
    let svc = t.json(&["show", "-s", "web", "-p", "acme"]).await;
    let name = format!("acme/apps/{}", svc["id"].as_str().unwrap());
    assert_eq!(first["image"].as_str(), Some(format!("{host}/{name}@{digest}").as_str()), "{first}");
    // The manifest names gzipped layers (the config as it was).
    let m: Value = reqwest::Client::new().get(format!("{}/v2/{name}/manifests/{digest}", t.api)).header("accept", "application/vnd.oci.image.manifest.v1+json").send().await.unwrap().json().await.unwrap();
    assert!(m["layers"].as_array().is_some_and(|l| l.len() == 2 && l.iter().all(|l| l["mediaType"] == "application/vnd.oci.image.layer.v1.tar+gzip")), "{m}");
    let (second, said) = deploy().await;
    assert!(said.contains(&format!("pushed 0 of 2 layers (0 B), deployed {digest}")), "{said}");
    assert_eq!(second["image"], first["image"]);
    // The digest runs (pulled in process, as rolld's pulls are).
    for _ in 0..200 {
        let d = t.json(&["deploys", "-s", "web", "-p", "acme"]).await;
        if d[0]["status"] == "active" {
            return;
        }
        assert_ne!(d[0]["status"], "failed", "{d}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the pushed image never went live");
}
