//! `/v1/accounts` behind rolld's real gate (`roll_auth::check`), on SQLite in a tempdir, with
//! mail in a file outbox and fake GitHub and Google servers (docs/accounts.md). One test per
//! flow: an invite to a session by email code, each OAuth provider, TOTP, revocation, operator
//! routes, CSRF.

use axum::body::Body;
use axum::extract::{Form, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use http_body_util::BodyExt;
use roll_accounts::{Accounts, Config, MailConfig, OAuthApp, Owners, Provider, ProviderConfig, Secret};
use roll_auth::{Access, AdminToken, Gate, Origins, Rule};
use serde_json::{Value, json};
use roll_crypto::sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt;

const OPERATOR: &str = "test-operator-token-0123456789abcdef";
const WEB: &str = "https://roll.test";
const API: &str = "http://api.roll.test";

/// roll code's owners, in memory: names taken, and the ones made (`org-…` names are orgs'); and
/// the owners cut off.
#[derive(Default)]
struct FakeOwners(Mutex<Vec<String>>, Mutex<Vec<String>>);

impl Owners for FakeOwners {
    fn available(&self, handle: &str) -> Result<bool, String> {
        Ok(handle != "admin" && !self.0.lock().unwrap().iter().any(|h| h == handle))
    }

    fn find(&self, handle: &str) -> Result<Option<roll_accounts::FoundOwner>, String> {
        let found = self.0.lock().unwrap().iter().any(|h| h == handle);
        Ok(found.then(|| roll_accounts::FoundOwner { id: format!("own_{handle}"), org: handle.starts_with("org-") }))
    }

    fn create(&self, handle: &str, _name: &str) -> Result<Option<String>, String> {
        self.0.lock().unwrap().push(handle.to_string());
        Ok(Some(format!("own_{handle}")))
    }

    fn suspend(&self, owner_id: &str) -> Result<(), String> {
        self.1.lock().unwrap().push(owner_id.to_string());
        Ok(())
    }
}

/// What the fake providers saw: the PKCE challenge and nonce of each authorize URL, by state.
#[derive(Default)]
struct Seen {
    challenge: HashMap<String, String>,
    nonce: HashMap<String, String>,
    /// The fake GitHub's login for its user (`Ada-L` when not set): renamed by a test.
    github_login: Option<String>,
    /// The Workspace domain the fake Google says signed its person in (`hd`; none: a personal account).
    google_hd: Option<String>,
}

struct Env {
    router: Router,
    accounts: Arc<Accounts>,
    outbox: std::path::PathBuf,
    owners: Arc<FakeOwners>,
    seen: Arc<Mutex<Seen>>,
    google_issuer: String,
    /// Shared by every node on this database.
    _dir: Arc<tempfile::TempDir>,
}

/// A browser: its cookies, and the CSRF token its last session answer carried.
#[derive(Default, Clone)]
struct Browser {
    cookies: HashMap<String, String>,
    csrf: Option<String>,
    /// Its User-Agent, if it sends one.
    user_agent: Option<String>,
    /// Where it calls from (the gate's client address).
    ip: Option<String>,
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    json: Value,
}

async fn fake_providers(seen: Arc<Mutex<Seen>>) -> String {
    #[derive(Clone)]
    struct S {
        seen: Arc<Mutex<Seen>>,
        base: Arc<Mutex<String>>,
    }
    // Both token endpoints: the code is `<state>`, and the verifier must match its challenge.
    async fn token(State(s): State<S>, Form(f): Form<HashMap<String, String>>) -> Json<Value> {
        let state = f.get("code").cloned().unwrap_or_default();
        let challenge = s.seen.lock().unwrap().challenge.get(&state).cloned().unwrap_or_default();
        let verifier = f.get("code_verifier").cloned().unwrap_or_default();
        let sent = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        if sent != challenge || f.get("client_secret").map(String::as_str) != Some("shh") {
            return Json(json!({ "error": "bad_verification_code" }));
        }
        let nonce = s.seen.lock().unwrap().nonce.get(&state).cloned().unwrap_or_default();
        let mut claims = json!({
            "iss": format!("{}/google", s.base.lock().unwrap()), "aud": "google-client", "exp": 4_000_000_000i64, "nonce": nonce,
            "sub": "g-7", "email": "grace@example.com", "email_verified": true, "name": "Grace",
        });
        if let Some(hd) = &s.seen.lock().unwrap().google_hd {
            claims["hd"] = json!(hd);
        }
        let b64 = |v: &Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
        Json(json!({ "access_token": "gho_fake", "id_token": format!("{}.{}.sig", b64(&json!({ "alg": "RS256" })), b64(&claims)) }))
    }
    let base = Arc::new(Mutex::new(String::new()));
    let app = Router::new()
        .route("/token", post(token))
        .route("/user", get(|State(s): State<S>| async move { Json(json!({ "id": 42, "login": s.seen.lock().unwrap().github_login.clone().unwrap_or_else(|| "Ada-L".into()), "name": "Ada Lovelace" })) }))
        .route("/user/orgs", get(|| async { Json(json!([{ "login": "Roll-sh" }, { "login": "acme" }])) }))
        .route(
            "/user/emails",
            get(|| async { Json(json!([{ "email": "ada@old.example", "primary": false, "verified": true }, { "email": "ada@example.com", "primary": true, "verified": true }])) }),
        )
        .with_state(S { seen, base: base.clone() });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    *base.lock().unwrap() = url.clone();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

impl Env {
    async fn new() -> Env {
        Env::on(Arc::new(tempfile::tempdir().unwrap()), "0123456789abcdef0123456789abcdef".into()).await
    }

    /// Accounts on `dir`'s database (another node, or the same after a restart), with `keys`.
    async fn on(dir: Arc<tempfile::TempDir>, keys: roll_keyring::DeploymentKeys) -> Env {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let fake = fake_providers(seen.clone()).await;
        let app = |id: &str| OAuthApp { client_id: id.into(), client_secret: Secret::new("shh") };
        let provider = |p, id: &str, api: String| ProviderConfig { authorize_url: format!("{fake}/authorize"), token_url: format!("{fake}/token"), api_url: api, ..ProviderConfig::new(p, app(id)) };
        let outbox = dir.path().join("outbox");
        let config = Config {
            api_url: API.into(),
            web_url: WEB.into(),
            mail: MailConfig::Outbox(outbox.clone()),
            github: Some(provider(Provider::Github, "github-client", fake.clone())),
            google: Some(provider(Provider::Google, "google-client", format!("{fake}/google"))),
            secret_key: Some(keys),
            open: false,
            // The fake SSO provider is on 127.0.0.1.
            sso_allow_private: true,
        };
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("accounts.db")), "accounts").unwrap();
        let owners = Arc::new(FakeOwners::default());
        let accounts = Arc::new(Accounts::new(db, config, Some(owners.clone())).await.unwrap());
        // As rolld composes it: products behind one gate that resolves the session cookie.
        let rules = vec![
            Rule { route: "/v1/accounts", access: Access::Product("accounts") },
            Rule { route: "/v1/workspace", access: Access::User("projects") },
        ];
        let gate = Gate::with_sessions(Some(AdminToken::new(OPERATOR).unwrap()), rules, accounts.sessions(), Origins::parse(WEB).unwrap(), API);
        // The client's address, as rolld's trusted proxies would read it (here: a test header).
        gate.set_client_ip(Arc::new(|req| req.headers().get("x-test-ip").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok())));
        let router = roll_accounts::router(accounts.clone())
            .route("/v1/projects", get(|| async { Json(json!([])) }).post(|| async { StatusCode::CREATED }))
            .route("/v1/workspace/projects", get(|| async { Json(json!([])) }))
            .layer(axum::middleware::from_fn_with_state(gate, roll_auth::check));
        Env { router, accounts, outbox, owners, seen, google_issuer: format!("{fake}/google"), _dir: dir }
    }

    /// One request from `b` (its cookies, and its CSRF token on writes), keeping what it sets.
    async fn call(&self, b: &mut Browser, method: Method, path: &str, body: Option<Value>) -> Answer {
        let mut req = Request::builder().method(method.clone()).uri(path).header("content-type", "application/json").header("origin", WEB);
        if !b.cookies.is_empty() {
            req = req.header(header::COOKIE, b.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "));
        }
        if let Some(c) = b.csrf.as_ref().filter(|_| method != Method::GET) {
            req = req.header("x-roll-csrf", c);
        }
        if let Some(ua) = &b.user_agent {
            req = req.header(header::USER_AGENT, ua);
        }
        if let Some(ip) = &b.ip {
            req = req.header("x-test-ip", ip);
        }
        let a = self.send(req.body(body.map_or(Body::empty(), |v| Body::from(v.to_string()))).unwrap()).await;
        for c in a.headers.get_all(header::SET_COOKIE) {
            let (kv, _) = c.to_str().unwrap().split_once(';').unwrap();
            let (k, v) = kv.split_once('=').unwrap();
            if v.is_empty() {
                b.cookies.remove(k);
            } else {
                b.cookies.insert(k.into(), v.into());
            }
        }
        if let Some(c) = a.json.get("csrf").and_then(Value::as_str) {
            b.csrf = Some(c.into());
        }
        a
    }

    async fn send(&self, req: Request<Body>) -> Answer {
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let (status, headers) = (resp.status(), resp.headers().clone());
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        Answer { status, headers, json: serde_json::from_slice(&bytes).unwrap_or(Value::Null) }
    }

    async fn operator(&self, method: Method, path: &str, body: Value) -> Answer {
        let req = Request::builder().method(method).uri(path).header("authorization", format!("Bearer {OPERATOR}")).header("content-type", "application/json");
        self.send(req.body(Body::from(body.to_string())).unwrap()).await
    }

    async fn invite(&self, email: &str) -> String {
        let a = self.operator(Method::POST, "/v1/accounts/invites", json!({ "email": email })).await;
        assert_eq!(a.status, StatusCode::CREATED, "{}", a.json);
        assert!(a.json["url"].as_str().unwrap().starts_with(&format!("{WEB}/signin?invite=rli_")));
        a.json["token"].as_str().unwrap().to_string()
    }

    /// The code in the newest sign-in mail to `to`, once there are more than `already`.
    async fn code_for(&self, to: &str, already: usize) -> String {
        for _ in 0..400 {
            if count_codes(&self.outbox, to) > already {
                return newest_code(&self.outbox, to);
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no sign-in mail to {to}");
    }

    /// Sign `b` in by email code (with `invite` for a first sign-in); the answer.
    async fn email_sign_in(&self, b: &mut Browser, email: &str, invite: Option<&str>) -> Answer {
        let sent = count_codes(&self.outbox, email);
        let a = self.call(b, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": email, "invite": invite }))).await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.json);
        let code = self.code_for(email, sent).await;
        let challenge = a.json["challenge"].as_str().unwrap().to_string();
        self.call(b, Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": challenge, "code": code }))).await
    }

    /// Run an OAuth sign-in through the fake provider: start, "consent", callback.
    async fn oauth(&self, b: &mut Browser, provider: &str, body: Value) -> Answer {
        let a = self.call(b, Method::POST, &format!("/v1/accounts/oauth/{provider}/start"), Some(body)).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.json);
        let url = url::Url::parse(a.json["url"].as_str().unwrap()).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!((q["code_challenge_method"].as_str(), q["redirect_uri"].clone()), ("S256", format!("{API}/v1/accounts/oauth/{provider}/callback")));
        let state = q["state"].clone();
        {
            let mut seen = self.seen.lock().unwrap();
            seen.challenge.insert(state.clone(), q["code_challenge"].clone());
            seen.nonce.insert(state.clone(), q.get("nonce").cloned().unwrap_or_default());
        }
        self.call(b, Method::GET, &format!("/v1/accounts/oauth/{provider}/callback?code={state}&state={state}"), None).await
    }
}

fn read_codes(outbox: &std::path::Path, to: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(outbox)
        .map(|d| {
            d.filter_map(|e| e.ok())
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                .map(|e| (e.file_name().to_string_lossy().into_owned(), serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap()))
                .filter(|(_, m)| m["to"] == to && ["sign-in code", "code to join"].iter().any(|s| m["subject"].as_str().unwrap().contains(s)))
                .map(|(name, m)| (name, m["subject"].as_str().unwrap()[..6].to_string()))
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

fn count_codes(outbox: &std::path::Path, to: &str) -> usize {
    read_codes(outbox, to).len()
}

fn newest_code(outbox: &std::path::Path, to: &str) -> String {
    read_codes(outbox, to).pop().unwrap().1
}

fn location(a: &Answer) -> &str {
    a.headers.get(header::LOCATION).unwrap().to_str().unwrap()
}

/// The sign-in link's token in the newest sign-in mail to `to`.
fn newest_link(outbox: &std::path::Path, to: &str) -> String {
    let (name, _) = read_codes(outbox, to).pop().unwrap();
    let mail: Value = serde_json::from_slice(&std::fs::read(outbox.join(name)).unwrap()).unwrap();
    let text = mail["text"].as_str().unwrap();
    let at = text.find(&format!("{WEB}/signin?link=rll_")).expect("the mail's link") + format!("{WEB}/signin?link=").len();
    text[at..].split_whitespace().next().unwrap().to_string()
}

#[tokio::test]
async fn a_mailed_link_signs_in_the_browser_that_asked_and_asks_any_other() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    assert_eq!(env.email_sign_in(&mut Browser::default(), "ada@example.com", Some(&invite)).await.status, StatusCode::OK);
    let mail = async |b: &mut Browser| {
        let sent = count_codes(&env.outbox, "ada@example.com");
        let a = env.call(b, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com", "return_to": "/dashboard/code" }))).await;
        assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.json);
        let code = env.code_for("ada@example.com", sent).await;
        (newest_link(&env.outbox, "ada@example.com"), a.json["challenge"].as_str().unwrap().to_string(), code)
    };
    let open = async |b: &mut Browser, link: &str, confirm: bool| env.call(b, Method::POST, "/v1/accounts/email/link", Some(json!({ "link": link, "confirm": confirm }))).await;

    let mut home = Browser::default();
    let (link, challenge, code) = mail(&mut home).await;
    // Another browser (the person's phone, or someone the link was sent on to): told whose
    // sign-in it is, signed in to nothing, and the link isn't spent.
    let mut other = Browser::default();
    let a = open(&mut other, &link, false).await;
    assert_eq!((a.status, a.json["status"].as_str(), a.json["email"].as_str()), (StatusCode::OK, Some("confirm"), Some("ada@example.com")), "{}", a.json);
    assert!(!other.cookies.contains_key("roll_session"));
    // The browser that asked for the mail: signed in at once, and told where it was going.
    let a = open(&mut home, &link, false).await;
    assert_eq!((a.status, a.json["status"].as_str(), a.json["return_to"].as_str()), (StatusCode::OK, Some("signed_in"), Some("/dashboard/code")), "{}", a.json);
    assert_eq!(env.call(&mut home, Method::GET, "/v1/accounts/session", None).await.json["user"]["email"], "ada@example.com");
    // Once: the link is spent, and the code that came with it.
    let a = open(&mut other, &link, true).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_link")), "{}", a.json);
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": challenge, "code": code }))).await;
    assert_eq!(a.json["code"], "bad_code", "{}", a.json);
    // So does one that no challenge can be (Postgres can't look for a NUL).
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": "chl_\0", "code": code }))).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_code")), "{}", a.json);
    // Another browser whose person says yes signs in; the code spends the link the same way.
    let (link, ..) = mail(&mut Browser::default()).await;
    let a = open(&mut other, &link, true).await;
    assert_eq!((a.status, a.json["status"].as_str()), (StatusCode::OK, Some("signed_in")), "{}", a.json);
    let (link, challenge, code) = mail(&mut Browser::default()).await;
    assert_eq!(env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": challenge, "code": code }))).await.status, StatusCode::OK);
    assert_eq!(open(&mut Browser::default(), &link, true).await.json["code"], "bad_link");
}

#[tokio::test]
async fn allowed_domains_decide_who_signs_in() {
    let env = Env::new().await;
    let policy = async |body: Value| env.operator(Method::PUT, "/v1/accounts/domain-policy", body).await;
    let add = async |email: &str, admin: bool| env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": email, "admin": admin })).await;
    // Someone an admin added signs in with their address alone: GitHub verified it, no invite link.
    assert_eq!(add("ada@example.com", false).await.status, StatusCode::CREATED);
    let mut ada = Browser::default();
    assert_eq!(location(&env.oauth(&mut ada, "github", json!({})).await), "https://roll.test/dashboard");
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.json["email"], "ada@example.com");
    assert_eq!(add("boss@roll.sh", true).await.status, StatusCode::CREATED);
    let mut boss = Browser::default();
    assert_eq!(env.email_sign_in(&mut boss, "boss@roll.sh", None).await.json["user"]["admin"], true);

    // An admin can't save a list that leaves out their own address.
    let a = env.call(&mut boss, Method::PUT, "/v1/accounts/domain-policy", Some(json!({ "domains": ["example.org"] }))).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("lockout")), "{}", a.json);
    let a = env.call(&mut boss, Method::PUT, "/v1/accounts/domain-policy", Some(json!({ "domains": ["@Roll.sh"] }))).await;
    assert_eq!((a.status, &a.json), (StatusCode::OK, &json!({ "domains": ["roll.sh"], "open": false })));
    // Which domains are let in is the admins' to know: the public answer doesn't say.
    assert!(env.call(&mut Browser::default(), Method::GET, "/v1/accounts", None).await.json.get("domains").is_none());

    // An account elsewhere stops at once; its address gets no mail and no invite, by its domain alone.
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    for email in ["ada@example.com", "nobody@example.com"] {
        let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": email }))).await;
        assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("domain_not_allowed")), "{}", a.json);
        assert!(!a.json["error"].as_str().unwrap().contains("roll.sh"), "a stranger is told only that they can't: {}", a.json);
    }
    assert_eq!(location(&env.oauth(&mut Browser::default(), "github", json!({})).await), "https://roll.test/signin?error=domain_not_allowed");
    let a = add("eve@example.com", false).await;
    assert!(a.json["code"] == "domain_not_allowed" && a.json["error"].as_str().unwrap().contains("@roll.sh"), "an admin is told which: {}", a.json);

    // At an allowed domain, still only the people an admin added…
    assert!(env.accounts.email_start("chl_nobody", "new@roll.sh", None, None, None).unwrap().is_none());
    assert_eq!(add("grace@roll.sh", false).await.status, StatusCode::CREATED);
    assert_eq!(env.email_sign_in(&mut Browser::default(), "grace@roll.sh", None).await.json["user"]["admin"], false);
    // …until the list is open: then anyone there joins by proving their address, never as an admin.
    assert_eq!(policy(json!({ "domains": ["gmail.com"], "open": true })).await.json["code"], "domains", "a public mail domain is nobody's to open");
    assert_eq!(policy(json!({ "domains": ["roll.sh", "example.com"], "open": true })).await.status, StatusCode::OK);
    let a = env.email_sign_in(&mut Browser::default(), "new@roll.sh", None).await;
    assert_eq!((a.status, a.json["user"]["email"].as_str(), a.json["user"]["admin"].as_bool()), (StatusCode::OK, Some("new@roll.sh"), Some(false)), "{}", a.json);
    // Google joins them only when its Workspace for that domain signed them in: a personal
    // account that verified the address once says nothing about today.
    assert_eq!(location(&env.oauth(&mut Browser::default(), "google", json!({})).await), "https://roll.test/signin?error=email_first");
    env.seen.lock().unwrap().google_hd = Some("example.com".into());
    let mut grace = Browser::default();
    assert_eq!(location(&env.oauth(&mut grace, "google", json!({})).await), "https://roll.test/dashboard");
    assert_eq!(env.call(&mut grace, Method::GET, "/v1/accounts/me", None).await.json["email"], "grace@example.com");

    // The list taken away: the account it stopped works again.
    assert_eq!(policy(json!({ "domains": [] })).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);
}

/// The device requests an agent's sign-up let in: the code, the person, and whether they had just
/// proved who they are.
#[derive(Default)]
struct FakeDevices(Mutex<Vec<(String, String, bool)>>);

#[async_trait::async_trait]
impl roll_accounts::agents::Devices for FakeDevices {
    async fn allow(&self, user_code: &str, person: roll_auth::SignedIn, _: Option<std::net::IpAddr>) -> Result<(), String> {
        if user_code == "GONE-GONE" {
            return Err("it ran out".into());
        }
        self.0.lock().unwrap().push((user_code.into(), person.handle.clone(), person.fresh_until > code_sql::now_ms()));
        Ok(())
    }
}

