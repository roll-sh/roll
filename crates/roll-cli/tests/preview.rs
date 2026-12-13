//! `roll preview …` against the real `/v1/previews`, `/v1/workspace` and `/v1/access` routers,
//! on a real roll code with its git server (in process, on a temp dir, locked: git and its API
//! take the operator's token), as a signed-in admin `ana`. The reconciler doesn't run: this checks
//! the commands against the routes' shapes, not branching (crates/roll-previews/tests/engine.rs
//! does that).

use serde_json::{Value, json};
use std::sync::Arc;

const TOKEN: &str = "operator-token-0123456789abcdef";

struct Server {
    api: String,
    store: Arc<roll_previews::Store>,
    _home: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn server() -> Server {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().to_path_buf();
    let api = rt.block_on(async move {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let objects = pg_storage::Objects::new(&pg_storage::StorageConfig::Local(path.join("objects"))).unwrap();
        let mut config = code_control::Config::local(path.clone());
        config.admin_token = Some(TOKEN.into());
        config.git_url = format!("http://{addr}/git");
        let code = code_control::Code::open(config, objects).unwrap();
        let caller = code_control::Caller::Admin;
        code.create_owner(&caller, "acme", code_control::model::OwnerKind::Org, None).unwrap();
        let repo = code.create_repo(&caller, &json!({ "owner": "acme", "name": "web" })).await.unwrap();
        let files = serde_json::from_value(json!({ "message": "init", "files": { "index.html": { "content": "hi" } } })).unwrap();
        code.land_api(&repo, &caller, &files, None, false).await.unwrap();
        let ws = Arc::new(roll_workspace::Workspace::open(&code_sql::Target::Sqlite(path.join("ws.db")), Default::default()).unwrap());
        let shop = ws.create("", "shop", "", None).unwrap();
        ws.place(roll_workspace::Scope::All, &shop.id, roll_workspace::Kind::Repo, "acme/web", 0.0, 0.0).unwrap();
        ws.place(roll_workspace::Scope::All, &shop.id, roll_workspace::Kind::Postgres, "prj_db", 0.0, 0.0).unwrap();
        let store = Arc::new(roll_previews::Store::open(&code_sql::Target::Sqlite(path.join("previews.db")), Default::default()).unwrap());
        let store_for_test = store.clone();
        let source = roll_previews::code::CodeSource::new(code.clone());
        let runtime = roll_previews::runtime::Runtime::new(Default::default(), Arc::new(code_preview::docker::Docker), source.clone(), store.clone());
        let engine = roll_previews::Engine::new(
            Default::default(),
            store,
            ws.clone(),
            source,
            vec![Arc::new(FakePostgres)],
            runtime,
            Arc::new(roll_previews::ports::NoSecrets),
            Box::new(|| false),
        );
        let kept = store_for_test.clone();
        let access = roll_access::Access::open(&code_sql::Target::Sqlite(path.join("access.db")), Default::default(), Default::default(), Default::default()).unwrap();
        // Signed in as rolld's gate leaves it: an admin, `ana`.
        let ana = roll_auth::SignedIn { user: "usr_ana".into(), handle: "ana".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_ana".into() };
        let router = roll_previews::api::router(engine)
            .merge(roll_workspace::router(ws))
            .merge(roll_access::api::router(access))
            .merge(code_control::api::router(code))
            .layer(axum::Extension(ana));
        tokio::spawn(async move { axum::serve(l, router).await });
        (format!("http://{addr}"), kept)
    });
    let (api, store) = api;
    Server { api, store, _home: home, _rt: rt }
}

/// A Postgres whose statistics are fixed: `public.orders` (20,000 rows, a `where` the planner
/// puts at 2,000) and `public.items` (60,000), the items' key to orders unindexed. It branches
/// nothing (the reconciler doesn't run here).
struct FakePostgres;

#[async_trait::async_trait]
impl roll_previews::ports::Brancher for FakePostgres {
    fn kind(&self) -> roll_previews::Kind {
        roll_previews::Kind::Postgres
    }
    async fn branch(&self, _: &str, _: &str, _: roll_previews::Mode) -> anyhow::Result<roll_previews::ports::Branched> {
        anyhow::bail!("not here")
    }
    async fn reset(&self, _: &str, _: &str, _: Option<&str>, _: &str, _: roll_previews::Mode) -> anyhow::Result<roll_previews::ports::Branched> {
        anyhow::bail!("not here")
    }
    async fn delete(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    async fn connect(&self, _: &str, _: &str, _: Option<&str>) -> anyhow::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    async fn usage(&self, _: &str, _: &str) -> anyhow::Result<roll_previews::ports::Usage> {
        Ok(Default::default())
    }
    async fn subset_stats(&self, _: &str, rules: &roll_previews::settings::SubsetRule, _: &[roll_previews::settings::Relation]) -> anyhow::Result<Option<roll_previews::subset::Stats>> {
        use roll_previews::subset::{Key, Limits, Stats, Table};
        let planned = rules.tables.get("public.orders").is_some_and(|r| r.starts_with("where")).then_some(Ok(2_000.0));
        Ok(Some(Stats {
            tables: vec![
                Table { name: "public.orders".into(), rows: 20_000.0, analyzed: true, extension: false, r#where: planned },
                Table { name: "public.items".into(), rows: 60_000.0, analyzed: true, extension: false, r#where: None },
            ],
            keys: vec![Key { child: "public.items".into(), parent: "public.orders".into(), columns: vec!["order_id".into()], indexed: false, distinct: None, null_frac: 0.0 }],
            limits: Some(Limits { max_rows: 10_000_000, deadline_s: 900, statement_s: 60, batch: 20_000 }),
        }))
    }
}

impl Server {
    fn roll(&self, args: &[&str]) -> (bool, String, String) {
        self.roll_in(self._home.path(), args)
    }

    /// In `dir` (a checkout), git's config kept to it (`HOME`).
    fn roll_in(&self, dir: &std::path::Path, args: &[&str]) -> (bool, String, String) {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_roll"))
            .current_dir(dir)
            .envs(git_env(self._home.path()))
            .env("ROLL_API_URL", &self.api)
            .env("ROLL_ADMIN_TOKEN", TOKEN)
            .arg("preview")
            .args(args)
            .output()
            .unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    /// With `input` on its stdin.
    fn roll_stdin(&self, args: &[&str], input: &str) -> (bool, String, String) {
        use std::io::Write;
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_roll"))
            .current_dir(self._home.path())
            .env("ROLL_API_URL", &self.api)
            .env("ROLL_ADMIN_TOKEN", TOKEN)
            .arg("preview")
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let o = child.wait_with_output().unwrap();
        (o.status.success(), String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
    }

    fn ok(&self, args: &[&str]) -> String {
        let (ok, out, err) = self.roll(args);
        assert!(ok, "roll preview {args:?} failed:\n{out}\n{err}");
        out
    }

    fn json(&self, args: &[&str]) -> Value {
        let mut a = vec!["--json"];
        a.extend_from_slice(args);
        let out = self.ok(&a);
        serde_json::from_str(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}"))
    }
}

#[test]
fn settings_create_list_and_remove_a_branch_preview() {
    let s = server();
    // Rules by project name, nested keys with --set; a production base needs a yes.
    let rules = s.json(&["settings", "shop", "--set", "enabled=true", "--set", "branches=[\"feat/*\",\"main\"]", "--set", "max_previews=2"]);
    assert_eq!((rules["enabled"].clone(), rules["max_previews"].clone()), (json!(true), json!(2)));
    let (ok, _, err) = s.roll(&["settings", "shop", "--set", "secrets.base=production"]);
    assert!(!ok && err.contains("allow_production"), "{err}");

    let p = s.json(&["create", "--project", "shop", "--repo", "acme/web", "--branch", "main"]);
    let id = p["id"].as_str().unwrap().to_string();
    assert_eq!(p["state"], "creating");
    assert_eq!(p["branch"], "main");
    let listed = s.ok(&["ls", "--project", "shop"]);
    assert!(listed.contains(&id) && listed.contains("acme/web"), "{listed}");
    let (ok, _, err) = s.roll(&["create", "--project", "shop", "--repo", "acme/nope", "--branch", "main"]);
    assert!(!ok && err.contains("isn't in project"), "{err}");

    // CI waits for it: not ready in time (the reconciler doesn't run here) is a failure that
    // says where it got to; so is a preview being deleted.
    let (ok, _, err) = s.roll(&["wait", &id, "--timeout", "0"]);
    assert!(!ok && err.contains("not ready after 0s (it's creating)"), "{err}");

    // Its screenshot to a file, byte for byte; none to save is an error that says so.
    let out = s._home.path().join("shot.png");
    let (ok, _, err) = s.roll(&["screenshot", &id, "-o", out.to_str().unwrap()]);
    assert!(!ok && err.contains("no screenshot"), "{err}");
    let png = b"\x89PNG\r\n\x1a\nnot really".to_vec();
    s.store.set_screenshot(&id, "cs_1", &png, None, None).unwrap();
    s.ok(&["screenshot", &id, "-o", out.to_str().unwrap()]);
    assert_eq!(std::fs::read(&out).unwrap(), png);

    s.ok(&["rm", &id]);
    assert_eq!(s.json(&["show", &id])["desired"], "deleted");
    let (ok, _, err) = s.roll(&["wait", &id]);
    assert!(!ok && err.contains("being deleted"), "{err}");
}

/// `roll preview visitors` answers who signed in to a preview lately (nobody here).
#[test]
fn visitors_from_the_cli() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true", "--set", "access=\"team\""]);
    let created = s.json(&["create", "--project", "shop", "--repo", "acme/web", "--branch", "main"]);
    let id = created["id"].as_str().unwrap();
    assert!(s.ok(&["visitors", id]).contains("nobody signed in has opened it"));
    assert_eq!(s.json(&["visitors", id]).as_array().map(Vec::len), Some(0));
}

/// git kept to `home`: no system or user config of this machine's, a fixed identity.
fn git_env(home: &std::path::Path) -> Vec<(&'static str, std::ffi::OsString)> {
    vec![
        ("HOME", home.as_os_str().to_owned()),
        ("XDG_CONFIG_HOME", home.join(".config").into_os_string()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_AUTHOR_NAME", "Ana".into()),
        ("GIT_AUTHOR_EMAIL", "ana@example.com".into()),
        ("GIT_COMMITTER_NAME", "Ana".into()),
        ("GIT_COMMITTER_EMAIL", "ana@example.com".into()),
    ]
}

impl Server {
    /// `git <args>` in `dir`; with `auth`, the operator's token for this call only.
    fn git(&self, dir: &std::path::Path, auth: bool, args: &[&str]) -> String {
        let mut c = std::process::Command::new("git");
        c.current_dir(dir).envs(git_env(self._home.path()));
        if auth {
            c.args(["-c", &format!("http.extraHeader=Authorization: Bearer {TOKEN}")]);
        }
        let out = c.args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// What `branch` holds in roll code: its commit's subject and parents, and `index.html`,
    /// `new.txt`, `staged.txt` and whether `secret.env` is there. `None`: no such branch.
    fn pushed(&self, branch: &str) -> Option<(String, String, String, String, bool)> {
        let dir = tempfile::tempdir_in(self._home.path()).unwrap();
        let url = format!("{}/git/acme/web.git", self.api);
        if self.git(dir.path(), true, &["ls-remote", &url, &format!("refs/heads/{branch}")]).is_empty() {
            return None;
        }
        self.git(dir.path(), true, &["clone", "-q", "--branch", branch, &url, "c"]);
        let c = dir.path().join("c");
        let read = |f: &str| std::fs::read_to_string(c.join(f)).unwrap_or_default();
        Some((self.git(&c, false, &["log", "-1", "--format=%s %P"]), read("index.html"), read("new.txt"), read("staged.txt"), c.join("secret.env").exists()))
    }
}

#[test]
fn up_previews_the_working_tree_and_down_removes_it() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true"]);
    // A checkout of roll's repo, on a branch, with changes nobody committed: an edit, a new file,
    // something staged, and a file .gitignore leaves out.
    let url = format!("{}/git/acme/web.git", s.api);
    s.git(s._home.path(), true, &["clone", "-q", &url, "work"]);
    let work = s._home.path().join("work");
    s.git(&work, false, &["switch", "-q", "-c", "feat/x"]);
    std::fs::write(work.join("index.html"), "changed").unwrap();
    std::fs::write(work.join("staged.txt"), "staged").unwrap();
    s.git(&work, false, &["add", "staged.txt"]);
    std::fs::write(work.join("new.txt"), "new").unwrap();
    std::fs::write(work.join(".gitignore"), "secret.env\n").unwrap();
    std::fs::write(work.join("secret.env"), "KEY=1").unwrap();
    // A hook that would see the push's environment (husky's way: core.hooksPath).
    let hooks = s._home.path().join("hooks");
    let hooked = s._home.path().join("hook-ran");
    std::fs::create_dir(&hooks).unwrap();
    std::fs::write(hooks.join("pre-push"), format!("#!/bin/sh\nenv > '{}'\n", hooked.display())).unwrap();
    std::fs::set_permissions(hooks.join("pre-push"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    s.git(&work, false, &["config", "core.hooksPath", hooks.to_str().unwrap()]);

    // An untracked file over 50 MB isn't pushed without --force.
    std::fs::File::create(work.join("dump.sql")).unwrap().set_len(51 << 20).unwrap();
    let (ok, _, err) = s.roll_in(&work, &["up", "--no-wait"]);
    assert!(!ok && err.contains("dump.sql") && err.contains("--force"), "{err}");
    std::fs::remove_file(work.join("dump.sql")).unwrap();
    // Nor one named like a secret (`.env.local`), whatever its size.
    std::fs::write(work.join(".env.local"), "STRIPE_KEY=sk_live_1").unwrap();
    let (ok, _, err) = s.roll_in(&work, &["up", "--no-wait"]);
    assert!(!ok && err.contains(".env.local") && err.contains("named like a secret") && err.contains("--force"), "{err}");
    std::fs::remove_file(work.join(".env.local")).unwrap();
    // A config that rewrites roll's URL to another host: refused, and that host gets nothing.
    let other = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let other_url = format!("http://{}/", other.local_addr().unwrap());
    let heard = Arc::new(std::sync::Mutex::new(String::new()));
    let ear = heard.clone();
    std::thread::spawn(move || {
        for c in other.incoming().flatten() {
            let mut c = c;
            let mut buf = [0u8; 4096];
            let n = std::io::Read::read(&mut c, &mut buf).unwrap_or(0);
            ear.lock().unwrap().push_str(&String::from_utf8_lossy(&buf[..n]));
            let _ = std::io::Write::write_all(&mut c, b"HTTP/1.1 500 Nope\r\nContent-Length: 0\r\n\r\n");
        }
    });
    let rewrite = format!("url.{other_url}.insteadOf");
    s.git(&work, false, &["config", &rewrite, &format!("{}/", s.api)]);
    let (ok, _, err) = s.roll_in(&work, &["up", "--no-wait"]);
    assert!(!ok && err.contains("insteadof"), "{err}");
    assert!(!heard.lock().unwrap().to_ascii_lowercase().contains("authorization"), "{}", heard.lock().unwrap());
    s.git(&work, false, &["config", "--unset", &rewrite]);
    let mine = |s: &Server| [&["rev-parse", "HEAD"][..], &["ls-files", "--stage"], &["status", "--porcelain"], &["for-each-ref"], &["config", "--list", "--local"]].map(|a| s.git(&work, false, a));
    let before = mine(&s);
    let head = before[0].clone();

    let up = |s: &Server| {
        let (ok, out, err) = s.roll_in(&work, &["--json", "up", "--no-wait"]);
        assert!(ok, "roll preview up:\n{out}\n{err}");
        (serde_json::from_str::<Value>(&out).unwrap(), err)
    };
    let (p, err) = up(&s);
    // The untracked files it adds are listed; what .gitignore leaves out isn't one.
    assert!(err.contains("adding 2 untracked files") && err.contains("new.txt") && !err.contains("secret.env"), "{err}");
    let id = p["id"].as_str().unwrap().to_string();
    assert_eq!((p["branch"].as_str(), p["repo"].as_str()), (Some("preview/ana/feat-x"), Some("acme/web")), "{p}");
    let (log, index, new, staged, secret) = s.pushed("preview/ana/feat-x").expect("the branch");
    assert_eq!((log, index.as_str(), new.as_str(), staged.as_str(), secret), (format!("roll preview up {head}"), "changed", "new", "staged", false));
    // Nothing of the user's moved: HEAD, the index, refs, files, config (no credential written).
    assert_eq!(mine(&s), before);
    assert!(!hooked.exists(), "no hook runs with the credential in its environment");

    // Again, after another edit: the same preview, its branch moved (forced: both are on HEAD).
    std::fs::write(work.join("index.html"), "again").unwrap();
    let (again, _) = up(&s);
    assert_eq!(again["id"].as_str(), Some(id.as_str()));
    assert_eq!(s.pushed("preview/ana/feat-x").unwrap().1, "again");

    let (ok, out, err) = s.roll_in(&work, &["--json", "down"]);
    assert!(ok, "roll preview down:\n{out}\n{err}");
    assert_eq!(s.json(&["show", &id])["desired"], "deleted");
    assert!(s.pushed("preview/ana/feat-x").is_none(), "the branch is gone");
    assert_eq!(s.git(&work, false, &["rev-parse", "HEAD"]), head);
}

/// `roll preview masks` lists a project's mask suggestions (none here: its canvas holds only a
/// repo), and `--apply` with none changes nothing.
#[test]
fn mask_suggestions_from_the_cli() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true"]);
    assert!(s.ok(&["masks", "shop"]).contains("nothing unmasked looks like personal data"));
    s.ok(&["masks", "shop", "--apply"]);
    assert_eq!(s.json(&["masks", "shop"])["suggestions"].as_array().map(Vec::len), Some(0));
}

/// `roll preview subset --estimate` prints each table's rows kept under the saved rules (the
/// default share here) or `--rules`' draft (orders by a `where`, their items with them), the
/// total against the cap and the warnings; a table the parent doesn't have is refused.
#[test]
fn a_subset_estimated_from_the_cli() {
    let s = server();
    let saved = s.json(&["subset", "shop", "prj_db", "--estimate"]);
    let items = saved["tables"].as_array().unwrap().iter().find(|t| t["table"] == "public.items").cloned().unwrap_or_default();
    assert_eq!((items["kept"].as_u64(), items["rule"].as_str(), saved["max_rows"].as_u64()), (Some(6_000), Some("10%"), Some(10_000_000)), "{saved}");
    let draft = r#"{"tables":{"public.orders":"where placed > now() - interval '30 days'"},"children":{"public.items":["public.orders"]}}"#;
    let (ok, out, err) = s.roll(&["subset", "shop", "postgres:prj_db", "--estimate", "--rules", draft]);
    assert!(ok, "{out}\n{err}");
    let items = out.lines().find(|l| l.starts_with("public.items")).unwrap_or_else(|| panic!("{out}"));
    assert!(items.contains("60000") && items.contains("6000") && items.contains("children"), "{out}");
    assert!(out.contains("about 8000 rows in all, 0.1% of the 10000000-row cap"), "{out}");
    assert!(err.contains("public.items has no index on (order_id)"), "{err}");
    let (ok, _, err) = s.roll(&["subset", "shop", "prj_db", "--estimate", "--rules", r#"{"tables":{"public.nope":"all"}}"#]);
    assert!(!ok && err.contains("public.nope, which isn't a table of the parent's"), "{err}");
}

/// `roll preview errors` answers a preview's grouped errors (none here: nothing runs in this
/// harness), and a preview that isn't one is an error.
#[test]
fn errors_from_the_cli() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true"]);
    let created = s.json(&["create", "--project", "shop", "--repo", "acme/web", "--branch", "main"]);
    let id = created["id"].as_str().unwrap();
    assert!(s.ok(&["errors", id]).contains("no errors in the last 60 minutes"));
    assert_eq!(s.json(&["errors", id, "--minutes", "1440"])["groups"].as_array().map(Vec::len), Some(0));
    assert!(!s.roll(&["errors", "pv_nope"]).0);
}

/// `roll preview hooks` makes a deploy hook (its URL printed once), lists it without its
/// secret and deletes it; `roll preview metrics` answers a preview's running services (none
/// here: the reconciler doesn't run).
#[test]
fn deploy_hooks_and_metrics_from_the_cli() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true"]);
    let url = s.ok(&["hooks", "shop", "--add", "CMS", "--branches", "feat/*"]);
    assert!(url.trim().contains("/v1/previews/hooks/rlb_"), "{url}");
    let hooks = s.json(&["hooks", "shop"]);
    let hook = &hooks["hooks"][0];
    assert_eq!((hook["name"].as_str(), hook["branches"][0].as_str()), (Some("CMS"), Some("feat/*")));
    assert!(!hooks.to_string().contains("rlb_"), "never the secret again");
    s.ok(&["hooks", "shop", "--rm", hook["id"].as_str().unwrap()]);
    assert_eq!(s.json(&["hooks", "shop"])["hooks"].as_array().map(Vec::len), Some(0));
    let created = s.json(&["create", "--project", "shop", "--repo", "acme/web", "--branch", "main"]);
    let id = created["id"].as_str().unwrap();
    assert!(s.ok(&["metrics", id]).contains("no service is running"));
}

/// `roll preview notes` leaves a note on a branch's preview (kept by the preview: it previews no
/// change) and answers it from stdin; both are listed, the reply under its note.
#[test]
fn notes_posted_and_answered_from_the_cli() {
    let s = server();
    s.ok(&["settings", "shop", "--set", "enabled=true"]);
    let created = s.json(&["create", "--project", "shop", "--repo", "acme/web", "--branch", "main"]);
    let id = created["id"].as_str().unwrap();
    let note = s.json(&["notes", id, "--post", "The pay button is cut off", "--page", "/checkout"]);
    let note = note["id"].as_str().expect("the note's id");
    let (ok, out, err) = s.roll_stdin(&["notes", id, "--reply", note, "-"], "Fixed on the next push\n");
    assert!(ok && out.contains(&format!("replied to {note}")), "{out}\n{err}");

    let listed = s.json(&["notes", id]);
    let n = &listed["notes"][0];
    assert_eq!((n["id"].as_str(), n["path"].as_str(), n["note"].as_str(), n["by"].as_str()), (Some(note), Some("/checkout"), Some("The pay button is cut off"), Some("ana")), "{listed}");
    assert_eq!(n["replies"][0]["note"], "Fixed on the next push", "{listed}");
    let text = s.ok(&["notes", id]);
    assert!(text.contains("/checkout  by ana: The pay button is cut off") && text.contains("↳ ana: Fixed on the next push"), "{text}");
}
