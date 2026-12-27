//! `roll token …` and `roll mcp …`, the real binary against rolld's gate and `/v1/access` in
//! process (docs/permissions.md): a token made from a preset works as `ROLL_TOKEN` within its
//! rules, a request it may only ask for waits for `roll mcp approve` (saying where, and asking
//! again once the gate's hold ends), and revoking it ends it.

use serde_json::{Value, json};
use std::process::{Command, Output};
use std::sync::Arc;

const OPERATOR: &str = "operator-token-0123456789abcdef-0123";

async fn serve() -> (String, tempfile::TempDir) {
    let (api, dir, _) = serve_access().await;
    (api, dir)
}

/// [`serve`], with roll-access itself (its audit chain is signed by its sweeper, run by hand).
async fn serve_access() -> (String, tempfile::TempDir, Arc<roll_access::Access>) {
    let dir = tempfile::tempdir().unwrap();
    let ws = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
    let workspace = Arc::new(roll_workspace::Workspace::new(ws).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    let config = roll_access::Config { locked: true, approval_wait: std::time::Duration::from_secs(2), api_url: api.clone(), device_interval: std::time::Duration::from_secs(1), audit_key: roll_access::audit_chain::AuditKey::new(OPERATOR), ..Default::default() };
    let access = roll_access::Access::open(&code_sql::Target::Sqlite(dir.path().join("access.db")), Default::default(), config, Default::default()).unwrap();
    let gate = roll_auth::Gate::new(Some(roll_auth::AdminToken::new(OPERATOR).unwrap()), Vec::new());
    gate.set_authorizer(Arc::new(roll_access::evaluate::Evaluator(access.clone())));
    // A stand-in for Postgres's routes.
    let postgres = axum::Router::new()
        .route("/v1/projects", axum::routing::get(|| async { axum::Json(json!([{ "id": "prj_a", "name": "shop" }])) }))
        .route("/v1/projects/{id}", axum::routing::delete(|| async { axum::http::StatusCode::NO_CONTENT }))
        // SQL: says whether it ran read-only.
        .route("/v1/endpoints/{id}/query", axum::routing::post(|axum::Json(b): axum::Json<Value>| async move { axum::Json(json!({ "read_only": b["read_only"] == true, "results": [], "took_ms": 1 })) }));
    let router = postgres
        .merge(roll_workspace::router(workspace))
        .merge(roll_access::api::router(access.clone()))
        .layer(axum::middleware::from_fn_with_state(gate, roll_auth::check))
        // Discovery, registration, token and revocation sit in front of the gate, as in rolld.
        .merge(roll_access::oauth::public_router(access.clone()))
        .merge(agent_sign_up(api.clone()));
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (api, dir, access)
}

/// A stand-in for accounts' `/v1/accounts/agent/…`: the code is 123456, `old@` has an account, and
/// `eve@` waits for the beta. The right code allows the device as rolld does.
fn agent_sign_up(api: String) -> axum::Router {
    use axum::http::StatusCode;
    let start = |axum::Json(b): axum::Json<Value>| async move {
        (StatusCode::ACCEPTED, axum::Json(json!({ "challenge": format!("{} {}", b["email"].as_str().unwrap(), b["user_code"].as_str().unwrap()) })))
    };
    let verify = move |axum::Json(b): axum::Json<Value>| {
        let api = api.clone();
        async move {
            let refuse = |status, code: &str| (status, axum::Json(json!({ "error": code, "code": code })));
            let (email, device) = b["challenge"].as_str().unwrap().split_once(' ').unwrap();
            if b["code"] != "123456" || email.starts_with("old@") {
                return refuse(StatusCode::BAD_REQUEST, "bad_code");
            }
            if email.starts_with("eve@") {
                return refuse(StatusCode::FORBIDDEN, "beta_requested");
            }
            allow_device(&api, device).await;
            (StatusCode::OK, axum::Json(json!({ "status": "connected" })))
        }
    };
    axum::Router::new().route("/v1/accounts/agent/start", axum::routing::post(start)).route("/v1/accounts/agent/verify", axum::routing::post(verify))
}

/// Someone lets the device waiting on `code` read Postgres.
async fn allow_device(api: &str, code: &str) {
    let allow = json!({ "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let r = reqwest::Client::new().post(format!("{api}/v1/access/oauth/devices/{code}")).bearer_auth(OPERATOR).json(&allow).send().await.unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
}

fn roll(api: &str, token: &str, args: &[&str]) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
    c.env_clear().env("PATH", std::env::var("PATH").unwrap_or_default()).env("ROLL_API_URL", api).env("ROLL_ADMIN_TOKEN", OPERATOR);
    if !token.is_empty() {
        c.env("ROLL_TOKEN", token);
    }
    c.args(args).output().unwrap()
}

fn json_of(o: &Output) -> Value {
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_token_from_the_cli_is_held_to_its_rules() {
    let (api, _dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--allow", "read", "--ask", "delete", "--expires", "7d"]));
    let token = made["token"].as_str().unwrap().to_string();
    let id = made["grant"]["id"].as_str().unwrap().to_string();
    // Listed by what it's for: a rule on postgres, but not naming one database.
    let ids = |args: &[&str]| json_of(&roll(&api, "", args))["tokens"].as_array().unwrap().iter().map(|g| g["id"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(ids(&["--json", "token", "list", "--product", "postgres"]), vec![id.clone()]);
    assert!(ids(&["--json", "token", "list", "--product", "postgres", "--resource", "prj_a"]).is_empty());
    // Who can delete prj_a: the operator, and this token once a person approves.
    let who = json_of(&roll(&api, "", &["--json", "token", "who-can", "postgres", "prj_a", "delete"]));
    let lines: Vec<(String, String)> = who["lines"].as_array().unwrap().iter().map(|l| (l["id"].as_str().unwrap().to_string(), l["outcome"].as_str().unwrap().to_string())).collect();
    assert_eq!(lines, vec![("operator".to_string(), "allow".to_string()), (id.clone(), "ask".to_string())]);

    // ROLL_TOKEN wins over ROLL_ADMIN_TOKEN: the scoped token is what's used.
    let me = json_of(&roll(&api, &token, &["--json", "token", "whoami"]));
    assert_eq!(me["grant"]["id"], id.as_str());
    assert!(roll(&api, &token, &["db", "list"]).status.success());
    let refused = roll(&api, &token, &["token", "list"]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("can't"), "{refused:?}");

    // An ask waits for `roll mcp approve`, then runs: the gate's hold ends first, so the CLI says
    // where to approve it and sends it again with its approval.
    let api2 = api.clone();
    let token2 = token.clone();
    let delete = std::thread::spawn(move || roll(&api2, &token2, &["db", "delete", "prj_a"]));
    let mut approval = None;
    for _ in 0..100 {
        let pending = json_of(&roll(&api, "", &["--json", "mcp", "approvals"]));
        if let Some(a) = pending.as_array().and_then(|l| l.first()) {
            approval = Some(a["id"].as_str().unwrap().to_string());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let approval = approval.expect("an approval");
    std::thread::sleep(std::time::Duration::from_millis(2500));
    // What runs is printed before the yes.
    let approved = roll(&api, "", &["mcp", "approve", &approval]);
    let said = String::from_utf8_lossy(&approved.stdout);
    assert!(approved.status.success() && said.find("DELETE /v1/projects/prj_a\n  ").is_some_and(|at| said.find("\napproved: ").is_some_and(|yes| at < yes)) && said.contains("it sends nothing"), "{approved:?}");
    let deleted = delete.join().unwrap();
    let said = String::from_utf8_lossy(&deleted.stderr);
    assert!(deleted.status.success() && said.contains(&format!("approve it ({approval})")) && said.contains("/dashboard/access/approvals?id="), "{deleted:?}");

    // Tightened to what it used: read as before (a list names no project), delete only on prj_a,
    // still asking.
    std::thread::sleep(std::time::Duration::from_millis(200));
    // The proposal says so first: it's narrower than its rules.
    let proposal = json_of(&roll(&api, "", &["--json", "token", "tighten", &id]));
    assert_eq!(proposal["narrower"], true, "{proposal}");
    // The checkup answers its tokens with when its stored findings (narrower ones) were worked out.
    let check = json_of(&roll(&api, "", &["--json", "token", "checkup"]));
    assert!(check["tokens"].is_array() && check.get("computed_at").is_some(), "{check}");
    let tight = json_of(&roll(&api, "", &["--json", "token", "tighten", &id, "--apply"]));
    let rules = &tight["rules"];
    assert_eq!(rules, &json!([
        { "product": "postgres", "resources": "*", "actions": { "read": "allow" } },
        { "product": "postgres", "resources": [{ "id": "prj_a" }], "actions": { "delete": "ask" } },
    ]), "{tight}");

    // It asks for more for a while (`roll token request --wait`), a person approves, and it may:
    // the delete it had to ask about each time runs without asking.
    let (api2, token2) = (api.clone(), token.clone());
    let asking = std::thread::spawn(move || roll(&api2, &token2, &["token", "request", "--product", "postgres", "--allow", "delete", "--resource", "prj_a", "--for", "15m", "--reason", "drop the copy", "--wait"]));
    let mut asked = None;
    for _ in 0..100 {
        let pending = json_of(&roll(&api, "", &["--json", "mcp", "approvals"]));
        if let Some(a) = pending.as_array().and_then(|l| l.iter().find(|a| a["method"] == "GRANT")) {
            asked = Some(a["id"].as_str().unwrap().to_string());
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(roll(&api, "", &["mcp", "approve", &asked.expect("an access request")]).status.success());
    let out = asking.join().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("approved"), "{out:?}");
    let started = std::time::Instant::now();
    let del = roll(&api, &token, &["db", "delete", "prj_a"]);
    assert!(del.status.success() && started.elapsed() < std::time::Duration::from_secs(10), "{del:?}");

    // Narrowed for a sub-agent (`roll token narrow`): the child alone on stdout, held to its
    // rules, and ended by its parent's revoke below.
    let narrowed = roll(&api, &token, &["token", "narrow", "--rules", r#"[{"product":"postgres","resources":"*","actions":{"read":"allow"}}]"#, "--minutes", "5"]);
    let child = String::from_utf8(narrowed.stdout.clone()).unwrap().trim_end().to_string();
    assert!(narrowed.status.success() && child.starts_with("rlt_") && !child.contains('\n'), "{narrowed:?}");
    assert!(roll(&api, &child, &["db", "list"]).status.success());

    // Revoked: the next command fails, its child's too.
    assert!(roll(&api, "", &["token", "revoke", &id]).status.success());
    assert!(!roll(&api, &token, &["db", "list"]).status.success());
    assert!(!roll(&api, &child, &["db", "list"]).status.success());
    let audit = json_of(&roll(&api, "", &["--json", "mcp", "audit", "--token", &id]));
    // And as CSV, for a spreadsheet: a header, then a row an event.
    let csv = String::from_utf8(roll(&api, "", &["mcp", "audit", "--token", &id, "--format", "csv"]).stdout).unwrap();
    assert!(csv.starts_with("at,token,token_name,") && csv.lines().count() > 1, "{csv}");
    assert!(audit.as_array().unwrap().iter().any(|e| e["decision"] == "ask"), "{audit}");
}

/// `roll mcp approve` prints everything a request sends, a secret as `[redacted]`, and refuses one
/// roll kept only a part of, with the page that decides it: `--yes` too.
#[tokio::test(flavor = "multi_thread")]
async fn approving_prints_the_whole_request_first() {
    let (api, _dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--ask", "read,write", "--expires", "7d"]));
    let ask = async |body: Value| {
        let sent = reqwest::Client::new().post(format!("{api}/v1/endpoints/ep_1/query")).bearer_auth(made["token"].as_str().unwrap()).header("roll-callback", "https://a.test/done").json(&body).send();
        assert!(!sent.await.unwrap().status().is_success());
        let waits = json_of(&roll(&api, "", &["--json", "mcp", "approvals"]));
        waits[0]["id"].as_str().unwrap().to_string()
    };
    let id = ask(json!({ "sql": "drop table a", "password": "hunter2", "note": "a\u{202e}b\nc" })).await;
    let done = roll(&api, "", &["mcp", "approve", &id]);
    let said = String::from_utf8_lossy(&done.stdout);
    assert!(done.status.success() && said.contains("POST /v1/endpoints/ep_1/query\n"), "{done:?}");
    for line in [r#""sql": "drop table a""#, r#""password": "[redacted]""#, r#""note": "a\u202eb\nc""#, "\n  sent with roll-callback: https://a.test/done\n"] {
        assert!(said.contains(line), "{line}: {done:?}");
    }
    // What pushes the rest off the screen is said, and what a long one does stands under it too.
    let id = ask(json!({ "sql": format!("select 1;{}drop table a", " ".repeat(5000)), "rows": (0..30).collect::<Vec<_>>() })).await;
    let done = roll(&api, "", &["mcp", "approve", &id]);
    let said = String::from_utf8_lossy(&done.stdout);
    assert!(done.status.success() && said.contains("select 1;[5000 spaces]drop table a") && said.matches("POST /v1/endpoints/ep_1/query\n").count() == 2, "{done:?}");
    let id = ask(json!({ "sql": "drop table b", "note": "x".repeat(5000) })).await;
    for more in [&[][..], &["--yes"]] {
        let refused = roll(&api, "", &[&["mcp", "approve", &id][..], more].concat());
        let (out, why) = (String::from_utf8_lossy(&refused.stdout), String::from_utf8_lossy(&refused.stderr));
        assert!(!refused.status.success() && out.contains("drop table b") && why.contains(&format!("/dashboard/access/approvals?id={id}")), "{refused:?}");
    }
    assert_eq!(json_of(&roll(&api, "", &["--json", "mcp", "approvals"]))[0]["id"], id.as_str(), "it still waits");
}

/// A token that may only read runs SQL with `roll db sql --read-only` (never switched on by
/// itself): without it the gate's refusal names `--read-only` and offers no write. Its requests
/// are read back by time range (`roll mcp audit --since`/`--before`).
#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_token_runs_sql_read_only() {
    let (api, _dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "reader", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    let (token, id) = (made["token"].as_str().unwrap(), made["grant"]["id"].as_str().unwrap());
    let refused = roll(&api, token, &["db", "sql", "ep_a", "select 1"]);
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success() && said.contains("--read-only") && !said.contains("/dashboard/access/tokens/"), "{said}");
    assert_eq!(json_of(&roll(&api, token, &["--json", "db", "sql", "--read-only", "ep_a", "select 1"]))["read_only"], true);
    let rows = |range: &[&str]| {
        let mut args = vec!["--json", "mcp", "audit", "--token", id];
        args.extend_from_slice(range);
        json_of(&roll(&api, "", &args)).as_array().unwrap().len()
    };
    let mut all = 0;
    for _ in 0..50 {
        all = rows(&["--since", "2020-01-01"]);
        if all >= 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(all >= 2, "its refused and its read-only SQL: {all}");
    assert_eq!((rows(&["--before", "2020-01-01"]), rows(&["--since", "2999-01-01T00:00:00Z"])), (0, 0));
}

/// `roll mcp audit verify` walks the audit log's chain and checks roll's digests: it holds as
/// written, an export whose last rows no digest signs yet fails unless `--allow-unsigned-tail`
/// (the file alone can't vouch for them), and an export with one row changed fails, naming it.
#[tokio::test(flavor = "multi_thread")]
async fn roll_mcp_audit_verify_checks_the_chain() {
    let (api, dir, access) = serve_access().await;
    for name in ["a", "b"] {
        json_of(&roll(&api, "", &["--json", "token", "create", name, "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    }
    // Each change's row is written just after its answer.
    for _ in 0..50 {
        if access.store.audit_log(&Default::default()).unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(access.store.flush_audit(std::time::Duration::from_secs(5)));
    assert!(access.store.sweep_audit_chain(90, 90).unwrap(), "a first digest");
    let (export, keys) = (dir.path().join("audit.jsonl"), dir.path().join("keys.json"));
    let ok = roll(&api, "", &["mcp", "audit", "verify", "--save", export.to_str().unwrap()]);
    assert!(ok.status.success(), "{}{}", String::from_utf8_lossy(&ok.stdout), String::from_utf8_lossy(&ok.stderr));
    std::fs::write(&keys, roll(&api, "", &["--json", "mcp", "audit", "digests"]).stdout).unwrap();
    let verify = |file: &std::path::Path, more: &[&str]| {
        let mut args = vec!["mcp", "audit", "verify", "--file", file.to_str().unwrap(), "--jwks", keys.to_str().unwrap()];
        args.extend_from_slice(more);
        roll(&api, "", &args)
    };
    // A row after the last digest: chained, but the file alone can't vouch for it.
    json_of(&roll(&api, "", &["--json", "token", "create", "late", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    assert!(access.store.flush_audit(std::time::Duration::from_secs(5)));
    let tail = dir.path().join("tail.jsonl");
    assert!(roll(&api, "", &["mcp", "audit", "verify", "--save", tail.to_str().unwrap()]).status.success());
    let unsigned = verify(&tail, &[]);
    let err = String::from_utf8_lossy(&unsigned.stderr);
    assert!(!unsigned.status.success() && err.contains("aren't signed by a digest yet"), "{err}");
    assert!(verify(&tail, &["--allow-unsigned-tail"]).status.success());
    let text = std::fs::read_to_string(&export).unwrap();
    assert!(text.contains("\"seq\":3") && text.contains("\"digest\":"), "{text}");
    std::fs::write(&export, text.replacen("\"grant_name\":\"b\"", "\"grant_name\":\"c\"", 1)).unwrap();
    let bad = roll(&api, "", &["mcp", "audit", "verify", "--file", export.to_str().unwrap(), "--jwks", keys.to_str().unwrap()]);
    let err = String::from_utf8_lossy(&bad.stderr);
    assert!(!bad.status.success() && err.contains("edited") && err.contains("doesn't match its hash"), "{err}");
}

/// `roll token test <file>` runs a file of assertions through the evaluator: a token by its id,
/// the credential itself (`self`) and rules nobody made yet (`tokens:`) are each decided as the
/// gate would, a file that holds passes, and one test that doesn't exits non-zero saying what
/// roll decided instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_of_access_tests_passes_or_fails_the_run() {
    let (api, dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--allow", "read", "--ask", "delete", "--expires", "7d"]));
    let (token, id) = (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string());
    let file = |name: &str, tests: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("tokens:\n  reader:\n    rules:\n      - product: postgres\n        resources: \"*\"\n        actions: {{ read: allow }}\ntests:\n{tests}")).unwrap();
        path.to_str().unwrap().to_string()
    };
    let holds = file(
        "holds.yaml",
        &format!("  - {{ name: the agent lists databases, token: {id}, method: GET, path: /v1/projects, expect: allow }}\n  - {{ token: {id}, method: DELETE, path: /v1/projects/prj_a, expect: ask }}\n  - {{ token: reader, method: DELETE, path: /v1/projects/prj_a, expect: deny }}\n"),
    );
    let out = roll(&api, "", &["token", "test", &holds]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("3 passed, 0 failed") && said.contains("DELETE /v1/projects/{id}"), "{out:?}");

    // As the token itself: its own decision holds, and rules within its own that don't allow a
    // delete fail the test that expects one, with roll's decision and the route it matched.
    let fails = file("fails.yaml", "  - { token: self, method: GET, path: /v1/projects, expect: allow }\n  - { token: reader, method: DELETE, path: /v1/projects/prj_a, expect: allow }\n");
    let out = roll(&api, &token, &["--json", "token", "test", &fails]);
    let got: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"));
    assert!(!out.status.success(), "{out:?}");
    assert_eq!((got["passed"].as_u64(), got["failed"].as_u64()), (Some(1), Some(1)), "{got}");
    assert_eq!((got["tests"][0]["pass"].as_bool(), got["tests"][1]["pass"].as_bool()), (Some(true), Some(false)), "{got}");
    assert_eq!((got["tests"][1]["decision"].as_str(), got["tests"][1]["route"].as_str()), (Some("deny"), Some("DELETE /v1/projects/{id}")), "{got}");
}

/// `roll token client` makes machine clients: one with a secret trades it at the token endpoint
/// for a token held to its rules, one given an openssl PEM signs with its key, and revoking the
/// first ends its token at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_client_from_the_cli_trades_its_secret_for_a_token_held_to_its_rules() {
    const ED25519_PUB: &str = "-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA5rj3iN7HTU2KOZ5TXM2Zyw8+3iISgidPeqHONeMvZQM=\n-----END PUBLIC KEY-----\n";
    let (api, dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "client", "create", "nightly", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    let (client_id, secret) = (made["client_id"].as_str().unwrap(), made["client_secret"].as_str().unwrap());
    let form = [("grant_type", "client_credentials"), ("client_id", client_id), ("client_secret", secret)];
    let body = form.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect::<Vec<_>>().join("&");
    let answer: Value = reqwest::Client::new().post(made["token_endpoint"].as_str().unwrap()).header("content-type", "application/x-www-form-urlencoded").body(body).send().await.unwrap().json().await.unwrap();
    let token = answer["access_token"].as_str().unwrap_or_else(|| panic!("{answer}")).to_string();
    assert!(roll(&api, &token, &["db", "list"]).status.success());
    assert!(!roll(&api, &token, &["db", "delete", "prj_a"]).status.success());

    let key = dir.path().join("ci.pub.pem");
    std::fs::write(&key, ED25519_PUB).unwrap();
    let signed = json_of(&roll(&api, "", &["--json", "token", "client", "create", "deploy", "--preset", "read-only", "--public-key", key.to_str().unwrap()]));
    assert!(signed.get("client_secret").is_none(), "{signed}");
    let list = json_of(&roll(&api, "", &["--json", "token", "client", "list"]));
    let by_key: Vec<(&str, bool)> = list.as_array().unwrap().iter().map(|c| (c["client_id"].as_str().unwrap(), c["signs_with_key"] == true)).collect();
    assert_eq!(by_key, vec![(signed["client_id"].as_str().unwrap(), true), (client_id, false)]);

    assert!(roll(&api, "", &["token", "client", "revoke", client_id]).status.success());
    assert!(!roll(&api, &token, &["db", "list"]).status.success());

    // GitHub Actions as the credential: the step to paste, and the one repository and ref trusted.
    let made = roll(&api, "", &["token", "client", "create", "ci", "--preset", "read-only", "--github", "acme/web", "--ref", "refs/heads/main"]);
    let step = String::from_utf8_lossy(&made.stdout);
    assert!(made.status.success() && step.contains("grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer") && step.contains("::add-mask::"), "{step}");
    let list = json_of(&roll(&api, "", &["--json", "token", "client", "list"]));
    assert_eq!(list[0]["trusts"]["subject"], "repo:acme/web:ref:refs/heads/main");
    let words = String::from_utf8_lossy(&roll(&api, "", &["token", "client", "list"]).stdout).to_string();
    assert!(words.contains("trusts token.actions.githubusercontent.com: repo:acme/web:ref:refs/heads/main  (never signed in)"), "{words}");
    assert!(!roll(&api, "", &["token", "client", "create", "x", "--preset", "read-only", "--github", "acme"]).status.success(), "owner/repo");
    let lab = roll(&api, "", &["token", "client", "create", "lab", "--preset", "read-only", "--gitlab", "acme/platform/api", "--ref", "main"]);
    assert!(lab.status.success() && String::from_utf8_lossy(&lab.stdout).contains("id_tokens:"), "{lab:?}");
    let list = json_of(&roll(&api, "", &["--json", "token", "client", "list"]));
    assert_eq!(list[0]["trusts"]["subject"], "project_path:acme/platform/api:ref_type:branch:ref:main");
    // Any CI system's: an issuer, a subject, claims; a shared issuer still names one tenant.
    let bk = roll(&api, "", &["--json", "token", "client", "create", "bk", "--preset", "read-only", "--issuer", "https://agent.buildkite.com", "--subject", "organization:acme:pipeline:deploy:*", "--claim", "build_branch=main"]);
    assert!(bk.status.success(), "{bk:?}");
    let list = json_of(&roll(&api, "", &["--json", "token", "client", "list"]));
    assert_eq!((list[0]["trusts"]["subject"].as_str(), list[0]["trusts"]["claims"]["build_branch"].as_str()), (Some("organization:acme:pipeline:deploy:*"), Some("main")));
    assert!(!roll(&api, "", &["token", "client", "create", "x", "--preset", "read-only", "--issuer", "https://agent.buildkite.com", "--subject", "*"]).status.success(), "a shared issuer names one tenant");
    // A client on a secret moves to CI's own identity, keeping its id (the checkup's fix).
    let moving = json_of(&roll(&api, "", &["--json", "token", "client", "create", "moving", "--preset", "read-only"]));
    let mid = moving["client_id"].as_str().unwrap();
    assert!(roll(&api, "", &["token", "client", "rotate", mid, "--github", "acme/api", "--environment", "production"]).status.success());
    let list = json_of(&roll(&api, "", &["--json", "token", "client", "list"]));
    let moved = list.as_array().unwrap().iter().find(|c| c["client_id"] == mid).unwrap();
    assert_eq!((moved["trusts"]["subject"].as_str(), moved["signs_with_key"].as_bool()), (Some("repo:acme/api:environment:production"), Some(false)), "{moved}");
}

/// `roll login` signs a person's CLI in through the browser: as roll's own client, the consent
/// screen's answer comes back to its loopback port, commands with no token set use the login
/// (within what was allowed), and `roll logout` revokes the connection. With no browser here
/// (`--no-browser`, SSH) it signs in with a code entered on roll instead (RFC 8628).
#[tokio::test(flavor = "multi_thread")]
async fn roll_login_signs_the_cli_in_through_the_browser() {
    use std::io::BufRead;
    let (api, _dir) = serve().await;
    let home = tempfile::tempdir().unwrap();
    let bare = |args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_roll"));
        c.env_clear().env("PATH", std::env::var("PATH").unwrap_or_default()).env("ROLL_API_URL", &api).env("XDG_CONFIG_HOME", home.path()).args(args);
        c
    };
    // A browser that opened, as far as the CLI can tell (`$BROWSER`, as gh reads it).
    let mut login = bare(&["login"]).env("BROWSER", "true").stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut lines = std::io::BufReader::new(login.stderr.take().unwrap()).lines();
    let address = lines.by_ref().map_while(Result::ok).find_map(|l| l.trim().contains("code_challenge=").then(|| l.trim().to_string())).expect("the address to open");
    let asked = url::Url::parse(&address).unwrap();
    let q = |k: &str| asked.query_pairs().find(|(n, _)| n == k).map(|(_, v)| v.into_owned()).unwrap();

    // The consent screen: the operator lets it read Postgres, nothing else.
    let http = reqwest::Client::new();
    let consent = json!({ "client_id": q("client_id"), "redirect_uri": q("redirect_uri"), "code_challenge": q("code_challenge"), "code_challenge_method": "S256", "state": q("state"),
        "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let answer: Value = http.post(format!("{api}/v1/access/oauth/authorize")).bearer_auth(OPERATOR).json(&consent).send().await.unwrap().json().await.unwrap();
    // The browser follows the redirect back to the CLI.
    let back = http.get(answer["redirect"].as_str().unwrap()).send().await.unwrap();
    assert!(back.status().is_success());
    let out = tokio::task::spawn_blocking(move || login.wait_with_output()).await.unwrap().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("Signed in"), "{out:?}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(home.path().join("roll/logins.json")).unwrap().permissions().mode() & 0o777, 0o600);
    // Its tokens are bound to a key of its own (DPoP, RFC 9449), kept with them: the access token
    // alone, as a bearer token, opens nothing.
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(home.path().join("roll/logins.json")).unwrap()).unwrap();
    assert!(kept[&api]["dpop_key"].is_string(), "{kept}");
    let alone = http.get(format!("{api}/v1/projects")).bearer_auth(kept[&api]["access_token"].as_str().unwrap()).send().await.unwrap();
    assert_eq!(alone.status(), 401);

    // No token set: commands use the login, within its rules, and whoami says it's the login's
    // (or, with the operator's token set too, that the login loses to it: gh auth status).
    let me = json_of(&bare(&["--json", "token", "whoami"]).output().unwrap());
    let id = me["grant"]["id"].as_str().unwrap().to_string();
    assert!(me["credential"]["source"].as_str().is_some_and(|s| s.starts_with("roll login")), "{me}");
    // Nor ROLL_API_URL: commands go to the one login's roll.
    assert!(bare(&["db", "list"]).env_remove("ROLL_API_URL").output().unwrap().status.success());
    let both = json_of(&bare(&["--json", "token", "whoami"]).env("ROLL_ADMIN_TOKEN", OPERATOR).output().unwrap());
    assert_eq!(both["credential"]["source"], "ROLL_ADMIN_TOKEN");
    assert!(both["credential"]["unused"][0].as_str().is_some_and(|s| s.starts_with("roll login")), "{both}");
    assert!(bare(&["db", "list"]).output().unwrap().status.success());
    assert!(!bare(&["token", "list"]).output().unwrap().status.success());
    // An access token at its end is refreshed, and the new pair kept.
    let file = home.path().join("roll/logins.json");
    let mut saved: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let before = saved[&api]["access_token"].as_str().unwrap().to_string();
    saved[&api]["expires_at"] = json!(0);
    std::fs::write(&file, saved.to_string()).unwrap();
    assert!(bare(&["db", "list"]).output().unwrap().status.success());
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert!(after[&api]["access_token"].as_str().unwrap() != before && after[&api]["expires_at"].as_i64().unwrap() > 0);
    assert_eq!(after[&api]["dpop_key"], saved[&api]["dpop_key"], "a refresh keeps the key");

    // Signing out revokes the connection, not just this machine's copy, and says so in its log.
    assert!(bare(&["logout"]).output().unwrap().status.success());
    let g: Value = http.get(format!("{api}/v1/access/tokens/{id}")).bearer_auth(OPERATOR).send().await.unwrap().json().await.unwrap();
    assert!(g["revoked_at"].is_number(), "{g}");
    let mut revoked = false;
    for _ in 0..50 {
        let log: Value = http.get(format!("{api}/v1/access/audit?grant={id}")).bearer_auth(OPERATOR).send().await.unwrap().json().await.unwrap();
        if log.as_array().unwrap().iter().any(|e| e["decision"] == "revoke" && e["args"]["by"] == "its client") {
            revoked = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(revoked, "the client's revoke is in the token's log");
    // An address that isn't the server's own (its issuer): no login, so a token is never kept
    // under, and later sent to, an address other than the one that issued it.
    let other = api.replace("127.0.0.1", "localhost");
    let wrong = bare(&["login", "--no-browser"]).env("ROLL_API_URL", &other).stdin(std::process::Stdio::null()).output().unwrap();
    assert!(!wrong.status.success() && String::from_utf8_lossy(&wrong.stderr).contains("says it's"), "{wrong:?}");
    assert!(!bare(&["db", "list"]).output().unwrap().status.success());

    // No browser here: a code to enter on roll, allowed by a person; the CLI's poll takes it.
    let mut login = bare(&["login", "--no-browser"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut lines = std::io::BufReader::new(login.stderr.take().unwrap()).lines();
    let said = lines.by_ref().map_while(Result::ok).find(|l| l.contains("enter the code")).expect("a code to enter");
    let code = said.split("enter the code ").nth(1).unwrap().split('.').next().unwrap().trim().to_string();
    let allow = json!({ "rules": [{ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }] });
    let r = http.post(format!("{api}/v1/access/oauth/devices/{code}")).bearer_auth(OPERATOR).json(&allow).send().await.unwrap();
    assert!(r.status().is_success(), "{:?}", r.text().await);
    let out = tokio::task::spawn_blocking(move || login.wait_with_output()).await.unwrap().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("Signed in"), "{out:?}");
    assert!(bare(&["db", "list"]).output().unwrap().status.success());
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(home.path().join("roll/logins.json")).unwrap()).unwrap();
    assert!(kept[&api]["dpop_key"].is_string(), "a device's login is bound too: {kept}");
}

/// An agent signs its person up in two commands that both return: `--email`, then `--code` with
/// what they read out, or `--wait` once they allowed the link. What waits in between is private,
/// and gone once it's over.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_signs_its_person_in_by_code_or_by_link() {
    let (api, _dir) = serve().await;
    let home = tempfile::tempdir().unwrap();
    let bare = |args: &[&str]| Command::new(env!("CARGO_BIN_EXE_roll")).env_clear().env("PATH", std::env::var("PATH").unwrap_or_default()).env("XDG_CONFIG_HOME", home.path()).args(args).output().unwrap();
    let said = |o: &Output| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let pending = home.path().join("roll/pending-login.json");

    let none = bare(&["login", "--code", "123456"]);
    assert!(!none.status.success() && said(&none).contains("no sign-in is waiting"), "{none:?}");

    // Someone new reads out the code; a wrong one can be tried again.
    let out = bare(&["login", &api, "--email", "ada@example.com"]);
    assert!(out.status.success() && said(&out).contains("6-digit code") && said(&out).contains("roll login --wait"), "{out:?}");
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&pending).unwrap().permissions().mode() & 0o777, 0o600);
    let wrong = bare(&["login", "--code", "000000"]);
    assert!(!wrong.status.success() && said(&wrong).contains("isn't right") && pending.exists(), "{wrong:?}");
    let out = bare(&["login", "--code", "123456"]);
    assert!(out.status.success() && said(&out).contains("Signed in"), "{out:?}");
    assert!(!pending.exists());
    assert!(bare(&["db", "list"]).status.success(), "commands use it, and know which roll");

    // Someone with an account opens the link.
    let out = json_of(&bare(&["--json", "login", &api, "--email", "old@example.com"]));
    let link = url::Url::parse(out["link"].as_str().unwrap()).unwrap();
    let code = link.query_pairs().find(|(k, _)| k == "code").unwrap().1.into_owned();
    allow_device(&api, &code).await;
    let out = bare(&["login", "--wait"]);
    assert!(out.status.success() && said(&out).contains("Signed in"), "{out:?}");

    // The beta's list: said so, and nothing is left waiting.
    assert!(bare(&["login", &api, "--email", "eve@example.com"]).status.success());
    let listed = bare(&["login", "--code", "123456"]);
    assert!(!listed.status.success() && said(&listed).contains("on the list") && !pending.exists(), "{listed:?}");
}

/// `roll token suspend` stops a token from its next request (the CLI says it's suspended), keeping
/// it, `roll token show` says so and that nobody sponsors it, and `roll token resume` brings it
/// back (docs/permissions.md, "Suspending a grant").
#[tokio::test(flavor = "multi_thread")]
async fn suspending_from_the_cli_stops_a_token_until_it_is_resumed() {
    let (api, _dir) = serve().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    let (token, id) = (made["token"].as_str().unwrap().to_string(), made["grant"]["id"].as_str().unwrap().to_string());
    assert!(roll(&api, &token, &["db", "list"]).status.success());

    let g = json_of(&roll(&api, "", &["--json", "token", "suspend", &id, "--note", "rotating the CI box"]));
    assert_eq!(g["suspended"]["note"], "rotating the CI box", "{g}");
    let refused = roll(&api, &token, &["db", "list"]);
    assert!(!refused.status.success() && String::from_utf8_lossy(&refused.stderr).contains("suspended"), "{refused:?}");
    let shown = roll(&api, "", &["token", "show", &id]);
    let shown = String::from_utf8_lossy(&shown.stdout);
    assert!(shown.contains("suspended") && shown.contains("no sponsor"), "{shown}");

    assert!(json_of(&roll(&api, "", &["--json", "token", "resume", &id]))["suspended"].is_null());
    assert!(roll(&api, &token, &["db", "list"]).status.success());
}

/// `roll access simulate --policy <file>` adds the file's list entries to the policy's, and says
/// so; `--replace` replaces the lists, so the what-if of a file without a guardrail the policy has
/// is that guardrail removed.
#[tokio::test(flavor = "multi_thread")]
async fn simulating_a_policy_file_adds_to_its_lists_unless_replace() {
    let (api, _dir, access) = serve_access().await;
    let made = json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    let token = made["token"].as_str().unwrap().to_string();
    assert!(roll(&api, &token, &["db", "list"]).status.success());
    for _ in 0..50 {
        if access.store.audit_log(&Default::default()).unwrap().iter().any(|e| e.route == "GET /v1/projects") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(access.store.flush_audit(std::time::Duration::from_secs(5)));
    // Since then, a guardrail refuses reading postgres; the file names another one.
    let put = reqwest::Client::new()
        .put(format!("{api}/v1/access/policy"))
        .bearer_auth(OPERATOR)
        .json(&json!({ "never": [{ "product": "postgres", "actions": ["read"] }] }))
        .send()
        .await
        .unwrap();
    assert!(put.status().is_success(), "{}", put.text().await.unwrap());
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("policy.json");
    std::fs::write(&file, json!({ "never": [{ "product": "redis", "actions": ["delete"] }] }).to_string()).unwrap();
    let file = file.to_str().unwrap();

    let added = json_of(&roll(&api, "", &["--json", "access", "simulate", "--policy", file, "--days", "1"]));
    assert_eq!((&added["lists"], &added["totals"]["changed"]), (&json!("added"), &json!(0)), "the guardrail stays: {added}");
    let text = roll(&api, "", &["access", "simulate", "--policy", file, "--days", "1"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("added to the policy's"), "{text:?}");

    let replaced = json_of(&roll(&api, "", &["--json", "access", "simulate", "--policy", file, "--replace", "--days", "1"]));
    assert_eq!(replaced["lists"], "replaced", "{replaced}");
    let rows = replaced["rows"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["route"] == "GET /v1/projects" && r["was"] == "deny" && r["would_be"] == "allow"), "the read goes through without the guardrail: {replaced}");
    let text = roll(&api, "", &["access", "simulate", "--policy", file, "--replace", "--days", "1"]);
    assert!(String::from_utf8_lossy(&text.stdout).contains("replace the policy's"), "{text:?}");
}

/// `roll access` is one home for access (docs/permissions.md, "One CLI home"): `who-can`,
/// `policy`, `audit` and `sinks` answer there as under their old names (`roll token …`,
/// `roll mcp …`), with the same flags, and only the new names are in help.
#[tokio::test(flavor = "multi_thread")]
async fn roll_access_answers_as_the_old_names_do() {
    let (api, _dir, access) = serve_access().await;
    json_of(&roll(&api, "", &["--json", "token", "create", "agent", "--product", "postgres", "--allow", "read", "--expires", "7d"]));
    for _ in 0..50 {
        if !access.store.audit_log(&Default::default()).unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(access.store.flush_audit(std::time::Duration::from_secs(5)));
    for (old, new) in [
        (vec!["token", "who-can", "postgres", "prj_a", "read"], vec!["access", "who-can", "postgres", "prj_a", "read"]),
        (vec!["token", "policy"], vec!["access", "policy"]),
        (vec!["mcp", "audit", "--source", "access", "--limit", "5"], vec!["access", "audit", "--source", "access", "--limit", "5"]),
        (vec!["mcp", "sinks"], vec!["access", "sinks"]),
    ] {
        let was = json_of(&roll(&api, "", &[&["--json"], old.as_slice()].concat()));
        let is = json_of(&roll(&api, "", &[&["--json"], new.as_slice()].concat()));
        assert_eq!(was, is, "{old:?} and {new:?}");
    }
    // A change through the new name is the one the old name reads.
    json_of(&roll(&api, "", &["--json", "access", "policy", "--max-days", "30"]));
    assert_eq!(json_of(&roll(&api, "", &["--json", "token", "policy"]))["max_days"], 30);
    let help = |args: &[&str]| String::from_utf8(roll(&api, "", args).stdout).unwrap();
    let access_help = help(&["access", "--help"]);
    assert!(["who-can", "policy", "audit", "sinks", "simulate"].iter().all(|c| access_help.contains(&format!("  {c} "))), "{access_help}");
    assert!(!help(&["token", "--help"]).contains("who-can") && !help(&["mcp", "--help"]).contains("  sinks "), "the old names are hidden");
}