/// Signing up from an agent: the code mailed to someone new makes their account and lets the agent
/// in. An address with an account or an invite gets no code, and the answer is the same; a code is
/// good for its own way in only; the beta's list holds here too.
#[tokio::test]
async fn an_agent_signs_someone_new_up_with_the_code_they_read_out() {
    let env = Env::new().await;
    let agent = &mut Browser::default();
    let start = async |agent: &mut Browser, email: &str, device: &str| env.call(agent, Method::POST, "/v1/accounts/agent/start", Some(json!({ "email": email, "user_code": device }))).await;
    let verify = async |agent: &mut Browser, challenge: &Value, code: &str| env.call(agent, Method::POST, "/v1/accounts/agent/verify", Some(json!({ "challenge": challenge, "code": code }))).await;
    assert_eq!(start(agent, "new@roll.sh", "BCDF-GHJK").await.status, StatusCode::SERVICE_UNAVAILABLE, "nowhere to let an agent in");
    let devices = Arc::new(FakeDevices::default());
    env.accounts.set_devices(devices.clone());

    // The newest mail to `to` whose subject has `subject`, once there are more than `already`.
    let mail = async |to: &str, subject: &str, already: usize| {
        for _ in 0..400 {
            let mut found: Vec<(String, Value)> = std::fs::read_dir(&env.outbox)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok().filter(|e| !e.file_name().to_string_lossy().starts_with('.')))
                .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), serde_json::from_slice::<Value>(&std::fs::read(e.path()).ok()?).ok()?)))
                .filter(|(_, m)| m["to"] == to && m["subject"].as_str().unwrap().contains(subject))
                .collect();
            if found.len() > already {
                found.sort_by(|a, b| a.0.cmp(&b.0));
                return found.pop().unwrap().1;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("no mail to {to} about {subject}");
    };
    let code_of = |m: &Value| m["subject"].as_str().unwrap()[..6].to_string();

    env.invite("boss@roll.sh").await;
    env.operator(Method::PUT, "/v1/accounts/domain-policy", json!({ "domains": ["roll.sh"], "open": true, "beta": false })).await;

    // Someone new: their code makes the account and lets the agent in, once, with no session.
    let a = start(agent, "new@roll.sh", "BCDF-GHJK").await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.json);
    let m = mail("new@roll.sh", "code to set up roll", 0).await;
    assert!(!m["text"].as_str().unwrap().contains("/signin"), "no link that signs anyone in: {m}");
    let (challenge, code) = (a.json["challenge"].clone(), code_of(&m));
    let as_a_browser = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": challenge, "code": code }))).await;
    assert_eq!(as_a_browser.json["code"], "bad_code", "an agent's code signs no browser in");
    let wrong = if code == "000000" { "000001" } else { "000000" };
    assert_eq!(verify(agent, &challenge, wrong).await.json["code"], "bad_code");
    let a = verify(agent, &challenge, &code).await;
    assert_eq!((a.status, &a.json), (StatusCode::OK, &json!({ "status": "connected", "handle": "new" })));
    assert!(a.headers.get(header::SET_COOKIE).is_none());
    assert_eq!(*devices.0.lock().unwrap(), [("BCDF-GHJK".to_string(), "new".to_string(), true)]);
    assert!(env.owners.0.lock().unwrap().iter().any(|h| h == "new"), "with an owner of their own");
    assert_eq!(verify(agent, &challenge, &code).await.json["code"], "bad_code", "used once");

    // Someone with an account, or an invite waiting: the same answer, a mail with no code or link.
    for email in ["new@roll.sh", "boss@roll.sh"] {
        let a = start(agent, email, "BCDF-GHJK").await;
        assert_eq!((a.status, a.json.as_object().unwrap().len()), (StatusCode::ACCEPTED, 1), "{}", a.json);
        let m = mail(email, "Connect your agent to roll", 0).await;
        assert!(!m["text"].as_str().unwrap().contains("http"), "{m}");
        assert_eq!(verify(agent, &a.json["challenge"], "123456").await.json["code"], "bad_code");
    }

    // A browser's code doesn't let an agent in.
    let sent = count_codes(&env.outbox, "new@roll.sh");
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "new@roll.sh" }))).await;
    let code = env.code_for("new@roll.sh", sent).await;
    assert_eq!(verify(agent, &a.json["challenge"], &code).await.json["code"], "bad_code");

    // An account made between the mail and the code is connected in the browser; so is one whose
    // device request ran out meanwhile.
    let a = start(agent, "late@roll.sh", "BCDF-GHJK").await;
    let code = code_of(&mail("late@roll.sh", "code to set up roll", 0).await);
    assert_eq!(env.email_sign_in(&mut Browser::default(), "late@roll.sh", None).await.status, StatusCode::OK);
    let late = verify(agent, &a.json["challenge"], &code).await;
    assert_eq!((late.status, &late.json["code"]), (StatusCode::CONFLICT, &json!("approve_in_browser")));
    let a = start(agent, "slow@roll.sh", "GONE-GONE").await;
    let code = code_of(&mail("slow@roll.sh", "code to set up roll", 0).await);
    assert_eq!(verify(agent, &a.json["challenge"], &code).await.json["code"], "approve_in_browser");
    assert_eq!(devices.0.lock().unwrap().len(), 1);

    // The beta: the code puts them on the list; once they're in, the next one makes the account.
    env.operator(Method::PUT, "/v1/accounts/domain-policy", json!({ "domains": ["roll.sh"], "open": false, "beta": true })).await;
    let a = start(agent, "eve@example.org", "BCDF-GHJK").await;
    let code = code_of(&mail("eve@example.org", "code to join the roll beta", 0).await);
    let a = verify(agent, &a.json["challenge"], &code).await;
    assert_eq!((a.status, &a.json["code"]), (StatusCode::FORBIDDEN, &json!("beta_requested")));
    let list = env.operator(Method::GET, "/v1/accounts/beta", json!({})).await.json;
    let id = list.as_array().unwrap().iter().find(|r| r["email"] == "eve@example.org").unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(env.operator(Method::POST, &format!("/v1/accounts/beta/{id}/approve"), json!({})).await.status, StatusCode::OK);
    let a = start(agent, "eve@example.org", "BCDF-GHJK").await;
    let code = code_of(&mail("eve@example.org", "code to set up roll", 0).await);
    assert_eq!(verify(agent, &a.json["challenge"], &code).await.json["status"], "connected");

    // Nobody at an address no policy lets in.
    env.operator(Method::PUT, "/v1/accounts/domain-policy", json!({ "domains": ["roll.sh"], "open": false, "beta": false })).await;
    assert_eq!(start(agent, "mallory@evil.example", "BCDF-GHJK").await.json["code"], "domain_not_allowed");
}

/// The beta: anyone can ask to join by signing in; an admin lets them in, and their next sign-in
/// makes their account. Admins hear of new names once a day, not once each.
#[tokio::test]
async fn the_beta_takes_names_and_an_admin_lets_them_in() {
    let env = Env::new().await;
    // How many mails `to` has with `subject` in theirs, once there are at least `least`.
    let mails = async |to: &str, subject: &str, least: usize| {
        let count = || {
            std::fs::read_dir(&env.outbox)
                .unwrap()
                .filter_map(|e| e.ok().filter(|e| !e.file_name().to_string_lossy().starts_with('.')))
                .filter_map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).ok())
                .filter(|m| m["to"] == to && m["subject"].as_str().unwrap().contains(subject))
                .count()
        };
        for _ in 0..400 {
            if count() >= least {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        count()
    };
    assert_eq!(env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "boss@roll.sh", "admin": true })).await.status, StatusCode::CREATED);
    let mut boss = Browser::default();
    assert_eq!(env.email_sign_in(&mut boss, "boss@roll.sh", None).await.status, StatusCode::OK);
    let a = env.call(&mut boss, Method::PUT, "/v1/accounts/domain-policy", Some(json!({ "domains": ["roll.sh"], "beta": true }))).await;
    assert_eq!(a.json, json!({ "domains": ["roll.sh"], "open": false, "beta": true }));
    assert_eq!(env.call(&mut Browser::default(), Method::GET, "/v1/accounts", None).await.json["beta"], true);

    // Someone new, by email and by GitHub: on the list, with no session, and mailed so once.
    for _ in 0..2 {
        let a = env.email_sign_in(&mut Browser::default(), "eve@example.org", None).await;
        assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("beta_requested")), "{}", a.json);
        assert!(a.headers.get(header::SET_COOKIE).is_none());
    }
    let mut ada = Browser::default();
    assert_eq!(location(&env.oauth(&mut ada, "github", json!({})).await), "https://roll.test/signin?error=beta_requested");
    assert_eq!(mails("eve@example.org", "on the list", 1).await, 1);
    assert_eq!(mails("boss@roll.sh", "waiting to join", 1).await, 1, "one mail for the day, not one each");

    // The list is the admins' alone.
    assert_eq!(env.call(&mut Browser::default(), Method::GET, "/v1/accounts/beta", None).await.status, StatusCode::UNAUTHORIZED);
    let list = env.call(&mut boss, Method::GET, "/v1/accounts/beta", None).await.json;
    let find = |email: &str| list.as_array().unwrap().iter().find(|r| r["email"] == email).cloned().unwrap();
    let (eve, gh) = (find("eve@example.org"), find("ada@example.com"));
    assert_eq!((&eve["state"], &eve["via"], &gh["via"], &gh["login"], &gh["name"]), (&json!("waiting"), &json!("email"), &json!("github"), &json!("Ada-L"), &json!("Ada Lovelace")));

    // Let in: mailed, and the next sign-in makes the account, never an admin's, and leaves the list.
    let decide = async |boss: &mut Browser, r: &Value, how: &str| env.call(boss, Method::POST, &format!("/v1/accounts/beta/{}/{how}", r["id"].as_str().unwrap()), Some(json!({}))).await;
    assert_eq!(decide(&mut boss, &gh, "approve").await.json["state"], "approved");
    assert_eq!(mails("ada@example.com", "You're in", 1).await, 1);
    assert_eq!(location(&env.oauth(&mut ada, "github", json!({})).await), "https://roll.test/dashboard");
    let me = env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.json;
    assert_eq!((&me["email"], &me["handle"], &me["admin"]), (&json!("ada@example.com"), &json!("ada-l"), &json!(false)));
    assert_eq!(decide(&mut ada, &eve, "approve").await.status, StatusCode::FORBIDDEN, "a tester lets nobody in");

    // Declined: they read what they read before, and get no mail about it. Let in after all, they join.
    assert_eq!(decide(&mut boss, &eve, "decline").await.json["state"], "declined");
    assert_eq!(env.email_sign_in(&mut Browser::default(), "eve@example.org", None).await.json["code"], "beta_requested");
    let list = env.call(&mut boss, Method::GET, "/v1/accounts/beta", None).await.json;
    assert_eq!((list.as_array().unwrap().len(), &list[0]["state"]), (1, &json!("declined")), "{list}");
    assert_eq!(decide(&mut boss, &eve, "approve").await.status, StatusCode::OK);
    assert_eq!(env.email_sign_in(&mut Browser::default(), "eve@example.org", None).await.json["user"]["email"], "eve@example.org");

    // One network's made-up addresses: only so many mails an hour.
    let mut far = Browser { ip: Some("203.0.113.9".into()), ..Browser::default() };
    for n in 0..25 {
        assert_eq!(env.call(&mut far, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": format!("made-up-{n}@example.net") }))).await.status, StatusCode::ACCEPTED);
    }
    let made_up = || (0..25).filter(|n| count_codes(&env.outbox, &format!("made-up-{n}@example.net")) > 0).count();
    for _ in 0..400 {
        if made_up() >= 20 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(made_up(), 20);
}

#[tokio::test]
async fn an_invite_becomes_a_session_by_email_code() {
    let env = Env::new().await;
    let token = env.invite("Ada@Example.com").await;
    let mut b = Browser::default();
    // Nobody signs in without an account or an invite, and the answer doesn't say so.
    let a = env.call(&mut b, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "eve@example.com" }))).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    let a = env.call(&mut b, Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": a.json["challenge"], "code": "000000" }))).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_code")));

    let a = env.call(&mut b, Method::POST, "/v1/accounts/invites/peek", Some(json!({ "token": token }))).await;
    assert_eq!(a.json["email"], "ada@example.com");
    // Resent (a lost mail): a fresh link, and the old one stops, a sign-in begun with it too.
    let sent = count_codes(&env.outbox, "ada@example.com");
    let begun = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com", "invite": token }))).await.json["challenge"].as_str().unwrap().to_string();
    let early = env.code_for("ada@example.com", sent).await;
    let list = env.operator(Method::GET, "/v1/accounts/invites", json!({})).await.json;
    let id = list.as_array().unwrap().iter().find(|i| i["email"] == "ada@example.com").unwrap()["id"].as_str().unwrap().to_string();
    let again = env.operator(Method::POST, &format!("/v1/accounts/invites/{id}/resend"), json!({})).await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.json);
    let old = token;
    let token = again.json["token"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/invites/peek", Some(json!({ "token": old }))).await.status, StatusCode::NOT_FOUND);
    let late = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": begun, "code": early }))).await;
    assert_eq!(late.json["code"], "bad_code", "a sign-in begun with the old link: {}", late.json);
    let a = env.email_sign_in(&mut b, "ada@example.com", Some(&token)).await;
    assert_eq!((a.status, a.json["status"].as_str()), (StatusCode::OK, Some("signed_in")), "{}", a.json);
    assert_eq!((a.json["user"]["handle"].as_str(), a.json["user"]["admin"].as_bool()), (Some("ada"), Some(false)));
    let set = a.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap();
    assert!(set.starts_with("roll_session=rls_") && set.contains("HttpOnly") && set.contains("SameSite=Lax"), "{set}");
    assert_eq!(*env.owners.0.lock().unwrap(), vec!["ada".to_string()], "a roll code owner on first sign-in");

    let a = env.call(&mut b, Method::GET, "/v1/accounts/session", None).await;
    assert_eq!((a.json["status"].as_str(), a.json["user"]["email"].as_str()), (Some("signed_in"), Some("ada@example.com")));
    // The invite is used up.
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/invites/peek", Some(json!({ "token": token }))).await;
    assert_eq!(a.status, StatusCode::NOT_FOUND);
    // Signing in again needs no invite, and a code works once.
    let mut b2 = Browser::default();
    assert_eq!(env.email_sign_in(&mut b2, "ada@example.com", None).await.json["status"], "signed_in");
}

/// The operator's token made an owner no account holds (docs/accounts.md, "Claiming an owner"):
/// an invite naming it gives the person who signs in with that address that owner, not a new one,
/// in the write that uses the invite up. Never an org's, nor one an account holds (on or off).
#[tokio::test]
async fn an_invite_claims_an_owner_no_account_holds() {
    let env = Env::new().await;
    let events = Arc::new(Events::default());
    env.accounts.set_audit(events.clone());
    for h in ["meszmate", "org-acme"] {
        env.owners.create(h, h).unwrap();
    }
    let invite = async |email: &str, handle: &str| env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": email, "admin": true, "handle": handle })).await;
    let a = invite("ada@example.com", "meszmate").await;
    assert_eq!((a.status, a.json["claims"].as_bool(), a.json["handle"].as_str()), (StatusCode::CREATED, Some(true), Some("meszmate")), "{}", a.json);
    let token = a.json["token"].as_str().unwrap().to_string();
    // A second claim may wait too; whichever is used first wins.
    let second = invite("grace@example.com", "meszmate").await;
    assert_eq!(second.json["claims"], true, "{}", second.json);
    // A handle no owner has is a new owner's name, as ever.
    assert_eq!(invite("alan@example.com", "alan").await.json["claims"], false);
    let a = invite("alan2@example.com", "org-acme").await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::CONFLICT, Some("owner_org")), "{}", a.json);

    // GitHub proves the address: the account holds meszmate (its handle too), and no owner is made.
    let mut ada = Browser::default();
    let a = env.oauth(&mut ada, "github", json!({ "invite": token })).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let me = env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!((me.json["handle"].as_str(), me.json["admin"].as_bool()), (Some("meszmate"), Some(true)), "{}", me.json);
    let user = me.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.accounts.code_owner_id(&user).unwrap().as_deref(), Some("own_meszmate"));
    assert_eq!(env.accounts.person(&user).unwrap().unwrap().code_owner.as_deref(), Some("own_meszmate"));
    assert_eq!(env.accounts.user_of_code_owner("own_meszmate").unwrap().as_deref(), Some(user.as_str()));
    assert!(!env.owners.0.lock().unwrap().iter().any(|h| h.starts_with("ada")), "no new owner");
    let made = events.0.lock().unwrap().iter().find(|e| e.action == "user.create").cloned().unwrap();
    assert_eq!((made.detail["via"].as_str(), made.detail["owner"]["name"].as_str()), (Some("invite"), Some("meszmate")), "{:?}", made.detail);

    // The other claim, used now: refused, and nothing made.
    let a = env.email_sign_in(&mut Browser::default(), "grace@example.com", second.json["token"].as_str()).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::CONFLICT, Some("owner_held")), "{}", a.json);
    assert!(env.accounts.user_by_handle("grace").unwrap().is_none());
    // Held now, then held by an account that's off: an invite can't claim it either way.
    assert_eq!(invite("eve@example.com", "meszmate").await.json["code"], "owner_held");
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/users/{user}"), json!({ "disabled": true })).await.status, StatusCode::OK);
    assert_eq!(*env.owners.1.lock().unwrap(), vec!["own_meszmate".to_string()], "turning the account off cuts the claimed owner off");
    assert_eq!(invite("eve@example.com", "meszmate").await.json["code"], "owner_suspended");
}

#[tokio::test]
async fn github_and_google_sign_in() {
    let env = Env::new().await;
    // GitHub: the invite's email is the account's primary verified one; the login is the handle.
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    let a = env.oauth(&mut b, "github", json!({ "invite": invite, "return_to": "/dashboard/code" })).await;
    assert_eq!((a.status, location(&a)), (StatusCode::SEE_OTHER, "https://roll.test/dashboard/code"));
    let me = env.call(&mut b, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!((me.json["handle"].as_str(), me.json["identities"][0]["login"].as_str()), (Some("ada-l"), Some("Ada-L")), "{}", me.json);
    // Once linked, the identity signs in without an invite; a login renamed on GitHub since follows.
    env.seen.lock().unwrap().github_login = Some("Ada-New".into());
    let mut b = Browser::default();
    let a = env.oauth(&mut b, "github", json!({})).await;
    assert_eq!(location(&a), "https://roll.test/dashboard");
    let me = env.call(&mut b, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!(me.json["identities"][0]["login"].as_str(), Some("Ada-New"), "{}", me.json);

    // An address in a commit is theirs by their account's and by GitHub's private one (its id, 42,
    // whatever login it says); a login alone could be anyone's by now.
    let asked = ["Ada@Example.com", "42+ada-l@users.noreply.github.com", "43+ada-l@users.noreply.github.com", "ada-l@users.noreply.github.com", "eve@example.com", ""].map(String::from);
    let mut found: Vec<_> = env.accounts.code_owners_by_email(&asked).unwrap().into_iter().collect();
    found.sort();
    let theirs = |e: &str| (e.to_string(), "own_ada-l".to_string());
    assert_eq!(found, [theirs("42+ada-l@users.noreply.github.com"), theirs("Ada@Example.com")]);
    let mut emails = env.accounts.emails_of_code_owner("own_ada-l").unwrap();
    emails.sort();
    emails.dedup();
    assert_eq!(emails, ["42+Ada-New@users.noreply.github.com", "ada@example.com"]);

    // No invite, no account: refused.
    let a = env.oauth(&mut Browser::default(), "google", json!({})).await;
    assert_eq!(location(&a), "https://roll.test/signin?error=not_invited");

    // Google: an ID token from the token endpoint, its nonce and audience checked.
    let invite = env.invite("grace@example.com").await;
    let mut g = Browser::default();
    let a = env.oauth(&mut g, "google", json!({ "invite": invite })).await;
    assert_eq!(location(&a), "https://roll.test/dashboard", "issuer {}", env.google_issuer);
    let me = env.call(&mut g, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!((me.json["email"].as_str(), me.json["name"].as_str()), (Some("grace@example.com"), Some("Grace")));

    // A callback in another browser (without the cookie that binds it): refused.
    let mut other = Browser::default();
    let started = env.call(&mut other, Method::POST, "/v1/accounts/oauth/github/start", Some(json!({}))).await;
    let state: String = url::Url::parse(started.json["url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
    let a = env.call(&mut Browser::default(), Method::GET, &format!("/v1/accounts/oauth/github/callback?code={state}&state={state}"), None).await;
    assert_eq!(location(&a), "https://roll.test/signin?error=state");
}

/// Sudo mode for someone who signs in with GitHub and has no passkey, app or mail: GitHub vouches
/// for them again, their own session is fresh (no new one is made), and another person's GitHub
/// proves nothing.
#[tokio::test]
async fn the_provider_someone_signs_in_with_confirms_its_them() {
    let env = Env::new().await;
    env.accounts.set_sudo_window(1500);
    let invite = env.invite("ada@example.com").await;
    let mut ada = Browser::default();
    env.oauth(&mut ada, "github", json!({ "invite": invite })).await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    env.call(&mut ada, Method::GET, "/v1/accounts/session", None).await;
    let info = env.call(&mut ada, Method::GET, "/v1/accounts/me/reauth", None).await.json;
    assert!(info["methods"].as_array().unwrap().contains(&json!("github")) && !info["methods"].as_array().unwrap().contains(&json!("google")), "{info}");
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/totp", None).await.json["code"], "reauth_required");
    let session = env.call(&mut ada, Method::GET, "/v1/accounts/me/sessions", None).await.json;
    let a = env.oauth(&mut ada, "github", json!({ "intent": "confirm" })).await;
    assert_eq!(location(&a), "https://roll.test/signin?step=confirmed");
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/totp", None).await.status, StatusCode::OK);
    let after = env.call(&mut ada, Method::GET, "/v1/accounts/me/sessions", None).await.json;
    assert_eq!(session.to_string().matches("ses_").count(), after.to_string().matches("ses_").count(), "no new session: {after}");

    // Bob, signed in here, sent through ada's GitHub: refused, and he's as stale as he was.
    let invite = env.invite("bob@example.com").await;
    let mut bob = Browser::default();
    env.email_sign_in(&mut bob, "bob@example.com", Some(&invite)).await;
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let a = env.oauth(&mut bob, "github", json!({ "intent": "confirm" })).await;
    assert_eq!(location(&a), "https://roll.test/signin?step=confirmed&error=other_account");
    assert_eq!(env.call(&mut bob, Method::POST, "/v1/accounts/me/totp", None).await.json["code"], "reauth_required");
    // Nobody signed in has nothing to confirm.
    assert_eq!(env.call(&mut Browser::default(), Method::POST, "/v1/accounts/oauth/github/start", Some(json!({ "intent": "confirm" }))).await.status, StatusCode::UNAUTHORIZED);
}

/// A visitor's sign-in (roll apps' `access.sso`): straight to the provider (GitHub asking for
/// organisations when told), back through the callback to the product's gate with the verified
/// email and organisations, and on to where the gate says, with no account or session of roll's;
/// a refusal is roll's own page, in the gate's words.
#[tokio::test]
async fn a_visitor_signs_in_for_a_product_without_an_account() {
    struct Gate(Mutex<Vec<(String, String, Vec<String>)>>);
    #[async_trait::async_trait]
    impl roll_accounts::VisitGate for Gate {
        async fn admit(&self, request: &str, who: &roll_accounts::Visitor) -> Result<String, String> {
            self.0.lock().unwrap().push((request.to_string(), who.email.clone(), who.orgs.clone()));
            match request {
                "ok-req" => Ok("https://wiki.apps.test/__roll/visit?ticket=t".into()),
                _ => Err(format!("{} isn't let in <here>", who.email)),
            }
        }
    }
    let env = Env::new().await;
    let gate = Arc::new(Gate(Mutex::new(Vec::new())));
    env.accounts.set_visit_gate(gate.clone());
    assert_eq!(env.accounts.visit_url("github", "ok-req", true).as_deref(), Some(format!("{API}/v1/accounts/oauth/github/visit?r=ok%2Dreq&orgs=1").as_str()));
    let visit = |r: &'static str| {
        let env = &env;
        async move {
            let mut b = Browser::default();
            let a = env.call(&mut b, Method::GET, &format!("/v1/accounts/oauth/github/visit?r={r}&orgs=1"), None).await;
            assert_eq!(a.status, StatusCode::SEE_OTHER);
            let url = url::Url::parse(location(&a)).unwrap();
            let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
            assert_eq!(q["scope"], "read:user user:email read:org");
            let state = q["state"].clone();
            env.seen.lock().unwrap().challenge.insert(state.clone(), q["code_challenge"].clone());
            let done = env.call(&mut b, Method::GET, &format!("/v1/accounts/oauth/github/callback?code={state}&state={state}"), None).await;
            (done, b)
        }
    };
    let (a, b) = visit("ok-req").await;
    assert_eq!((a.status, location(&a)), (StatusCode::SEE_OTHER, "https://wiki.apps.test/__roll/visit?ticket=t"));
    assert!(b.cookies.is_empty(), "no session of roll's, and the sign-in's own cookie gone: {:?}", b.cookies);
    assert_eq!(gate.0.lock().unwrap()[0], ("ok-req".into(), "ada@example.com".into(), vec!["roll-sh".into(), "acme".into()]));
    let (a, _) = visit("no-req").await;
    assert_eq!((a.status, a.headers.get(header::LOCATION)), (StatusCode::FORBIDDEN, None), "roll's page, not the dashboard's sign-in");
}

#[tokio::test]
async fn totp_enrolment_then_a_sign_in_needs_it() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.json);
    assert!(a.json["otpauth_url"].as_str().unwrap().starts_with("otpauth://totp/") && a.json["qr_png"].as_str().unwrap().starts_with("data:image/png;base64,"));
    let seed = roll_auth::totp::base32_decode(a.json["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    let code = |s: i64| format!("{:06}", roll_auth::totp::totp(&seed, s));
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": code(step) }))).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.json);
    let recovery: Vec<String> = serde_json::from_value(a.json["recovery_codes"].clone()).unwrap();
    assert_eq!(recovery.len(), 10);

    // The next sign-in owes the second factor: the session reaches nothing else yet.
    let mut b = Browser::default();
    let a = env.email_sign_in(&mut b, "ada@example.com", None).await;
    assert_eq!(a.json, json!({ "status": "mfa_required", "methods": ["totp", "recovery"], "csrf": a.json["csrf"] }));
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::UNAUTHORIZED);
    // A code is used once: the one that confirmed the app is spent.
    let a = env.call(&mut b, Method::POST, "/v1/accounts/signin/totp", Some(json!({ "code": code(step) }))).await;
    assert_eq!(a.json["code"], "bad_code");
    let a = env.call(&mut b, Method::POST, "/v1/accounts/signin/totp", Some(json!({ "code": code(step + 1) }))).await;
    assert_eq!((a.status, a.json["status"].as_str()), (StatusCode::OK, Some("signed_in")), "{}", a.json);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["totp"], true);

    // A recovery code works once, in place of the app.
    let mut c = Browser::default();
    env.email_sign_in(&mut c, "ada@example.com", None).await;
    let a = env.call(&mut c, Method::POST, "/v1/accounts/signin/recovery", Some(json!({ "code": recovery[0].to_uppercase() }))).await;
    assert_eq!(a.json["status"], "signed_in", "{}", a.json);
    let mut d = Browser::default();
    env.email_sign_in(&mut d, "ada@example.com", None).await;
    let a = env.call(&mut d, Method::POST, "/v1/accounts/signin/recovery", Some(json!({ "code": recovery[0] }))).await;
    assert_eq!(a.json["code"], "bad_code");
}

/// What `GET /v1/accounts` tells the operator of the reseal.
async fn reseal(env: &Env) -> Value {
    let req = Request::builder().uri("/v1/accounts").header("authorization", format!("Bearer {OPERATOR}")).body(Body::empty()).unwrap();
    env.send(req).await.json["reseal"].clone()
}

/// A rotated deployment key (docs/accounts.md, "Key rotation"): authenticator seeds and SSO
/// connections' client secrets sealed with the old key are sealed again with the new one, so the
/// old key can go and both still work.
#[tokio::test]
async fn a_rotated_key_reseals_seeds_and_sso_secrets_so_the_previous_key_can_go() {
    let (old, new) = ("0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210");
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    let keys = |current: &str, previous: Option<&str>| roll_keyring::DeploymentKeys::new(z(current), previous.map(z), None).unwrap();
    let env = Env::new().await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&env.invite("ada@example.com").await)).await;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await;
    let seed = roll_auth::totp::base32_decode(a.json["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    let code = |s: i64| format!("{:06}", roll_auth::totp::totp(&seed, s));
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": code(step) }))).await.status, StatusCode::OK);
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"], "provision": true })).await.json;
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{}/verify", conn["id"].as_str().unwrap()), json!({})).await;
    assert_eq!(reseal(&env).await["resealed"], "all", "one key: nothing to reseal");
    assert!(env.call(&mut Browser::default(), Method::GET, "/v1/accounts", None).await.json.get("reseal").is_none(), "only an admin sees it");

    // Rotated: the new key seals, the old one still opens, and the sweep moves what it sealed (the
    // process on the old key stopped a while ago).
    let Env { _dir: dir, .. } = env;
    let rotated = Env::on(dir, keys(new, Some(old))).await;
    rotated.accounts.backdate_reseal_heartbeats().unwrap();
    assert_eq!(reseal(&rotated).await["resealed"], 0, "not yet");
    while rotated.accounts.reseal_page().unwrap() {}
    assert_ne!(reseal(&rotated).await["resealed"], "all", "a pass that moved values is confirmed by one that moves none");
    while rotated.accounts.reseal_page().unwrap() {}
    let r = reseal(&rotated).await;
    assert_eq!((&r["resealed"], &r["unopened"]), (&json!("all"), &json!(0)), "{r}");

    // A fleet restarts one node at a time (docs/secrets.md, "Rotating a fleet"): one not yet
    // restarted (the old key current, the new one next) still seals with the old key, and says so
    // in its heartbeat. Grace's seed is newer than the pass, so "all" waits until that node can't
    // be live any more, and for a pass that starts after.
    let Env { _dir: dir, .. } = rotated;
    let unmoved = Env::on(dir, roll_keyring::DeploymentKeys::new(z(old), None, Some(z(new))).unwrap()).await;
    let grace = enrol_totp(&unmoved, "grace@example.com", step).await;
    let Env { _dir: dir, .. } = unmoved;
    let last = Env::on(dir, keys(new, Some(old))).await;
    assert_ne!(reseal(&last).await["resealed"], "all", "the unmoved node may still be sealing with the old key");
    assert!(!last.accounts.reseal_page().unwrap(), "no pass while it may be live");
    last.accounts.backdate_reseal_heartbeats().unwrap();
    while last.accounts.reseal_page().unwrap() {}
    while last.accounts.reseal_page().unwrap() {}
    let r = reseal(&last).await;
    assert_eq!((&r["resealed"], &r["unopened"]), (&json!("all"), &json!(0)), "{r}");

    // The old key gone: Ada's and Grace's authenticators and the provider's client secret still work.
    let Env { _dir: dir, .. } = last;
    let after = Env::on(dir, keys(new, None)).await;
    let mut b = Browser::default();
    assert_eq!(after.email_sign_in(&mut b, "ada@example.com", None).await.json["status"], "mfa_required");
    let a = after.call(&mut b, Method::POST, "/v1/accounts/signin/totp", Some(json!({ "code": code(step + 1) }))).await;
    assert_eq!(a.json["status"], "signed_in", "{}", a.json);
    totp_signs_in(&after, "grace@example.com", &grace, step + 1).await;
    let mut bob = Browser::default();
    assert_eq!(location(&after.sso(&idp, &mut bob, "bob@acme.test", json!({ "sub": "00u-bob", "email": "bob@acme.test" })).await), "https://roll.test/dashboard");
    assert_eq!(reseal(&after).await["resealed"], "all");
}

/// A blue/green rotation, as roll cloud's deploy rolls ECS (`MinimumHealthyPercent` 100): new
/// tasks on the new key start and become healthy while the old ones, on the old key with no next
/// key, keep serving; only then do the old ones stop. What an old task seals after the new tasks'
/// pass is under the old key, so "all" waits until no old task can be live, and for a pass that
/// starts after; then the old key can go (docs/secrets.md, "Key rotation").
#[tokio::test]
async fn a_blue_green_rotation_waits_for_the_old_nodes_before_all() {
    let (old, new) = ("0123456789abcdef0123456789abcdef", "fedcba9876543210fedcba9876543210");
    let z = |k: &str| zeroize::Zeroizing::new(k.to_string());
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    // The old task serves; a new one starts beside it and finishes a pass.
    let blue = Env::new().await;
    let green = Env::on(blue._dir.clone(), roll_keyring::DeploymentKeys::new(z(new), Some(z(old)), None).unwrap()).await;
    while green.accounts.reseal_page().unwrap() {}

    // The old task still serves (its heartbeat says the old key): Ada's seed is sealed with it.
    let ada = enrol_totp(&blue, "ada@example.com", step).await;
    assert_ne!(reseal(&green).await["resealed"], "all", "the old task may still be sealing with the old key");
    assert!(!green.accounts.reseal_page().unwrap(), "no pass while it may be live");

    // The old task stops, and its heartbeat ages past the window: a new pass moves Ada's seed, and
    // the old key can go.
    let dir = blue._dir.clone();
    drop(blue);
    green.accounts.backdate_reseal_heartbeats().unwrap();
    while green.accounts.reseal_page().unwrap() {}
    while green.accounts.reseal_page().unwrap() {}
    let r = reseal(&green).await;
    assert_eq!((&r["resealed"], &r["unopened"]), (&json!("all"), &json!(0)), "{r}");
    drop(green);
    let after = Env::on(dir, roll_keyring::DeploymentKeys::new(z(new), None, None).unwrap()).await;
    totp_signs_in(&after, "ada@example.com", &ada, step + 1).await;
}

/// Invite `email`, sign them in and turn on an authenticator app: its seed.
async fn enrol_totp(env: &Env, email: &str, step: i64) -> Vec<u8> {
    let mut b = Browser::default();
    env.email_sign_in(&mut b, email, Some(&env.invite(email).await)).await;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await;
    let seed = roll_auth::totp::base32_decode(a.json["secret"].as_str().unwrap()).unwrap();
    let code = format!("{:06}", roll_auth::totp::totp(&seed, step));
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": code }))).await.status, StatusCode::OK);
    seed
}

/// `email` signs in with a code from `seed` at `step`.
async fn totp_signs_in(env: &Env, email: &str, seed: &[u8], step: i64) {
    let mut b = Browser::default();
    assert_eq!(env.email_sign_in(&mut b, email, None).await.json["status"], "mfa_required");
    let a = env.call(&mut b, Method::POST, "/v1/accounts/signin/totp", Some(json!({ "code": format!("{:06}", roll_auth::totp::totp(seed, step)) }))).await;
    assert_eq!(a.json["status"], "signed_in", "{}", a.json);
}

#[tokio::test]
async fn revocation_is_immediate() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let (mut laptop, mut phone) = (Browser::default(), Browser::default());
    env.email_sign_in(&mut laptop, "ada@example.com", Some(&invite)).await;
    let a = env.email_sign_in(&mut phone, "ada@example.com", None).await;
    let phone_session = a.json["session"]["id"].as_str().unwrap().to_string();

    let a = env.call(&mut laptop, Method::GET, "/v1/accounts/me/sessions", None).await;
    assert_eq!(a.json.as_array().unwrap().len(), 2);
    let laptop_session = a.json.as_array().unwrap().iter().find(|s| s["current"] == true).unwrap()["id"].as_str().unwrap().to_string();
    let user = env.call(&mut laptop, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    // What a team-access preview's session asks by the session's id (roll previews' visitors).
    assert!(env.accounts.session_live(&user, &phone_session).unwrap());
    let a = env.call(&mut laptop, Method::DELETE, &format!("/v1/accounts/me/sessions/{phone_session}"), None).await;
    assert_eq!(a.status, StatusCode::NO_CONTENT);
    assert_eq!(env.call(&mut phone, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(env.call(&mut phone, Method::GET, "/v1/accounts/session", None).await.json["status"], "anonymous");
    assert!(!env.accounts.session_live(&user, &phone_session).unwrap());

    // "Sign out of all other sessions": every one but this browser's.
    let mut tablet = Browser::default();
    env.email_sign_in(&mut tablet, "ada@example.com", None).await;
    let a = env.call(&mut laptop, Method::DELETE, "/v1/accounts/me/sessions", None).await;
    assert_eq!((a.status, a.json["ended"].as_u64()), (StatusCode::OK, Some(1)), "{}", a.json);
    assert_eq!(env.call(&mut tablet, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(env.call(&mut laptop, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);

    // Disabling the user ends the rest, on the next request.
    assert!(env.accounts.session_live(&user, &laptop_session).unwrap());
    let a = env.operator(Method::PATCH, &format!("/v1/accounts/users/{user}"), json!({ "disabled": true })).await;
    assert_eq!((a.status, a.json["disabled"].as_bool()), (StatusCode::OK, Some(true)));
    assert_eq!(env.call(&mut laptop, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::UNAUTHORIZED);
    assert!(!env.accounts.session_live(&user, &laptop_session).unwrap());
}

#[tokio::test]
async fn a_user_who_isnt_an_admin_gets_403_on_operator_routes() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    for (m, path) in [(Method::GET, "/v1/projects"), (Method::POST, "/v1/projects"), (Method::GET, "/v1/accounts/users"), (Method::POST, "/v1/accounts/invites")] {
        let a = env.call(&mut b, m.clone(), path, Some(json!({ "email": "x@example.com" }))).await;
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{m} {path}: {}", a.json);
        assert!(a.json["error"].is_string() && ["operator_only", "admin_only"].contains(&a.json["code"].as_str().unwrap()), "{}", a.json);
    }
    assert_eq!(env.call(&mut b, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK, "projects are for every user");
    // Without a session: the usual 401.
    assert_eq!(env.call(&mut Browser::default(), Method::GET, "/v1/projects", None).await.status, StatusCode::UNAUTHORIZED);

    // An admin acts as the operator.
    let id = env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    env.operator(Method::PATCH, &format!("/v1/accounts/users/{id}"), json!({ "admin": true })).await;
    assert_eq!(env.call(&mut b, Method::POST, "/v1/projects", None).await.status, StatusCode::CREATED);
}

#[tokio::test]
async fn csrf_is_refused() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    let csrf = b.csrf.take().unwrap();
    let a = env.call(&mut b, Method::PATCH, "/v1/accounts/me", Some(json!({ "name": "Ada" }))).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("csrf")));
    // The right header from another origin: refused too.
    let cookie = b.cookies.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; ");
    let req = Request::builder().method(Method::PATCH).uri("/v1/accounts/me").header("cookie", &cookie).header("x-roll-csrf", &csrf).header("origin", "https://evil.example");
    let a = env.send(req.body(Body::from(json!({ "name": "Ada" }).to_string())).unwrap()).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("csrf")));
    b.csrf = Some(csrf);
    let a = env.call(&mut b, Method::PATCH, "/v1/accounts/me", Some(json!({ "name": "Ada" }))).await;
    assert_eq!((a.status, a.json["name"].as_str()), (StatusCode::OK, Some("Ada")));
    // A request carrying a token is judged by it: it doesn't end the cookie's session.
    let req = Request::builder().uri("/v1/accounts/session").header("cookie", &cookie).header("authorization", "Bearer rlc_someone_elses");
    assert!(env.send(req.body(Body::empty()).unwrap()).await.headers.get(header::SET_COOKIE).is_none());

    // Login CSRF: another site's form posts the attacker's own code (any text can be the body)
    // to sign the visitor in to the attacker's account. Only JSON is taken from a browser.
    let sent = count_codes(&env.outbox, "ada@example.com");
    let start = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com" }))).await;
    let code = env.code_for("ada@example.com", sent).await;
    let body = format!("{{\"challenge\":\"{}\",\"code\":\"{code}\",\"pad\":\"=\"}}", start.json["challenge"].as_str().unwrap());
    let req = Request::builder().method(Method::POST).uri("/v1/accounts/email/verify").header("content-type", "text/plain").header("origin", "https://evil.example");
    let a = env.send(req.body(Body::from(body.clone())).unwrap()).await;
    assert_eq!(a.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(a.headers.get(header::SET_COOKIE).is_none());
    let req = Request::builder().method(Method::POST).uri("/v1/accounts/email/verify").header("content-type", "application/json");
    assert_eq!(env.send(req.body(Body::from(body)).unwrap()).await.status, StatusCode::OK, "the same code as JSON");
}

/// A company's OpenID Connect provider, faked: discovery, its keys, and a token endpoint that
/// signs an ES256 ID token for the code (a state), with the nonce its authorize URL carried and
/// whatever `next` says about the person.
#[derive(Clone, Default)]
struct Idp {
    base: Arc<Mutex<String>>,
    /// The nonce and PKCE challenge of each authorize URL, by state.
    seen: Arc<Mutex<HashMap<String, (String, String)>>>,
    /// Claims for the next ID token (email, email_verified, sub, nonce…).
    next: Arc<Mutex<Value>>,
    key: Arc<Vec<u8>>,
    /// The scope each authorize URL asked for, by state.
    scopes: Arc<Mutex<HashMap<String, String>>>,
    /// Refresh tokens it gave (one live per person, rotated on use), with their person's claims.
    refresh: Arc<Mutex<HashMap<String, Value>>>,
    refreshes: Arc<Mutex<u32>>,
    /// Each token exchange it was asked, as its form; and whether it refuses them.
    exchanges: Arc<Mutex<Vec<HashMap<String, String>>>>,
    refuse_exchange: Arc<Mutex<bool>>,
}

impl Idp {
    /// An ID token for `claims` (its issuer and roll's client added), signed with its key.
    fn sign(&self, mut claims: Value) -> String {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut all = json!({ "iss": self.base.lock().unwrap().clone(), "aud": "roll-sso", "exp": now + 300, "iat": now, "email_verified": true });
        for (k, v) in claims.as_object_mut().map(std::mem::take).unwrap_or_default() {
            all[k] = v;
        }
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let input = format!("{}.{}", b64(json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" }).to_string().as_bytes()), b64(all.to_string().as_bytes()));
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &self.key, &rng).unwrap();
        format!("{input}.{}", b64(key.sign(&rng, input.as_bytes()).unwrap().as_ref()))
    }
}

async fn fake_idp() -> Idp {
    use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
    let rng = roll_crypto::ring::rand::SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let idp = Idp { key: Arc::new(pkcs8.as_ref().to_vec()), ..Idp::default() };
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let point = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &idp.key, &rng).unwrap().public_key().as_ref().to_vec();
    let jwks = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "alg": "ES256", "x": b64(&point[1..33]), "y": b64(&point[33..]) }] });
    async fn token(State(idp): State<Idp>, Form(f): Form<HashMap<String, String>>) -> axum::response::Response {
        use axum::response::IntoResponse;
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let roll = f.get("client_secret").map(String::as_str) == Some("s3cret") && f.get("client_id").map(String::as_str) == Some("roll-sso");
        let refused = |code: &str| (axum::http::StatusCode::BAD_REQUEST, Json(json!({ "error": code, "error_description": "rt-never-echoed" }))).into_response();
        match f.get("grant_type").map(String::as_str) {
            // A refresh token is good once: a fresh ID token for its person, and the next one.
            Some("refresh_token") if roll => {
                let Some(claims) = idp.refresh.lock().unwrap().remove(f.get("refresh_token").map_or("", String::as_str)) else { return refused("invalid_grant") };
                *idp.refreshes.lock().unwrap() += 1;
                let next = format!("rt-{}", rand_hex());
                idp.refresh.lock().unwrap().insert(next.clone(), claims.clone());
                return Json(json!({ "access_token": "at", "token_type": "Bearer", "id_token": idp.sign(claims), "refresh_token": next })).into_response();
            }
            // RFC 8693: an ID-JAG for the audience, for the person its ID token names.
            Some("urn:ietf:params:oauth:grant-type:token-exchange") if roll => {
                idp.exchanges.lock().unwrap().push(f.clone());
                if *idp.refuse_exchange.lock().unwrap() {
                    return refused("access_denied");
                }
                let sub = f.get("subject_token").and_then(|t| t.split('.').nth(1)).and_then(|p| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(p).ok()).and_then(|c| serde_json::from_slice::<Value>(&c).ok()).and_then(|c| c["sub"].as_str().map(str::to_string)).unwrap_or_default();
                let jag = format!("idjag-{sub}-for-{}", f.get("audience").map_or("", String::as_str));
                return Json(json!({ "access_token": jag, "issued_token_type": "urn:ietf:params:oauth:token-type:id-jag", "token_type": "N_A", "expires_in": 300 })).into_response();
            }
            Some("authorization_code") | None => {}
            _ => return refused("unauthorized_client"),
        }
        let state = f.get("code").cloned().unwrap_or_default();
        let (nonce, challenge) = idp.seen.lock().unwrap().get(&state).cloned().unwrap_or_default();
        let sent = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(f.get("code_verifier").cloned().unwrap_or_default().as_bytes()));
        if sent != challenge || !roll {
            return Json(json!({ "error": "invalid_grant" })).into_response();
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let mut claims = json!({ "iss": idp.base.lock().unwrap().clone(), "aud": "roll-sso", "exp": now + 300, "iat": now, "nonce": nonce, "email_verified": true });
        for (k, v) in idp.next.lock().unwrap().as_object().cloned().unwrap_or_default() {
            claims[k] = v;
        }
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let input = format!("{}.{}", b64(json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &idp.key, &rng).unwrap();
        let sig = key.sign(&rng, input.as_bytes()).unwrap();
        let mut answer = json!({ "access_token": "at", "token_type": "Bearer", "id_token": format!("{input}.{}", b64(sig.as_ref())) });
        // Asked for offline access: a refresh token too, for the person's claims.
        if idp.scopes.lock().unwrap().get(&state).is_some_and(|s| s.split(' ').any(|w| w == "offline_access")) {
            let rt = format!("rt-{}", rand_hex());
            let mut person = json!({});
            for k in ["sub", "email"] {
                person[k] = claims[k].clone();
            }
            idp.refresh.lock().unwrap().insert(rt.clone(), person);
            answer["refresh_token"] = json!(rt);
        }
        Json(answer).into_response()
    }
    let base = idp.base.clone();
    let app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || {
                let b = base.lock().unwrap().clone();
                async move { Json(json!({ "issuer": b, "authorization_endpoint": format!("{b}/authorize"), "token_endpoint": format!("{b}/token"), "jwks_uri": format!("{b}/jwks") })) }
            }),
        )
        .route("/jwks", get(move || async move { Json(jwks) }))
        .route("/token", post(token))
        .with_state(idp.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    *idp.base.lock().unwrap() = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    idp
}

impl Env {
    /// Sign `b` in through SSO as `email`, the provider saying `claims` about them: start,
    /// the provider's answer, callback. The callback's answer (a redirect).
    async fn sso(&self, idp: &Idp, b: &mut Browser, email: &str, claims: Value) -> Answer {
        let a = self.call(b, Method::POST, "/v1/accounts/sso/start", Some(json!({ "email": email }))).await;
        assert_eq!(a.status, StatusCode::OK, "{}", a.json);
        let url = url::Url::parse(a.json["url"].as_str().unwrap()).unwrap();
        let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
        assert_eq!((q["client_id"].as_str(), q["login_hint"].as_str(), q["code_challenge_method"].as_str()), ("roll-sso", email, "S256"));
        let state = q["state"].clone();
        idp.seen.lock().unwrap().insert(state.clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
        idp.scopes.lock().unwrap().insert(state.clone(), q["scope"].clone());
        *idp.next.lock().unwrap() = claims;
        let callback = url::Url::parse(&q["redirect_uri"]).unwrap();
        self.call(b, Method::GET, &format!("{}?code={state}&state={state}", callback.path()), None).await
    }
}

/// Enterprise-Managed Authorization's provider half (docs/accounts.md, "Enterprise-managed
/// authorization"): a connection whose admin turned it on asks for offline access at sign-in and
/// keeps what mints a fresh ID token; roll trades it at the provider (RFC 8693, as roll's client
/// there) for an ID-JAG naming another app, only for a person whose session came through that
/// connection; the provider's refusal is its error code alone; a back-channel logout or the toggle
/// turned off ends it, and says so to whoever holds what it made.
#[tokio::test]
async fn an_ema_connections_sign_in_gets_id_jags_until_it_ends() {
    use roll_accounts::ema::{IdJagAsk, IdJagError, SsoEnded};
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let ended: Arc<Mutex<Vec<String>>> = Default::default();
    let e2 = ended.clone();
    env.accounts.on_sso_ended(Box::new(move |e| e2.lock().unwrap().push(format!("{e:?}"))));
    let mut by_code = Browser::default();
    env.email_sign_in(&mut by_code, "bob@acme.test", Some(&env.invite("bob@acme.test").await)).await;
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme Okta", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"], "provision": true })).await.json;
    let id = conn["id"].as_str().unwrap().to_string();
    assert_eq!(conn["ema"], false, "off until its admin turns it on");
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    let turned = env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "ema": true })).await;
    assert_eq!((turned.status, &turned.json["ema"]), (StatusCode::OK, &json!(true)), "{}", turned.json);

    // Ada signs in through it: offline access is asked for. Her ID token lapses in half a minute,
    // so the first ID-JAG takes a fresh one from her refresh token.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut ada = Browser::default();
    env.sso(&idp, &mut ada, "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test", "exp": now + 30 })).await;
    assert!(idp.scopes.lock().unwrap().values().all(|s| s == "openid email profile offline_access"));
    let ada_id = env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    let session = env.accounts.sessions_of(&ada_id, "").unwrap()[0].id.clone();
    let bob_id = env.call(&mut by_code, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    let ask = |user: &str, session: Option<&str>| {
        let (a, user, session, id) = (env.accounts.clone(), user.to_string(), session.map(str::to_string), id.clone());
        async move { a.id_jag(IdJagAsk { user: &user, session: session.as_deref(), connection: &id, audience: "https://work.example/auth", resource: "https://work.example/mcp", scope: None }).await }
    };
    let jag = ask(&ada_id, None).await.unwrap();
    assert_eq!((jag.assertion.as_str(), jag.session.as_str()), ("idjag-00u-ada-for-https://work.example/auth", session.as_str()));
    assert!(!format!("{jag:?}").contains("idjag-"), "an ID-JAG never prints");
    assert_eq!(*idp.refreshes.lock().unwrap(), 1);
    let sent = idp.exchanges.lock().unwrap()[0].clone();
    for (k, v) in [("requested_token_type", "urn:ietf:params:oauth:token-type:id-jag"), ("subject_token_type", "urn:ietf:params:oauth:token-type:id_token"), ("audience", "https://work.example/auth"), ("resource", "https://work.example/mcp"), ("client_id", "roll-sso")] {
        assert_eq!(sent.get(k).map(String::as_str), Some(v), "{k}");
    }
    // In her session, the same; the renewed ID token is used as it is while it's fresh.
    assert!(ask(&ada_id, Some(&session)).await.is_ok());
    assert_eq!(*idp.refreshes.lock().unwrap(), 1);
    // Not for another session, nor for Bob, signed in another way: nothing is asked of the provider.
    let asked = idp.exchanges.lock().unwrap().len();
    assert!(matches!(ask(&ada_id, Some("ses_another")).await, Err(IdJagError::NotSignedIn(_))));
    assert!(matches!(ask(&bob_id, None).await, Err(IdJagError::NotSignedIn(_))));
    assert!(!env.accounts.sso_signed_in(&bob_id, None, &id).unwrap() && env.accounts.sso_signed_in(&ada_id, Some(&session), &id).unwrap());
    assert_eq!(idp.exchanges.lock().unwrap().len(), asked);
    // The provider's refusal is its error code, nothing it said besides.
    *idp.refuse_exchange.lock().unwrap() = true;
    match ask(&ada_id, None).await {
        Err(IdJagError::Refused(why)) => assert!(why.contains("access_denied") && !why.contains("rt-never-echoed"), "{why}"),
        other => panic!("{other:?}"),
    }
    *idp.refuse_exchange.lock().unwrap() = false;

    // Her provider signs her out (back-channel logout): what her session kept goes with it.
    let logout = {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let claims = json!({ "iss": issuer, "aud": "roll-sso", "iat": now, "exp": now + 120, "jti": format!("j-{}", rand_hex()), "sub": "00u-ada", "events": { "http://schemas.openid.net/event/backchannel-logout": {} } });
        let input = format!("{}.{}", b64(json!({ "alg": "ES256", "kid": "k1", "typ": "logout+jwt" }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let k = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &idp.key, &roll_crypto::ring::rand::SystemRandom::new()).unwrap();
        format!("{input}.{}", b64(k.sign(&roll_crypto::ring::rand::SystemRandom::new(), input.as_bytes()).unwrap().as_ref()))
    };
    let req = Request::builder().method(Method::POST).uri(format!("/v1/accounts/sso/{id}/backchannel-logout")).header("content-type", "application/x-www-form-urlencoded");
    assert_eq!(env.send(req.body(Body::from(format!("logout_token={logout}"))).unwrap()).await.status, StatusCode::OK);
    assert!(matches!(ask(&ada_id, None).await, Err(IdJagError::NotSignedIn(_))) && !env.accounts.sso_signed_in(&ada_id, None, &id).unwrap());
    assert_eq!(ended.lock().unwrap().last().map(String::as_str), Some(format!("{:?}", SsoEnded::Person(ada_id.clone())).as_str()));

    // Signed in again, then its admin turns it off: nothing kept answers, and holders are told.
    env.sso(&idp, &mut Browser::default(), "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test" })).await;
    assert!(ask(&ada_id, None).await.is_ok());
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "ema": false })).await.status, StatusCode::OK);
    assert!(matches!(ask(&ada_id, None).await, Err(IdJagError::NotSignedIn(_))));
    assert_eq!(ended.lock().unwrap().last().map(String::as_str), Some(format!("{:?}", SsoEnded::Connection(id.clone())).as_str()));
}

/// TXT records from a table.
#[derive(Default)]
struct Txt(Mutex<HashMap<String, Vec<String>>>);

impl roll_accounts::sso::TxtLookup for Txt {
    fn txt<'a>(&'a self, host: &'a str) -> std::pin::Pin<Box<dyn std::future::Future<Output = Vec<String>> + Send + 'a>> {
        let v = self.0.lock().unwrap().get(host).cloned().unwrap_or_default();
        Box::pin(async move { v })
    }
}

/// Enterprise SSO (docs/accounts.md, "SSO"): a connection's domains count once a TXT record
/// proves them; the provider's ID token (signature, issuer, audience, nonce, a verified email in
/// those domains) signs the person in, linking their account (an admin's only from their own
/// session; never over another subject's link); new people need an invite unless it provisions
/// them; with `enforce`, the domain signs in only that way and its other sessions end.
#[tokio::test]
async fn sso_signs_people_in_by_their_domain() {
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    // Ada (a person) and Root (an admin) have accounts already, by email code.
    let mut ada = Browser::default();
    env.email_sign_in(&mut ada, "ada@acme.test", Some(&env.invite("ada@acme.test").await)).await;
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@acme.test", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut root = Browser::default();
    env.email_sign_in(&mut root, "root@acme.test", Some(&root_invite)).await;

    assert_eq!(env.operator(Method::POST, "/v1/accounts/sso", json!({ "issuer": issuer, "client_id": "x", "client_secret": "y", "domains": ["gmail.com"] })).await.json["code"], "public_domain");
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme Okta", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["Acme.test"] })).await;
    assert_eq!(conn.status, StatusCode::CREATED, "{}", conn.json);
    assert!(conn.json.get("client_secret").is_none() && conn.json["redirect_uri"].as_str().unwrap().ends_with("/callback"), "{}", conn.json);
    let id = conn.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.operator(Method::POST, "/v1/accounts/sso", json!({ "issuer": issuer, "client_id": "x", "client_secret": "y", "domains": ["acme.test"] })).await.status, StatusCode::CONFLICT, "a domain has one connection");
    // Claimed, not proven: nothing routes to it until the TXT record is there.
    let start = |email: &str| {
        let (env, email) = (&env, email.to_string());
        async move { env.call(&mut Browser::default(), Method::POST, "/v1/accounts/sso/start", Some(json!({ "email": email }))).await.json["code"].clone() }
    };
    assert_eq!(start("ada@acme.test").await, "no_sso");
    assert_eq!(env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await.json["verified"], json!([]));
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn.json["dns"]["value"].as_str().unwrap().to_string()]);
    assert_eq!(env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await.json["verified"], json!(["acme.test"]));
    assert_eq!(start("eve@elsewhere.test").await, "no_sso");

    // Ada through the provider: her account, linked.
    let mut b = Browser::default();
    let a = env.sso(&idp, &mut b, "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test" })).await;
    assert_eq!(location(&a), "https://roll.test/dashboard");
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["email"], "ada@acme.test");
    let refused = |claims: Value| {
        let (env, idp) = (&env, &idp);
        async move { location(&env.sso(idp, &mut Browser::default(), "ada@acme.test", claims).await).to_string() }
    };
    // What the provider doesn't vouch for: an unverified email, another domain, another sign-in's
    // nonce; and another subject with Ada's address (reassigned there) doesn't take her account.
    assert!(refused(json!({ "sub": "00u-ada", "email": "ada@acme.test", "email_verified": false })).await.ends_with("error=unverified_email"));
    assert!(refused(json!({ "sub": "00u-x", "email": "mallory@evil.test" })).await.ends_with("error=domain"));
    assert!(refused(json!({ "sub": "00u-ada", "email": "ada@acme.test", "nonce": "another" })).await.ends_with("error=provider"));
    assert!(refused(json!({ "sub": "00u-new-ada", "email": "ada@acme.test" })).await.ends_with("error=linked_elsewhere"));
    // An admin's account isn't linked by its email: Root links from their own session first.
    assert!(location(&env.sso(&idp, &mut Browser::default(), "root@acme.test", json!({ "sub": "00u-root", "email": "root@acme.test" })).await).ends_with("error=link_required"));
    let a = env.call(&mut root, Method::POST, "/v1/accounts/sso/start", Some(json!({ "intent": "link" }))).await;
    let q: HashMap<String, String> = url::Url::parse(a.json["url"].as_str().unwrap()).unwrap().query_pairs().into_owned().collect();
    idp.seen.lock().unwrap().insert(q["state"].clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
    *idp.next.lock().unwrap() = json!({ "sub": "00u-root", "email": "root@acme.test" });
    let linked = env.call(&mut root, Method::GET, &format!("/v1/accounts/sso/{id}/callback?code={0}&state={0}", q["state"]), None).await;
    assert_eq!(location(&linked), "https://roll.test/dashboard/account");
    assert_eq!(location(&env.sso(&idp, &mut Browser::default(), "root@acme.test", json!({ "sub": "00u-root", "email": "root@acme.test" })).await), "https://roll.test/dashboard");
    // No account: an invite, or a connection that provisions (never an admin).
    assert!(refused(json!({ "sub": "00u-bob", "email": "bob@acme.test" })).await.ends_with("error=not_invited"));
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "provision": true })).await.status, StatusCode::OK);
    let mut bob = Browser::default();
    assert_eq!(location(&env.sso(&idp, &mut bob, "bob@acme.test", json!({ "sub": "00u-bob", "email": "bob@acme.test", "name": "Bob" })).await), "https://roll.test/dashboard");
    let me = env.call(&mut bob, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!((me.json["email"].as_str(), me.json["admin"].as_bool()), (Some("bob@acme.test"), Some(false)), "{}", me.json);

    // Enforced: the domain signs in only through the provider. Ada's email-code session ends;
    // her SSO session stays; an email code is refused at once (account or not); the operator's
    // token still works.
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "enforce": true })).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED, "the email-code session ended");
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK, "the SSO session stays");
    // Acted for with no session (`roll_auth::ActAsPerson`: a button pressed in chat), she's her
    // provider's to check, as her SSO sessions are: a second factor the company requires isn't
    // asked of someone who has none at roll to set up.
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "require_second_factor": true })).await.status, StatusCode::OK);
    let ada_id = env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.accounts.sessions().acting_lacks(&ada_id).await.unwrap(), None);
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "require_second_factor": false })).await.status, StatusCode::OK);
    // Her company's sign-in decides who she is: she can't move her address off the domain or
    // delete her account (her admin removes her).
    // (The session answer carries the CSRF token, as the dashboard reads it after a redirect.)
    let ada_handle = env.call(&mut b, Method::GET, "/v1/accounts/session", None).await.json["user"]["handle"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/email", Some(json!({ "email": "ada@elsewhere.test" }))).await.json["code"], "sso_required");
    assert_eq!(env.call(&mut b, Method::DELETE, "/v1/accounts/me", Some(json!({ "confirm": ada_handle }))).await.json["code"], "sso_required");
    for who in ["ada@acme.test", "nobody@acme.test"] {
        let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": who }))).await;
        assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("sso_required")), "{}", a.json);
    }
    assert_eq!(env.operator(Method::GET, "/v1/accounts/sso", json!({})).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut Browser::default(), Method::GET, "/v1/accounts", None).await.json["providers"]["sso"], true);

    // Removed: the domain is free again, and its people sign in other ways.
    assert_eq!(env.operator(Method::DELETE, &format!("/v1/accounts/sso/{id}"), json!({})).await.status, StatusCode::NO_CONTENT);
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@acme.test" }))).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
}

/// A visitor's sign-in through their organisation's SSO (roll apps' `access.sso` with `provider:
/// "sso"`): a page asks for their work email, whose domain picks the connection; the provider's
/// verified email and groups go to the product's gate, bound to the browser it began in, and no
/// account or session of roll's comes of it.
#[tokio::test]
async fn a_visitor_signs_in_through_their_organisations_sso() {
    struct Gate(Mutex<Vec<roll_accounts::Visitor>>);
    #[async_trait::async_trait]
    impl roll_accounts::VisitGate for Gate {
        async fn admit(&self, _request: &str, who: &roll_accounts::Visitor) -> Result<String, String> {
            self.0.lock().unwrap().push(who.clone());
            Ok("https://wiki.apps.test/__roll/visit?ticket=t".into())
        }
        async fn plausible(&self, request: &str) -> bool {
            request == "req"
        }
    }
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme Okta", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"] })).await;
    let id = conn.json["id"].as_str().unwrap().to_string();
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn.json["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    let gate = Arc::new(Gate(Mutex::new(Vec::new())));
    env.accounts.set_visit_gate(gate.clone());
    assert_eq!(env.accounts.visit_url("sso", "req", false).as_deref(), Some(format!("{API}/v1/accounts/sso/visit?r=req").as_str()));
    let mut b = Browser::default();
    // The page asks for their email; one no connection answers for, or a request the product
    // didn't make, stays on it (and costs no throttle or state).
    for q in ["r=req", "r=req&email=eve%40elsewhere.test", "r=forged&email=ann%40acme.test"] {
        let a = env.call(&mut b, Method::GET, &format!("/v1/accounts/sso/visit?{q}"), None).await;
        assert_eq!((a.status, a.headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok())), (StatusCode::OK, Some("text/html; charset=utf-8")));
    }
    let a = env.call(&mut b, Method::GET, "/v1/accounts/sso/visit?r=req&email=Ann%40Acme.test", None).await;
    assert_eq!(a.status, StatusCode::SEE_OTHER);
    let q: HashMap<String, String> = url::Url::parse(location(&a)).unwrap().query_pairs().into_owned().collect();
    assert_eq!(q["login_hint"], "ann@acme.test");
    idp.seen.lock().unwrap().insert(q["state"].clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
    *idp.next.lock().unwrap() = json!({ "sub": "00u-ann", "email": "ann@acme.test", "groups": ["Eng", "Ops"] });
    let callback = url::Url::parse(&q["redirect_uri"]).unwrap().path().to_string();
    // Another browser with the link: not this sign-in.
    let stolen = env.call(&mut Browser::default(), Method::GET, &format!("{callback}?code={0}&state={0}", q["state"]), None).await;
    assert_eq!(stolen.status, StatusCode::SEE_OTHER, "an ordinary failed sign-in, not the visit");
    assert!(gate.0.lock().unwrap().is_empty());
    let a = env.call(&mut b, Method::GET, "/v1/accounts/sso/visit?r=req&email=ann%40acme.test", None).await;
    let q: HashMap<String, String> = url::Url::parse(location(&a)).unwrap().query_pairs().into_owned().collect();
    idp.seen.lock().unwrap().insert(q["state"].clone(), (q["nonce"].clone(), q["code_challenge"].clone()));
    let done = env.call(&mut b, Method::GET, &format!("{callback}?code={0}&state={0}", q["state"]), None).await;
    assert_eq!((done.status, location(&done)), (StatusCode::SEE_OTHER, "https://wiki.apps.test/__roll/visit?ticket=t"));
    assert!(b.cookies.is_empty(), "no session of roll's, and the visit's cookie gone: {:?}", b.cookies);
    let who = gate.0.lock().unwrap()[0].clone();
    assert_eq!((who.provider.as_str(), who.email.as_str(), who.groups.clone()), ("sso", "ann@acme.test", vec!["eng".to_string(), "ops".to_string()]));
    assert_eq!(who.subject, format!("{id}:00u-ann"));
}

/// SCIM (docs/accounts.md, "SCIM"): a connection's token lets its provider create people in its
/// verified domains (never admins, never elsewhere), find them by userName, and deactivate them,
/// which ends their sessions at once; a new token or a removed connection stops the old one.
#[tokio::test]
async fn scim_provisions_and_deactivates_people() {
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@acme.test", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let root = env.email_sign_in(&mut Browser::default(), "root@acme.test", Some(&root_invite)).await.json["user"]["id"].as_str().unwrap().to_string();
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"] })).await.json;
    let id = conn["id"].as_str().unwrap().to_string();
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    let made = env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/scim"), json!({})).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.json);
    let token = made.json["token"].as_str().unwrap().to_string();
    assert!(made.json["base_url"].as_str().unwrap().ends_with("/v1/accounts/scim/v2"));

    let scim = |method: Method, path: String, body: Option<Value>, token: String| {
        let env = &env;
        async move {
            let req = Request::builder().method(method).uri(format!("/v1/accounts/scim/v2{path}")).header("authorization", format!("Bearer {token}")).header("content-type", "application/scim+json");
            env.send(req.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap()).await
        }
    };
    assert_eq!(scim(Method::GET, "/ServiceProviderConfig".into(), None, token.clone()).await.status, StatusCode::OK);
    assert_eq!(scim(Method::GET, "/Users".into(), None, "rlp_wrong".into()).await.status, StatusCode::UNAUTHORIZED);
    // Who it is comes before what they send.
    let long = json!({ "pad": "x".repeat(roll_accounts::scim_groups::BODY_MAX) });
    assert_eq!(scim(Method::POST, "/Users".into(), Some(long.clone()), "rlp_wrong".into()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(scim(Method::POST, "/Users".into(), Some(long), token.clone()).await.status, StatusCode::PAYLOAD_TOO_LARGE);

    // Carol, made by the provider: not an admin, active, found by her userName.
    let carol = scim(Method::POST, "/Users".into(), Some(json!({ "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"], "userName": "carol@acme.test", "name": { "givenName": "Carol", "familyName": "Shaw" }, "externalId": "00u-carol", "active": true })), token.clone()).await;
    assert_eq!(carol.status, StatusCode::CREATED, "{}", carol.json);
    assert_eq!(carol.headers.get(header::CONTENT_TYPE).unwrap(), "application/scim+json");
    let carol_id = carol.json["id"].as_str().unwrap().to_string();
    assert_eq!((carol.json["active"].as_bool(), carol.json["displayName"].as_str(), carol.json["externalId"].as_str()), (Some(true), Some("Carol Shaw"), Some("00u-carol")));
    assert_eq!(scim(Method::POST, "/Users".into(), Some(json!({ "userName": "carol@acme.test" })), token.clone()).await.json["scimType"], "uniqueness");
    assert_eq!(scim(Method::POST, "/Users".into(), Some(json!({ "userName": "eve@elsewhere.test" })), token.clone()).await.status, StatusCode::BAD_REQUEST, "outside its domains");
    let found = scim(Method::GET, "/Users?filter=userName%20eq%20%22carol@acme.test%22".into(), None, token.clone()).await;
    assert_eq!((found.json["totalResults"].as_u64(), found.json["Resources"][0]["id"].as_str()), (Some(1), Some(carol_id.as_str())), "{}", found.json);
    // The admin is roll's to manage: invisible to SCIM.
    assert_eq!(scim(Method::GET, format!("/Users/{root}"), None, token.clone()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(scim(Method::GET, "/Users".into(), None, token.clone()).await.json["totalResults"], 1, "Carol only");

    // Other products hear of each deactivation from the outbox (docs/accounts.md, "Offboarding":
    // rolld ends her leases, shares and sandboxes); a reactivation gives nothing back, so it's silent.
    let offboarded = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let heard = offboarded.clone();
    env.accounts.on_offboarded("heard", Box::new(move |user| {
        heard.lock().unwrap().push(user.to_string());
        Ok(())
    }));

    // Carol signs in; deactivated by the provider (Entra's string), her session ends at once.
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "carol@acme.test", None).await;
    let carol_handle = env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["handle"].as_str().unwrap().to_string();
    // The provider manages her: she can't move her account to another address or delete it.
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/email", Some(json!({ "email": "carol@elsewhere.test" }))).await.json["code"], "managed");
    assert_eq!(env.call(&mut b, Method::DELETE, "/v1/accounts/me", Some(json!({ "confirm": carol_handle }))).await.json["code"], "managed");
    let off = scim(Method::PATCH, format!("/Users/{carol_id}"), Some(json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": [{ "op": "Replace", "path": "active", "value": "False" }] })), token.clone()).await;
    assert_eq!((off.status, off.json["active"].as_bool()), (StatusCode::OK, Some(false)), "{}", off.json);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED, "her session ended");
    let on = scim(Method::PATCH, format!("/Users/{carol_id}"), Some(json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": [{ "op": "replace", "value": { "active": true } }] })), token.clone()).await;
    assert_eq!(on.json["active"], true);
    assert_eq!(scim(Method::DELETE, format!("/Users/{carol_id}"), None, token.clone()).await.status, StatusCode::NO_CONTENT);
    assert_eq!(scim(Method::GET, format!("/Users/{carol_id}"), None, token.clone()).await.json["active"], false, "DELETE deactivates");
    assert_eq!(*offboarded.lock().unwrap(), [carol_id.as_str(), carol_id.as_str()], "the PATCH and the DELETE, not the reactivation");

    // Entra's userName is often a UPN, not the address: roll's address is the primary email,
    // and the UPN finds the person.
    let dave = scim(Method::POST, "/Users".into(), Some(json!({ "userName": "d.ruiz@acme.onmicrosoft.example", "emails": [{ "value": "dave@acme.test", "primary": true, "type": "work" }], "displayName": "Dave Ruiz" })), token.clone()).await;
    assert_eq!((dave.status, dave.json["emails"][0]["value"].as_str()), (StatusCode::CREATED, Some("dave@acme.test")), "{}", dave.json);
    assert!(dave.headers.get(header::LOCATION).is_some(), "201 says where");
    let dave_id = dave.json["id"].as_str().unwrap().to_string();
    let by_upn = scim(Method::GET, "/Users?filter=userName%20eq%20%22d.ruiz@acme.onmicrosoft.example%22".into(), None, token.clone()).await;
    assert_eq!(by_upn.json["Resources"][0]["id"].as_str(), Some(dave_id.as_str()), "{}", by_upn.json);
    // A deactivation roll can't read is refused, never silently nothing; a remove of what roll
    // keeps nothing of goes through with the rest.
    let patch = |ops: Value| json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": ops });
    assert_eq!(scim(Method::PATCH, format!("/Users/{dave_id}"), Some(patch(json!([{ "op": "replace", "path": "active", "value": "no" }]))), token.clone()).await.status, StatusCode::BAD_REQUEST);
    let mixed = scim(Method::PATCH, format!("/Users/{dave_id}"), Some(patch(json!([{ "op": "Remove", "path": "title" }, { "op": "Replace", "path": "active", "value": "False" }]))), token.clone()).await;
    assert_eq!((mixed.status, mixed.json["active"].as_bool()), (StatusCode::OK, Some(false)), "{}", mixed.json);
    // An admin's disable is roll's: SCIM can't lift it.
    let ruth = scim(Method::POST, "/Users".into(), Some(json!({ "userName": "ruth@acme.test" })), token.clone()).await.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/users/{ruth}"), json!({ "disabled": true })).await.status, StatusCode::OK);
    assert_eq!(scim(Method::PATCH, format!("/Users/{ruth}"), Some(patch(json!([{ "op": "replace", "path": "active", "value": true }]))), token.clone()).await.status, StatusCode::FORBIDDEN);
    assert_eq!(scim(Method::GET, format!("/Users/{ruth}"), None, token.clone()).await.json["active"], false);
    // What roll's SCIM doesn't serve is a SCIM 404 to the token (a 401 would read as a bad token).
    assert_eq!(scim(Method::GET, "/Groups".into(), None, token.clone()).await.status, StatusCode::NOT_FOUND);
    assert_eq!(scim(Method::GET, "/Groups".into(), None, "rlp_wrong".into()).await.status, StatusCode::UNAUTHORIZED);

    // A new token stops the old one; removing the connection stops SCIM.
    let token2 = env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/scim"), json!({})).await.json["token"].as_str().unwrap().to_string();
    assert_eq!(scim(Method::GET, "/Users".into(), None, token.clone()).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(scim(Method::GET, "/Users".into(), None, token2.clone()).await.status, StatusCode::OK);

    // A leaked token (scanners find it by its checksum) stops at once, and the connection says
    // where it was found until a new one is made.
    assert!(roll_auth::credentials::checksum_ok(&token2), "a SCIM token is checksummed: {}", &token2[..4]);
    let revoked = env.accounts.revoke_leaked_scim(&token2, "found in acme/app (README.md)");
    assert!(revoked.is_some_and(|w| w.contains("SCIM token")));
    assert_eq!(env.accounts.revoke_leaked_scim(&token2, "again"), None, "only a live token is revoked");
    assert_eq!(scim(Method::GET, "/Users".into(), None, token2.clone()).await.status, StatusCode::UNAUTHORIZED);
    let listed = env.operator(Method::GET, "/v1/accounts/sso", json!({})).await.json;
    let c = listed.as_array().unwrap().iter().find(|c| c["id"] == id.as_str()).unwrap().clone();
    assert_eq!((c["scim"].clone(), c["scim_leaked"].clone()), (json!(false), json!("found in acme/app (README.md)")));
    let token3 = env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/scim"), json!({})).await.json["token"].as_str().unwrap().to_string();
    assert_eq!(scim(Method::GET, "/Users".into(), None, token3).await.status, StatusCode::OK);
    let listed = env.operator(Method::GET, "/v1/accounts/sso", json!({})).await.json;
    assert_eq!(listed.as_array().unwrap().iter().find(|c| c["id"] == id.as_str()).unwrap()["scim_leaked"], Value::Null);
    env.operator(Method::DELETE, &format!("/v1/accounts/sso/{id}"), json!({})).await;
    assert_eq!(scim(Method::GET, "/Users".into(), None, token2).await.status, StatusCode::UNAUTHORIZED);
}

/// The workspace as rolld hands it to SCIM (`rolld::workspace::Directory`): each change one write.
struct Groups(Arc<roll_workspace::Workspace>);

fn dir_err(e: roll_workspace::Error) -> roll_accounts::scim_groups::DirError {
    use roll_accounts::scim_groups::DirError;
    match e {
        roll_workspace::Error::NotFound(m) => DirError::NotFound(m),
        roll_workspace::Error::Conflict(m) => DirError::Conflict(m),
        roll_workspace::Error::TooMany(m) | roll_workspace::Error::Limit(m) => DirError::TooMany(m),
        e => DirError::Internal(e.to_string()),
    }
}

impl roll_accounts::scim_groups::Directory for Groups {
    fn list(&self, conn: &str, filter: Option<(&str, &str)>, offset: i64, count: i64) -> Result<(i64, Vec<roll_accounts::scim_groups::DirGroup>), roll_accounts::scim_groups::DirError> {
        let (n, page) = self.0.scim_groups(conn, filter, offset, count).map_err(dir_err)?;
        Ok((n, page.into_iter().map(|g| roll_accounts::scim_groups::DirGroup { id: g.id, name: g.name, external_id: g.external_id, members: vec![], created_at: g.created_at }).collect()))
    }
    fn get(&self, conn: &str, id: &str, members: bool) -> Result<roll_accounts::scim_groups::DirGroup, roll_accounts::scim_groups::DirError> {
        let (g, m) = self.0.scim_group(conn, id, members).map_err(dir_err)?;
        Ok(roll_accounts::scim_groups::DirGroup { id: g.id, name: g.name, external_id: g.external_id, members: m.into_iter().map(|m| (m.user, m.handle)).collect(), created_at: g.created_at })
    }
    fn create(&self, conn: &str, name: &str, external_id: Option<&str>, members: &[String]) -> Result<(roll_accounts::scim_groups::DirGroup, roll_accounts::scim_groups::Counts), roll_accounts::scim_groups::DirError> {
        let (g, c) = self.0.scim_create(conn, name, external_id, members).map_err(dir_err)?;
        Ok((roll_accounts::scim_groups::DirGroup { id: g.id, name: g.name, external_id: g.external_id, members: vec![], created_at: g.created_at }, roll_accounts::scim_groups::Counts { added: c.added, removed: c.removed, skipped: c.skipped }))
    }
    fn patch(&self, conn: &str, id: &str, ops: &[roll_accounts::scim_groups::GroupOp]) -> Result<roll_accounts::scim_groups::Counts, roll_accounts::scim_groups::DirError> {
        use roll_accounts::scim_groups::GroupOp as A;
        use roll_workspace::GroupOp as W;
        let ops: Vec<W> = ops.iter().map(|o| match o { A::Add(l) => W::AddMembers(l.clone()), A::Remove(l) => W::RemoveMembers(l.clone()), A::Replace(l) => W::ReplaceMembers(l.clone()), A::Rename(n) => W::Rename(n.clone()), A::ExternalId(x) => W::ExternalId(x.clone()) }).collect();
        let c = self.0.scim_patch(conn, id, &ops).map_err(dir_err)?;
        Ok(roll_accounts::scim_groups::Counts { added: c.added, removed: c.removed, skipped: c.skipped })
    }
    fn delete(&self, conn: &str, id: &str) -> Result<(), roll_accounts::scim_groups::DirError> {
        self.0.scim_delete(conn, id).map_err(dir_err)
    }
    fn forget_connection(&self, conn: &str) -> Result<(), roll_accounts::scim_groups::DirError> {
        self.0.forget_connection_groups(conn).map(|_| ()).map_err(dir_err)
    }
}

/// docs/members-v1-1.md, "SCIM Groups": off until an admin turns a connection's groups on; then the
/// provider's group is one roll group whose members it keeps. Adding someone gives them the
/// group's project role at once and taking them out (Entra's path form, a PUT, a DELETE) takes it;
/// people the connection doesn't reach are skipped, and the bounds hold.
#[tokio::test]
async fn scim_groups_give_and_take_a_projects_role() {
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@acme.test", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let root = env.email_sign_in(&mut Browser::default(), "root@acme.test", Some(&root_invite)).await.json["user"]["id"].as_str().unwrap().to_string();
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"] })).await.json;
    let id = conn["id"].as_str().unwrap().to_string();
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    let token = env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/scim"), json!({})).await.json["token"].as_str().unwrap().to_string();
    let dir = tempfile::tempdir().unwrap();
    let ws = Arc::new(roll_workspace::Workspace::new(code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap()).unwrap());
    env.accounts.set_directory(Arc::new(Groups(ws.clone())));
    let project = ws.create("", "shop", "", None).unwrap().id;
    let scim = |method: Method, path: String, body: Option<String>| {
        let (env, token) = (&env, token.clone());
        async move {
            let req = Request::builder().method(method).uri(format!("/v1/accounts/scim/v2{path}")).header("authorization", format!("Bearer {token}")).header("content-type", "application/scim+json");
            env.send(req.body(body.map_or(Body::empty(), Body::from)).unwrap()).await
        }
    };
    let patch = |ops: Value| Some(json!({ "schemas": ["urn:ietf:params:scim:api:messages:2.0:PatchOp"], "Operations": ops }).to_string());
    let mut people = vec![];
    for who in ["carol", "dave"] {
        people.push(scim(Method::POST, "/Users".into(), Some(json!({ "userName": format!("{who}@acme.test") }).to_string())).await.json["id"].as_str().unwrap().to_string());
    }
    let (carol, dave) = (people[0].clone(), people[1].clone());

    // Off by default: a SCIM 404, and the config describes users only.
    let eng = json!({ "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"], "displayName": "eng", "externalId": "okta-eng", "members": [{ "value": carol }, { "value": root }, { "value": "usr_nobody" }] }).to_string();
    assert_eq!(scim(Method::POST, "/Groups".into(), Some(eng.clone())).await.status, StatusCode::NOT_FOUND);
    assert_eq!(scim(Method::GET, "/ResourceTypes".into(), None).await.json["totalResults"], 1);
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "groups": true })).await.json["groups"], true);
    assert_eq!(scim(Method::GET, "/ResourceTypes".into(), None).await.json["totalResults"], 2);

    // Made with carol; the admin and the unknown id are skipped, never an error.
    let made = scim(Method::POST, "/Groups".into(), Some(eng.clone())).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.json);
    let group = made.json["id"].as_str().unwrap().to_string();
    assert_eq!(made.json["members"].as_array().unwrap().iter().map(|m| m["value"].as_str().unwrap()).collect::<Vec<_>>(), vec![carol.as_str()]);
    assert_eq!(scim(Method::POST, "/Groups".into(), Some(eng)).await.json["scimType"], "uniqueness");
    let found = scim(Method::GET, "/Groups?filter=displayName%20eq%20%22eng%22&excludedAttributes=members".into(), None).await;
    assert_eq!((found.json["totalResults"].as_i64(), found.json["Resources"][0]["id"].as_str()), (Some(1), Some(group.as_str())), "{}", found.json);
    ws.set_group_role(&roll_workspace::Actor::operator(), &project, &group, "developer", None).unwrap();
    assert!(ws.reaches(&project, &carol).unwrap() && !ws.reaches(&project, &dave).unwrap());

    // Okta adds dave; Entra removes carol by its path form: each takes effect at once.
    let r = scim(Method::PATCH, format!("/Groups/{group}"), patch(json!([{ "op": "add", "path": "members", "value": [{ "value": dave }] }]))).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.json);
    assert!(ws.reaches(&project, &dave).unwrap());
    assert_eq!(scim(Method::PATCH, format!("/Groups/{group}"), patch(json!([{ "op": "Remove", "path": format!("members[value eq \"{carol}\"]") }]))).await.status, StatusCode::OK);
    assert!(!ws.reaches(&project, &carol).unwrap(), "removed from the group, she's out of the project");
    // A PUT replaces the members: carol back, dave out.
    let put = json!({ "schemas": ["urn:ietf:params:scim:schemas:core:2.0:Group"], "displayName": "eng", "members": [{ "value": carol }] }).to_string();
    assert_eq!(scim(Method::PUT, format!("/Groups/{group}"), Some(put)).await.status, StatusCode::OK);
    assert!(ws.reaches(&project, &carol).unwrap() && !ws.reaches(&project, &dave).unwrap());

    // Bounds: a body that is too long isn't read; too many members or operations change nothing.
    let huge = format!("{{\"pad\": \"{}\"}}", "x".repeat(roll_accounts::scim_groups::BODY_MAX));
    assert_eq!(scim(Method::PATCH, format!("/Groups/{group}"), Some(huge)).await.status, StatusCode::PAYLOAD_TOO_LARGE);
    let many: Vec<Value> = (0..=roll_accounts::scim_groups::MEMBERS_PER_REQUEST).map(|i| json!({ "value": format!("usr_{i}") })).collect();
    assert_eq!(scim(Method::PATCH, format!("/Groups/{group}"), patch(json!([{ "op": "add", "path": "members", "value": many }]))).await.json["scimType"], "tooMany");
    let ops: Vec<Value> = (0..=roll_accounts::scim_groups::OPS_MAX).map(|_| json!({ "op": "remove", "path": "members", "value": [{ "value": carol }] })).collect();
    assert_eq!(scim(Method::PATCH, format!("/Groups/{group}"), patch(json!(ops))).await.json["scimType"], "tooMany");
    assert!(ws.reaches(&project, &carol).unwrap());

    // Deleted by the provider: its people lose its role, and it's gone.
    assert_eq!(scim(Method::DELETE, format!("/Groups/{group}"), None).await.status, StatusCode::NO_CONTENT);
    assert!(!ws.reaches(&project, &carol).unwrap());
    assert_eq!(scim(Method::GET, format!("/Groups/{group}"), None).await.status, StatusCode::NOT_FOUND);
}

/// Account events, as rolld's audit log gets them (docs/accounts.md, "Audit").
#[derive(Default)]
struct Events(Mutex<Vec<roll_accounts::audit::AccountEvent>>);

impl roll_accounts::audit::Audit for Events {
    fn record(&self, e: roll_accounts::audit::AccountEvent) {
        self.0.lock().unwrap().push(e);
    }
    fn client_ip(&self, _req: &Request<Body>) -> Option<std::net::IpAddr> {
        Some("203.0.113.7".parse().unwrap())
    }
    // As rolld answers it: the events about the person, newest first.
    fn activity(&self, user: &str, _before: Option<i64>, limit: usize) -> Vec<roll_accounts::audit::Activity> {
        let all = self.0.lock().unwrap();
        all.iter()
            .enumerate()
            .rev()
            .filter(|(_, e)| e.target.as_deref() == Some(user))
            .take(limit)
            .map(|(i, e)| roll_accounts::audit::Activity { at: i as i64, action: e.action.clone(), actor: e.actor.clone(), ok: e.ok, status: e.status, ip: e.ip.map(|i| i.to_string()), user_agent: e.user_agent.clone(), detail: e.detail.clone() })
            .collect()
    }
}

/// Who signed in and how, who failed to, and every change to accounts go to the audit log, with
/// the client's address and the actor; never a code or a token.
#[tokio::test]
async fn account_events_are_audited() {
    let env = Env::new().await;
    let events = Arc::new(Events::default());
    env.accounts.set_audit(events.clone());
    let invite = env.invite("ada@example.com").await;
    let mut adab = Browser::default();
    let ada = env.email_sign_in(&mut adab, "ada@example.com", Some(&invite)).await.json["user"]["id"].as_str().unwrap().to_string();
    // A wrong code for her account: a refused sign-in, by nobody known, in her log.
    let mut b = Browser::default();
    let started = env.call(&mut b, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com" }))).await;
    // The code is made after the answer (its timing says nothing): wait for its mail.
    for _ in 0..200 {
        if read_codes(&env.outbox, "ada@example.com").len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let wrong = env.call(&mut b, Method::POST, "/v1/accounts/email/verify", Some(json!({ "challenge": started.json["challenge"], "code": "000000" }))).await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    // Her own security log: her account made, her sign-in, the refused code, and her own change,
    // newest first.
    assert_eq!(env.call(&mut adab, Method::PATCH, "/v1/accounts/me", Some(json!({ "name": "Ada L." }))).await.status, StatusCode::OK);
    let log = env.call(&mut adab, Method::GET, "/v1/accounts/me/activity", None).await;
    let rows = log.json["events"].as_array().unwrap();
    let actions: Vec<(&str, bool)> = rows.iter().map(|e| (e["action"].as_str().unwrap(), e["ok"].as_bool().unwrap())).collect();
    assert_eq!(actions, [("PATCH /v1/accounts/me", true), ("sign_in", false), ("sign_in", true), ("user.create", true)], "{}", log.json);
    assert_eq!((rows[1]["actor"].as_str(), rows[1]["detail"]["refused"].as_str()), (Some("anonymous"), Some("bad_code")));
    assert_eq!((rows[2]["detail"]["method"].as_str(), rows[2]["ip"].as_str()), (Some("email"), Some("203.0.113.7")));
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/users/{ada}"), json!({ "disabled": true })).await.status, StatusCode::OK);
    // An unusual method is `other`.
    env.operator(Method::from_bytes(b"UNUSUAL").unwrap(), &format!("/v1/accounts/users/{ada}"), json!({})).await;

    let got = events.0.lock().unwrap().clone();
    let find = |f: &dyn Fn(&roll_accounts::audit::AccountEvent) -> bool| got.iter().find(|e| f(e)).cloned().unwrap_or_else(|| panic!("{got:#?}"));
    // The invite: who, from where, the address it's for and the invite it made.
    let made = find(&|e| e.action == "POST /v1/accounts/invites");
    assert_eq!((made.actor.as_str(), made.ok, made.ip.map(|i| i.to_string())), ("operator", true, Some("203.0.113.7".into())));
    assert_eq!(made.detail["set"]["email"], "ada@example.com");
    assert!(made.target.as_deref().is_some_and(|t| t.starts_with("inv_")), "{made:?}");
    // Its use made an account, then signed her in.
    let created = find(&|e| e.action == "user.create");
    assert_eq!((created.target.as_deref(), created.detail["via"].as_str()), (Some(ada.as_str()), Some("invite")));
    let signed = find(&|e| e.action == "sign_in" && e.ok);
    assert_eq!((signed.actor.as_str(), signed.detail["method"].as_str()), (ada.as_str(), Some("email")));
    let refused = find(&|e| e.action == "sign_in" && !e.ok);
    assert_eq!((refused.actor.as_str(), refused.target.as_deref(), refused.detail["refused"].as_str(), refused.status), ("anonymous", Some(ada.as_str()), Some("bad_code"), 400));
    // The disable says what it set.
    let off = find(&|e| e.action == "PATCH /v1/accounts/users/{id}");
    assert_eq!((off.actor.as_str(), off.target.as_deref(), off.detail["set"]["disabled"].as_bool()), ("operator", Some(ada.as_str()), Some(true)));
    assert_eq!(find(&|e| e.method == "other").action, "other /v1/accounts/users/{id}");
    let all = serde_json::to_string(&got).unwrap();
    assert!(!all.contains("UNUSUAL") && !all.contains(&invite) && !all.contains(&newest_code(&env.outbox, "ada@example.com")), "never a token or a code");
}

/// A passkey on a device, in software: a P-256 key, attestation `none`, its own sign count.
struct Authenticator {
    key: roll_crypto::ring::signature::EcdsaKeyPair,
    credential: Vec<u8>,
    count: u32,
    /// Flags besides user presence: `UV` (0x04), `BS` (0x10, synced).
    flags: u8,
    /// Its model (AAGUID).
    aaguid: [u8; 16],
}

impl Authenticator {
    fn new(flags: u8) -> Authenticator {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair};
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &rng).unwrap();
        Authenticator { key, credential: (0..32).map(|i| i as u8 ^ 0x5a).collect(), count: 0, flags, aaguid: [0; 16] }
    }
    fn b64(b: &[u8]) -> String {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    }
    /// Its public key as COSE: {1: 2, 3: -7, -1: 1, -2: x, -3: y}.
    fn cose(&self) -> Vec<u8> {
        use roll_crypto::ring::signature::KeyPair;
        let p = self.key.public_key().as_ref();
        let mut c = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
        c.extend_from_slice(&p[1..33]);
        c.extend_from_slice(&[0x22, 0x58, 0x20]);
        c.extend_from_slice(&p[33..65]);
        c
    }
    fn auth_data(&self, rp: &str, new: bool) -> Vec<u8> {
        let mut d = Sha256::digest(rp.as_bytes()).to_vec();
        d.push(0x01 | self.flags | if new { 0x40 } else { 0 });
        d.extend_from_slice(&self.count.to_be_bytes());
        if new {
            d.extend_from_slice(&self.aaguid);
            d.extend_from_slice(&(self.credential.len() as u16).to_be_bytes());
            d.extend_from_slice(&self.credential);
            d.extend_from_slice(&self.cose());
        }
        d
    }
    fn client(kind: &str, options: &Value, origin: &str) -> Vec<u8> {
        json!({ "type": kind, "challenge": options["publicKey"]["challenge"], "origin": origin, "crossOrigin": false }).to_string().into_bytes()
    }
    /// `navigator.credentials.create`, as the browser answers it.
    fn create(&mut self, options: &Value) -> Value {
        let rp = options["publicKey"]["rp"]["id"].as_str().unwrap().to_string();
        let data = self.auth_data(&rp, true);
        let mut att = vec![0xa3, 0x63, b'f', b'm', b't', 0x64, b'n', b'o', b'n', b'e', 0x67];
        att.extend_from_slice(b"attStmt");
        att.extend_from_slice(&[0xa0, 0x68]);
        att.extend_from_slice(b"authData");
        att.extend_from_slice(&[0x58, data.len() as u8]);
        att.extend_from_slice(&data);
        let id = Self::b64(&self.credential);
        json!({ "id": id, "rawId": id, "type": "public-key", "response": { "clientDataJSON": Self::b64(&Self::client("webauthn.create", options, WEB)), "attestationObject": Self::b64(&att) } })
    }
    /// `navigator.credentials.create` with a `packed` attestation signed by `signer`, whose
    /// certificate is `cert` (a hardware key proving its model).
    fn create_packed(&mut self, options: &Value, signer: &roll_crypto::ring::signature::EcdsaKeyPair, cert: &[u8]) -> Value {
        let rp = options["publicKey"]["rp"]["id"].as_str().unwrap().to_string();
        let data = self.auth_data(&rp, true);
        let client = Self::client("webauthn.create", options, WEB);
        let mut msg = data.clone();
        msg.extend_from_slice(&Sha256::digest(&client));
        let sig = signer.sign(&roll_crypto::ring::rand::SystemRandom::new(), &msg).unwrap();
        let bytes = |b: &[u8]| {
            let mut v = if b.len() < 24 { vec![0x40 | b.len() as u8] } else if b.len() < 256 { vec![0x58, b.len() as u8] } else { let mut h = vec![0x59]; h.extend_from_slice(&(b.len() as u16).to_be_bytes()); h };
            v.extend_from_slice(b);
            v
        };
        let text = |t: &str| {
            let mut v = vec![0x60 | t.len() as u8];
            v.extend_from_slice(t.as_bytes());
            v
        };
        let mut att = vec![0xa3];
        att.extend(text("fmt"));
        att.extend(text("packed"));
        att.extend(text("attStmt"));
        att.push(0xa3);
        att.extend(text("alg"));
        att.push(0x26);
        att.extend(text("sig"));
        att.extend(bytes(sig.as_ref()));
        att.extend(text("x5c"));
        att.push(0x81);
        att.extend(bytes(cert));
        att.extend(text("authData"));
        att.extend(bytes(&data));
        let id = Self::b64(&self.credential);
        json!({ "id": id, "rawId": id, "type": "public-key", "response": { "clientDataJSON": Self::b64(&client), "attestationObject": Self::b64(&att) } })
    }

    /// `navigator.credentials.get` at `origin`: the count goes up, the data is signed.
    fn get(&mut self, options: &Value, origin: &str) -> Value {
        self.count += 1;
        let data = self.auth_data(options["publicKey"]["rpId"].as_str().unwrap(), false);
        let client = Self::client("webauthn.get", options, origin);
        let mut msg = data.clone();
        msg.extend_from_slice(&Sha256::digest(&client));
        let sig = self.key.sign(&roll_crypto::ring::rand::SystemRandom::new(), &msg).unwrap();
        let id = Self::b64(&self.credential);
        json!({ "id": id, "rawId": id, "type": "public-key", "response": { "clientDataJSON": Self::b64(&client), "authenticatorData": Self::b64(&data), "signature": Self::b64(sig.as_ref()) } })
    }
}

/// Passkeys (docs/accounts.md, "Passkeys"): made on the account page, they sign a person in on
/// their own when the authenticator verified them, or give the second factor a sign-in owes. A
/// challenge is used once and only for the sign-in it was made for; another site's, an unverified
/// or a copied (counter going back) passkey is refused.
#[tokio::test]
async fn passkeys_sign_people_in_on_their_own_or_as_a_second_factor() {
    let env = Env::new().await;
    let events = Arc::new(Events::default());
    env.accounts.set_audit(events.clone());
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts", None).await.json["providers"]["passkey"], true);

    // Made on the account page: for roll's dashboard, discoverable, no attestation.
    let opts = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    assert_eq!((opts["publicKey"]["rp"]["id"].as_str(), opts["publicKey"]["attestation"].as_str(), opts["publicKey"]["authenticatorSelection"]["residentKey"].as_str()), (Some("roll.test"), Some("none"), Some("required")), "{opts}");
    let mut phone = Authenticator::new(0x04 | 0x10);
    let made = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": opts["id"], "name": "Ada's phone", "credential": phone.create(&opts) }))).await;
    assert_eq!((made.status, made.json["synced"].as_bool()), (StatusCode::CREATED, Some(true)), "{}", made.json);
    let again = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": opts["id"], "name": "again", "credential": phone.create(&opts) }))).await;
    assert_eq!((again.status, again.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("passkey")), "a challenge is used once");
    let pk = made.json["id"].as_str().unwrap().to_string();

    // On its own: any passkey the browser holds for roll, verified by the authenticator.
    let mut c = Browser::default();
    let o = env.call(&mut c, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    assert_eq!((o["publicKey"]["userVerification"].as_str(), o["publicKey"]["allowCredentials"].as_array().map(Vec::len)), (Some("required"), Some(0)), "{o}");
    let a = env.call(&mut c, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": phone.get(&o, WEB) }))).await;
    assert_eq!((a.status, a.json["status"].as_str(), a.json["user"]["email"].as_str()), (StatusCode::OK, Some("signed_in"), Some("ada@example.com")), "{}", a.json);
    assert_eq!(env.call(&mut c, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);
    // Her sessions say how each signed in: this one with the passkey, the first by email code.
    let sessions = env.call(&mut c, Method::GET, "/v1/accounts/me/sessions", None).await.json;
    let how: Vec<(Value, Value, Value)> = sessions.as_array().unwrap().iter().map(|s| (s["current"].clone(), s["method"].clone(), s["passkey"].clone())).collect();
    assert_eq!(how, [(json!(true), json!("passkey"), json!(true)), (json!(false), json!("email"), json!(false))], "{sessions}");
    // Refused: another site's origin, an authenticator that didn't verify the person, a copied key.
    let refused = |browser: &mut Browser, credential: Value, id: Value| {
        let env = &env;
        let mut b = std::mem::take(browser);
        async move { (env.call(&mut b, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": id, "credential": credential }))).await, b) }
    };
    let mut d = Browser::default();
    let o = env.call(&mut d, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    let (a, mut d) = refused(&mut d, phone.get(&o, "https://evil.test"), o["id"].clone()).await;
    assert_eq!((a.status, a.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("passkey")), "another site: {}", a.json);
    let o = env.call(&mut d, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    phone.flags = 0x10;
    let (a, mut d) = refused(&mut d, phone.get(&o, WEB), o["id"].clone()).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("didn't verify you")), "no user verification: {}", a.json);
    phone.flags = 0x04 | 0x10;
    let o = env.call(&mut d, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    phone.count = 0;
    let (a, _) = refused(&mut d, phone.get(&o, WEB), o["id"].clone()).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("copied")), "a counter going back: {}", a.json);
    phone.count = 100;

    // As a second factor: with TOTP on, an email sign-in owes one, and the passkey gives it.
    let t = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await.json;
    let seed = roll_auth::totp::base32_decode(t["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": format!("{:06}", roll_auth::totp::totp(&seed, step)) }))).await.status, StatusCode::OK);
    let mut e = Browser::default();
    let a = env.email_sign_in(&mut e, "ada@example.com", None).await;
    assert_eq!(a.json["methods"], json!(["totp", "recovery", "passkey"]), "{}", a.json);
    let o = env.call(&mut e, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    assert_eq!((o["publicKey"]["userVerification"].as_str(), o["publicKey"]["allowCredentials"][0]["id"].as_str()), (Some("preferred"), Some(Authenticator::b64(&phone.credential).as_str())), "{o}");
    // That challenge is this owing sign-in's: it never signs anyone in on its own elsewhere.
    let mut f = Browser::default();
    let (a, _) = refused(&mut f, phone.get(&o, WEB), o["id"].clone()).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("another sign-in")), "{}", a.json);
    let o = env.call(&mut e, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    phone.flags = 0x10; // a second factor needs presence, not verification
    let a = env.call(&mut e, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": phone.get(&o, WEB) }))).await;
    assert_eq!(a.json["status"], "signed_in", "{}", a.json);
    phone.flags = 0x04 | 0x10;
    // On its own it's both factors, TOTP on or not.
    let mut g = Browser::default();
    let o = env.call(&mut g, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    assert_eq!(env.call(&mut g, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": phone.get(&o, WEB) }))).await.json["status"], "signed_in");

    // Renamed, listed, removed: a removed passkey signs nobody in.
    assert_eq!(env.call(&mut b, Method::PATCH, &format!("/v1/accounts/me/passkeys/{pk}"), Some(json!({ "name": "Phone" }))).await.json["name"], "Phone");
    let listed = env.call(&mut b, Method::GET, "/v1/accounts/me/passkeys", None).await.json;
    assert_eq!((listed["passkeys"][0]["name"].as_str(), listed["passkeys"][0]["last_used_at"].is_i64()), (Some("Phone"), true), "{listed}");
    assert!(listed.get("public_key").is_none() && !listed.to_string().contains("credential"), "never the key: {listed}");
    assert_eq!(env.call(&mut b, Method::DELETE, &format!("/v1/accounts/me/passkeys/{pk}"), None).await.status, StatusCode::NO_CONTENT);
    let mut h = Browser::default();
    let o = env.call(&mut h, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    let (a, _) = refused(&mut h, phone.get(&o, WEB), o["id"].clone()).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("doesn't know")), "{}", a.json);

    // The audit log: passkey sign-ins and refusals by method, the passkey's add and removal; never
    // the ceremonies' options, never a credential.
    let got = events.0.lock().unwrap().clone();
    let ada = listed_owner(&got);
    assert!(got.iter().any(|e| e.action == "sign_in" && e.ok && e.detail["method"] == "passkey" && e.target.as_deref() == Some(ada.as_str())), "{got:#?}");
    assert!(got.iter().any(|e| e.action == "sign_in" && !e.ok && e.detail["method"] == "passkey" && e.actor == "anonymous" && e.target.as_deref() == Some(ada.as_str())), "a refusal is the owner's");
    assert!(got.iter().any(|e| e.action == "POST /v1/accounts/me/passkeys") && got.iter().any(|e| e.action == "DELETE /v1/accounts/me/passkeys/{id}"));
    assert!(!got.iter().any(|e| e.action.contains("options")), "no row for asking for a challenge");
    assert!(!serde_json::to_string(&got).unwrap().contains("clientDataJSON"));
}

/// Ada's id, from the account event that made her.
fn listed_owner(got: &[roll_accounts::audit::AccountEvent]) -> String {
    got.iter().find(|e| e.action == "POST /v1/accounts/me/passkeys").and_then(|e| e.target.clone()).unwrap()
}

/// Sudo mode (docs/accounts.md): changing how an account is reached, or who's an admin, needs a
/// proof from the last two hours (here 1.5 s): a sign-in, or a confirmation by email code (or the
/// authenticator app, or a passkey). Another person's code proves nothing; the operator's token
/// has no session and is exempt.
#[tokio::test]
async fn sudo_mode_asks_for_a_recent_proof() {
    let env = Env::new().await;
    let events = Arc::new(Events::default());
    env.accounts.set_audit(events.clone());
    env.accounts.set_sudo_window(1500);
    let invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "root@example.com", Some(&invite)).await;
    let bob_invite = env.invite("bob@example.com").await;
    let mut bb = Browser::default();
    let bob = env.email_sign_in(&mut bb, "bob@example.com", Some(&bob_invite)).await.json["user"]["id"].as_str().unwrap().to_string();

    // Just signed in: fresh.
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    let stale = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await;
    assert_eq!((stale.status, stale.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("reauth_required")), "{}", stale.json);
    assert_eq!(env.call(&mut b, Method::PATCH, &format!("/v1/accounts/users/{bob}"), Some(json!({ "admin": true }))).await.json["code"], "reauth_required");
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await.json["code"], "reauth_required");
    // Not everything: a name change, inviting someone who isn't an admin.
    assert_eq!(env.call(&mut b, Method::PATCH, "/v1/accounts/me", Some(json!({ "name": "Root" }))).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/invites", Some(json!({ "email": "carol@example.com" }))).await.status, StatusCode::CREATED);
    // The operator's token has no session to prove.
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/users/{bob}"), json!({ "admin": false })).await.status, StatusCode::OK);

    let info = env.call(&mut b, Method::GET, "/v1/accounts/me/reauth", None).await.json;
    assert_eq!(info["methods"], json!(["email"]), "{info}");
    // Someone else's email code proves nothing.
    let theirs = env.call(&mut bb, Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "bob@example.com" }))).await.json["challenge"].as_str().unwrap().to_string();
    let wait_codes = |to: &'static str, n: usize| {
        let outbox = env.outbox.clone();
        async move {
            for _ in 0..200 {
                if read_codes(&outbox, to).len() >= n {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    wait_codes("bob@example.com", 2).await;
    let wrong = env.call(&mut b, Method::POST, "/v1/accounts/me/reauth", Some(json!({ "challenge": theirs, "code": newest_code(&env.outbox, "bob@example.com") }))).await;
    assert_eq!((wrong.status, wrong.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_code")), "{}", wrong.json);
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/reauth", Some(json!({ "code": "123456" }))).await.json["code"], "bad_code", "no app to check");
    // Their own code: fresh again.
    let ch = env.call(&mut b, Method::POST, "/v1/accounts/me/reauth/email", None).await;
    assert_eq!(ch.status, StatusCode::ACCEPTED);
    wait_codes("root@example.com", 2).await;
    let ok = env.call(&mut b, Method::POST, "/v1/accounts/me/reauth", Some(json!({ "challenge": ch.json["challenge"], "code": newest_code(&env.outbox, "root@example.com") }))).await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.json);
    assert!(ok.json["fresh_until"].as_i64().unwrap() > 0);
    assert_eq!(env.call(&mut b, Method::PATCH, &format!("/v1/accounts/users/{bob}"), Some(json!({ "admin": true }))).await.status, StatusCode::OK);

    let got = events.0.lock().unwrap().clone();
    assert_eq!(got.iter().filter(|e| e.action == "reauth").map(|e| (e.ok, e.detail["method"].as_str().unwrap().to_string())).collect::<Vec<_>>(), [(false, "email".into()), (false, "totp".into()), (true, "email".into())]);
}

/// The mails "a new sign-in to your roll account" sent to `to`.
fn new_sign_in_mails(outbox: &std::path::Path, to: &str) -> Vec<String> {
    let mut out: Vec<(String, String)> = std::fs::read_dir(outbox)
        .map(|d| d.filter_map(|e| e.ok()).map(|e| (e.file_name().to_string_lossy().into_owned(), serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap())).filter(|(_, m)| m["to"] == to && m["subject"] == "A new sign-in to your roll account").map(|(n, m)| (n, m["text"].as_str().unwrap().to_string())).collect())
        .unwrap_or_default();
    out.sort();
    out.into_iter().map(|(_, t)| t).collect()
}

/// A whole sign-in from a browser and network a person hasn't signed in from before mails them
/// (docs/accounts.md, "New sign-ins"); their first sign-in, and the same place again, don't.
#[tokio::test]
async fn a_sign_in_from_somewhere_new_mails_the_person() {
    let env = Env::new().await;
    env.accounts.set_audit(Arc::new(Events::default()));
    let mac = "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_5) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0 Safari/537.36";
    let windows = "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0";
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser { user_agent: Some(mac.into()), ..Default::default() };
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    let mut again = Browser { user_agent: Some(mac.into()), ..Default::default() };
    assert_eq!(env.email_sign_in(&mut again, "ada@example.com", None).await.json["status"], "signed_in");
    let mut elsewhere = Browser { user_agent: Some(windows.into()), ..Default::default() };
    assert_eq!(env.email_sign_in(&mut elsewhere, "ada@example.com", None).await.json["status"], "signed_in");
    let mut twice = Browser { user_agent: Some(windows.into()), ..Default::default() };
    env.email_sign_in(&mut twice, "ada@example.com", None).await;
    // The mail goes out off the request: wait for it, then a moment for any wrong second one.
    for _ in 0..100 {
        if !new_sign_in_mails(&env.outbox, "ada@example.com").is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mails = new_sign_in_mails(&env.outbox, "ada@example.com");
    assert_eq!(mails.len(), 1, "one mail, for the one new place: {mails:?}");
    assert!(mails[0].contains("Firefox on Windows, from 203.0.113.7") && mails[0].contains(&format!("{WEB}/dashboard/account#activity")), "{}", mails[0]);
}

/// Second-factor recovery (docs/accounts.md, "Recovery"): someone who lost their authenticator app
/// and recovery codes asks after their email code, admins are mailed, and an admin's approval
/// takes their TOTP away: their next sign-in is whole and they set it up again. Asked twice it's
/// one request; decided once; each step in their security log.
#[tokio::test]
async fn an_admin_resets_a_lost_second_factor() {
    let env = Env::new().await;
    let events = Arc::new(Events::default());
    env.accounts.set_audit(events.clone());
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut root = Browser::default();
    let root_id = env.email_sign_in(&mut root, "root@example.com", Some(&root_invite)).await.json["user"]["id"].as_str().unwrap().to_string();
    let bob_invite = env.invite("bob@example.com").await;
    let mut b = Browser::default();
    let bob = env.email_sign_in(&mut b, "bob@example.com", Some(&bob_invite)).await.json["user"]["id"].as_str().unwrap().to_string();
    let t = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await.json;
    let seed = roll_auth::totp::base32_decode(t["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": format!("{:06}", roll_auth::totp::totp(&seed, step)) }))).await.status, StatusCode::OK);

    // Bob lost his phone and his codes: his email code gets him as far as the second factor.
    let mut lost = Browser::default();
    assert_eq!(env.email_sign_in(&mut lost, "bob@example.com", None).await.json["status"], "mfa_required");
    let ask = json!({ "reason": "Lost my phone and my codes. Call me on the desk phone." });
    assert_eq!(env.call(&mut Browser::default(), Method::POST, "/v1/accounts/signin/reset-request", Some(ask.clone())).await.status, StatusCode::UNAUTHORIZED, "a first factor first");
    let r = env.call(&mut lost, Method::POST, "/v1/accounts/signin/reset-request", Some(ask.clone())).await;
    assert_eq!((r.status, r.json["state"].as_str()), (StatusCode::ACCEPTED, Some("pending")), "{}", r.json);
    let id = r.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut lost, Method::POST, "/v1/accounts/signin/reset-request", Some(ask)).await.json["id"], id.as_str(), "one pending request");
    // Admins are told; Bob can't see or decide requests.
    let mut told = false;
    for _ in 0..100 {
        told = std::fs::read_dir(&env.outbox).unwrap().filter_map(|e| e.ok()).any(|e| {
            // A message still being written reads as nothing yet: the next look sees it whole.
            let Ok(m) = serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap_or_default()) else { return false };
            m["to"] == "root@example.com" && m["subject"] == "bob asks for a second-factor reset" && m["text"].as_str().unwrap().contains("desk phone")
        });
        if told {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(told, "the admin was mailed the request and its reason");
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/reset-requests", None).await.status, StatusCode::FORBIDDEN);
    assert_eq!(env.call(&mut b, Method::POST, &format!("/v1/accounts/reset-requests/{id}/approve"), None).await.status, StatusCode::FORBIDDEN);
    let listed = env.call(&mut root, Method::GET, "/v1/accounts/reset-requests", None).await.json;
    assert_eq!((listed[0]["id"].as_str(), listed[0]["handle"].as_str(), listed[0]["state"].as_str()), (Some(id.as_str()), Some("bob"), Some("pending")), "{listed}");

    // Approved: his TOTP is gone, the sign-in waiting for it ends, the next one is whole.
    let ok = env.call(&mut root, Method::POST, &format!("/v1/accounts/reset-requests/{id}/approve"), None).await;
    assert_eq!((ok.status, ok.json["state"].as_str(), ok.json["decided_by"].as_str()), (StatusCode::OK, Some("approved"), Some(root_id.as_str())), "{}", ok.json);
    assert_eq!(env.call(&mut root, Method::POST, &format!("/v1/accounts/reset-requests/{id}/deny"), None).await.status, StatusCode::CONFLICT, "decided once");
    assert_eq!(env.call(&mut lost, Method::GET, "/v1/accounts/session", None).await.json["status"], "anonymous");
    let mut again = Browser::default();
    let whole = env.email_sign_in(&mut again, "bob@example.com", None).await.json;
    assert_eq!((whole["status"].as_str(), whole["user"]["totp"].as_bool()), (Some("signed_in"), Some(false)), "{whole}");

    let got = events.0.lock().unwrap().clone();
    let steps: Vec<(String, String, Option<String>)> = got.iter().filter(|e| e.action.starts_with("recovery.")).map(|e| (e.action.clone(), e.actor.clone(), e.target.clone())).collect();
    assert_eq!(steps, [("recovery.request".to_string(), bob.clone(), Some(bob.clone())), ("recovery.approve".to_string(), root_id.clone(), Some(bob.clone()))]);
}

/// A person's own data (docs/accounts.md, "Your data"): one JSON download of their account,
/// sessions, passkeys, security log and more, behind sudo mode, with no secret or hash in it.
#[tokio::test]
async fn a_person_exports_their_own_data() {
    let env = Env::new().await;
    env.accounts.set_audit(Arc::new(Events::default()));
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    let t = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await.json;
    let seed = t["secret"].as_str().unwrap().to_string();
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/export", None).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.json);
    assert_eq!(a.headers.get(header::CONTENT_DISPOSITION).and_then(|v| v.to_str().ok()), Some("attachment; filename=\"roll-account-ada.json\""));
    let d = &a.json;
    assert_eq!(d["account"]["email"], "ada@example.com");
    assert_eq!(d["sessions"].as_array().map(Vec::len), Some(1), "{d}");
    assert!(d["security_log"].as_array().unwrap().iter().any(|e| e["action"] == "sign_in"), "{d}");
    assert!(d["passkeys"].is_array() && d["tokens"].is_array() && d["sign_in_places"].is_array());
    let all = d.to_string();
    assert!(!all.contains(&seed) && !all.contains("token_hash") && !all.contains("code_hash") && !all.contains(&invite), "no secret in an export");
    // Sudo mode: an old session can't take it.
    env.accounts.set_sudo_window(1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/export", None).await.json["code"], "reauth_required");
}

/// An Ed25519 SSH key made in-process (a security key's, `sk-ssh-ed25519@openssh.com`, when its
/// third field is set): its `.pub` line, its fingerprint, and the armored signature
/// `ssh-keygen -Y sign -n roll-ssh-key` would make with it.
struct SshKeyPair(roll_crypto::ring::signature::Ed25519KeyPair, Vec<u8>, bool);

const SK_ED25519: &str = "sk-ssh-ed25519@openssh.com";

impl SshKeyPair {
    fn new(seed: u8) -> SshKeyPair {
        use roll_crypto::ring::signature::KeyPair as _;
        let pair = roll_crypto::ring::signature::Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let blob = ssh_strings(&[b"ssh-ed25519", pair.public_key().as_ref()]);
        SshKeyPair(pair, blob, false)
    }

    fn security_key(seed: u8) -> SshKeyPair {
        use roll_crypto::ring::signature::KeyPair as _;
        let pair = roll_crypto::ring::signature::Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap();
        let blob = ssh_strings(&[SK_ED25519.as_bytes(), pair.public_key().as_ref(), b"ssh:"]);
        SshKeyPair(pair, blob, true)
    }

    fn line(&self) -> String {
        format!("{} {} ada@laptop", if self.2 { SK_ED25519 } else { "ssh-ed25519" }, base64::engine::general_purpose::STANDARD.encode(&self.1))
    }

    fn fingerprint(&self) -> String {
        format!("SHA256:{}", base64::engine::general_purpose::STANDARD_NO_PAD.encode(Sha256::digest(&self.1)))
    }

    fn sign(&self, message: &str) -> String {
        self.sign_touched(message, true)
    }

    /// A security key signs `SHA-256("ssh:") ‖ flags ‖ counter ‖ SHA-256(data)` (PROTOCOL.u2f),
    /// its flags saying whether it was `touched`.
    fn sign_touched(&self, message: &str, touched: bool) -> String {
        let digest = roll_crypto::sha2::Sha512::digest(message.as_bytes());
        let signed = [&b"SSHSIG"[..], &ssh_strings(&[b"roll-ssh-key", b"", b"sha512", &digest])].concat();
        let signature = if self.2 {
            let trailer = [u8::from(touched), 0, 0, 0, 1];
            let data = [&Sha256::digest(b"ssh:")[..], &trailer[..], &Sha256::digest(&signed)[..]].concat();
            [&ssh_strings(&[SK_ED25519.as_bytes(), self.0.sign(&data).as_ref()])[..], &trailer].concat()
        } else {
            ssh_strings(&[b"ssh-ed25519", self.0.sign(&signed).as_ref()])
        };
        let blob = [&b"SSHSIG"[..], &1u32.to_be_bytes(), &ssh_strings(&[&self.1, b"roll-ssh-key", b"", b"sha512", &signature])].concat();
        format!("-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n", base64::engine::general_purpose::STANDARD.encode(blob))
    }
}

fn ssh_strings(parts: &[&[u8]]) -> Vec<u8> {
    parts.iter().flat_map(|p| [&(p.len() as u32).to_be_bytes()[..], p].concat()).collect()
}

/// SSH keys (docs/accounts.md, "SSH keys"): a person asks for a challenge for the line of their
/// `.pub` file and adds it with the key's signature over its nonce (sudo mode); the nonce works
/// once and for that key only, and another key's signature proves nothing. roll apps' SSH listener
/// finds them by its fingerprint, a private key is refused, and a removed key signs nobody in.
/// Refused SSH connections count per address in the durable throttle.
#[tokio::test]
async fn ssh_keys_sign_one_person_in_to_the_ssh_listener() {
    let env = Env::new().await;
    let (key, other) = (SshKeyPair::new(1), SshKeyPair::new(2));
    let mut ada = Browser::default();
    let invite = env.invite("ada@example.com").await;
    env.email_sign_in(&mut ada, "ada@example.com", Some(&invite)).await;
    let mut bob = Browser::default();
    let invite = env.invite("bob@example.com").await;
    env.email_sign_in(&mut bob, "bob@example.com", Some(&invite)).await;

    let challenge = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": key.line() }))).await.json;
    let nonce = challenge["nonce"].as_str().unwrap().to_string();
    assert_eq!(challenge["namespace"], "roll-ssh-key");
    assert!(challenge["command"].as_str().unwrap().contains(&format!("'{nonce}' | ssh-keygen -Y sign -n roll-ssh-key -f ~/.ssh/id_ed25519")), "{challenge}");
    // Another key's signature over the nonce, and the other key with it (it has no challenge).
    let add = |line: String, signature: String| Some(json!({ "public_key": line, "signature": signature }));
    let wrong = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(key.line(), other.sign(&nonce))).await;
    assert_eq!((wrong.status, wrong.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("bad_signature")), "{}", wrong.json);
    assert!(!wrong.json.to_string().contains(&nonce));
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(other.line(), other.sign(&nonce))).await.json["code"], "no_challenge");

    let made = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(key.line(), key.sign(&nonce))).await;
    assert_eq!(made.status, StatusCode::CREATED, "{}", made.json);
    assert_eq!((made.json["name"].as_str(), made.json["fingerprint"].as_str(), made.json["verified"].as_bool()), (Some("ada@laptop"), Some(key.fingerprint().as_str()), Some(true)));
    let ada_id = env.accounts.ssh_key_person(&key.fingerprint(), true).unwrap().expect("the listener finds her");
    // The nonce is used up: the same request again is refused, and so is bob with her signature.
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(key.line(), key.sign(&nonce))).await.json["code"], "no_challenge");
    env.call(&mut bob, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": key.line() }))).await;
    assert_eq!(env.call(&mut bob, Method::POST, "/v1/accounts/me/ssh-keys", add(key.line(), key.sign(&nonce))).await.json["code"], "bad_signature");
    // Never a private key.
    let private = env.call(&mut bob, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n" }))).await;
    assert_eq!(private.status, StatusCode::BAD_REQUEST, "{}", private.json);
    let listed = env.call(&mut ada, Method::GET, "/v1/accounts/me/ssh-keys", None).await.json;
    assert_eq!(listed["ssh_keys"].as_array().map(Vec::len), Some(1), "{listed}");
    assert!(listed["ssh_keys"][0]["last_used_at"].is_i64(), "{listed}");
    assert!(env.call(&mut bob, Method::GET, "/v1/accounts/me/ssh-keys", None).await.json["ssh_keys"].as_array().unwrap().is_empty());
    // Bob can't remove hers; she can.
    let id = made.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut bob, Method::DELETE, &format!("/v1/accounts/me/ssh-keys/{id}"), None).await.status, StatusCode::NOT_FOUND);
    assert_eq!(env.call(&mut ada, Method::DELETE, &format!("/v1/accounts/me/ssh-keys/{id}"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(env.accounts.ssh_key_person(&key.fingerprint(), true).unwrap(), None);
    assert!(ada_id.starts_with("usr_"));
    // A key from before the proof (unverified) signs in until its deadline, never after; bob
    // proving it moves it to him, and ada is told, never with the key.
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(env._dir.path().join("accounts.db")), "accounts").unwrap();
    let (fp, line) = (other.fingerprint(), other.line());
    let public_key = line.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    db.write(|c| c.execute("INSERT INTO ssh_keys (id, user_id, fingerprint, public_key, name, created_at) VALUES ('ssh_old', ?, ?, ?, 'old laptop', 0)", code_sql::params![ada_id, fp, public_key])).unwrap();
    assert_eq!(env.accounts.ssh_key_person(&fp, false).unwrap().as_deref(), Some(ada_id.as_str()));
    env.accounts.set_ssh_unverified_until(0);
    assert_eq!(env.accounts.ssh_key_person(&fp, false).unwrap(), None);
    let nonce = env.call(&mut bob, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": line }))).await.json["nonce"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut bob, Method::POST, "/v1/accounts/me/ssh-keys", add(other.line(), other.sign(&nonce))).await.status, StatusCode::CREATED);
    assert!(env.accounts.ssh_key_person(&fp, false).unwrap().is_some_and(|u| u != ada_id), "bob's, verified");
    let mut told = None;
    for _ in 0..100 {
        told = std::fs::read_dir(&env.outbox).unwrap().filter_map(|e| e.ok()).filter(|e| !e.file_name().to_string_lossy().starts_with('.')).map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap()).find(|m| m["to"] == "ada@example.com" && m["subject"].as_str().unwrap().contains("SSH key"));
        if told.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let told = told.expect("ada is mailed").to_string();
    assert!(told.contains(&fp) && !told.contains(public_key.split(' ').nth(1).unwrap()) && !told.contains("bob"), "{told}");
    // A security key (`sk-ssh-ed25519@openssh.com`) is added only with a proof made with a touch.
    let sk = SshKeyPair::security_key(4);
    let challenge = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": sk.line() }))).await.json;
    let nonce = challenge["nonce"].as_str().unwrap().to_string();
    assert!(challenge["command"].as_str().unwrap().ends_with("-f ~/.ssh/id_ed25519_sk"), "{challenge}");
    let untouched = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(sk.line(), sk.sign_touched(&nonce, false))).await;
    assert_eq!(untouched.json["code"], "bad_signature", "{}", untouched.json);
    assert!(untouched.json.to_string().contains("touched"), "{}", untouched.json);
    let made = env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys", add(sk.line(), sk.sign(&nonce))).await;
    assert_eq!((made.status, made.json["kind"].as_str()), (StatusCode::CREATED, Some(SK_ED25519)), "{}", made.json);
    assert!(env.accounts.ssh_key_person(&sk.fingerprint(), false).unwrap().is_some());
    // Proving a key is sudo mode: an old session can't start.
    env.accounts.set_sudo_window(1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/ssh-keys/challenge", Some(json!({ "public_key": other.line() }))).await.json["code"], "reauth_required");

    // 30 refused connections from one address, then every key is refused there (not elsewhere).
    let (here, there) = ("203.0.113.7".parse().unwrap(), "203.0.113.8".parse().unwrap());
    for _ in 0..30 {
        assert!(env.accounts.ssh_failed(here).unwrap());
    }
    assert!(!env.accounts.ssh_failed(here).unwrap());
    assert!(!env.accounts.ssh_allowed(here).unwrap() && env.accounts.ssh_allowed(there).unwrap());
    // An IPv6 client counts as its /64: another address of it is refused too, the next /64 isn't.
    let (v6, same, next): (std::net::IpAddr, std::net::IpAddr, std::net::IpAddr) = ("2001:db8::1".parse().unwrap(), "2001:db8::ffff:2".parse().unwrap(), "2001:db8:0:1::1".parse().unwrap());
    for _ in 0..=30 {
        env.accounts.ssh_failed(v6).unwrap();
    }
    assert!(!env.accounts.ssh_allowed(same).unwrap() && env.accounts.ssh_allowed(next).unwrap());
}

/// A maker's root and an attestation certificate it signed for model `aaguid` (OU "Authenticator
/// Attestation", FIDO's AAGUID extension), with the certificate's signing key: the root's PEM, the
/// certificate's DER, the key.
fn attestation_chain(maker: &str, aaguid: [u8; 16]) -> (String, Vec<u8>, roll_crypto::ring::signature::EcdsaKeyPair) {
    use rcgen::{BasicConstraints, CertificateParams, CustomExtension, DnType, IsCa, Issuer, KeyPair};
    let root_key = KeyPair::generate().unwrap();
    let mut root = CertificateParams::new(Vec::<String>::new()).unwrap();
    root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    root.distinguished_name.push(DnType::CommonName, format!("{maker} Attestation Root"));
    let root_cert = root.self_signed(&root_key).unwrap();
    let issuer = Issuer::from_params(&root, &root_key);
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(Vec::<String>::new()).unwrap();
    leaf.is_ca = IsCa::ExplicitNoCa;
    leaf.distinguished_name.push(DnType::OrganizationName, maker);
    leaf.distinguished_name.push(DnType::OrganizationalUnitName, "Authenticator Attestation");
    leaf.distinguished_name.push(DnType::CommonName, format!("{maker} Key"));
    let mut ext = vec![0x04, 16];
    ext.extend_from_slice(&aaguid);
    leaf.custom_extensions.push(CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 45724, 1, 1, 4], ext));
    let leaf_cert = leaf.signed_by(&leaf_key, &issuer).unwrap();
    let signer = roll_crypto::ring::signature::EcdsaKeyPair::from_pkcs8(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1_SIGNING, &leaf_key.serialize_der(), &roll_crypto::ring::rand::SystemRandom::new()).unwrap();
    (root_cert.pem(), leaf_cert.der().to_vec(), signer)
}

/// Hardware keys only (docs/accounts.md, "Passkeys"): with the policy on, registration asks for
/// attestation and keeps only a listed model whose `packed` statement chains to its maker's root;
/// no attestation, another model, or another maker's chain is refused, and an older passkey that
/// proved nothing stops signing in. Off, nothing changes.
#[tokio::test]
async fn hardware_keys_only_takes_verified_listed_models() {
    let env = Env::new().await;
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "root@example.com", Some(&root_invite)).await;
    // Off: any passkey, no attestation asked.
    let o = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    assert_eq!(o["publicKey"]["attestation"], "none");
    let mut phone = Authenticator::new(0x04);
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": o["id"], "name": "phone", "credential": phone.create(&o) }))).await.status, StatusCode::CREATED);

    // On: one model, with its maker's root.
    let yk: [u8; 16] = *b"yubikey-5-model!";
    let (root_pem, cert, signer) = attestation_chain("Yubico", yk);
    let model_id = roll_accounts::attestation::uuid(&yk);
    let bad = env.call(&mut b, Method::PUT, "/v1/accounts/passkey-policy", Some(json!({ "require": true, "models": [] }))).await;
    assert_eq!((bad.status, bad.json["code"].as_str()), (StatusCode::BAD_REQUEST, Some("policy")), "at least one model");
    let set = env.call(&mut b, Method::PUT, "/v1/accounts/passkey-policy", Some(json!({ "require": true, "models": [{ "aaguid": model_id, "name": "YubiKey 5", "roots": [root_pem] }] }))).await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.json);

    // A listed model, attested by its maker: kept, with its model's name.
    let o = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    assert_eq!(o["publicKey"]["attestation"], "direct");
    let mut key = Authenticator::new(0x04);
    key.credential = vec![7; 32];
    key.aaguid = yk;
    let made = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": o["id"], "name": "my key", "credential": key.create_packed(&o, &signer, &cert) }))).await;
    assert_eq!((made.status, made.json["model"].as_str()), (StatusCode::CREATED, Some("YubiKey 5")), "{}", made.json);
    // Refused: no attestation, an unlisted model, a chain to another maker's root.
    let mut none = Authenticator::new(0x04);
    none.credential = vec![8; 32];
    none.aaguid = yk;
    let o = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": o["id"], "name": "x", "credential": none.create(&o) }))).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("doesn't prove its model")), "no attestation: {}", a.json);
    let mut other = Authenticator::new(0x04);
    other.credential = vec![9; 32];
    other.aaguid = *b"another-model-xx";
    let (_, other_cert, other_signer) = attestation_chain("Yubico", other.aaguid);
    let o = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": o["id"], "name": "x", "credential": other.create_packed(&o, &other_signer, &other_cert) }))).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("isn't one")), "unlisted model: {}", a.json);
    let mut fake = Authenticator::new(0x04);
    fake.credential = vec![10; 32];
    fake.aaguid = yk;
    let (_, fake_cert, fake_signer) = attestation_chain("Counterfeit", yk);
    let o = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    let a = env.call(&mut b, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": o["id"], "name": "x", "credential": fake.create_packed(&o, &fake_signer, &fake_cert) }))).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("isn't from this model's maker")), "another maker's chain: {}", a.json);

    // Signing in: the attested key works; the phone's passkey, which proved nothing, doesn't.
    let mut c = Browser::default();
    let o = env.call(&mut c, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    assert_eq!(env.call(&mut c, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": key.get(&o, WEB) }))).await.json["status"], "signed_in");
    let mut d = Browser::default();
    let o = env.call(&mut d, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    let a = env.call(&mut d, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": phone.get(&o, WEB) }))).await;
    assert!(a.json["error"].as_str().is_some_and(|e| e.contains("isn't on one")), "{}", a.json);
}

/// An SSO connection's session length (docs/accounts.md, "SSO"): what it signs in lasts at most
/// that long, a shorter one applies at once to its running sessions, and a sign-in another way
/// keeps roll's 30 days.
#[tokio::test]
async fn an_sso_connection_caps_its_sessions() {
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let mut by_code = Browser::default();
    env.email_sign_in(&mut by_code, "ada@acme.test", Some(&env.invite("ada@acme.test").await)).await;
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme Okta", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"] })).await.json;
    let id = conn["id"].as_str().unwrap().to_string();
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "session_hours": 721 })).await.status, StatusCode::BAD_REQUEST);
    let set = env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "session_hours": 12 })).await;
    assert_eq!(set.json["session_hours"], 12, "{}", set.json);

    let hours = |b: &mut Browser| {
        let env = &env;
        let mut b = b.clone();
        async move {
            let s = env.call(&mut b, Method::GET, "/v1/accounts/session", None).await.json;
            (s["session"]["expires_at"].as_i64().unwrap() - s["session"]["created_at"].as_i64().unwrap()) / 3_600_000
        }
    };
    let mut by_sso = Browser::default();
    env.sso(&idp, &mut by_sso, "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test" })).await;
    assert_eq!(hours(&mut by_sso).await, 12, "an SSO session lasts the connection's length");
    assert_eq!(hours(&mut by_code).await, 30 * 24, "a sign-in another way keeps roll's 30 days");
    // Shorter: its running sessions shorten now; the email-code one doesn't.
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/sso/{id}"), json!({ "session_hours": 1 })).await.status, StatusCode::OK);
    assert_eq!(hours(&mut by_sso).await, 1);
    assert_eq!(hours(&mut by_code).await, 30 * 24);
}

/// OIDC Back-Channel Logout (docs/accounts.md, "SSO"): the provider posts a signed logout token
/// and the sessions it names end: by the provider's session (`sid`), else the person (`sub`).
/// A replayed, unsigned, nonce-bearing or event-less token is refused; other sign-ins stay.
#[tokio::test]
async fn an_sso_providers_logout_ends_its_sessions() {
    let env = Env::new().await;
    let idp = fake_idp().await;
    let issuer = idp.base.lock().unwrap().clone();
    let txt = Arc::new(Txt::default());
    env.accounts.set_txt_lookup(txt.clone());
    let mut by_code = Browser::default();
    env.email_sign_in(&mut by_code, "ada@acme.test", Some(&env.invite("ada@acme.test").await)).await;
    let conn = env.operator(Method::POST, "/v1/accounts/sso", json!({ "name": "Acme Okta", "issuer": issuer, "client_id": "roll-sso", "client_secret": "s3cret", "domains": ["acme.test"] })).await.json;
    let id = conn["id"].as_str().unwrap().to_string();
    assert!(conn["backchannel_logout_uri"].as_str().unwrap().ends_with(&format!("/v1/accounts/sso/{id}/backchannel-logout")), "{conn}");
    txt.0.lock().unwrap().insert("_roll-sso.acme.test".into(), vec![conn["dns"]["value"].as_str().unwrap().to_string()]);
    env.operator(Method::POST, &format!("/v1/accounts/sso/{id}/verify"), json!({})).await;
    let mut laptop = Browser::default();
    env.sso(&idp, &mut laptop, "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test", "sid": "okta-sid-1" })).await;
    let mut phone = Browser::default();
    env.sso(&idp, &mut phone, "ada@acme.test", json!({ "sub": "00u-ada", "email": "ada@acme.test", "sid": "okta-sid-2" })).await;

    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let sign = |claims: Value, key: &[u8]| {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
        let input = format!("{}.{}", b64(json!({ "alg": "ES256", "kid": "k1", "typ": "logout+jwt" }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let k = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, key, &roll_crypto::ring::rand::SystemRandom::new()).unwrap();
        format!("{input}.{}", b64(k.sign(&roll_crypto::ring::rand::SystemRandom::new(), input.as_bytes()).unwrap().as_ref()))
    };
    let token = |extra: Value| {
        let mut c = json!({ "iss": issuer, "aud": "roll-sso", "iat": now, "exp": now + 120, "jti": format!("j-{}", rand_hex()), "events": { "http://schemas.openid.net/event/backchannel-logout": {} } });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                c.as_object_mut().unwrap().remove(k);
            } else {
                c[k] = v.clone();
            }
        }
        c
    };
    let post = |t: String| {
        let (env, id) = (&env, id.clone());
        async move {
            let req = Request::builder().method(Method::POST).uri(format!("/v1/accounts/sso/{id}/backchannel-logout")).header("content-type", "application/x-www-form-urlencoded");
            env.send(req.body(Body::from(format!("logout_token={t}"))).unwrap()).await
        }
    };
    let status = |b: &Browser| {
        let env = &env;
        let mut b = b.clone();
        async move { env.call(&mut b, Method::GET, "/v1/accounts/session", None).await.json["status"].as_str().unwrap().to_string() }
    };
    // Its session, by sid: the laptop's SSO session ends; the phone's and the email code's stay.
    let first = sign(token(json!({ "sid": "okta-sid-1" })), &idp.key);
    let a = post(first.clone()).await;
    assert_eq!(a.status, StatusCode::OK, "{}", a.json);
    assert_eq!(a.headers.get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()), Some("no-store"));
    assert_eq!((status(&laptop).await, status(&phone).await, status(&by_code).await), ("anonymous".into(), "signed_in".into(), "signed_in".into()));
    // Refused: a replay, a nonce, no logout event, another key's signature.
    assert_eq!(post(first).await.status, StatusCode::BAD_REQUEST, "used once");
    assert_eq!(post(sign(token(json!({ "sub": "00u-ada", "nonce": "n" })), &idp.key)).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(post(sign(token(json!({ "sub": "00u-ada", "events": null })), &idp.key)).await.status, StatusCode::BAD_REQUEST);
    let other = roll_crypto::ring::signature::EcdsaKeyPair::generate_pkcs8(&roll_crypto::ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING, &roll_crypto::ring::rand::SystemRandom::new()).unwrap();
    assert_eq!(post(sign(token(json!({ "sub": "00u-ada" })), other.as_ref())).await.status, StatusCode::BAD_REQUEST);
    assert_eq!(status(&phone).await, "signed_in");
    // The person, by sub: every session this connection signed in for them ends; the code's stays.
    assert_eq!(post(sign(token(json!({ "sub": "00u-ada" })), &idp.key)).await.status, StatusCode::OK);
    assert_eq!((status(&phone).await, status(&by_code).await), ("anonymous".into(), "signed_in".into()));
}

fn rand_hex() -> String {
    let mut b = [0u8; 8];
    roll_crypto::random(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A second factor for everyone (docs/accounts.md): while it's on, a person without one reaches
/// only their account, where they set one up; then everything again.
#[tokio::test]
async fn a_company_can_require_a_second_factor() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    assert_eq!(env.call(&mut b, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK);
    let set = env.operator(Method::PUT, "/v1/accounts/policy", json!({ "require_second_factor": true })).await;
    assert_eq!((set.status, set.json["require_second_factor"].as_bool()), (StatusCode::OK, Some(true)), "{}", set.json);

    let refused = env.call(&mut b, Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((refused.status, refused.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("second_factor_required")), "{}", refused.json);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/session", None).await.json["second_factor_required"], true);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK, "her account, to set one up");
    // She sets up an authenticator app: everything again.
    let t = env.call(&mut b, Method::POST, "/v1/accounts/me/totp", None).await.json;
    let seed = roll_auth::totp::base32_decode(t["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    assert_eq!(env.call(&mut b, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": format!("{:06}", roll_auth::totp::totp(&seed, step)) }))).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/session", None).await.json["second_factor_required"], false);
    // Off: nobody's held to it.
    let invite = env.invite("bob@example.com").await;
    let mut bob = Browser::default();
    env.email_sign_in(&mut bob, "bob@example.com", Some(&invite)).await;
    // The people list says who has a second factor.
    let people = env.operator(Method::GET, "/v1/accounts/users", json!({})).await.json;
    let factors = |email: &str| people.as_array().unwrap().iter().find(|u| u["email"] == email).map(|u| (u["totp"].as_bool().unwrap(), u["passkeys"].as_u64().unwrap())).unwrap();
    assert_eq!((factors("ada@example.com"), factors("bob@example.com")), ((true, 0), (false, 0)), "{people}");
    // And when each last used roll (signing in counts).
    assert!(people.as_array().unwrap().iter().all(|u| u["last_active_at"].as_i64().is_some_and(|t| t > 0)), "{people}");
    // A token's use counts too (rolld's gate notes it): Bob, idle for months, is active again.
    let bob_id = people.as_array().unwrap().iter().find(|u| u["email"] == "bob@example.com").unwrap()["id"].as_str().unwrap().to_string();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(env._dir.path().join("accounts.db")), "accounts").unwrap();
    db.write(|c| c.execute("UPDATE users SET last_active_at = 1 WHERE id = ?", [bob_id.as_str()])).unwrap();
    env.accounts.note_active(&bob_id).unwrap();
    let again = env.operator(Method::GET, "/v1/accounts/users", json!({})).await.json;
    assert!(again.as_array().unwrap().iter().any(|u| u["id"] == bob_id.as_str() && u["last_active_at"].as_i64().is_some_and(|t| t > 1)), "{again}");
    assert_eq!(env.call(&mut bob, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::FORBIDDEN);
    env.operator(Method::PUT, "/v1/accounts/policy", json!({ "require_second_factor": false })).await;
    assert_eq!(env.call(&mut bob, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK);
}

/// Allowed networks (docs/accounts.md): a person's session is used only from the company's
/// networks; saving a list that leaves the saving admin's own address out is refused; the
/// operator's token is never held to it.
#[tokio::test]
async fn sessions_are_used_only_from_allowed_networks() {
    let env = Env::new().await;
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut office = Browser { ip: Some("203.0.113.20".into()), ..Default::default() };
    env.email_sign_in(&mut office, "root@example.com", Some(&root_invite)).await;
    let mut cafe = Browser { ip: Some("192.0.2.50".into()), ..Default::default() };
    env.email_sign_in(&mut cafe, "root@example.com", None).await;
    assert_eq!(env.call(&mut cafe, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK, "off: anywhere");

    let put = |b: &mut Browser, body: Value| {
        let env = &env;
        let mut b = b.clone();
        async move { env.call(&mut b, Method::PUT, "/v1/accounts/network-policy", Some(body)).await }
    };
    assert_eq!(put(&mut office, json!({ "on": true, "networks": [] })).await.json["code"], "networks");
    assert_eq!(put(&mut office, json!({ "on": true, "networks": ["198.51.100.0/24"] })).await.json["code"], "lockout", "the admin's own address left out");
    let on = put(&mut office, json!({ "on": true, "networks": ["203.0.113.7/24"] })).await;
    assert_eq!((on.status, on.json["networks"].clone()), (StatusCode::OK, json!(["203.0.113.0/24"])), "{}", on.json);

    assert_eq!(env.call(&mut office, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);
    let refused = env.call(&mut cafe, Method::GET, "/v1/accounts/me", None).await;
    assert_eq!((refused.status, refused.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("network")), "{}", refused.json);
    assert_eq!(env.operator(Method::GET, "/v1/accounts/network-policy", json!({})).await.status, StatusCode::OK, "the operator's token isn't held to it");
    // Off again, from the office: the café works again.
    assert_eq!(put(&mut office, json!({ "on": false, "networks": ["203.0.113.0/24"] })).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut cafe, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);
}

/// An idle timeout and a longest session (docs/accounts.md): a session unused longer than the
/// company's minutes ends, and so does one older than its hours, however much it's used;
/// out-of-range values are refused.
#[tokio::test]
async fn a_company_sets_an_idle_timeout() {
    let env = Env::new().await;
    let invite = env.invite("ada@example.com").await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, "ada@example.com", Some(&invite)).await;
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "idle_minutes": 5 })).await.json["code"], "policy");
    let set = env.operator(Method::PUT, "/v1/accounts/policy", json!({ "idle_minutes": 30 })).await;
    assert_eq!(set.json["idle_minutes"], 30, "{}", set.json);
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK, "used just now");
    // Unused for 31 minutes (as the database's clock sees it): gone.
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(env._dir.path().join("accounts.db")), "accounts").unwrap();
    db.write(|c| c.execute("UPDATE sessions SET seen_at = seen_at - 31 * 60000", ())).unwrap();
    assert_eq!(env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);

    // The longest session (Okta's maximum session lifetime): 8 hours after its sign-in, however
    // much it's used.
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "max_session_hours": 721 })).await.json["code"], "policy");
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "idle_minutes": 30, "max_session_hours": 8 })).await.json["max_session_hours"], 8);
    let mut c = Browser::default();
    env.email_sign_in(&mut c, "ada@example.com", None).await;
    db.write(|c| c.execute("UPDATE sessions SET created_at = created_at - 7 * 3600000", ())).unwrap();
    assert_eq!(env.call(&mut c, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK, "7 hours in, in use");
    // The session list says when it ends: 8 hours after its sign-in, not roll's 30 days.
    let listed = env.call(&mut c, Method::GET, "/v1/accounts/me/sessions", None).await.json;
    let s = &listed.as_array().unwrap()[0];
    assert_eq!(s["expires_at"].as_i64().unwrap() - s["created_at"].as_i64().unwrap(), 8 * 3600000, "{listed}");
    db.write(|c| c.execute("UPDATE sessions SET created_at = created_at - 3600000", ())).unwrap();
    assert_eq!(env.call(&mut c, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED, "8 hours in");
}

/// Phishing-resistant sign-in (docs/accounts.md): on for admins, an admin's session that hasn't
/// used a passkey reaches only their account, and confirming it's them with one (or signing in
/// with one) opens the rest; people who aren't admins are untouched until it's everyone's. An
/// admin can't turn it on from a session that hasn't used one (it would lock them out).
#[tokio::test]
async fn a_company_requires_phishing_resistant_sign_in() {
    let env = Env::new().await;
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut root = Browser::default();
    env.email_sign_in(&mut root, "root@example.com", Some(&root_invite)).await;
    let mut ada = Browser::default();
    env.email_sign_in(&mut ada, "ada@example.com", Some(&env.invite("ada@example.com").await)).await;
    let admins = json!({ "phishing_resistant": "admins" });

    assert_eq!(env.call(&mut root, Method::PUT, "/v1/accounts/policy", Some(admins.clone())).await.status, StatusCode::CONFLICT, "not from an email-code session");
    // The admin adds a passkey and confirms it's them with it.
    let opts = env.call(&mut root, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    let mut key = Authenticator::new(0x04 | 0x10);
    assert_eq!(env.call(&mut root, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": opts["id"], "name": "Root's key", "credential": key.create(&opts) }))).await.status, StatusCode::CREATED);
    let o = env.call(&mut root, Method::POST, "/v1/accounts/me/reauth/passkey/options", None).await.json;
    let confirmed = env.call(&mut root, Method::POST, "/v1/accounts/me/reauth", Some(json!({ "id": o["id"], "credential": key.get(&o, WEB) }))).await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.json);
    let set = env.call(&mut root, Method::PUT, "/v1/accounts/policy", Some(admins)).await;
    assert_eq!((set.status, set.json["phishing_resistant"].as_str()), (StatusCode::OK, Some("admins")), "{}", set.json);
    for b in [&mut root, &mut ada] {
        assert_eq!(env.call(b, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK);
    }

    // The admin by email code elsewhere: only their account, until a passkey is used.
    let mut laptop = Browser::default();
    env.email_sign_in(&mut laptop, "root@example.com", None).await;
    let refused = env.call(&mut laptop, Method::GET, "/v1/workspace/projects", None).await;
    assert_eq!((refused.status, refused.json["code"].as_str()), (StatusCode::FORBIDDEN, Some("passkey_required")), "{}", refused.json);
    assert_eq!(env.call(&mut laptop, Method::GET, "/v1/accounts/session", None).await.json["passkey_required"], true);
    let mut signed = Browser::default();
    let o = env.call(&mut signed, Method::POST, "/v1/accounts/signin/passkey/options", None).await.json;
    assert_eq!(env.call(&mut signed, Method::POST, "/v1/accounts/signin/passkey", Some(json!({ "id": o["id"], "credential": key.get(&o, WEB) }))).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut signed, Method::GET, "/v1/workspace/projects", None).await.status, StatusCode::OK, "a passkey sign-in");
    // Acted for with no session at all (`roll_auth::ActAsPerson`: a button pressed in chat), the
    // admin's isn't the sign-in the company requires, whatever passkeys they hold; Ada's is fine.
    let sessions = env.accounts.sessions();
    let root_id = env.call(&mut root, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    let ada_id = env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    assert_eq!(sessions.acting_lacks(&root_id).await.unwrap(), Some(roll_auth::Missing::Passkey));
    assert_eq!(sessions.acting_lacks(&ada_id).await.unwrap(), None);

    // Everyone's (the operator has no session to check): Ada too.
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "phishing_resistant": "everyone" })).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/workspace/projects", None).await.json["code"], "passkey_required");
    assert_eq!(sessions.acting_lacks(&ada_id).await.unwrap(), Some(roll_auth::Missing::Passkey));
}

/// Mails to `to` whose subject has `about`, oldest first: (subject, text).
async fn mails_about(outbox: &std::path::Path, to: &str, about: &str, n: usize) -> Vec<(String, String)> {
    for _ in 0..400 {
        let mut out: Vec<(String, String, String)> = std::fs::read_dir(outbox)
            .map(|d| d.filter_map(|e| e.ok()).filter(|e| !e.file_name().to_string_lossy().starts_with('.')).map(|e| (e.file_name().to_string_lossy().into_owned(), serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap())).filter(|(_, m)| m["to"] == to && m["subject"].as_str().unwrap().contains(about)).map(|(f, m)| (f, m["subject"].as_str().unwrap().to_string(), m["text"].as_str().unwrap().to_string())).collect())
            .unwrap_or_default();
        if out.len() >= n {
            out.sort();
            return out.into_iter().map(|(_, s, t)| (s, t)).collect();
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no mail to {to} about {about:?}");
}

async fn change(env: &Env, b: &mut Browser, email: &str) -> Answer {
    env.call(b, Method::POST, "/v1/accounts/me/email", Some(json!({ "email": email }))).await
}

async fn confirm(env: &Env, b: &mut Browser, challenge: &str, code: &str) -> Answer {
    env.call(b, Method::POST, "/v1/accounts/me/email/confirm", Some(json!({ "challenge": challenge, "code": code }))).await
}

/// A person moves their account to another address (docs/accounts.md, "Your address"): from a
/// fresh session, with the code sent there; the old address is told, and signs in no more.
#[tokio::test]
async fn a_person_moves_their_account_to_another_address() {
    let env = Env::new().await;
    let mut ada = Browser::default();
    let id = env.email_sign_in(&mut ada, "ada@example.com", Some(&env.invite("ada@example.com").await)).await.json["user"]["id"].as_str().unwrap().to_string();
    let mut bob = Browser::default();
    env.email_sign_in(&mut bob, "bob@example.com", Some(&env.invite("bob@example.com").await)).await;

    // A stolen cookie alone can't move it.
    env.accounts.set_sudo_window(0);
    assert_eq!(change(&env, &mut ada, "ada@new.test").await.json["code"], "reauth_required");
    env.accounts.set_sudo_window(2 * 60 * 60 * 1000);

    let started = change(&env, &mut ada, "Ada@New.test").await;
    assert_eq!(started.status, StatusCode::ACCEPTED, "{}", started.json);
    let challenge = started.json["challenge"].as_str().unwrap().to_string();
    let code = mails_about(&env.outbox, "ada@new.test", "is your code to move", 1).await[0].0[..6].to_string();
    // Only Ada's session confirms Ada's change, and only with its code.
    assert_eq!(confirm(&env, &mut bob, &challenge, &code).await.json["code"], "bad_code");
    assert_eq!(confirm(&env, &mut ada, &challenge, "000000").await.json["code"], "bad_code");
    let moved = confirm(&env, &mut ada, &challenge, &code).await;
    assert_eq!((moved.status, moved.json["email"].as_str()), (StatusCode::OK, Some("ada@new.test")), "{}", moved.json);
    assert_eq!(confirm(&env, &mut ada, &challenge, &code).await.json["code"], "bad_code", "single use");
    let told = mails_about(&env.outbox, "ada@example.com", "moved to another address", 1).await;
    assert!(told[0].1.contains("ada@new.test"), "{}", told[0].1);

    // The new address signs Ada in; the old one gets no code.
    let old_codes = count_codes(&env.outbox, "ada@example.com");
    let a = env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com" }))).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    let again = env.email_sign_in(&mut Browser::default(), "ada@new.test", None).await;
    assert_eq!(again.json["user"]["id"].as_str(), Some(id.as_str()));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(count_codes(&env.outbox, "ada@example.com"), old_codes);

    // Bob's address: the same answer, a note to Bob instead of a code, and nothing to confirm.
    let taken = change(&env, &mut ada, "bob@example.com").await;
    assert_eq!(taken.status, StatusCode::ACCEPTED);
    assert!(mails_about(&env.outbox, "bob@example.com", "Someone tried to move", 1).await[0].1.contains("Nothing changed"));
    let guess = env.call(&mut ada, Method::POST, "/v1/accounts/me/email/confirm", Some(json!({ "challenge": taken.json["challenge"], "code": "123456" }))).await;
    assert_eq!(guess.json["code"], "bad_code");
    assert_eq!(change(&env, &mut ada, "ada@new.test").await.status, StatusCode::BAD_REQUEST, "already hers");
}

async fn delete(env: &Env, b: &mut Browser, confirm: &str) -> Answer {
    env.call(b, Method::DELETE, "/v1/accounts/me", Some(json!({ "confirm": confirm }))).await
}

/// A person deletes their own account (docs/accounts.md, "Deleting your account"): from a fresh
/// session, typing their handle; every way in ends at once, the address can be invited again,
/// and nothing (an admin included) brings it back. The last admin can't leave.
#[tokio::test]
async fn a_person_deletes_their_own_account() {
    let env = Env::new().await;
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut root = Browser::default();
    env.email_sign_in(&mut root, "root@example.com", Some(&root_invite)).await;
    let mut ada = Browser::default();
    let signed = env.email_sign_in(&mut ada, "ada@example.com", Some(&env.invite("ada@example.com").await)).await.json;
    let (id, handle) = (signed["user"]["id"].as_str().unwrap().to_string(), signed["user"]["handle"].as_str().unwrap().to_string());

    // Other products hear of a deletion from its outbox, until each has acted (docs/members.md:
    // the workspace removes their memberships). The first try fails here; the next run delivers.
    let heard = Arc::new(std::sync::Mutex::new((0u32, Vec::<String>::new())));
    let h = heard.clone();
    env.accounts.on_deleted(Box::new(move |user| {
        let mut h = h.lock().unwrap();
        h.0 += 1;
        if h.0 == 1 {
            return Err("the workspace is busy".into());
        }
        h.1.push(user.to_string());
        Ok(())
    }));
    env.accounts.set_sudo_window(0);
    assert_eq!(delete(&env, &mut ada, &handle).await.json["code"], "reauth_required", "a stolen cookie alone can't");
    env.accounts.set_sudo_window(2 * 60 * 60 * 1000);
    assert_eq!(delete(&env, &mut ada, "not-me").await.json["code"], "confirm");
    assert_eq!(delete(&env, &mut root, "root").await.status, StatusCode::CONFLICT, "roll's last admin stays");

    let gone = delete(&env, &mut ada, &handle).await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.json);
    assert!(gone.headers.get(header::SET_COOKIE).unwrap().to_str().unwrap().contains("Max-Age=0"));
    assert_eq!(env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert!(env.accounts.person(&id).unwrap().is_none(), "its tokens act as nobody");
    assert!(heard.lock().unwrap().1.is_empty(), "the first try failed, and it's kept");
    env.accounts.run_deletions();
    assert_eq!(heard.lock().unwrap().1, [id.as_str()], "delivered once, on the next run");
    env.accounts.run_deletions();
    assert_eq!(heard.lock().unwrap().1.len(), 1, "and never again");
    assert!(mails_about(&env.outbox, "ada@example.com", "was deleted", 1).await[0].1.contains(&handle));
    // Gone from the admin's list, and no admin turns it back on.
    let people = env.call(&mut root, Method::GET, "/v1/accounts/users", None).await.json;
    assert!(!people.to_string().contains(&id), "{people}");
    assert_eq!(env.call(&mut root, Method::PATCH, &format!("/v1/accounts/users/{id}"), Some(json!({ "disabled": false }))).await.status, StatusCode::NOT_FOUND);

    // The address signs nothing in; invited again, it's a new account.
    let codes = count_codes(&env.outbox, "ada@example.com");
    env.call(&mut Browser::default(), Method::POST, "/v1/accounts/email/start", Some(json!({ "email": "ada@example.com" }))).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(count_codes(&env.outbox, "ada@example.com"), codes);
    let again = env.email_sign_in(&mut Browser::default(), "ada@example.com", Some(&env.invite("ada@example.com").await)).await.json;
    assert_ne!(again["user"]["id"].as_str(), Some(id.as_str()), "{again}");
}

/// An admin reads a person's security log and sessions from People (Okta's per-user System Log),
/// and ends one session (a lost laptop) while the others stay; nobody else can.
#[tokio::test]
async fn an_admin_reads_a_persons_log_and_ends_one_session() {
    let env = Env::new().await;
    env.accounts.set_audit(Arc::new(Events::default()));
    let root_invite = env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": "root@example.com", "admin": true })).await.json["token"].as_str().unwrap().to_string();
    let mut root = Browser::default();
    env.email_sign_in(&mut root, "root@example.com", Some(&root_invite)).await;
    let mut laptop = Browser::default();
    let ada = env.email_sign_in(&mut laptop, "ada@example.com", Some(&env.invite("ada@example.com").await)).await.json["user"]["id"].as_str().unwrap().to_string();
    let mut phone = Browser::default();
    env.email_sign_in(&mut phone, "ada@example.com", None).await;
    let mut bob = Browser::default();
    env.email_sign_in(&mut bob, "bob@example.com", Some(&env.invite("bob@example.com").await)).await;

    assert_eq!(env.call(&mut bob, Method::GET, &format!("/v1/accounts/users/{ada}/activity"), None).await.status, StatusCode::FORBIDDEN, "not an admin");
    let log = env.call(&mut root, Method::GET, &format!("/v1/accounts/users/{ada}/activity"), None).await.json;
    assert_eq!(log["events"].as_array().unwrap().iter().filter(|e| e["action"] == "sign_in" && e["ok"] == true).count(), 2, "{log}");
    let sessions = env.call(&mut root, Method::GET, &format!("/v1/accounts/users/{ada}/sessions"), None).await.json;
    let list = sessions.as_array().unwrap();
    assert!(list.len() == 2 && list.iter().all(|s| s["current"] == false), "{sessions}");
    // Her laptop's session (the older one) ends; her phone's stays.
    let oldest = list.iter().min_by_key(|s| s["created_at"].as_i64()).unwrap()["id"].as_str().unwrap().to_string();
    assert_eq!(env.call(&mut root, Method::DELETE, &format!("/v1/accounts/users/{ada}/sessions/{oldest}"), None).await.status, StatusCode::NO_CONTENT);
    assert_eq!(env.call(&mut laptop, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(env.call(&mut phone, Method::GET, "/v1/accounts/me", None).await.status, StatusCode::OK);
    assert_eq!(env.call(&mut root, Method::GET, "/v1/accounts/users/usr_nobody/sessions", None).await.status, StatusCode::NOT_FOUND);
}

/// Admin alerts (docs/accounts.md): making someone an admin or changing how people sign in mails
/// every other admin, naming who did it; the admin who did it isn't mailed.
#[tokio::test]
async fn other_admins_are_told_of_security_changes() {
    let env = Env::new().await;
    let admin_invite = |email: &'static str| {
        let env = &env;
        async move { env.operator(Method::POST, "/v1/accounts/invites", json!({ "email": email, "admin": true })).await.json["token"].as_str().unwrap().to_string() }
    };
    let mut root = Browser::default();
    env.email_sign_in(&mut root, "root@example.com", Some(&admin_invite("root@example.com").await)).await;
    env.email_sign_in(&mut Browser::default(), "ruth@example.com", Some(&admin_invite("ruth@example.com").await)).await;
    let ada = env.email_sign_in(&mut Browser::default(), "ada@example.com", Some(&env.invite("ada@example.com").await)).await.json["user"]["id"].as_str().unwrap().to_string();

    assert_eq!(env.call(&mut root, Method::PATCH, &format!("/v1/accounts/users/{ada}"), Some(json!({ "admin": true }))).await.status, StatusCode::OK);
    let told = mails_about(&env.outbox, "ruth@example.com", "was made an admin", 1).await;
    assert!(told[0].0.starts_with("roll security: ") && told[0].1.contains("by root (root@example.com)"), "{told:?}");
    assert_eq!(env.operator(Method::PUT, "/v1/accounts/policy", json!({ "require_second_factor": true })).await.status, StatusCode::OK);
    let policy = mails_about(&env.outbox, "root@example.com", "sign-in policy changed", 1).await;
    assert!(policy[0].1.contains("a second factor for everyone on") && policy[0].1.contains("by the operator's token"), "{policy:?}");
    // Whoever made a change isn't told of it.
    let mine = |to: &str| {
        std::fs::read_dir(&env.outbox).unwrap().filter_map(|e| e.ok()).map(|e| serde_json::from_slice::<Value>(&std::fs::read(e.path()).unwrap()).unwrap()).filter(|m| m["to"] == to && m["subject"].as_str().unwrap().contains("was made an admin")).count()
    };
    assert_eq!(mine("root@example.com"), 0);
}

/// A fresh second factor for one approval (docs/permissions.md, "A fresh second factor"): with
/// neither a passkey nor an app there's none; a passkey's challenge is bound to its approval (a
/// proof answered for one never decides another) and used once; without a passkey, an app's code
/// counts once; someone with a passkey uses it.
#[tokio::test]
async fn a_fresh_factor_is_bound_to_its_approval() {
    use roll_auth::{Factor, FactorProof, FreshFactor};
    let env = Env::new().await;
    let mut ada = Browser::default();
    env.email_sign_in(&mut ada, "ada@example.com", Some(&env.invite("ada@example.com").await)).await;
    let ada_id = env.call(&mut ada, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    assert_eq!(env.accounts.fresh_factor(&ada_id, "apr-a").unwrap(), FreshFactor::None);
    assert!(env.accounts.check_fresh_factor(&ada_id, "apr-a", &FactorProof::Totp("123456".into())).unwrap().is_err(), "no factor, nothing counts");

    // Ada's app: a code approves once.
    let seed = roll_auth::totp::base32_decode(env.call(&mut ada, Method::POST, "/v1/accounts/me/totp", None).await.json["secret"].as_str().unwrap()).unwrap();
    let step = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 / roll_auth::totp::STEP_S;
    let code = |s: i64| format!("{:06}", roll_auth::totp::totp(&seed, s));
    assert_eq!(env.call(&mut ada, Method::POST, "/v1/accounts/me/totp/confirm", Some(json!({ "code": code(step - 1) }))).await.status, StatusCode::OK);
    assert_eq!(env.accounts.fresh_factor(&ada_id, "apr-a").unwrap(), FreshFactor::Totp);
    let totp = FactorProof::Totp(code(step));
    assert_eq!(env.accounts.check_fresh_factor(&ada_id, "apr-a", &totp).unwrap(), Ok(Factor::Totp));
    assert!(env.accounts.check_fresh_factor(&ada_id, "apr-b", &totp).unwrap().is_err(), "a code works once");

    // Bob's passkey: its challenge carries the approval it was made for.
    let mut bob = Browser::default();
    env.email_sign_in(&mut bob, "bob@example.com", Some(&env.invite("bob@example.com").await)).await;
    let bob_id = env.call(&mut bob, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string();
    let opts = env.call(&mut bob, Method::POST, "/v1/accounts/me/passkeys/options", None).await.json;
    let mut key = Authenticator::new(0x04 | 0x10);
    assert_eq!(env.call(&mut bob, Method::POST, "/v1/accounts/me/passkeys", Some(json!({ "id": opts["id"], "name": "Bob's key", "credential": key.create(&opts) }))).await.status, StatusCode::CREATED);
    let FreshFactor::Passkey(o) = env.accounts.fresh_factor(&bob_id, "apr-a").unwrap() else { panic!("a passkey challenge") };
    let proof = FactorProof::Passkey { id: o["id"].as_str().unwrap().into(), credential: key.get(&o, WEB) };
    assert!(env.accounts.check_fresh_factor(&bob_id, "apr-b", &proof).unwrap().is_err(), "another approval's proof");
    assert_eq!(env.accounts.check_fresh_factor(&bob_id, "apr-a", &proof).unwrap(), Ok(Factor::Passkey));
    assert!(env.accounts.check_fresh_factor(&bob_id, "apr-a", &proof).unwrap().is_err(), "used once");
    let FreshFactor::Passkey(o2) = env.accounts.fresh_factor(&bob_id, "apr-a").unwrap() else { panic!("a passkey challenge") };
    assert_ne!(o2["publicKey"]["challenge"], o["publicKey"]["challenge"], "a new challenge each time");
    assert!(env.accounts.check_fresh_factor(&bob_id, "apr-a", &FactorProof::Totp(code(step + 1))).unwrap().is_err(), "a passkey's holder uses it");
}

/// A person `email` who signed in once; their id.
async fn signed_up(env: &Env, email: &str) -> String {
    let invite = env.invite(email).await;
    let mut b = Browser::default();
    env.email_sign_in(&mut b, email, Some(&invite)).await;
    env.call(&mut b, Method::GET, "/v1/accounts/me", None).await.json["id"].as_str().unwrap().to_string()
}

/// A hook that counts its calls for `user`, failing the first `fail` and taking `slow` each.
fn counting(user: &str, fail: usize, slow: Duration) -> (Arc<std::sync::atomic::AtomicUsize>, roll_accounts::offboarding::OnOffboarded) {
    let n = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seen, user) = (n.clone(), user.to_string());
    let hook = Box::new(move |u: &str| {
        assert_eq!(u, user);
        let i = seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(slow);
        if i < fail { Err("down".into()) } else { Ok(()) }
    });
    (n, hook)
}

// docs/accounts.md, "Offboarding": a run holds its person while their hooks run, however long.
#[tokio::test]
async fn an_offboarding_hook_that_outlasts_the_claim_runs_once() {
    let env = Env::new().await;
    let ada = signed_up(&env, "ada@example.com").await;
    env.accounts.set_offboarding_claim(600);
    let (slow, hook) = counting(&ada, 0, Duration::from_millis(2000));
    env.accounts.on_offboarded("slow", hook);
    let (after, hook) = counting(&ada, 0, Duration::ZERO);
    env.accounts.on_offboarded("after", hook);
    // Another node, running the outbox all along.
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let other = {
        let (accounts, stop) = (env.accounts.clone(), stop.clone());
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                accounts.run_offboardings();
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    assert_eq!(env.operator(Method::PATCH, &format!("/v1/accounts/users/{ada}"), json!({ "disabled": true })).await.status, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(3000)).await;
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    other.join().unwrap();
    env.accounts.run_offboardings();
    let n = |c: &Arc<std::sync::atomic::AtomicUsize>| c.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!((n(&slow), n(&after)), (1, 1), "over three claims long, run once, and done");
}

// docs/accounts.md, "Offboarding": a retry runs only the hooks that failed.
#[tokio::test]
async fn a_failed_offboarding_hook_is_retried_alone() {
    let env = Env::new().await;
    let ada = signed_up(&env, "ada@example.com").await;
    env.accounts.set_offboarding_claim(1000);
    let (ok, hook) = counting(&ada, 0, Duration::ZERO);
    env.accounts.on_offboarded("ok", hook);
    let (flaky, hook) = counting(&ada, 1, Duration::ZERO);
    env.accounts.on_offboarded("flaky", hook);
    let n = |c: &Arc<std::sync::atomic::AtomicUsize>| c.load(std::sync::atomic::Ordering::SeqCst);
    let path = format!("/v1/accounts/users/{ada}");
    let disabled = |on: bool| env.operator(Method::PATCH, &path, json!({ "disabled": on }));
    assert_eq!(disabled(true).await.status, StatusCode::OK);
    assert_eq!((n(&ok), n(&flaky)), (1, 1));
    env.accounts.run_offboardings();
    assert_eq!((n(&ok), n(&flaky)), (1, 1), "tried again once the claim lapses, not at once");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    env.accounts.run_offboardings();
    assert_eq!((n(&ok), n(&flaky)), (1, 2), "only the hook that failed");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    env.accounts.run_offboardings();
    assert_eq!((n(&ok), n(&flaky)), (1, 2), "done");
    // Losing rights again runs every hook again.
    assert_eq!(disabled(false).await.status, StatusCode::OK);
    assert_eq!(disabled(true).await.status, StatusCode::OK);
    assert_eq!((n(&ok), n(&flaky)), (2, 3));
}
