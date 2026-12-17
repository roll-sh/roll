//! `/v1/secrets` in process, on SQLite in a tempdir (docs/secrets.md), next to the workspace
//! router it reads projects from. One test per flow a person relies on.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use roll_secrets::links::{Field, Issued, Link, LinkProvider, Links, Mode, Planted, SourceFailed};
use roll_secrets::syncs::{Push, Resources, SyncField, SyncTarget, Syncs};
use roll_secrets::{Keyring, Options, Secrets, Value as Secret};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

mod common;
use common::{fresh_secrets_db, scratch};

/// A fake product: a database whose password rotates, and access keys it issues and revokes.
#[derive(Default)]
struct Fake {
    password: Mutex<u32>,
    issued: Mutex<u32>,
    live_keys: Mutex<Vec<String>>,
    /// The product doesn't answer.
    down: std::sync::atomic::AtomicBool,
    /// Every resource it was asked to read or issue for, in order.
    asked: Mutex<Vec<String>>,
    /// Its rotation changes the password, then fails (a 5xx after the swap).
    rotate_fails: std::sync::atomic::AtomicBool,
    /// Its next rotation says it started, then waits to be let go.
    rotate_held: Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

impl LinkProvider for Fake {
    fn kind(&self) -> &str {
        "bucket"
    }
    fn fields(&self) -> &[Field] {
        const F: &[Field] = &[
            Field { field: "url", label: "URL", modes: &[Mode::Live], secret: true, suggest: "BUCKET_URL", credential: None },
            Field { field: "access_key_id", label: "Access key id", modes: &[Mode::Managed, Mode::Dynamic], secret: false, suggest: "AWS_ACCESS_KEY_ID", credential: Some("key") },
            Field { field: "secret_access_key", label: "Secret", modes: &[Mode::Managed, Mode::Dynamic], secret: true, suggest: "AWS_SECRET_ACCESS_KEY", credential: Some("key") },
        ];
        F
    }
    fn suggested(&self) -> &[(&'static str, Mode)] {
        &[("url", Mode::Live), ("access_key_id", Mode::Managed), ("secret_access_key", Mode::Managed)]
    }
    fn read(&self, r#ref: &str, _: &str, _: &Link) -> roll_secrets::Result<Secret> {
        self.asked.lock().unwrap().push(r#ref.to_string());
        if self.down.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(roll_secrets::Error::Link("bucket: timed out".into()));
        }
        Ok(Secret::new(format!("s3://{ref}?pw={}", self.password.lock().unwrap())))
    }
    fn issue(&self, r#ref: &str, _: &str, _: &Link, _: &str, _: Option<u64>) -> roll_secrets::Result<Issued> {
        self.asked.lock().unwrap().push(r#ref.to_string());
        let mut n = self.issued.lock().unwrap();
        *n += 1;
        let id = format!("AK{n}");
        self.live_keys.lock().unwrap().push(id.clone());
        let parts = BTreeMap::from([("access_key_id".to_string(), Secret::new(id.clone())), ("secret_access_key".to_string(), Secret::new(format!("sk-{n}")))]);
        Ok(Issued { expires_at: None, parts, handle: json!({ "id": id }) })
    }
    fn revoke(&self, _: &str, handle: &Value) -> roll_secrets::Result<()> {
        self.live_keys.lock().unwrap().retain(|k| Some(k.as_str()) != handle["id"].as_str());
        Ok(())
    }
    fn rotate_source(&self, _: &str, _: &Link, _: &roll_secrets::Caller) -> Result<Option<Vec<String>>, SourceFailed> {
        let held = self.rotate_held.lock().unwrap().take();
        if let Some((started, go)) = held {
            started.send(()).unwrap();
            go.recv().unwrap();
        }
        *self.password.lock().unwrap() += 1;
        if self.rotate_fails.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(SourceFailed { error: roll_secrets::Error::Link("the fake product: 500 after the swap".into()), changed: true });
        }
        Ok(Some(vec![]))
    }
}

/// A fake roll Postgres, for decoys: the decoy roles it holds, by handle (`<database>/<role>`).
#[derive(Default)]
struct FakePg(Mutex<std::collections::BTreeSet<String>>);

impl LinkProvider for FakePg {
    fn kind(&self) -> &str {
        "postgres"
    }
    fn fields(&self) -> &[Field] {
        &[]
    }
    fn read(&self, _: &str, _: &str, _: &Link) -> roll_secrets::Result<Secret> {
        Err(roll_secrets::Error::Link("no live fields here".into()))
    }
    fn plant_decoy(&self, r#ref: &str) -> roll_secrets::Result<Planted> {
        let mut roles = self.0.lock().unwrap();
        let role = format!("roll_fakedecoy{}", roles.len());
        roles.insert(format!("{ref}/{role}"));
        Ok(Planted { value: Secret::new(format!("postgres://{role}:fake-decoy-password@db.example.test:5432/main")), handle: format!("{ref}/{role}") })
    }
    fn remove_decoy(&self, handle: &str) -> roll_secrets::Result<()> {
        self.0.lock().unwrap().remove(handle);
        Ok(())
    }
}

/// A fake platform that holds variables by target and name, ignoring case as GitHub does:
/// `THEIRS` at every target is the team's own. It follows roll's rule for a platform that keeps
/// no mark: it writes only what the sync made or what isn't there, deletes only what the sync made.
#[derive(Default)]
struct FakeStore {
    /// (target name, NAME upper-cased) → value.
    held: Mutex<BTreeMap<(String, String), String>>,
}

impl FakeStore {
    fn at(&self, target: &str, name: &str) -> Option<String> {
        let held = self.held.lock().unwrap();
        held.get(&(target.to_string(), name.to_ascii_uppercase())).cloned().or_else(|| (name == "THEIRS").then(|| "their-value".to_string()))
    }
}

impl SyncTarget for FakeStore {
    fn kind(&self) -> &str {
        "fake-store"
    }
    fn label(&self) -> &str {
        "Fake store"
    }
    fn fields(&self) -> &[SyncField] {
        &[]
    }
    fn check(&self, _: &str, _: &Resources, target: &Value) -> roll_secrets::Result<()> {
        target.get("name").map(|_| ()).ok_or_else(|| roll_secrets::Error::BadRequest("target needs a name".into()))
    }
    fn fold(&self, name: &str) -> String {
        name.to_ascii_uppercase()
    }
    fn push(&self, target: &Value, p: &Push<'_>) -> roll_secrets::Result<()> {
        let t = target["name"].as_str().unwrap_or_default().to_string();
        let there = p.unowned().into_iter().filter(|n| self.at(&t, n).is_some()).cloned().collect();
        for n in p.writable(&there, "the fake store") {
            self.held.lock().unwrap().insert((t.clone(), n.to_ascii_uppercase()), p.values[n].expose().to_string());
            p.owned.made(n);
        }
        for n in p.deletable() {
            self.held.lock().unwrap().remove(&(t.clone(), n.to_ascii_uppercase()));
            p.owned.deleted(n);
        }
        Ok(())
    }
}

/// A push a fake platform got: its values and credentials (`credential:<key>`), exposed;
/// changed and removed names.
type Pushed = (BTreeMap<String, String>, Vec<String>, Vec<String>);

/// A fake outside platform: the pushes it got.
#[derive(Default)]
struct FakeSync {
    pushes: Mutex<Vec<Pushed>>,
}

impl SyncTarget for FakeSync {
    fn kind(&self) -> &str {
        "fake"
    }
    fn label(&self) -> &str {
        "Fake"
    }
    fn fields(&self) -> &[SyncField] {
        &[]
    }
    fn signed(&self) -> bool {
        true
    }
    fn credentials(&self, target: &Value) -> Vec<String> {
        target["token_key"].as_str().map(String::from).into_iter().collect()
    }
    fn check(&self, _: &str, _: &Resources, target: &Value) -> roll_secrets::Result<()> {
        target.get("name").map(|_| ()).ok_or_else(|| roll_secrets::Error::BadRequest("target needs a name".into()))
    }
    fn refuses(&self, name: &str) -> Option<String> {
        name.starts_with("FAKE_").then(|| format!("{name}: FAKE_ is the platform's"))
    }
    fn push(&self, target: &Value, p: &Push<'_>) -> roll_secrets::Result<()> {
        // A target that's down answers every push with an error (and no value).
        if target["name"] == "down" {
            return Err(roll_secrets::Error::Link("fake down: 503 Service Unavailable".into()));
        }
        // The platform's owner made `NPM_TOKEN` there: a sync that didn't make it leaves it alone,
        // as GitHub's does.
        let theirs = |n: &str| n == "NPM_TOKEN" && !p.owned.owns(n);
        for n in p.changed.iter().filter(|n| theirs(n)) {
            p.owned.refuse(n, "a secret of that name exists and roll didn't make it");
        }
        let credentials = p.credentials.iter().map(|(k, v)| (format!("credential:{k}"), v.expose().to_string()));
        let values = p.values.iter().filter(|(k, _)| !theirs(k)).map(|(k, v)| (k.clone(), v.expose().to_string())).chain(credentials).collect();
        self.pushes.lock().unwrap().push((values, p.changed.to_vec(), p.removed.to_vec()));
        Ok(())
    }
}

/// What a fake certificate platform got: certificate, private key, chain, the id it was given,
/// and the AWS session's key id it signed in with.
type CertPushed = (String, String, String, Option<String>, Option<String>);

/// A fake certificate platform (`aws-acm`'s shape): the first push makes `arn:fake:1`, later ones
/// replace what they're given; what it was asked to delete, refused while `in_use`.
#[derive(Default)]
struct FakeCertSync {
    pushes: Mutex<Vec<CertPushed>>,
    removed: Mutex<Vec<String>>,
    in_use: std::sync::atomic::AtomicBool,
}

impl SyncTarget for FakeCertSync {
    fn kind(&self) -> &str {
        "fake-cert"
    }
    fn label(&self) -> &str {
        "Fake certificates"
    }
    fn fields(&self) -> &[SyncField] {
        &[]
    }
    fn certificate(&self) -> bool {
        true
    }
    fn aws_role(&self, target: &Value) -> Option<String> {
        target["role"].as_str().map(String::from)
    }
    fn check(&self, _: &str, _: &Resources, _: &Value) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn push(&self, _: &Value, _: &Push<'_>) -> roll_secrets::Result<()> {
        Err(roll_secrets::Error::BadRequest("certificates only".into()))
    }
    fn push_certificate(&self, _: &Value, p: &Push<'_>, c: &roll_secrets::syncs::Certificate, remote: Option<&str>) -> roll_secrets::Result<String> {
        let aws = p.aws.map(|s| s.access_key_id.expose().to_string());
        self.pushes.lock().unwrap().push((c.certificate.expose().into(), c.private_key.expose().into(), c.chain.expose().into(), remote.map(String::from), aws));
        Ok(remote.unwrap_or("arn:fake:1").to_string())
    }
    fn remove_certificate(&self, _: &Value, p: &Push<'_>, remote: &str) -> roll_secrets::Result<()> {
        assert!(p.aws.is_some(), "signed in as the sync's role");
        if self.in_use.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(roll_secrets::Error::Conflict("in_use", format!("fake-cert: {remote} is in use")));
        }
        self.removed.lock().unwrap().push(remote.to_string());
        Ok(())
    }
}

/// Audit deliveries, kept instead of sent; an OIDC issuer's keys, served; vendors' APIs; a
/// Snowflake account's SQL API; MongoDB Atlas's Admin API; and STS, answering AWS identities'
/// logins with the caller set in `.8`; the providers validity checks ask (`.9`); and GitLab's,
/// OpenAI's, Datadog's and the other SaaS vendors' key APIs (`.10`).
#[derive(Default)]
struct Sent(Mutex<Vec<Value>>, Mutex<Option<Value>>, std::sync::atomic::AtomicBool, Mutex<Option<(String, String)>>, Mutex<BTreeMap<(String, String), Value>>, Mutex<Vendors>, FakeSnowflake, FakeAtlas, Mutex<FakeStsLogin>, FakeProviders, FakeKeyVendors);

/// A self-managed GitLab's access tokens for project `acme/web`, OpenAI's service accounts in one
/// project, Datadog's keys on its EU site, an account's Cloudflare API tokens, a Databricks
/// workspace's tokens, Confluent Cloud's API keys, a SonarQube Server's and SonarQube Cloud's
/// tokens, a Jenkins user's API tokens and a Salesforce app's consumer key and secret, as their
/// docs describe them, each taking only its admin
/// credential (all obviously fake): the key ids live, every request body, and whether the admin
/// credentials still work (`refuse`).
#[derive(Default)]
struct FakeKeyVendors {
    live: Mutex<Vec<String>>,
    made: std::sync::atomic::AtomicU32,
    bodies: Mutex<Vec<Value>>,
    refuse: std::sync::atomic::AtomicBool,
    /// The admin credential each GitLab request came with.
    gitlab_admins: Mutex<Vec<String>>,
    /// Jenkins' API tokens by uuid, and whether new ones fail to sign in (`unverified`).
    jenkins_tokens: Mutex<BTreeMap<String, String>>,
    jenkins_unverified: std::sync::atomic::AtomicBool,
    salesforce: Mutex<FakeSalesforce>,
    prisma: Mutex<FakePrisma>,
    paddle: Mutex<FakePaddle>,
    cognito: Mutex<FakeCognito>,
}

/// Cognito's app client `rollfakeclient1` in pool `eu-west-1_RollFake1`: its secrets' ids (two at
/// most, never none), each value `fake-cognito-secret-<n>`, and how many were made. It starts with
/// the client's own first secret, `rollfakeclient1--0`.
struct FakeCognito {
    secrets: Vec<String>,
    made: u32,
}

impl Default for FakeCognito {
    fn default() -> Self {
        FakeCognito { secrets: vec!["rollfakeclient1--0".into()], made: 0 }
    }
}

/// A Prisma Cloud tenant on `api2.eu.prismacloud.io`: its access keys by id as (secret, service
/// account, name), and the sessions it signed in. The System Admin's key is
/// `FAKEPRISMAADMIN:fake-prisma-admin`; a service account has two keys at most.
#[derive(Default)]
struct FakePrisma {
    keys: BTreeMap<String, (String, String, String)>,
    sessions: Vec<String>,
}

/// A Paddle sandbox account's one rotatable API key, as Paddle's docs describe it: the secret in
/// use, a pending rotation (activated by the first request made with its secret), the old secret
/// and the grace it was given at its rotation, and every rotation's body.
#[derive(Default)]
struct FakePaddle {
    current: String,
    pending: Option<(String, String, u64)>,
    old: Option<(String, u64)>,
    made: u32,
    bodies: Vec<Value>,
}

/// A made-up Paddle sandbox key, written in pieces: secret scanners take the whole shape for a
/// real one.
const PADDLE_KEY_ID: &str = concat!("apikey_", "01jrollfake", "paddlekey00000a");
fn paddle_secret(n: u32) -> String {
    format!("{}{}_fakesecret{n}", concat!("pdl_", "sdbx_", "apikey_"), PADDLE_KEY_ID.trim_start_matches("apikey_"))
}
const PRISMA: &str = "https://api2.eu.prismacloud.io/";
const PADDLE: &str = "https://sandbox-api.paddle.com/api-keys/";

/// A Salesforce org's external client app `0xIRollFakeApp1` and its OAuth consumer: the consumer's
/// current key (`FAKESFKEY0` until a set is promoted), and its staged sets as (id, key, active).
#[derive(Default)]
struct FakeSalesforce {
    main: String,
    staged: Vec<(String, String, bool)>,
    made: u32,
}

impl FakeSalesforce {
    /// The consumer keys that sign in: the current one and any staged beside it.
    fn working(&self) -> Vec<String> {
        let main = if self.main.is_empty() { "FAKESFKEY0".to_string() } else { self.main.clone() };
        std::iter::once(main).chain(self.staged.iter().filter(|s| s.2).map(|s| s.1.clone())).collect()
    }
}

const GITLAB_TOKENS: &str = "https://gitlab.example.com/api/v4/projects/acme%2Fweb/access_tokens";
const OPENAI_ACCOUNTS: &str = "https://api.openai.com/v1/organization/projects/proj_rollfake/service_accounts";
const DATADOG_API: &str = "https://api.datadoghq.eu/api/v2/";
const CLOUDFLARE_TOKENS: &str = "https://api.cloudflare.com/client/v4/accounts/rollfakeaccount/tokens";
const DATABRICKS_TOKENS: &str = "https://dbc-rollfake.cloud.databricks.com/api/2.0/token/";
const CONFLUENT_KEYS: &str = "https://api.confluent.cloud/iam/v2/api-keys";
const SONAR_TOKENS: &str = "https://sonar.example.com/api/user_tokens/";
const SONARCLOUD_TOKENS: &str = "https://sonarcloud.io/api/user_tokens/";
const JENKINS: &str = "https://jenkins.example.com/";
const JENKINS_TOKENS: &str = "user/roll-bot/descriptorByName/jenkins.security.ApiTokenProperty/";
const SALESFORCE: &str = "https://acme-rollfake.my.salesforce.com/services/";
const COGNITO: &str = "https://cognito-idp.eu-west-1.amazonaws.com/";

/// A form body as JSON: `{name: value}`.
fn form_json(b: &str) -> Value {
    let dec = |s: &str| {
        let s = s.replace('+', " ");
        let (mut out, b) = (Vec::new(), s.as_bytes());
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%' && i + 2 < b.len() {
                out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
    };
    Value::Object(b.split('&').filter(|p| !p.is_empty()).map(|p| p.split_once('=').unwrap_or((p, ""))).map(|(k, v)| (dec(k), json!(dec(v)))).collect())
}

fn basic(pair: &str) -> String {
    use base64::Engine;
    format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair))
}

/// The Cloudflare template's policies, as Cloudflare answers them (permission groups named too).
fn cloudflare_policies(named: bool) -> Value {
    let group = if named { json!({ "id": "fakepermissiongroup1", "name": "Workers Scripts Write" }) } else { json!({ "id": "fakepermissiongroup1" }) };
    json!([{ "effect": "allow", "resources": { "com.cloudflare.api.account.rollfakeaccount": "*" }, "permission_groups": [group] }])
}

impl FakeKeyVendors {
    /// Cognito's JSON API, each call SigV4-signed (checked by s3-proto's verifier) with a session
    /// [`FakeSts`] gave: ASIA<n>, secret-<n>, token-<n>.
    fn cognito(&self, method: &str, headers: &[(&str, &Secret)], body: Option<(&str, &Secret)>) -> (u16, Value) {
        use roll_crypto::sha2::Digest;
        let error = |code: &str| (400, json!({ "__type": format!("com.amazonaws.cognito#{code}"), "message": "fake" }));
        let (content_type, body) = body.map(|(t, b)| (t, b.expose().to_string())).unwrap_or_default();
        let mut hs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.expose())).collect();
        hs.extend([("host", "cognito-idp.eu-west-1.amazonaws.com"), ("content-type", content_type)]);
        let req = s3_proto::sigv4::Request { method, path: "/", query: "", headers: &hs };
        let hash: String = roll_crypto::sha2::Sha256::digest(body.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let n = hs.iter().find(|(k, _)| *k == "authorization").and_then(|(_, a)| a.split("Credential=ASIA").nth(1)).and_then(|r| r.split('/').next()).unwrap_or_default().to_string();
        let signed = s3_proto::sigv4::authenticate_service(&req, chrono::Utc::now().timestamp(), "cognito-idp", &hash, |ak| (ak == format!("ASIA{n}")).then(|| format!("secret-{n}")));
        let token = hs.iter().find(|(k, _)| *k == "x-amz-security-token").map(|(_, t)| *t);
        if !matches!(signed, Ok(Some(_))) || token != Some(format!("token-{n}").as_str()) || content_type != "application/x-amz-json-1.1" {
            return (400, json!({ "__type": "UnrecognizedClientException" }));
        }
        let asked: Value = serde_json::from_str(&body).unwrap();
        if (&asked["UserPoolId"], &asked["ClientId"]) != (&json!("eu-west-1_RollFake1"), &json!("rollfakeclient1")) {
            return error("ResourceNotFoundException");
        }
        let target = hs.iter().find(|(k, _)| *k == "x-amz-target").map(|(_, t)| *t).unwrap_or_default();
        let mut c = self.cognito.lock().unwrap();
        match target.strip_prefix("AWSCognitoIdentityProviderService.").unwrap_or_default() {
            "ListUserPoolClientSecrets" => (200, json!({ "ClientSecrets": c.secrets.iter().map(|id| json!({ "ClientSecretId": id, "ClientSecretCreateDate": 1 })).collect::<Vec<_>>() })),
            "AddUserPoolClientSecret" if c.secrets.len() >= 2 => error("LimitExceededException"),
            "AddUserPoolClientSecret" => {
                c.made += 1;
                let id = format!("rollfakeclient1--{}", c.made);
                c.secrets.push(id.clone());
                (200, json!({ "ClientSecretDescriptor": { "ClientSecretId": id, "ClientSecretValue": format!("fake-cognito-secret-{}", c.made), "ClientSecretCreateDate": 1 } }))
            }
            "DeleteUserPoolClientSecret" => {
                let id = asked["ClientSecretId"].as_str().unwrap_or_default();
                if !c.secrets.iter().any(|s| s == id) {
                    error("ResourceNotFoundException")
                } else if c.secrets.len() == 1 {
                    error("InvalidParameterException")
                } else {
                    c.secrets.retain(|s| s != id);
                    (200, Value::Null)
                }
            }
            _ => error("UnknownOperationException"),
        }
    }

    /// Prisma Cloud's login (an access key's pair for a session) and its access keys, each call
    /// signed in with a session.
    fn prisma(&self, method: &str, rest: &str, auth: &str, body: Value) -> (u16, Value) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut p = self.prisma.lock().unwrap();
        if (method, rest) == ("POST", "login") {
            let (user, pass) = (body["username"].as_str().unwrap_or_default(), body["password"].as_str().unwrap_or_default());
            let ok = !self.refuse.load(Relaxed) && ((user, pass) == ("FAKEPRISMAADMIN", "fake-prisma-admin") || p.keys.get(user).is_some_and(|k| k.0 == pass));
            if !ok {
                return (401, json!({ "message": "invalid_credentials" }));
            }
            let token = format!("fake-prisma-jwt-{}-{user}", p.sessions.len());
            p.sessions.push(token.clone());
            return (200, json!({ "token": token, "message": "login_successful", "customerNames": [{ "customerName": "Roll Fake", "prismaId": "123456789", "tosAccepted": true }] }));
        }
        // Only the System Admin manages access keys.
        if !p.sessions.iter().any(|s| s == auth && s.ends_with("-FAKEPRISMAADMIN")) {
            return (401, Value::Null);
        }
        match (method, rest) {
            ("GET", "access_keys") => (200, json!(p.keys.iter().map(|(id, k)| json!({ "id": id, "name": k.2, "status": "active", "role": { "name": "Build and Deploy Security" } })).collect::<Vec<_>>())),
            ("POST", "access_keys") => {
                let (account, name) = (body["serviceAccountName"].as_str().unwrap_or_default().to_string(), body["name"].as_str().unwrap_or_default().to_string());
                if p.keys.values().filter(|k| k.1 == account).count() >= 2 {
                    return (400, json!({ "message": "already_have_two_access_keys" }));
                }
                if p.keys.values().any(|k| k.2 == name) {
                    return (409, json!({ "message": "duplicate_access_key_name" }));
                }
                let n = self.made.fetch_add(1, Relaxed) + 1;
                self.bodies.lock().unwrap().push(body.clone());
                let id = format!("00000000-0000-4000-9000-{n:012}");
                p.keys.insert(id.clone(), (format!("fake-prisma-secret-{n}"), account, name));
                self.live.lock().unwrap().push(id.clone());
                (200, json!({ "id": id, "secretKey": format!("fake-prisma-secret-{n}") }))
            }
            ("DELETE", r) => {
                let id = r.trim_start_matches("access_keys/");
                self.live.lock().unwrap().retain(|k| k != id);
                if p.keys.remove(id).is_some() { (200, Value::Null) } else { (404, Value::Null) }
            }
            _ => (404, Value::Null),
        }
    }

    /// Paddle's API for its one key: a request made with a pending rotation's secret activates
    /// it, and the old secret then works for its grace (here: while that grace isn't 0).
    fn paddle(&self, method: &str, rest: &str, auth: &str, body: Value) -> (u16, Value) {
        let mut p = self.paddle.lock().unwrap();
        if p.current.is_empty() {
            p.current = paddle_secret(0);
        }
        let key = auth.strip_prefix("Bearer ").unwrap_or_default().to_string();
        if let Some((rotation, secret, grace)) = p.pending.clone().filter(|pending| pending.1 == key) {
            let _ = rotation;
            let old = std::mem::replace(&mut p.current, secret);
            p.old = Some((old, grace));
            p.pending = None;
        }
        let works = key == p.current || p.pending.as_ref().is_some_and(|x| x.1 == key) || p.old.as_ref().is_some_and(|(old, grace)| *old == key && *grace > 0);
        if !works {
            return (401, json!({ "error": { "type": "request_error", "code": "authentication_malformed" } }));
        }
        let Some(rest) = rest.strip_prefix(&format!("{PADDLE_KEY_ID}/")) else { return (403, json!({ "error": { "code": "forbidden" } })) };
        let rotation = |id: &str, secret: Option<&str>, grace: u64| json!({ "id": id, "api_key_id": PADDLE_KEY_ID, "new_key": secret.unwrap_or("pdl_sdbx_apikey_****"), "grace_period_seconds": grace, "status": "pending", "expires_at": null });
        match (method, rest) {
            ("GET", "rotations") => (200, json!({ "data": [], "meta": { "request_id": "fake" } })),
            ("POST", "rotations") => {
                // A new rotation cancels a pending one.
                p.made += 1;
                let n = p.made;
                let (id, secret, grace) = (format!("apkrot_fake{n}"), paddle_secret(n), body["grace_period_seconds"].as_u64().unwrap());
                p.bodies.push(body);
                p.pending = Some((id.clone(), secret.clone(), grace));
                (201, json!({ "data": rotation(&id, Some(&secret), grace), "meta": { "request_id": "fake" } }))
            }
            ("GET", r) if r.starts_with("rotations/apkrot_fake") => (200, json!({ "data": rotation(r.trim_start_matches("rotations/"), None, 0) })),
            _ => (404, Value::Null),
        }
    }

    /// A Jenkins controller with one user, `roll-bot`, signing in with its API tokens; its POSTs
    /// take the CSRF crumb.
    fn jenkins(&self, method: &str, rest: &str, auth: &str, crumb: &str, body: Value) -> (u16, Value) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut tokens = self.jenkins_tokens.lock().unwrap();
        let signed_in = !self.refuse.load(Relaxed) && (auth == basic("roll-bot:fake-jenkins-admin") || tokens.values().any(|t| auth == basic(&format!("roll-bot:{t}"))));
        match (method, rest) {
            ("GET", "whoami/api/json") if signed_in => (200, json!({ "_class": "hudson.security.WhoAmI", "anonymous": false, "authenticated": true, "name": "roll-bot" })),
            _ if !signed_in => (401, Value::Null),
            ("GET", "crumbIssuer/api/json") => (200, json!({ "_class": "hudson.security.csrf.DefaultCrumbIssuer", "crumb": "fakejenkinscrumb", "crumbRequestField": "Jenkins-Crumb" })),
            ("POST", _) if crumb != "fakejenkinscrumb" => (403, Value::Null),
            ("POST", r) if r == format!("{JENKINS_TOKENS}generateNewToken") => {
                let n = self.made.fetch_add(1, Relaxed) + 1;
                self.bodies.lock().unwrap().push(body.clone());
                let uuid = format!("00000000-0000-4000-8000-{n:012}");
                let value = format!("fake-jenkins-token-{n}");
                self.live.lock().unwrap().push(uuid.clone());
                if !self.jenkins_unverified.load(Relaxed) {
                    tokens.insert(uuid.clone(), value.clone());
                }
                (200, json!({ "status": "ok", "data": { "tokenName": body["newTokenName"], "tokenUuid": uuid, "tokenValue": value } }))
            }
            ("POST", r) if r == format!("{JENKINS_TOKENS}revoke") => {
                let uuid = body["tokenUuid"].as_str().unwrap().to_string();
                tokens.remove(&uuid);
                self.live.lock().unwrap().retain(|k| *k != uuid);
                (200, json!({ "status": "ok" }))
            }
            _ => (404, Value::Null),
        }
    }

    /// Salesforce's token endpoint (the admin app's client credentials) and the Connect REST API's
    /// OAuth credentials: one staged set at a time, promoting one ends the consumer's key before it.
    fn salesforce(&self, method: &str, rest: &str, auth: &str, body: Value) -> (u16, Value) {
        use std::sync::atomic::Ordering::Relaxed;
        if (method, rest) == ("POST", "oauth2/token") {
            let ok = !self.refuse.load(Relaxed) && body == json!({ "grant_type": "client_credentials", "client_id": "FAKESFADMINKEY", "client_secret": "fake-sf-admin-secret" });
            return if ok { (200, json!({ "access_token": "fake-sf-access", "instance_url": "https://acme-rollfake.my.salesforce.com", "token_type": "Bearer" })) } else { (400, json!({ "error": "invalid_client" })) };
        }
        if auth != "Bearer fake-sf-access" {
            return (401, json!([{ "errorCode": "INVALID_SESSION_ID" }]));
        }
        let mut sf = self.salesforce.lock().unwrap();
        let main = sf.working()[0].clone();
        let entry = |(id, key, active): &(String, String, bool), secret: bool| {
            let n = key.trim_start_matches("FAKESFKEY");
            let mut e = json!({ "id": id, "state": if *active { "active" } else { "rotated" }, "key": key, "createdBy": "roll-admin@example.com", "expirationDate": "2099-01-01T00:00:00.000+0000" });
            if secret {
                e["secret"] = json!(format!("fake-sf-secret-{n}"));
            }
            e
        };
        let Some(rest) = rest.strip_prefix("data/v65.0/apps/oauth/credentials/") else { return (404, Value::Null) };
        match (method, rest) {
            // The admin's own app, and the one that rotates (its consumer id in the 18-character form).
            ("GET", "0xIRollFakeAdmn") => (200, json!({ "consumers": [{ "id": "888RollFakeAdmn", "key": "FAKESFADMINKEY", "name": "roll" }] })),
            ("GET", "0xIRollFakeApp1") => (200, json!({ "consumers": [{ "id": "888RollFakeCon1AAA", "key": main, "name": "web" }] })),
            ("GET", "0xIRollFakeApp1/888RollFakeCon1/staged") => (200, json!({ "stagedCredentials": sf.staged.iter().map(|s| entry(s, true)).collect::<Vec<_>>() })),
            ("POST", "0xIRollFakeApp1/888RollFakeCon1/staged") => {
                if sf.staged.iter().any(|s| s.2) {
                    return (400, json!([{ "errorCode": "INVALID_STATE", "message": "rotate or delete the staged credentials first" }]));
                }
                sf.made += 1;
                let n = sf.made;
                sf.staged = vec![(format!("0ugRollFake{n:04}"), format!("FAKESFKEY{n}"), true)];
                (201, json!({ "stagedCredentials": [entry(&sf.staged[0], true)] }))
            }
            (m, r) => {
                let Some(id) = r.strip_prefix("0xIRollFakeApp1/888RollFakeCon1/staged/") else { return (404, Value::Null) };
                let Some(i) = sf.staged.iter().position(|s| s.0 == id && s.2) else { return (404, Value::Null) };
                match m {
                    "PATCH" if body == json!({ "command": "rotate" }) => {
                        sf.staged[i].2 = false;
                        sf.main = sf.staged[i].1.clone();
                        (200, entry(&sf.staged[i], false))
                    }
                    "DELETE" => {
                        sf.staged.remove(i);
                        (204, Value::Null)
                    }
                    _ => (400, Value::Null),
                }
            }
        }
    }

    fn answer(&self, method: &str, url: &str, headers: &[(&str, &Secret)], body: Option<(&str, &Secret)>) -> Option<(u16, Value)> {
        use std::sync::atomic::Ordering::Relaxed;
        let header = |name: &str| headers.iter().find(|(k, _)| *k == name).map(|(_, v)| v.expose().to_string()).unwrap_or_default();
        if let Some(rest) = url.strip_prefix(SALESFORCE) {
            let body = body.map(|(t, b)| if t == "application/json" { serde_json::from_str(b.expose()).unwrap() } else { form_json(b.expose()) }).unwrap_or(Value::Null);
            return Some(self.salesforce(method, rest, &header("authorization"), body));
        }
        if let Some(rest) = url.strip_prefix(JENKINS) {
            return Some(self.jenkins(method, rest, &header("authorization"), &header("jenkins-crumb"), body.map(|(_, b)| form_json(b.expose())).unwrap_or(Value::Null)));
        }
        if let Some(rest) = url.strip_prefix(PRISMA) {
            return Some(self.prisma(method, rest, &header("x-redlock-auth"), body.map(|(_, b)| serde_json::from_str(b.expose()).unwrap()).unwrap_or(Value::Null)));
        }
        if let Some(rest) = url.strip_prefix(PADDLE) {
            return Some(self.paddle(method, rest, &header("authorization"), body.map(|(_, b)| serde_json::from_str(b.expose()).unwrap()).unwrap_or(Value::Null)));
        }
        if url == COGNITO {
            return Some(self.cognito(method, headers, body));
        }
        let (vendor, rest, authorized) = if let Some(rest) = url.strip_prefix(GITLAB_TOKENS) {
            self.gitlab_admins.lock().unwrap().push(header("private-token"));
            ("gitlab", rest, ["fake-gitlab-admin", "fake-gitlab-admin-2"].contains(&header("private-token").as_str()))
        } else if let Some(rest) = url.strip_prefix(OPENAI_ACCOUNTS) {
            ("openai", rest, header("authorization") == "Bearer fake-openai-admin")
        } else if let Some(rest) = url.strip_prefix(CLOUDFLARE_TOKENS) {
            ("cloudflare", rest, header("authorization") == "Bearer fake-cf-admin")
        } else if let Some(rest) = url.strip_prefix(DATABRICKS_TOKENS) {
            ("databricks", rest, header("authorization") == "Bearer fake-dbx-admin")
        } else if let Some(rest) = url.strip_prefix(SONAR_TOKENS).or_else(|| url.strip_prefix(SONARCLOUD_TOKENS)) {
            ("sonarqube", rest, header("authorization") == basic("fake-sonar-admin:"))
        } else if let Some(rest) = url.strip_prefix(CONFLUENT_KEYS) {
            use base64::Engine;
            ("confluent", rest, header("authorization") == format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("FAKECONFLUENTADMIN:fake-confluent-admin")))
        } else {
            let rest = url.strip_prefix(DATADOG_API)?;
            ("datadog", rest, header("dd-api-key") == "fake-dd-api" && header("dd-application-key") == "fake-dd-app")
        };
        if !authorized || self.refuse.load(Relaxed) {
            return Some((if vendor == "datadog" { 403 } else { 401 }, json!({ "message": "401 Unauthorized" })));
        }
        let body: Value = body.map(|(t, b)| match t {
            "application/x-www-form-urlencoded" => form_json(b.expose()),
            t => {
                assert_eq!(t, "application/json");
                serde_json::from_str(b.expose()).unwrap()
            }
        }).unwrap_or(Value::Null);
        let mut live = self.live.lock().unwrap();
        let made = || {
            let n = self.made.fetch_add(1, Relaxed) + 1;
            self.bodies.lock().unwrap().push(body.clone());
            n
        };
        Some(match (vendor, method, rest) {
            // Registering checks the credential, read only.
            ("gitlab", "GET", "?per_page=1") | ("openai", "GET", "?limit=1") => (200, json!([])),
            ("datadog", "GET", "api_keys?page%5Bsize%5D=1" | "current_user/application_keys?page%5Bsize%5D=1") | ("confluent", "GET", "?spec.owner=sa-rollfake&page_size=1") => (200, json!({ "data": [] })),
            ("databricks", "GET", "list") => (200, json!({ "token_infos": [] })),
            ("sonarqube", "GET", "search") => (200, json!({ "login": "roll-bot", "userTokens": [] })),
            ("sonarqube", "POST", "generate") => {
                let name = body["name"].as_str().unwrap().to_string();
                if live.contains(&name) {
                    return Some((400, json!({ "errors": [{ "msg": "A user token with this name already exists" }] })));
                }
                let n = made();
                live.push(name.clone());
                (200, json!({ "login": "roll-bot", "name": name, "token": format!("squ_fakesonar{n}"), "type": body["type"], "projectKey": body["projectKey"] }))
            }
            ("sonarqube", "POST", "revoke") => {
                let name = body["name"].as_str().unwrap().to_string();
                let found = live.contains(&name);
                live.retain(|k| *k != name);
                (if found { 204 } else { 404 }, Value::Null)
            }
            // The template, read at registration and before each new token.
            ("cloudflare", "GET", "/tmplrollfake") => {
                (200, json!({ "success": true, "errors": [], "result": { "id": "tmplrollfake", "name": "template", "status": "disabled", "policies": cloudflare_policies(true), "condition": { "request.ip": { "in": ["192.0.2.0/24"] } } } }))
            }
            ("cloudflare", "POST", "") => {
                assert_eq!((&body["policies"], &body["condition"]["request.ip"]["in"][0]), (&cloudflare_policies(false), &json!("192.0.2.0/24")), "the template's policies and condition: {body}");
                let n = made();
                live.push(format!("cftokfake{n}"));
                (200, json!({ "success": true, "errors": [], "result": { "id": format!("cftokfake{n}"), "name": body["name"], "status": "active", "value": format!("fake-cf-token-{n}") } }))
            }
            ("databricks", "POST", "create") => {
                assert_eq!(body["lifetime_seconds"], 30 * 86_400, "{body}");
                let n = made();
                live.push(format!("dbxtokfake{n}"));
                (200, json!({ "token_value": format!("fake-dbx-token-{n}"), "token_info": { "token_id": format!("dbxtokfake{n}"), "comment": body["comment"] } }))
            }
            ("databricks", "POST", "delete") => {
                let id = body["token_id"].as_str().unwrap().to_string();
                let found = live.contains(&id);
                live.retain(|k| *k != id);
                if found { (200, json!({})) } else { (404, json!({ "error_code": "RESOURCE_DOES_NOT_EXIST" })) }
            }
            ("confluent", "POST", "") => {
                assert_eq!((&body["spec"]["owner"], &body["spec"]["resource"]), (&json!({ "id": "sa-rollfake" }), &json!({ "id": "lkc-rollfake", "environment": "env-rollfake" })), "{body}");
                let n = made();
                live.push(format!("CONFLUENTFAKE{n}"));
                (202, json!({ "api_version": "iam/v2", "kind": "ApiKey", "id": format!("CONFLUENTFAKE{n}"), "spec": { "secret": format!("fake-confluent-secret-{n}"), "display_name": body["spec"]["display_name"] } }))
            }
            ("gitlab", "POST", "") => {
                assert!(body["expires_at"].as_str().is_some_and(|d| d.len() == 10) && body["scopes"] == json!(["read_api"]), "{body}");
                let n = made();
                live.push(format!("{n}"));
                (201, json!({ "id": n, "name": body["name"], "token": format!("fake-gitlab-token-{n}"), "active": true }))
            }
            ("openai", "POST", "") => {
                let n = made();
                let id = format!("svc_acct_fake{n}");
                live.push(id.clone());
                (200, json!({ "object": "organization.project.service_account", "id": id, "name": body["name"], "role": "member", "api_key": { "object": "organization.project.service_account.api_key", "value": format!("fake-openai-key-{n}"), "id": format!("key_fake{n}") } }))
            }
            ("datadog", "POST", "api_keys" | "current_user/application_keys") => {
                let kind = if rest == "api_keys" { "api_keys" } else { "application_keys" };
                assert_eq!(body["data"]["type"], kind, "{body}");
                let n = made();
                let id = format!("00000000-0000-0000-0000-{n:012}");
                live.push(id.clone());
                (201, json!({ "data": { "type": kind, "id": id, "attributes": { "name": body["data"]["attributes"]["name"], "key": format!("fake-dd-{kind}-{n}") } } }))
            }
            (_, "DELETE", r) => {
                let id = r.trim_start_matches('/').rsplit('/').next().unwrap().to_string();
                let found = live.contains(&id);
                live.retain(|k| *k != id);
                (if found { 204 } else { 404 }, Value::Null)
            }
            _ => (404, json!({ "message": "404 Not Found" })),
        })
    }
}

/// Fixture credentials for validity checks, built from pieces (push protection scans this repo):
/// obviously roll's, still each detector's shape. `live` ones work, the rest are refused.
struct Creds {
    github_live: String,
    github_dead: String,
    github_moved: String,
    aws_id: String,
    aws_secret: String,
    stripe: String,
    slack: String,
    openai: String,
    anthropic: String,
}

fn creds() -> Creds {
    let tail = "0123456789abcdef";
    Creds {
        github_live: ["ghp_", "RollFixtureLiveToken", tail].concat(),
        github_dead: ["ghp_", "RollFixtureDeadToken", tail].concat(),
        github_moved: ["ghp_", "RollFixtureRedirects", tail].concat(),
        aws_id: ["AKIA", "ROLLFIXTURE", "23456"].concat(),
        aws_secret: ["rollFixture", "SecretKey", "0123456789", "abcdefghij"].concat(),
        stripe: ["sk_", "live_", "RollFixtureLive", tail].concat(),
        slack: ["xoxb-", "1234567890-", "RollFixtureLive"].concat(),
        openai: ["sk-", "proj-", "RollFixtureLive", tail, "gh"].concat(),
        anthropic: ["sk-", "ant-", "RollFixtureLive", tail, "gh"].concat(),
    }
}

/// The providers validity checks ask, answering as each API does: every request kept (URL and
/// header names) to show nothing but the credential went.
#[derive(Default)]
struct FakeProviders(Mutex<Vec<(String, Vec<String>)>>);

impl FakeProviders {
    fn answer(&self, method: &str, url: &str, headers: &[(&str, &Secret)]) -> Option<(u16, Value)> {
        let c = creds();
        let header = |n: &str| headers.iter().find(|(h, _)| *h == n).map(|(_, v)| v.expose().to_string()).unwrap_or_default();
        let bearer = |t: &str| header("authorization") == format!("Bearer {t}");
        let (status, answer) = match (method, url) {
            ("POST", "https://sts.amazonaws.com/") => {
                let a = header("authorization");
                if a.starts_with(&format!("AWS4-HMAC-SHA256 Credential={}/", c.aws_id)) && a.contains("SignedHeaders=content-type;host;x-amz-date, Signature=") && !header("x-amz-date").is_empty() {
                    (200, Value::String("<GetCallerIdentityResponse><GetCallerIdentityResult><Arn>arn:aws:iam::123456789012:user/ci</Arn><Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>".into()))
                } else {
                    (403, Value::String("<ErrorResponse><Error><Code>InvalidClientTokenId</Code></Error></ErrorResponse>".into()))
                }
            }
            ("GET", "https://api.github.com/user") if bearer(&c.github_live) => (200, json!({ "login": "roll-fixture", "id": 1 })),
            ("GET", "https://api.github.com/user") if bearer(&c.github_moved) => (302, json!({ "location": "https://github.example/elsewhere" })),
            ("GET", "https://api.github.com/user") => (401, json!({ "message": "Bad credentials" })),
            ("GET", "https://api.stripe.com/v1/balance") if bearer(&c.stripe) => (200, json!({ "object": "balance" })),
            ("POST", "https://slack.com/api/auth.test") if bearer(&c.slack) => (200, json!({ "ok": true, "team_id": "T0ROLLFIX" })),
            ("POST", "https://slack.com/api/auth.test") => (200, json!({ "ok": false, "error": "invalid_auth" })),
            ("GET", "https://api.openai.com/v1/models") if bearer(&c.openai) => (200, json!({ "data": [] })),
            ("GET", "https://api.anthropic.com/v1/models") if header("x-api-key") == c.anthropic && header("anthropic-version") == "2023-06-01" => (200, json!({ "data": [] })),
            ("GET", "https://api.stripe.com/v1/balance" | "https://api.openai.com/v1/models" | "https://api.anthropic.com/v1/models") => (401, json!({ "error": "unauthorized" })),
            _ => return None,
        };
        self.0.lock().unwrap().push((url.to_string(), headers.iter().map(|(h, _)| h.to_string()).collect()));
        Some((status, answer))
    }
}

/// STS as an AWS identity's login meets it: who signed (`None`: the signature doesn't match), and
/// what was sent to it.
#[derive(Default)]
struct FakeStsLogin {
    caller: Option<String>,
    calls: Vec<StsSent>,
}

/// A request roll sent STS: the host, the headers and the body.
type StsSent = (String, Vec<(String, String)>, String);

/// A fake Snowflake user: its two key slots (base64 SPKI DER), password, default role, granted
/// roles and days to expiry.
#[derive(Clone, Default, Debug)]
struct SnowflakeUser {
    keys: [Option<String>; 2],
    password: Option<String>,
    default_role: Option<String>,
    roles: Vec<String>,
    days: Option<i64>,
}

/// Snowflake's SQL API for the account `myorg-acct`: the admin key it trusts (fingerprint, PKCS#1
/// DER), its users and roles, every statement it ran, one answer still running, and a flag that
/// refuses role grants.
#[derive(Default)]
struct FakeSnowflake {
    admin: Mutex<Option<(String, Vec<u8>)>>,
    users: Mutex<BTreeMap<String, SnowflakeUser>>,
    roles: Mutex<Vec<String>>,
    statements: Mutex<Vec<String>>,
    running: Mutex<Option<Value>>,
    fail_grants: std::sync::atomic::AtomicBool,
}

/// A public key as Snowflake keeps it (base64 SPKI DER), and its fingerprint.
fn snowflake_public(key: &rsa::RsaPrivateKey) -> (String, String) {
    use base64::Engine;
    use rsa::pkcs8::EncodePublicKey;
    use roll_crypto::sha2::Digest;
    let der = key.to_public_key().to_public_key_der().unwrap();
    let b64 = base64::engine::general_purpose::STANDARD;
    (b64.encode(der.as_bytes()), format!("SHA256:{}", b64.encode(roll_crypto::sha2::Sha256::digest(der.as_bytes()))))
}

impl FakeSnowflake {
    fn trust(&self, key: &rsa::RsaPrivateKey) {
        use rsa::pkcs1::EncodeRsaPublicKey;
        *self.admin.lock().unwrap() = Some((snowflake_public(key).1, key.to_public_key().to_pkcs1_der().unwrap().as_bytes().to_vec()));
    }

    /// The bearer is a key-pair JWT for ROLL_ADMIN, signed by the key it trusts.
    fn signed_in(&self, headers: &[(&str, &str)]) -> bool {
        use base64::Engine;
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let header = |k: &str| headers.iter().find(|(h, _)| h.eq_ignore_ascii_case(k)).map(|(_, v)| *v);
        let Some((fp, pkcs1)) = self.admin.lock().unwrap().clone() else { return false };
        let Some(jwt) = header("authorization").and_then(|a| a.strip_prefix("Bearer ")) else { return false };
        let parts: Vec<&str> = jwt.split('.').collect();
        if header("x-snowflake-authorization-token-type") != Some("KEYPAIR_JWT") || parts.len() != 3 {
            return false;
        }
        let claims: Value = serde_json::from_slice(&b64.decode(parts[1]).unwrap_or_default()).unwrap_or_default();
        let sig = b64.decode(parts[2]).unwrap_or_default();
        let signed = roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, pkcs1).verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).is_ok();
        signed && claims["iss"] == format!("MYORG-ACCT.ROLL_ADMIN.{fp}") && claims["sub"] == "MYORG-ACCT.ROLL_ADMIN"
    }

    fn statement(&self, s: &str) -> Result<(Vec<&'static str>, Vec<Vec<String>>), String> {
        let re = |p: &str| regex::Regex::new(&format!("^{p}$")).unwrap();
        let mut users = self.users.lock().unwrap();
        let none = || "SQL compilation error: User does not exist or not authorized.".to_string();
        if let Some(c) = re(r#"DESCRIBE USER "(\w+)""#).captures(s) {
            let u = users.get(&c[1]).ok_or_else(none)?;
            let fp = |k: &Option<String>| k.clone().map_or("null".to_string(), |k| format!("SHA256:{}", k.len()));
            return Ok((vec!["property", "value"], vec![vec!["RSA_PUBLIC_KEY_FP".into(), fp(&u.keys[0])], vec!["RSA_PUBLIC_KEY_2_FP".into(), fp(&u.keys[1])]]));
        }
        if let Some(c) = re(r"SHOW ROLES LIKE '(\w+)'").captures(s) {
            return Ok((vec!["created_on", "name"], self.roles.lock().unwrap().iter().filter(|r| **r == c[1]).map(|r| vec!["2026-01-01".into(), r.clone()]).collect()));
        }
        if let Some(c) = re(r#"ALTER USER "(\w+)" SET (RSA_PUBLIC_KEY(?:_2)?) = '([A-Za-z0-9+/=]+)'"#).captures(s) {
            users.get_mut(&c[1]).ok_or_else(none)?.keys[usize::from(&c[2] != "RSA_PUBLIC_KEY")] = Some(c[3].to_string());
        } else if let Some(c) = re(r#"ALTER USER "(\w+)" UNSET (RSA_PUBLIC_KEY(?:_2)?)"#).captures(s) {
            users.get_mut(&c[1]).ok_or_else(none)?.keys[usize::from(&c[2] != "RSA_PUBLIC_KEY")] = None;
        } else if let Some(c) = re(r#"ALTER USER "(\w+)" SET PASSWORD = '([^'\\]+)' MUST_CHANGE_PASSWORD = FALSE"#).captures(s) {
            users.get_mut(&c[1]).ok_or_else(none)?.password = Some(c[2].to_string());
        } else if let Some(c) = re(r#"ALTER USER "(\w+)" SET DAYS_TO_EXPIRY = (\d+)"#).captures(s) {
            users.get_mut(&c[1]).ok_or_else(none)?.days = c[2].parse().ok();
        } else if let Some(c) = re(r#"CREATE USER "(ROLL_\w+)" TYPE = SERVICE RSA_PUBLIC_KEY = '([A-Za-z0-9+/=]+)' DEFAULT_ROLE = "(\w+)" DAYS_TO_EXPIRY = (\d+) COMMENT = '([^'\\]*)'"#).captures(s) {
            users.insert(c[1].to_string(), SnowflakeUser { keys: [Some(c[2].to_string()), None], default_role: Some(c[3].to_string()), days: c[4].parse().ok(), ..Default::default() });
        } else if let Some(c) = re(r#"GRANT ROLE "(\w+)" TO USER "(\w+)""#).captures(s) {
            if self.fail_grants.load(std::sync::atomic::Ordering::Relaxed) || !self.roles.lock().unwrap().iter().any(|r| *r == c[1]) {
                return Err("SQL access control error: Insufficient privileges to operate on role.".into());
            }
            users.get_mut(&c[2]).ok_or_else(none)?.roles.push(c[1].to_string());
        } else if let Some(c) = re(r#"DROP USER IF EXISTS "(\w+)""#).captures(s) {
            users.remove(&c[1]);
        } else {
            return Err(format!("SQL compilation error: syntax error in {s}"));
        }
        Ok((vec!["status"], vec![vec!["Statement executed successfully.".into()]]))
    }
}

/// SendGrid and Twilio: the key ids each has live, and how many were ever made.
#[derive(Default)]
struct Vendors {
    live: Vec<String>,
    made: u32,
}

/// A made-up account SID, written in pieces: secret scanners take the whole shape for a real one.
const TWILIO_SID: &str = concat!("AC", "0123456789abcdef", "0123456789abcdef");
const TWILIO_KEYS: &str = concat!("https://api.twilio.com/2010-04-01/Accounts/", "AC", "0123456789abcdef", "0123456789abcdef", "/Keys");

const ATLAS_GROUP: &str = "5f1d3c2b4a6e7f8091a2b3c4";
const ATLAS_CLIENT: &str = "mdb_sa_id_0123456789abcdef";

/// MongoDB Atlas's Admin API for one project, as its docs describe it: the service account's
/// secret, the access tokens it gave, its database users (as the API shows them, with the
/// password kept aside), every call (method and path) and every request body.
#[derive(Default)]
struct FakeAtlas {
    secret: Mutex<String>,
    tokens: Mutex<Vec<String>>,
    token_requests: std::sync::atomic::AtomicUsize,
    users: Mutex<BTreeMap<String, (Value, String)>>,
    calls: Mutex<Vec<String>>,
    bodies: Mutex<Vec<String>>,
}

impl FakeAtlas {
    fn password(&self, user: &str) -> Option<String> {
        self.users.lock().unwrap().get(user).map(|(_, pw)| pw.clone())
    }

    /// An ISO 8601 date in UTC (`2026-11-17T12:00:00Z`), as unix ms.
    fn date_ms(d: &Value) -> Option<i64> {
        let c = regex::Regex::new(r"^(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)Z$").unwrap().captures(d.as_str()?)?;
        let n = |i: usize| c[i].parse::<u16>().unwrap();
        let date = time::Date::from_calendar_date(i32::from(n(1)), time::Month::try_from(n(2) as u8).ok()?, n(3) as u8).ok()?;
        Some(date.with_hms(n(4) as u8, n(5) as u8, n(6) as u8).ok()?.assume_utc().unix_timestamp() * 1000)
    }

    /// A date Atlas takes for `deleteAfterDate`: in the future, within a week of the request.
    fn check_date(&self, d: &Value, now_ms: i64) -> bool {
        Self::date_ms(d).is_some_and(|ms| ms > now_ms && ms <= now_ms + 7 * 24 * 3_600_000)
    }

    fn answer(&self, method: &str, url: &str, headers: &[(&str, &str)], body: Option<(&str, &str)>) -> (u16, Value) {
        use base64::Engine;
        let header = |k: &str| headers.iter().find(|(h, _)| h.eq_ignore_ascii_case(k)).map(|(_, v)| *v);
        let path = url.strip_prefix("https://cloud.mongodb.com").unwrap();
        self.calls.lock().unwrap().push(format!("{method} {path}"));
        if path == "/api/oauth/token" {
            self.token_requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let basic = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{ATLAS_CLIENT}:{}", self.secret.lock().unwrap())));
            if method != "POST" || body != Some(("application/x-www-form-urlencoded", "grant_type=client_credentials")) || header("authorization") != Some(basic.as_str()) {
                return (401, json!({ "error": "invalid_client", "error_description": "Invalid client credentials" }));
            }
            let token = format!("eyJ.fake-{}", self.tokens.lock().unwrap().len());
            self.tokens.lock().unwrap().push(token.clone());
            return (200, json!({ "access_token": token, "expires_in": 3600, "token_type": "Bearer" }));
        }
        let bearer = header("authorization").and_then(|a| a.strip_prefix("Bearer ")).unwrap_or_default();
        if !self.tokens.lock().unwrap().iter().any(|t| t == bearer) {
            return (401, json!({ "error": 401, "errorCode": "NOT_AUTHORIZED", "reason": "Unauthorized" }));
        }
        let Some(rest) = path.strip_prefix(&format!("/api/atlas/v2/groups/{ATLAS_GROUP}")) else {
            return (404, json!({ "error": 404, "errorCode": "GROUP_NOT_FOUND", "detail": "No group with ID found." }));
        };
        // Each resource answers only its own versions (406 otherwise), and a body is that version.
        let version = match rest {
            r if r.starts_with("/clusters/") => "application/vnd.atlas.2024-08-05+json",
            r if r.starts_with("/flexClusters/") => "application/vnd.atlas.2024-11-13+json",
            _ => "application/vnd.atlas.2023-01-01+json",
        };
        if header("accept") != Some(version) || body.is_some_and(|(t, _)| t != version) {
            return (406, json!({ "error": 406, "errorCode": "INVALID_VERSION_DATE" }));
        }
        let body: Value = body.map(|(_, b)| serde_json::from_str(b).unwrap()).unwrap_or_default();
        if body.is_object() {
            self.bodies.lock().unwrap().push(body.to_string());
        }
        let now = code_sql::now_ms();
        let mut users = self.users.lock().unwrap();
        let shown = |u: &Value| {
            let mut u = u.clone();
            u["links"] = json!([{ "href": "https://cloud.mongodb.com/x", "rel": "self" }]);
            u
        };
        match (method, rest) {
            ("GET", "/databaseUsers?itemsPerPage=1") => (200, json!({ "results": users.values().take(1).map(|(u, _)| shown(u)).collect::<Vec<_>>(), "totalCount": users.len() })),
            ("GET", "/clusters/Cluster0") => (200, json!({ "name": "Cluster0", "connectionStrings": { "standard": "mongodb://x", "standardSrv": "mongodb+srv://cluster0.abcde.mongodb.net" } })),
            ("GET", "/flexClusters/Flex0") => (200, json!({ "name": "Flex0", "connectionStrings": { "standardSrv": "mongodb+srv://flex0.fghij.mongodb.net" } })),
            ("GET", r) if r.starts_with("/clusters/") => (404, json!({ "error": 404, "errorCode": "CLUSTER_NOT_FOUND" })),
            ("GET", r) if r.starts_with("/flexClusters/") => (404, json!({ "error": 404, "errorCode": "FLEX_CLUSTER_NOT_FOUND" })),
            ("POST", "/databaseUsers") => {
                let name = body["username"].as_str().unwrap_or_default().to_string();
                let roles_ok = body["roles"].as_array().is_some_and(|r| !r.is_empty() && r.iter().all(|r| r["roleName"].is_string() && r["databaseName"].is_string()));
                if body["groupId"] != ATLAS_GROUP || body["databaseName"] != "admin" || !roles_ok || !body["password"].is_string() || body.get("deleteAfterDate").is_some_and(|d| !self.check_date(d, now)) {
                    return (400, json!({ "error": 400, "errorCode": "INVALID_ATTRIBUTE" }));
                }
                if users.contains_key(&name) {
                    return (409, json!({ "error": 409, "errorCode": "USER_ALREADY_EXISTS" }));
                }
                let mut u = body.clone();
                let pw = u.as_object_mut().unwrap().remove("password").unwrap().as_str().unwrap().to_string();
                u.as_object_mut().unwrap().remove("groupId");
                users.insert(name, (u.clone(), pw));
                (201, shown(&u))
            }
            (m, r) => {
                let Some(name) = r.strip_prefix("/databaseUsers/admin/") else { return (404, json!({ "error": 404, "errorCode": "RESOURCE_NOT_FOUND" })) };
                let name = name.replace("%40", "@");
                let Some((user, pw)) = users.get(&name).cloned() else { return (404, json!({ "error": 404, "errorCode": "USERNAME_NOT_FOUND" })) };
                match m {
                    "GET" => (200, shown(&user)),
                    "DELETE" => {
                        users.remove(&name);
                        (204, Value::Null)
                    }
                    "PATCH" => {
                        // The whole user comes back as read, with what changed.
                        if body["groupId"] != ATLAS_GROUP || body["username"] != name.as_str() || body.get("links").is_some() || body["roles"] != user["roles"] || body.get("scopes") != user.get("scopes") || body.get("deleteAfterDate").is_some_and(|d| !self.check_date(d, now)) {
                            return (400, json!({ "error": 400, "errorCode": "INVALID_ATTRIBUTE" }));
                        }
                        let mut u = body.clone();
                        let pw = u.as_object_mut().unwrap().remove("password").and_then(|p| p.as_str().map(String::from)).unwrap_or(pw);
                        u.as_object_mut().unwrap().remove("groupId");
                        users.insert(name, (u.clone(), pw));
                        (200, shown(&u))
                    }
                    _ => (405, json!({ "error": 405 })),
                }
            }
        }
    }
}

impl roll_secrets::Deliver for Sent {
    /// A recorded GetCallerIdentityResponse for the caller set, or STS's refusal.
    fn sts(&self, host: &str, headers: &[(String, String)], body: &str, _: usize) -> roll_secrets::Result<(u16, Vec<u8>)> {
        let mut sts = self.8.lock().unwrap();
        sts.calls.push((host.to_string(), headers.to_vec(), body.to_string()));
        let Some(arn) = sts.caller.clone() else {
            return Ok((403, br#"<ErrorResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/"><Error><Type>Sender</Type><Code>SignatureDoesNotMatch</Code><Message>The request signature we calculated does not match the signature you provided.</Message></Error><RequestId>4c8f1fbc-0000-4000-8000-000000000000</RequestId></ErrorResponse>"#.to_vec()));
        };
        let account = arn.split(':').nth(4).unwrap();
        let answer = format!(r#"<GetCallerIdentityResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
  <GetCallerIdentityResult>
    <Arn>{arn}</Arn>
    <UserId>AROAEXAMPLEROLEID:session</UserId>
    <Account>{account}</Account>
  </GetCallerIdentityResult>
  <ResponseMetadata>
    <RequestId>01234567-89ab-cdef-0123-456789abcdef</RequestId>
  </ResponseMetadata>
</GetCallerIdentityResponse>"#);
        Ok((200, answer.into_bytes()))
    }
    fn check(&self, url: &str) -> roll_secrets::Result<()> {
        if url.starts_with("https://") { Ok(()) } else { Err(roll_secrets::Error::BadRequest("url is a public https:// URL".into())) }
    }
    fn post(&self, url: &str, _: &str, _: &Secret, body: &Value) -> roll_secrets::Result<()> {
        // A 429 with `Retry-After: 600`, as rolld reads one.
        if url.starts_with("https://busy.example/") {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
            return Err(roll_secrets::Error::Throttled("busy.example answered 429 Too Many Requests".into(), roll_secrets::sinks::retry_after("600", now).unwrap()));
        }
        self.0.lock().unwrap().push(body.clone());
        Ok(())
    }
    /// A SIEM's format: what it was sent with (the token as rolld would put it in a header).
    fn post_format(&self, url: &str, id: &str, secret: &Secret, format: &str, token: Option<&Secret>, body: &Value) -> roll_secrets::Result<()> {
        if format == "roll" {
            return self.post(url, id, secret, body);
        }
        self.0.lock().unwrap().push(json!({ "format": format, "token": token.map(|t| t.expose().to_string()), "events": body["events"] }));
        Ok(())
    }
    /// A Kubernetes API server at `KUBE` taking only the admin token (or its replacement): discovery; creating and
    /// deleting service accounts, roles and bindings (kept as `{"kube_obj": {"create": path,
    /// "body"}}` and `{"kube_obj": {"delete": path}}`; RoleBindings in `flaky` are forbidden); and
    /// TokenRequest for `ci/deployer` or an account it holds (each request kept, with the CA it
    /// trusted, as `{"kube": …}`).
    fn request_trusting(&self, ca: Option<&str>, method: &str, url: &str, headers: &[(&str, &Secret)], body: Option<(&str, &Secret)>, _: usize) -> roll_secrets::Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        let admin = headers.iter().any(|(h, v)| *h == "authorization" && ["Bearer fake-admin-token", "Bearer fake-admin-token-2"].contains(&v.expose()));
        let path = url.strip_prefix(KUBE).unwrap_or_default();
        let collection = ["/serviceaccounts", "/roles", "/rolebindings", "/clusterroles", "/clusterrolebindings"].iter().any(|c| path.ends_with(c));
        let live = kube_objects(&self.0.lock().unwrap());
        let account = path.strip_prefix("/api/v1/namespaces/").and_then(|p| p.strip_suffix("/token")).and_then(|p| p.split_once("/serviceaccounts/"));
        let (status, answer) = match (method, path) {
            _ if !admin => (401, json!({ "kind": "Status", "reason": "Unauthorized" })),
            ("GET", "/api") => (200, json!({ "kind": "APIVersions", "versions": ["v1"] })),
            ("POST", _) if collection => {
                let sent: Value = serde_json::from_str(body.unwrap().1.expose()).unwrap();
                let at = format!("{path}/{}", sent["metadata"]["name"].as_str().unwrap());
                if path.ends_with("/namespaces/flaky/rolebindings") {
                    (403, json!({ "kind": "Status", "reason": "Forbidden" }))
                } else if live.contains(&at) {
                    (409, json!({ "kind": "Status", "reason": "AlreadyExists" }))
                } else {
                    self.0.lock().unwrap().push(json!({ "kube_obj": { "create": at, "body": sent } }));
                    (201, sent)
                }
            }
            ("DELETE", _) if live.contains(path) => {
                self.0.lock().unwrap().push(json!({ "kube_obj": { "delete": path } }));
                (200, json!({ "kind": "Status", "status": "Success" }))
            }
            ("POST", _) if account.is_some_and(|(ns, sa)| (ns, sa) == ("ci", "deployer") || live.contains(&format!("/api/v1/namespaces/{ns}/serviceaccounts/{sa}"))) => {
                let sent: Value = serde_json::from_str(body.unwrap().1.expose()).unwrap();
                let mut kept = self.0.lock().unwrap();
                kept.push(json!({ "kube": { "ca": ca, "request": sent } }));
                let n = kept.iter().filter(|b| b.get("kube").is_some()).count();
                let t = time::OffsetDateTime::now_utc() + time::Duration::seconds(sent["spec"]["expirationSeconds"].as_i64().unwrap());
                let expires = format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", t.year(), t.month() as u8, t.day(), t.hour(), t.minute(), t.second());
                (201, json!({ "kind": "TokenRequest", "spec": sent["spec"], "status": { "token": format!("fake-sa-token-{n}"), "expirationTimestamp": expires } }))
            }
            _ => (404, json!({ "kind": "Status", "reason": "NotFound" })),
        };
        Ok((status, answer.to_string().into_bytes().into()))
    }
    fn get(&self, url: &str, _: usize) -> roll_secrets::Result<Vec<u8>> {
        let doc = match url.strip_prefix(ISSUER) {
            Some("/.well-known/openid-configuration") => json!({ "issuer": ISSUER, "jwks_uri": format!("{ISSUER}/keys") }),
            Some("/keys") => self.1.lock().unwrap().clone().unwrap_or(json!({ "keys": [] })),
            _ => return Err(roll_secrets::Error::Link(format!("{url}: 404"))),
        };
        Ok(doc.to_string().into_bytes())
    }
    /// A roll bucket's objects.
    fn put_object(&self, bucket: &str, key: &str, body: &Value) -> roll_secrets::Result<()> {
        self.4.lock().unwrap().insert((bucket.into(), key.into()), body.clone());
        Ok(())
    }
    fn get_object(&self, bucket: &str, key: &str, _: usize) -> roll_secrets::Result<Value> {
        self.4.lock().unwrap().get(&(bucket.into(), key.into())).cloned().ok_or_else(|| roll_secrets::Error::Link("404".into()))
    }
    fn list_objects(&self, bucket: &str, prefix: &str) -> roll_secrets::Result<Vec<String>> {
        Ok(self.4.lock().unwrap().keys().filter(|(b, k)| b == bucket && k.starts_with(prefix)).map(|(_, k)| k.clone()).collect())
    }
    fn delete_object(&self, bucket: &str, key: &str) -> roll_secrets::Result<()> {
        self.4.lock().unwrap().remove(&(bucket.into(), key.into()));
        Ok(())
    }
    /// A rotator outside roll: each issue is a new vendor key.
    fn call(&self, url: &str, _: &str, secret: &Secret, body: &Value, _: usize) -> roll_secrets::Result<zeroize::Zeroizing<Vec<u8>>> {
        *self.3.lock().unwrap() = Some((url.to_string(), secret.expose().to_string()));
        if self.2.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(roll_secrets::Error::Link("rotator.example: connection refused".into()));
        }
        let mut sent = self.0.lock().unwrap();
        sent.push(body.clone());
        // One that tests what it issued, and refuses it.
        if body["action"] == "test" && url.contains("refuse-tests") {
            return Err(roll_secrets::Error::Link("rotator.example answered 422".into()));
        }
        let n = sent.iter().filter(|b| b["action"] == "issue").count();
        let answer = if body["action"] == "issue" { json!({ "value": format!("vendor-key-{n}"), "handle": n }) } else { json!({}) };
        Ok(answer.to_string().into_bytes().into())
    }
    /// SendGrid's and Twilio's key APIs, matched on the URL, each taking only its credential;
    /// Snowflake's SQL API ([`Sent::snowflake`]) and MongoDB Atlas's Admin API ([`FakeAtlas`]) apart.
    fn request(&self, method: &str, url: &str, headers: &[(&str, &Secret)], body: Option<(&str, &Secret)>, _: usize) -> roll_secrets::Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        if let Some((status, v)) = self.10.answer(method, url, headers, body) {
            return Ok((status, if v.is_null() { Vec::new() } else { v.to_string().into_bytes() }.into()));
        }
        if let Some((status, answer)) = self.9.answer(method, url, headers) {
            let bytes = match answer {
                Value::String(xml) => xml.into_bytes(),
                v => v.to_string().into_bytes(),
            };
            return Ok((status, bytes.into()));
        }
        if url.starts_with("https://cloud.mongodb.com/") {
            let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.expose())).collect();
            let (status, v) = self.7.answer(method, url, &headers, body.map(|(t, b)| (t, b.expose())));
            return Ok((status, if v.is_null() { Vec::new() } else { v.to_string().into_bytes() }.into()));
        }
        if url.starts_with("https://myorg-acct.snowflakecomputing.com") {
            return self.snowflake(method, url, headers, body);
        }
        use base64::Engine;
        let auth = headers.iter().find(|(h, _)| *h == "authorization").map(|(_, v)| v.expose().to_string()).unwrap_or_default();
        let twilio_auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{TWILIO_SID}:twilio-token")));
        let mut v = self.5.lock().unwrap();
        let (status, answer) = match (method, url) {
            ("POST", "https://api.sendgrid.com/v3/api_keys") if auth == "Bearer SG.admin" => {
                let sent: Value = serde_json::from_str(body.unwrap().1.expose()).unwrap();
                assert_eq!(sent["scopes"], json!(["mail.send"]));
                v.made += 1;
                let id = format!("sgk{}", v.made);
                v.live.push(id.clone());
                (201, json!({ "api_key": format!("SG.key-{}", v.made), "api_key_id": id, "name": sent["name"] }))
            }
            ("POST", u) if u == format!("{TWILIO_KEYS}.json") && auth == twilio_auth => {
                assert!(body.unwrap().1.expose().starts_with("FriendlyName=roll%20secrets%20production%20TWILIO_API_"));
                v.made += 1;
                let sid = format!("SK{}", v.made);
                v.live.push(sid.clone());
                (201, json!({ "sid": sid, "secret": format!("twilio-secret-{}", v.made) }))
            }
            // Registering checks the credential: SendGrid's scopes, Twilio's key list.
            ("GET", "https://api.sendgrid.com/v3/scopes") if auth == "Bearer SG.admin" => (200, json!({ "scopes": ["api_keys.create", "api_keys.delete", "mail.send"] })),
            ("GET", "https://api.sendgrid.com/v3/scopes") if auth == "Bearer SG.mail-only" => (200, json!({ "scopes": ["mail.send"] })),
            ("GET", u) if u == format!("{TWILIO_KEYS}.json?PageSize=1") && auth == twilio_auth => (200, json!({ "keys": [] })),
            ("DELETE", u) if (u.starts_with("https://api.sendgrid.com/v3/api_keys/") && auth == "Bearer SG.admin") || (u.starts_with(TWILIO_KEYS) && auth == twilio_auth) => {
                let id = u.rsplit('/').next().unwrap().trim_end_matches(".json").to_string();
                let found = v.live.contains(&id);
                v.live.retain(|k| *k != id);
                (if found { 204 } else { 404 }, json!(null))
            }
            _ => (401, json!({ "errors": [{ "message": "authorization required" }] })),
        };
        Ok((status, answer.to_string().into_bytes().into()))
    }
}

impl Sent {
    /// Snowflake's SQL API: one statement a request, as rolld's guarded client would send it.
    fn snowflake(&self, method: &str, url: &str, headers: &[(&str, &roll_secrets::Value)], body: Option<(&str, &roll_secrets::Value)>) -> roll_secrets::Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        let sf = &self.6;
        let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.expose())).collect();
        let headers = &headers[..];
        let body: Option<Value> = body.map(|(t, b)| {
            assert_eq!(t, "application/json");
            serde_json::from_str(b.expose()).unwrap()
        });
        let body = body.as_ref();
        let answer = |status: u16, v: Value| Ok((status, v.to_string().into_bytes().into()));
        let Some(path) = url.strip_prefix("https://myorg-acct.snowflakecomputing.com") else { return Err(roll_secrets::Error::Link(format!("{url}: connection refused"))) };
        if !sf.signed_in(headers) {
            return answer(401, json!({ "code": "390144", "message": "JWT token is invalid." }));
        }
        if method == "GET" {
            let done = sf.running.lock().unwrap().take().filter(|_| path == "/api/v2/statements/01-fake-handle");
            return done.map_or_else(|| answer(404, json!({ "code": "000709", "message": "Statement not found." })), |v| answer(200, v));
        }
        let body = body.unwrap();
        assert!(path == "/api/v2/statements" && body["role"] == "ROLL_ADMIN", "{path} {body}");
        let statement = body["statement"].as_str().unwrap().to_string();
        sf.statements.lock().unwrap().push(statement.clone());
        match sf.statement(&statement) {
            Ok((columns, rows)) => {
                let v = json!({ "code": "090001", "resultSetMetaData": { "rowType": columns.iter().map(|c| json!({ "name": c })).collect::<Vec<_>>() }, "data": rows });
                // A DESCRIBE is still running when first asked: its answer comes from the status URL.
                if statement.starts_with("DESCRIBE") {
                    *sf.running.lock().unwrap() = Some(v);
                    return answer(202, json!({ "code": "333334", "statementHandle": "01-fake-handle", "statementStatusUrl": "/api/v2/statements/01-fake-handle" }));
                }
                answer(200, v)
            }
            Err(message) => answer(422, json!({ "code": "002003", "sqlState": "02000", "message": message })),
        }
    }
}

const ISSUER: &str = "https://token.actions.githubusercontent.com";
const ISSUER_URL: &str = "https://roll.example/v1/secrets/oidc";
/// The objects the fake Kubernetes API holds: created and not deleted since, by path.
fn kube_objects(kept: &[Value]) -> std::collections::BTreeSet<String> {
    let mut live = std::collections::BTreeSet::new();
    for op in kept.iter().filter_map(|b| b.get("kube_obj")) {
        match (op["create"].as_str(), op["delete"].as_str()) {
            (Some(p), _) => live.insert(p.to_string()),
            (_, Some(p)) => live.remove(p),
            _ => false,
        };
    }
    live
}

const KUBE: &str = "https://kube.example";
const KUBE_CA: &str = "-----BEGIN CERTIFICATE-----\nfake-cluster-ca\n-----END CERTIFICATE-----";

/// GCP and Azure: they trust roll's token only for the pinned subject, and keep what they saw.
#[derive(Default)]
struct FakeClouds {
    pinned: Mutex<Option<String>>,
    seen: Mutex<Vec<String>>,
    /// Answer every exchange with an outage.
    down: std::sync::atomic::AtomicBool,
}

impl FakeClouds {
    fn trust(&self, jwt: &Secret, audience: &str) -> Result<u32, String> {
        use base64::Engine;
        let claims: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(jwt.expose().split('.').nth(1).unwrap()).unwrap()).unwrap();
        if self.down.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("503 Service Unavailable".into());
        }
        let mut seen = self.seen.lock().unwrap();
        seen.push(jwt.expose().to_string());
        if claims["aud"] != audience || self.pinned.lock().unwrap().as_deref().is_some_and(|p| claims["sub"] != p) {
            return Err("invalid_grant: the subject isn't trusted".into());
        }
        Ok(seen.len() as u32)
    }
}

impl roll_secrets::clouds::CloudTokens for FakeClouds {
    fn gcp(&self, audience: &str, _: &str, jwt: &Secret, lifetime: u32) -> Result<(Secret, i64), String> {
        let n = self.trust(jwt, audience)?;
        Ok((Secret::new(format!("ya29.{n}")), i64::from(lifetime) * 1000))
    }
    fn azure(&self, _: &str, _: &str, _: &str, jwt: &Secret) -> Result<(Secret, i64), String> {
        let n = self.trust(jwt, roll_secrets::clouds::AZURE_AUDIENCE)?;
        Ok((Secret::new(format!("eyJ0eXAi.{n}")), 3_600_000))
    }
}

/// A Postgres server outside roll: each role's current password and, for a dynamic login, its
/// group and `VALID UNTIL`; the flag refuses every change; the gateways calls went through.
#[derive(Default)]
struct Outside(std::sync::Mutex<BTreeMap<String, String>>, std::sync::atomic::AtomicBool, std::sync::Mutex<BTreeMap<String, (String, i64)>>, std::sync::atomic::AtomicBool, std::sync::atomic::AtomicBool, std::sync::Mutex<Vec<Option<String>>>);

impl Outside {
    /// The admin's password as the server has it.
    fn admin(&self) -> String {
        self.0.lock().unwrap().get("admin").cloned().unwrap_or_else(|| "hunter2".into())
    }
}

impl roll_secrets::outside::OutsideDb for Outside {
    fn check(&self, at: &roll_secrets::outside::Target<'_>, roles: &[String], _: Option<&str>) -> Result<(), String> {
        self.5.lock().unwrap().push(at.gateway.map(str::to_string));
        // With the flag set, the server can't be reached at all.
        if self.4.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("connection timed out".into());
        }
        if !at.url.contains(&format!("admin:{}@", self.admin())) {
            return Err("password authentication failed".into());
        }
        if at.url.contains("@db.example") && roles.iter().all(|r| r.starts_with("app_")) { Ok(()) } else { Err("there's no role that can log in".into()) }
    }
    fn set_password(&self, at: &roll_secrets::outside::Target<'_>, role: &str, password: &str) -> Result<(), String> {
        self.5.lock().unwrap().push(at.gateway.map(str::to_string));
        if self.1.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("connection refused".into());
        }
        self.0.lock().unwrap().insert(role.into(), password.into());
        Ok(())
    }
    fn create_login(&self, _: &roll_secrets::outside::Target<'_>, name: &str, password: &str, group: &str, until: i64) -> Result<(), String> {
        self.0.lock().unwrap().insert(name.into(), password.into());
        self.2.lock().unwrap().insert(name.into(), (group.into(), until));
        Ok(())
    }
    fn extend_login(&self, _: &roll_secrets::outside::Target<'_>, name: &str, until: i64) -> Result<(), String> {
        self.2.lock().unwrap().get_mut(name).ok_or("no such role")?.1 = until;
        Ok(())
    }
    fn drop_login(&self, _: &roll_secrets::outside::Target<'_>, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        self.2.lock().unwrap().remove(name);
        Ok(())
    }
    fn set_own_password(&self, at: &roll_secrets::outside::Target<'_>, password: &str) -> Result<(), String> {
        // The admin logs in with the password it has, which then changes; with the flag set, the
        // reply is lost after the change.
        if !at.url.contains(&format!(":{}@", self.admin())) {
            return Err("password authentication failed".into());
        }
        self.0.lock().unwrap().insert("admin".into(), password.into());
        if self.3.load(std::sync::atomic::Ordering::Relaxed) { Err("connection reset by peer".into()) } else { Ok(()) }
    }
}

/// GitHub for App 1's installation 7: the live tokens, each with the repositories and
/// permissions it was narrowed to.
#[derive(Default)]
struct FakeGitHub(std::sync::Mutex<BTreeMap<String, Narrowed>>);

/// A token's repositories and permissions.
type Narrowed = (Vec<String>, BTreeMap<String, String>);

impl roll_secrets::github_app::GitHubApps for FakeGitHub {
    fn token(&self, _: &str, app_id: u64, key: &roll_secrets::Value, installation: u64, repositories: &[String], permissions: &BTreeMap<String, String>) -> Result<(roll_secrets::Value, i64), String> {
        if app_id != 1 || installation != 7 || !key.expose().contains("BEGIN RSA PRIVATE KEY") {
            return Err("404 Not Found: Integration not found".into());
        }
        let mut live = self.0.lock().unwrap();
        let token = format!("ghs_{}", live.len() + 100);
        live.insert(token.clone(), (repositories.to_vec(), permissions.clone()));
        Ok((roll_secrets::Value::new(token), 4_102_444_800_000))
    }
    fn revoke(&self, _: &str, token: &roll_secrets::Value) -> Result<(), String> {
        self.0.lock().unwrap().remove(token.expose());
        Ok(())
    }
    fn check(&self, api_base: &str) -> Result<(), String> {
        if api_base.starts_with("https://") { Ok(()) } else { Err("api_base is an https:// URL".into()) }
    }
}

/// A fake directory's entry: its password, groups and description.
type Entry = (String, Vec<String>, String);

/// An LDAP directory outside roll: its entries (DN → password, groups, description), the binds it
/// proved, and a flag that fails a new user's group membership after making the user.
#[derive(Default)]
struct FakeDirectory {
    entries: Mutex<BTreeMap<String, Entry>>,
    binds: std::sync::atomic::AtomicUsize,
    fail_groups: std::sync::atomic::AtomicBool,
}

impl FakeDirectory {
    fn bound(&self, b: &roll_secrets::directories::Bind<'_>) -> Result<(), String> {
        if b.url != "ldaps://ldap.example:636" || !["fake-bind-pw", "fake-bind-pw-2"].contains(&b.bind_password) {
            return Err("invalid credentials (49)".into());
        }
        Ok(())
    }
    fn password(&self, dn: &str) -> Option<String> {
        self.entries.lock().unwrap().get(dn).map(|e| e.0.clone())
    }
}

impl roll_secrets::directories::Directory for FakeDirectory {
    fn check(&self, b: &roll_secrets::directories::Bind<'_>, accounts: &[String], groups: &[String], base: Option<&str>) -> Result<(), String> {
        self.binds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.bound(b)?;
        let entries = self.entries.lock().unwrap();
        match accounts.iter().chain(groups).map(String::as_str).chain(base).find(|dn| !entries.contains_key(*dn)) {
            Some(dn) => Err(format!("no such object: {dn}")),
            None => Ok(()),
        }
    }
    fn set_password(&self, b: &roll_secrets::directories::Bind<'_>, dn: &str, password: &str) -> Result<(), String> {
        self.bound(b)?;
        self.entries.lock().unwrap().get_mut(dn).ok_or("no such object")?.0 = password.into();
        Ok(())
    }
    fn create_user(&self, b: &roll_secrets::directories::Bind<'_>, dn: &str, password: &str, groups: &[String], description: &str, _: i64) -> Result<(), String> {
        self.bound(b)?;
        self.entries.lock().unwrap().insert(dn.into(), (password.into(), vec![], description.into()));
        if self.fail_groups.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("insufficient access to the group (50)".into());
        }
        self.entries.lock().unwrap().get_mut(dn).unwrap().1 = groups.to_vec();
        Ok(())
    }
    fn extend_user(&self, _: &roll_secrets::directories::Bind<'_>, _: &str, _: i64) -> Result<(), String> {
        Ok(())
    }
    fn delete_user(&self, b: &roll_secrets::directories::Bind<'_>, dn: &str, _: &[String]) -> Result<(), String> {
        self.bound(b)?;
        self.entries.lock().unwrap().remove(dn);
        Ok(())
    }
    fn account_names(&self, b: &roll_secrets::directories::Bind<'_>, dns: &[String]) -> Result<Vec<roll_secrets::directories::AccountNames>, String> {
        self.bound(b)?;
        Ok(dns.iter().map(|dn| roll_secrets::directories::AccountNames { account_name: dn[3..dn.find(',').unwrap()].into(), upn: format!("{}@corp.example", &dn[3..dn.find(',').unwrap()]) }).collect())
    }
}

/// An ES256 key of the fake issuer, its JWKS, and tokens it signs.
struct Issuer(roll_crypto::ring::signature::EcdsaKeyPair);

impl Issuer {
    fn new() -> Issuer {
        use roll_crypto::ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
        let rng = roll_crypto::ring::rand::SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        Issuer(EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng).unwrap())
    }
    fn jwks(&self) -> Value {
        use roll_crypto::ring::signature::KeyPair;
        let p = self.0.public_key().as_ref();
        json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "k1", "use": "sig", "x": b64(&p[1..33]), "y": b64(&p[33..65]) }] })
    }
    fn sign(&self, claims: Value) -> String {
        let signed = format!("{}.{}", b64(json!({ "alg": "ES256", "kid": "k1", "typ": "JWT" }).to_string().as_bytes()), b64(claims.to_string().as_bytes()));
        let sig = self.0.sign(&roll_crypto::ring::rand::SystemRandom::new(), signed.as_bytes()).unwrap();
        format!("{signed}.{}", b64(sig.as_ref()))
    }
}

fn b64(b: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

/// People's accounts: `ada` until disabled, and `root`, an admin until demoted or disabled.
#[derive(Default)]
struct People {
    disabled: std::sync::Mutex<bool>,
    root_demoted: std::sync::Mutex<bool>,
    root_disabled: std::sync::Mutex<bool>,
}

impl roll_secrets::People for People {
    fn person(&self, user: &str) -> Result<Option<roll_secrets::Person>, String> {
        Ok(match user {
            "usr_ada" if !*self.disabled.lock().unwrap() => Some(roll_secrets::Person { admin: false, code_owner: Some("ada".into()) }),
            // Members of ada's projects (docs/members.md).
            "usr_bob" | "usr_vic" | "usr_cat" | "usr_lead" | "usr_former" => Some(roll_secrets::Person { admin: false, code_owner: None }),
            "usr_root" if !*self.root_disabled.lock().unwrap() => Some(roll_secrets::Person { admin: !*self.root_demoted.lock().unwrap(), code_owner: None }),
            _ => None,
        })
    }

    fn admins(&self) -> Result<Option<usize>, String> {
        Ok(Some(usize::from(!*self.root_disabled.lock().unwrap() && !*self.root_demoted.lock().unwrap())))
    }
}

/// People's addresses, as roll accounts answers the workspace: `<handle>@example.com`.
impl roll_workspace::People for People {
    fn person(&self, user: &str) -> Option<roll_workspace::Person> {
        let p = roll_secrets::People::person(self, user).ok().flatten()?;
        let handle = user.strip_prefix("usr_")?;
        Some(roll_workspace::Person { handle: handle.into(), email: Some(format!("{handle}@example.com")), admin: p.admin })
    }
}

/// As rolld answers: an admin's canvas stands for anything, a person's for their own repos.
impl roll_workspace::Owners for People {
    fn trusts(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        match roll_secrets::People::person(self, user) {
            Ok(Some(p)) => p.admin || (kind == roll_workspace::Kind::Repo && r#ref.starts_with(&format!("{}/", p.code_owner.unwrap_or_default()))),
            _ => false,
        }
    }
    fn owns(&self, user: &str, kind: roll_workspace::Kind, r#ref: &str) -> bool {
        match roll_secrets::People::person(self, user) {
            Ok(Some(p)) => kind == roll_workspace::Kind::Repo && r#ref.starts_with(&format!("{}/", p.code_owner.unwrap_or_default())),
            _ => false,
        }
    }
}

/// A customer's KMS: its key policy pins one project (or, unpinned, takes any), and it stops
/// decrypting once revoked.
#[derive(Default)]
struct FakeKms {
    revoked: Mutex<bool>,
    pinned: Mutex<Option<String>>,
    /// The probe of a key's policy (`prj_probe_…`) not answered: a throttle, a timeout.
    probe_down: Mutex<bool>,
}

impl roll_secrets::kms::ProjectKms for FakeKms {
    fn encrypt(&self, key: &str, project: &str, plain: &[u8]) -> Result<Vec<u8>, String> {
        if *self.probe_down.lock().unwrap() && project.starts_with("prj_probe_") {
            return Err("ThrottlingException".into());
        }
        if self.pinned.lock().unwrap().as_deref().is_some_and(|p| p != project) {
            return Err("AccessDeniedException".into());
        }
        Ok([format!("{key}|{project}|").as_bytes(), plain].concat())
    }
    fn decrypt(&self, key: &str, project: &str, ct: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, String> {
        if *self.revoked.lock().unwrap() {
            return Err("AccessDeniedException".into());
        }
        let prefix = format!("{key}|{project}|");
        ct.strip_prefix(prefix.as_bytes()).map(|p| zeroize::Zeroizing::new(p.to_vec())).ok_or_else(|| "InvalidCiphertextException".into())
}
}

/// STS for one role whose trust policy pins one ExternalId (or, unpinned, takes any).
#[derive(Default)]
struct FakeSts {
    pinned: Mutex<Option<String>>,
    /// The `sub` a role trusting roll's issuer pins (or, unpinned, any of roll's projects).
    web_pinned: Mutex<Option<String>>,
    /// STS throttling every call (a failure to ask, not a refusal).
    throttled: Mutex<bool>,
    sessions: Mutex<u32>,
    /// The last session's name and inline policy.
    last: Mutex<Option<(String, Option<String>)>>,
    /// IAM user `legacy-ci`'s access key ids, and how many were ever made.
    keys: Mutex<(Vec<String>, u32)>,
    /// The role's trust takes only sessions whose name starts so (`sts:RoleSessionName`).
    session_like: Mutex<Option<&'static str>>,
}

impl FakeSts {
    fn named_ok(&self, session: &str) -> bool {
        self.session_like.lock().unwrap().is_none_or(|p| session.starts_with(p))
    }
}

impl roll_secrets::aws::Sts for FakeSts {
    fn assume(&self, role_arn: &str, external_id: &str, session: &str, seconds: i32, policy: Option<&str>) -> Result<roll_secrets::aws::Session, String> {
        *self.last.lock().unwrap() = Some((session.to_string(), policy.map(String::from)));
        if *self.throttled.lock().unwrap() {
            return Err("Throttling".into());
        }
        // The role, the same role under another name, and one like it in another (fake) account.
        let known = ["arn:aws:iam::123456789012:role/roll", "arn:aws:iam::123456789012:role/roll-2", "arn:aws:iam::210987654321:role/roll"];
        if !known.contains(&role_arn) || self.pinned.lock().unwrap().as_deref().is_some_and(|p| p != external_id) || !self.named_ok(session) {
            return Err("AccessDenied".into());
        }
        let mut n = self.sessions.lock().unwrap();
        *n += 1;
        Ok(roll_secrets::aws::Session {
            access_key_id: Secret::new(format!("ASIA{n}")),
            secret_access_key: Secret::new(format!("secret-{n}")),
            session_token: Secret::new(format!("token-{n}")),
            expires_at: i64::from(seconds) * 1000,
        })
    }
    /// As AWS checks a web identity: the token's audience, and the subject the trust pins.
    fn assume_web_identity(&self, role_arn: &str, token: &str, session: &str, seconds: i32, policy: Option<&str>) -> Result<roll_secrets::aws::Session, String> {
        use base64::Engine;
        *self.last.lock().unwrap() = Some((session.to_string(), policy.map(String::from)));
        let payload = token.split('.').nth(1).ok_or("InvalidIdentityToken")?;
        let claims: Value = serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload).map_err(|_| "InvalidIdentityToken")?).map_err(|_| "InvalidIdentityToken")?;
        let sub_ok = self.web_pinned.lock().unwrap().as_deref().is_none_or(|p| claims["sub"] == p);
        if role_arn != "arn:aws:iam::123456789012:role/roll-oidc" || claims["aud"] != "sts.amazonaws.com" || claims["iss"] != ISSUER_URL || !sub_ok || !self.named_ok(session) {
            return Err("AccessDenied".into());
        }
        let mut n = self.sessions.lock().unwrap();
        *n += 1;
        Ok(roll_secrets::aws::Session { access_key_id: Secret::new(format!("ASIA{n}")), secret_access_key: Secret::new(format!("secret-{n}")), session_token: Secret::new(format!("token-{n}")), expires_at: i64::from(seconds) * 1000 })
    }
    fn iam_keys(&self, role_arn: &str, external_id: &str, user: &str) -> Result<Vec<String>, String> {
        self.assume(role_arn, external_id, "iam", 900, None)?;
        if user != "legacy-ci" {
            return Err("NoSuchEntity".into());
        }
        Ok(self.keys.lock().unwrap().0.clone())
    }
    fn iam_create_key(&self, role_arn: &str, external_id: &str, user: &str) -> Result<(Secret, Secret), String> {
        if self.iam_keys(role_arn, external_id, user)?.len() >= 2 {
            return Err("LimitExceeded".into());
        }
        let mut k = self.keys.lock().unwrap();
        k.1 += 1;
        let id = format!("AKIA{}", k.1);
        k.0.push(id.clone());
        Ok((Secret::new(id), Secret::new(format!("iam-secret-{}", k.1))))
    }
    fn iam_delete_key(&self, role_arn: &str, external_id: &str, user: &str, key_id: &str) -> Result<(), String> {
        self.iam_keys(role_arn, external_id, user)?;
        self.keys.lock().unwrap().0.retain(|k| k != key_id);
        Ok(())
    }
}

/// rolld's gate as far as secrets sees it: a roll-access token (`rlt_…`) becomes its `Grant` on the
/// request; one it doesn't know is a 401. Workload identities' logins mint here too.
#[derive(Default)]
struct Gate {
    tokens: Mutex<BTreeMap<String, roll_auth::Grant>>,
    /// People's live time-boxed elevations' rules, as roll-access adds them to their session grant
    /// (docs/members-v1-1.md); `Grants::try_standing` leaves them out.
    elevated: Mutex<BTreeMap<String, Vec<roll_auth::scope::Rule>>>,
    /// When the faked elevations end (Unix ms; 0: in a day), as `Grants::try_elevations` says.
    elevation_until: std::sync::atomic::AtomicI64,
    /// More live elevations, for anyone `elevated` names (their own approvals and ends).
    more_elevations: Mutex<Vec<roll_auth::Elevated>>,
    /// Grants made so far: ids stay unique after revocations.
    made: std::sync::atomic::AtomicUsize,
    /// Decoy grants' ids (roll-access's decoys): they allow nothing, and a use is told to secrets.
    decoys: Mutex<std::collections::BTreeSet<String>>,
    /// Where a decoy's use is told, as rolld's `on_decoy` hook does.
    secrets: std::sync::OnceLock<Arc<Secrets>>,
    /// Workload logins' grants: roll-access's token list leaves them out.
    workloads: Mutex<std::collections::BTreeSet<String>>,
    /// roll-access's reads fail (its database didn't answer): a lookup is an error, never "gone".
    down: std::sync::atomic::AtomicBool,
    /// Every grant's person, revoked ones too (roll-access keeps revoked rows).
    owners: Mutex<BTreeMap<String, Option<String>>>,
    /// Machine chains (roll-access's bootstrap tokens, none exchanged here): when each ends, and
    /// when it was revoked.
    chains: Mutex<BTreeMap<String, (i64, Option<i64>)>>,
    /// How long a bootstrap token lives, in ms, when set (a test's short one); its minutes otherwise.
    chain_ms: std::sync::atomic::AtomicI64,
    /// The next lookup of this grant's person waits ([`Pause`]): a rotation looks its
    /// registration's maker up after reading the secret and before issuing, so a test can settle
    /// another rotation in between.
    pause: Mutex<Option<Pause>>,
}

/// One party of a race held at a point a fake names (`at`) while a test settles the other: it says
/// it's there on `held`, then waits for `go`.
struct Pause {
    at: String,
    held: std::sync::mpsc::Sender<()>,
    go: std::sync::mpsc::Receiver<()>,
}

impl Pause {
    /// Hold the next party to reach `at` in `slot`: wait for it with the first receiver, and let
    /// it go with the sender.
    fn arm(slot: &Mutex<Option<Pause>>, at: &str) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let ((held, held_rx), (go, go_rx)) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
        *slot.lock().unwrap() = Some(Pause { at: at.into(), held, go: go_rx });
        (held_rx, go)
    }

    /// At `at`: wait here if a test armed it.
    fn reach(slot: &Mutex<Option<Pause>>, at: &str) {
        let armed = { slot.lock().unwrap().take_if(|p| p.at == at) };
        if let Some(p) = armed {
            p.held.send(()).unwrap();
            p.go.recv().unwrap();
        }
    }

    /// Until the party reached it (in a blocking thread: the other party runs meanwhile).
    async fn reached(held: std::sync::mpsc::Receiver<()>) {
        tokio::task::spawn_blocking(move || held.recv_timeout(std::time::Duration::from_secs(60))).await.unwrap().expect("the held party reached its pause");
    }
}

impl Gate {
    /// A checksummed token's secret, as roll-access makes them (a decoy, with `decoy`): what
    /// scanners find.
    fn checksummed(&self, decoy: bool) -> String {
        let (short, id) = self.grant("found", roll_secrets::access::rule("p", None, None, &[roll_secrets::Action::Read]), None);
        let secret = roll_auth::credentials::new_secret("rlt_");
        let mut tokens = self.tokens.lock().unwrap();
        let g = tokens.remove(&short).expect("just made");
        tokens.insert(secret.clone(), g);
        if decoy {
            self.decoys.lock().unwrap().insert(id);
        }
        secret
    }

    /// A grant's secret and id.
    fn grant(&self, name: &str, rule: roll_auth::scope::Rule, user: Option<&str>) -> (String, String) {
        self.grant_rules(name, roll_auth::scope::Scope(vec![rule]), user)
    }

    fn grant_rules(&self, name: &str, rules: roll_auth::scope::Scope, user: Option<&str>) -> (String, String) {
        let mut tokens = self.tokens.lock().unwrap();
        let n = self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (secret, id) = (format!("rlt_test{n}"), format!("tok_{n}"));
        let grant = roll_auth::Grant { ask_otherwise: false, consented: false, user: user.map(Into::into), id: id.clone().into(), name: name.into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(rules) };
        tokens.insert(secret.clone(), grant);
        self.owners.lock().unwrap().insert(id.clone(), user.map(Into::into));
        (secret, id)
    }

    fn issue(&self, name: &str, rule: roll_auth::scope::Rule, user: Option<&str>) -> String {
        self.grant(name, rule, user).0
    }

    /// `user`'s OAuth connection (`rlo_…`: an MCP client they authorized) with `rule`; its id.
    fn oauth(&self, name: &str, rule: roll_auth::scope::Rule, user: &str) -> String {
        let (secret, id) = self.grant(name, rule, Some(user));
        self.signed_in(&secret, true);
        id
    }

    /// `secret`'s grant becomes an OAuth connection: one its person signed in themselves
    /// (`consented`), or one made for them (an enterprise app's, their company's sign-in).
    fn signed_in(&self, secret: &str, consented: bool) {
        let mut tokens = self.tokens.lock().unwrap();
        let grant = tokens.get_mut(secret).expect("just made");
        (grant.kind, grant.consented) = (roll_auth::GrantKind::Oauth, consented);
    }
}

/// roll-access's grants as #25 answers them: a person's own token is no grant once they can't
/// sign in.
struct Granted {
    gate: Arc<Gate>,
    people: Arc<People>,
    ws: Arc<roll_workspace::Workspace>,
}

/// A person's session grant as roll-access builds it: their memberships' roles, now.
fn session_of(ws: &roll_workspace::Workspace, user: &str) -> roll_auth::Grant {
    let scope = roll_auth::roles::session_scope(&ws.memberships_of(user).unwrap());
    roll_auth::Grant { id: format!("session:{user}").into(), name: "session".into(), kind: roll_auth::GrantKind::Session, scope: Arc::new(scope), user: Some(user.into()), ask_otherwise: false, consented: false }
}

impl Gate {
    /// A session grant with its person's live elevations' rules, as roll-access builds it.
    fn elevate(&self, mut g: roll_auth::Grant) -> roll_auth::Grant {
        if let Some(more) = g.user.as_deref().and_then(|u| self.elevated.lock().unwrap().get(u).cloned()) {
            g.scope = Arc::new(roll_auth::scope::Scope(g.scope.0.iter().cloned().chain(more).collect()));
        }
        g
    }
}

impl roll_auth::Grants for Granted {
    fn grant(&self, id: &str) -> Option<roll_auth::Grant> {
        if self.gate.decoys.lock().unwrap().contains(id) {
            return None;
        }
        let g = self.gate.tokens.lock().unwrap().values().find(|g| &*g.id == id).cloned()?;
        match &g.user {
            Some(user) if roll_secrets::People::person(&*self.people, user).ok().flatten().is_none() => None,
            _ => Some(g),
        }
    }

    fn owner(&self, id: &str) -> Option<Option<String>> {
        Pause::reach(&self.gate.pause, id);
        self.gate.owners.lock().unwrap().get(id).cloned()
    }

    fn try_grants_of(&self, user: &str) -> Result<Vec<String>, String> {
        Ok(self.gate.owners.lock().unwrap().iter().filter(|(_, u)| u.as_deref() == Some(user)).map(|(id, _)| id.clone()).collect())
    }

    fn session(&self, user: &str) -> Option<roll_auth::Grant> {
        roll_secrets::People::person(&*self.people, user).ok().flatten()?;
        Some(self.gate.elevate(session_of(&self.ws, user)))
    }

    fn try_elevations(&self, user: &str) -> Result<Vec<roll_auth::Elevated>, String> {
        let until = match self.gate.elevation_until.load(std::sync::atomic::Ordering::SeqCst) {
            0 => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 86_400_000,
            u => u,
        };
        let mut live: Vec<roll_auth::Elevated> = self.gate.elevated.lock().unwrap().get(user).map(|rules| vec![roll_auth::Elevated { rules: rules.clone(), until, approval: "apr_fakeelevation".into(), by: vec!["usr_cy".into()] }]).unwrap_or_default();
        if !live.is_empty() {
            live.extend(self.gate.more_elevations.lock().unwrap().iter().cloned());
        }
        Ok(live)
    }

    fn try_standing(&self, user: &str) -> Result<Option<roll_auth::Grant>, String> {
        if self.gate.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("access database: it didn't answer".into());
        }
        Ok(roll_secrets::People::person(&*self.people, user).ok().flatten().map(|_| session_of(&self.ws, user)))
    }

    fn try_grant(&self, id: &str) -> Result<Option<roll_auth::Grant>, String> {
        if self.gate.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("access database: it didn't answer".into());
        }
        Ok(self.grant(id))
    }

    fn try_session(&self, user: &str) -> Result<Option<roll_auth::Grant>, String> {
        if self.gate.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("access database: it didn't answer".into());
        }
        Ok(self.session(user))
    }
}

impl roll_secrets::Workloads for Gate {
    fn mint(&self, name: &str, rules: roll_auth::scope::Scope, _: Option<Vec<String>>, minutes: u32, owner: Option<&str>) -> roll_secrets::Result<roll_secrets::Minted> {
        let (secret, id) = self.grant_rules(name, rules, owner);
        self.workloads.lock().unwrap().insert(id.clone());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        Ok(roll_secrets::Minted { id, secret, expires_at: now + minutes as i64 * 60_000 })
    }
    fn grants(&self) -> roll_secrets::Result<Vec<roll_auth::Grant>> {
        let decoys = self.decoys.lock().unwrap().clone();
        let workloads = self.workloads.lock().unwrap();
        Ok(self.tokens.lock().unwrap().values().filter(|g| !decoys.contains(&*g.id) && !workloads.contains(&*g.id)).cloned().collect())
    }
    fn revoke(&self, id: &str) -> roll_secrets::Result<()> {
        self.tokens.lock().unwrap().retain(|_, g| &*g.id != id);
        Ok(())
    }
    /// All or none, as roll-access's: an id it doesn't know refuses the lot.
    fn revoke_many(&self, ids: &[String], _: &str, _: &str) -> roll_secrets::Result<()> {
        let mut tokens = self.tokens.lock().unwrap();
        if let Some(id) = ids.iter().find(|id| !tokens.values().any(|g| &*g.id == id.as_str())) {
            return Err(roll_secrets::Error::NotFound(format!("no token {id}: nothing was revoked")));
        }
        tokens.retain(|_, g| !ids.iter().any(|id| *id == *g.id));
        Ok(())
    }
    fn mint_decoy(&self, name: &str, rule: roll_auth::scope::Rule, owner: Option<&str>) -> roll_secrets::Result<roll_secrets::Minted> {
        let (short, id) = self.grant(name, rule, owner);
        // As long and random as a real token's, so nothing about the value sets it apart.
        let secret = format!("rlt_fakedecoy{}{short}", "Q7wZ3kP9xR2mV8tL5nB4cY6h");
        let mut tokens = self.tokens.lock().unwrap();
        let g = tokens.remove(&short).expect("just made");
        tokens.insert(secret.clone(), g);
        self.decoys.lock().unwrap().insert(id.clone());
        Ok(roll_secrets::Minted { id, secret, expires_at: 0 })
    }
    fn revoke_decoy(&self, id: &str) -> roll_secrets::Result<()> {
        self.revoke(id)
    }
    /// As `POST /v1/access/tokens`: its owner is whoever's request it is. As roll-access's
    /// `create_grant`, extensions that name no one (no operator marker, person or grant) are
    /// refused, even on an open server.
    fn token(&self, ext: &axum::http::Extensions, name: &str, rule: roll_auth::scope::Rule) -> roll_secrets::Result<roll_secrets::Minted> {
        if !roll_auth::Operator::on(ext) && ext.get::<roll_auth::SignedIn>().is_none() && roll_auth::Grant::on(ext).is_none() {
            return Err(roll_secrets::Error::Forbidden("these extensions name no one".into()));
        }
        let (secret, id) = self.grant(name, rule, ext.get::<roll_auth::SignedIn>().map(|u| u.user.as_str()));
        Ok(roll_secrets::Minted { id, secret, expires_at: 0 })
    }
    fn revoke_token(&self, id: &str, _: &str) -> roll_secrets::Result<()> {
        self.revoke(id)
    }
    fn bootstrap(&self, _: &str, _: Option<Vec<String>>, minutes: u32, _: Option<&str>) -> roll_secrets::Result<roll_secrets::Chained> {
        let n = self.made.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let ms = Some(self.chain_ms.load(std::sync::atomic::Ordering::SeqCst)).filter(|ms| *ms > 0).unwrap_or(minutes as i64 * 60_000);
        let chain = format!("tok_chain{n}");
        self.chains.lock().unwrap().insert(chain.clone(), (now + ms, None));
        Ok(roll_secrets::Chained { chain, secret: format!("rlbt_fake{n}"), issued_at: now, expires_at: now + ms })
    }
    fn revoke_chain(&self, chain: &str, _: &str) -> roll_secrets::Result<()> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        if let Some(c) = self.chains.lock().unwrap().get_mut(chain) {
            c.1.get_or_insert(now);
        }
        Ok(())
    }
    fn chains(&self, chains: &[String]) -> roll_secrets::Result<Vec<roll_secrets::ChainState>> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
        let held = self.chains.lock().unwrap();
        Ok(chains
            .iter()
            .filter_map(|c| held.get(c).map(|&(until, revoked)| (c, until, revoked)))
            .map(|(c, until, revoked_at)| {
                let state = if revoked_at.is_some() { "revoked" } else if until > now { "waiting" } else { "ended" };
                roll_secrets::ChainState { chain: c.clone(), state, refreshed_at: None, expires_at: Some(until), revoked_at, revoked_why: revoked_at.map(|_| "an admin revoked the machine".into()) }
            })
            .collect())
    }
}

async fn fake_gate(axum::extract::State(gate): axum::extract::State<Arc<Gate>>, mut req: Request<Body>, next: axum::middleware::Next) -> axum::response::Response {
    use axum::response::IntoResponse;
    if let Some(t) = roll_auth::bearer(req.headers()).map(str::to_string) {
        let Some(g) = gate.tokens.lock().unwrap().get(&t).cloned() else { return StatusCode::UNAUTHORIZED.into_response() };
        // A decoy answers as an unknown token does, and roll secrets hears of it.
        if gate.decoys.lock().unwrap().contains(&*g.id) {
            if let Some(s) = gate.secrets.get().cloned() {
                let id = g.id.to_string();
                tokio::task::spawn_blocking(move || s.decoy_used("rlt", &id, Some("203.0.113.7"), "/v1/secrets/whoami").unwrap()).await.unwrap();
            }
            return StatusCode::UNAUTHORIZED.into_response();
        }
        req.extensions_mut().insert(g);
    }
    next.run(req).await
}

struct Api {
    sent: Arc<Sent>,
    gate: Arc<Gate>,
    kms: Arc<FakeKms>,
    ws: Arc<roll_workspace::Workspace>,
    /// The workspace's own database: a project changing hands, which no route does yet.
    ws_db: code_sql::Db,
    sts: Arc<FakeSts>,
    people: Arc<People>,
    router: Router,
    secrets: Arc<Secrets>,
    db: code_sql::Db,
    fake: Arc<Fake>,
    pg: Arc<FakePg>,
    sync: Arc<FakeSync>,
    store: Arc<FakeStore>,
    certs: Arc<FakeCertSync>,
    clouds: Arc<FakeClouds>,
    outside: Arc<Outside>,
    directory: Arc<FakeDirectory>,
    github: Arc<FakeGitHub>,
    project: String,
    _dir: tempfile::TempDir,
}

impl Api {
    async fn new() -> Api {
        let dir = scratch();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db.clone()).unwrap());
        fresh_secrets_db(&dir.path().join("secrets.db"));
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let fake = Arc::new(Fake::default());
        let mut links = Links::default();
        links.register(fake.clone());
        let pg = Arc::new(FakePg::default());
        links.register(pg.clone());
        let sync = Arc::new(FakeSync::default());
        let mut syncs = Syncs::default();
        syncs.register(sync.clone());
        let store = Arc::new(FakeStore::default());
        syncs.register(store.clone());
        let certs = Arc::new(FakeCertSync::default());
        syncs.register(certs.clone());
        let sent = Arc::new(Sent::default());
        let people = Arc::new(People::default());
        let kms = Arc::new(FakeKms::default());
        let outside = Arc::new(Outside::default());
        let directory = Arc::new(FakeDirectory::default());
        let github = Arc::new(FakeGitHub::default());
        let sts = Arc::new(FakeSts::default());
        ws.set_owners(people.clone());
        ws.set_people(people.clone());
        let clouds = Arc::new(FakeClouds::default());
        let gate = Arc::new(Gate::default());
        let granted: Arc<dyn roll_auth::Grants> = Arc::new(Granted { gate: gate.clone(), people: people.clone(), ws: ws.clone() });
        let opts = Options { keyring: Ok(Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links, syncs, open: true, trust_forwarded_for: false, web_url: None, deliver: Some(sent.clone()), grants: Some(granted), people: Some(people.clone()), workloads: Some(gate.clone()), kms: Some(kms.clone()), sts: Some(sts.clone()), outside: Some(outside.clone()), directory: Some(directory.clone()), github: Some(github.clone()), clouds: Some(roll_secrets::clouds::Clouds { issuer: ISSUER_URL.into(), tokens: clouds.clone() }), gateways: None };
        let secrets = Arc::new(Secrets::new(db.clone(), ws.clone(), opts).unwrap());
        secrets.watch_workspace();
        let _ = gate.secrets.set(secrets.clone());
        // As rolld: a member removed, demoted or gone (or narrowed by a group) ends what they
        // shared and handed out.
        let s2 = secrets.clone();
        ws.on_event(Box::new(move |e| match (e.action.as_str(), &e.subject) {
            ("member.remove" | "member.leave" | "member.role", Some(user)) => s2.member_changed(&e.project, user).map_err(|e| e.to_string()),
            ("group.lost", Some(user)) => e.lost_projects().iter().try_for_each(|p| s2.member_changed(p, user)).map_err(|e| e.to_string()),
            _ => Ok(()),
        }));
        let router = roll_workspace::router(ws.clone()).merge(roll_secrets::router(secrets.clone())).layer(axum::middleware::from_fn_with_state(gate.clone(), fake_gate));
        let mut api = Api { sent, gate, kms, sts, ws: ws.clone(), ws_db, people, router, secrets, db, fake, pg, sync, store, certs, outside, directory, github, clouds, project: String::new(), _dir: dir };
        let (_, p) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await;
        api.project = p["id"].as_str().unwrap().to_string();
        api
    }

    async fn req(&self, method: Method, path: &str, body: Option<Value>, token: Option<&str>) -> (StatusCode, Value) {
        let path = if path.starts_with("/v1/") { path.to_string() } else { format!("/v1/secrets/projects/{}{path}", self.project) };
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let req = req.body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())))
    }

    /// A roll-access token for this project with `scope`'s `environments`, `paths` and `actions`, as
    /// `POST /v1/access/tokens` makes from secrets' page.
    fn token(&self, scope: Value) -> String {
        let list = |k: &str| scope[k].as_array().map(|a| a.iter().map(|v| v.as_str().unwrap().to_string()).collect::<Vec<_>>());
        let actions: Vec<roll_secrets::Action> = serde_json::from_value(scope["actions"].clone()).unwrap();
        let name = scope["name"].as_str().unwrap_or("test");
        self.gate.issue(name, roll_secrets::access::rule(&self.project, list("environments"), list("paths"), &actions), None)
    }

    /// `env`'s protection with `policy` (its `notify_url` among it) as a token set it before only a
    /// standing admin's session could (#1920, the 66th review): set by the operator, then recorded
    /// as `by`'s (`token:<id>`, or a person's token's person), not a session's, as those servers
    /// left the row.
    async fn notify_set_by_token(&self, env: &str, policy: Value, by: &str) {
        self.ok(Method::PUT, &format!("/environments/{env}/policy"), Some(policy)).await;
        let (project, env, by) = (self.project.clone(), env.to_string(), by.to_string());
        self.db.write(move |c| c.execute("UPDATE environments SET notify_set_by_session = 0, notify_by = ? WHERE project_id = ? AND slug = ?", [&by, &project, &env])).unwrap();
    }

    /// `handle` joins this project as `role` (only `environments`, when given), invited by the
    /// operator: a person who reviews change requests from their own session, as reviews are made.
    async fn member(&self, handle: &str, role: &str, environments: Option<Vec<&str>>) {
        let (s, inv) = self.call(Method::POST, &format!("/v1/workspace/projects/{}/invites", self.project), Some(json!({ "email": format!("{handle}@example.com"), "role": role, "environments": environments }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        let (s, m) = self.signed_in(handle, false, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
    }

    /// `handle`'s signed-in call to `path` in this project's secrets.
    async fn as_member(&self, handle: &str, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.signed_in(handle, false, method, &format!("/v1/secrets/projects/{}{path}", self.project), body).await
    }

    /// As `usr_ada`, signed in and not an admin (the gate put her session on the request).
    async fn as_ada(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.signed_in("ada", false, method, path, body).await
    }

    async fn signed_in(&self, handle: &str, admin: bool, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.signed_in_until(handle, admin, 0, method, path, body).await
    }

    /// [`Api::signed_in`] with a session that proved who it is until `fresh_until` (ms; 0: a sign-in
    /// over two hours ago), as roll accounts resolves it with the request (sudo mode).
    async fn signed_in_until(&self, handle: &str, admin: bool, fresh_until: i64, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        req.extensions_mut().insert(roll_auth::SignedIn { user: format!("usr_{handle}"), handle: handle.into(), admin, code_owner: None, fresh_until, session: format!("ses_{handle}") });
        if admin {
            req.extensions_mut().insert(roll_auth::Operator);
        } else {
            // What rolld's gate adds for a person: their memberships as their session's grant.
            req.extensions_mut().insert(self.gate.elevate(session_of(&self.ws, &format!("usr_{handle}"))));
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.req(method, path, body, None).await
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method.clone(), path, body).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }

    async fn set(&self, env: &str, key: &str, value: &str) -> Value {
        self.ok(Method::PUT, &format!("/environments/{env}/secrets/{key}"), Some(json!({ "value": value }))).await
    }

    async fn values(&self, env: &str, path: &str) -> Value {
        self.ok(Method::GET, &format!("/environments/{env}/values?path={path}"), None).await
    }
}



fn slugs(v: &Value) -> Vec<&str> {
    v.as_array().unwrap().iter().map(|e| e["slug"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn environments_start_as_three_and_can_be_added_renamed_reordered_and_deleted() {
    let api = Api::new().await;
    let envs = api.ok(Method::GET, "/environments", None).await;
    assert_eq!(slugs(&envs), ["development", "staging", "production"]);
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "qa" }))).await;
    let (s, e) = api.call(Method::POST, "/environments", Some(json!({ "slug": "qa" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("conflict")));
    // A reference to staging follows the rename.
    api.set("staging", "HOST", "db.internal").await;
    api.set("development", "UPSTREAM", "https://${staging.HOST}/api").await;
    let e = api.ok(Method::PATCH, "/environments/staging", Some(json!({ "slug": "preprod", "name": "Pre-production" }))).await;
    assert_eq!((e["slug"].as_str(), e["name"].as_str()), (Some("preprod"), Some("Pre-production")));
    assert_eq!(api.values("development", "/").await["values"]["UPSTREAM"], "https://db.internal/api");
    let s = api.ok(Method::GET, "/environments/development/secrets/UPSTREAM", None).await;
    assert_eq!(s["references"], json!(["preprod.HOST"]));

    let envs = api.ok(Method::PUT, "/environments/order", Some(json!({ "order": ["qa", "development", "preprod", "production"] }))).await;
    assert_eq!(slugs(&envs), ["qa", "development", "preprod", "production"]);
    let (s, _) = api.call(Method::DELETE, "/environments/qa", None).await;
    assert_eq!(s, StatusCode::OK);
    // Production starts protected: deleting it names it.
    let (s, e) = api.call(Method::DELETE, "/environments/production", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("confirm_required")));
    for slug in ["development", "preprod"] {
        api.call(Method::DELETE, &format!("/environments/{slug}"), None).await;
    }
    let (s, e) = api.call(Method::DELETE, "/environments/production?confirm=production", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("last_environment")));
}

#[tokio::test]
async fn every_write_is_a_version_and_an_environment_rolls_back_to_any_change() {
    let api = Api::new().await;
    api.set("production", "A", "1").await;
    let first = api.ok(Method::POST, "/environments/production/changes", Some(json!({ "message": "launch", "ops": [{ "op": "set", "key": "B", "value": "2", "comment": "the b" }, { "op": "set", "key": "A", "value": "10" }] }))).await;
    let seq = first["change"]["seq"].as_i64().unwrap();
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "delete", "key": "A" }, { "op": "set", "key": "C", "value": "3" }] }))).await;
    assert_eq!(api.values("production", "/").await["values"], json!({ "B": "2", "C": "3" }));

    let versions = api.ok(Method::GET, "/environments/production/secrets/A/versions", None).await;
    let ops: Vec<(i64, &str)> = versions.as_array().unwrap().iter().map(|v| (v["version"].as_i64().unwrap(), v["op"].as_str().unwrap())).collect();
    assert_eq!(ops, [(3, "delete"), (2, "set"), (1, "set")]);
    let old = api.ok(Method::GET, "/environments/production/secrets/A/versions/1/value", None).await;
    assert_eq!(old["value"], "1");
    let detail = api.ok(Method::GET, &format!("/environments/production/changes/{seq}"), None).await;
    assert_eq!(detail["message"], "launch");
    assert!(!detail.to_string().contains("\"10\""), "a change shows fingerprints, never values: {detail}");

    // What production had then, without rolling back.
    let then = api.ok(Method::GET, &format!("/environments/production/values?seq={seq}"), None).await;
    assert_eq!((then["values"].clone(), then["seq"].as_i64()), (json!({ "A": "10", "B": "2" }), Some(seq)));
    let r = api.ok(Method::POST, "/environments/production/rollback", Some(json!({ "to": seq }))).await;
    assert_eq!(r["change"]["kind"], "rollback");
    assert_eq!(api.values("production", "/").await["values"], json!({ "A": "10", "B": "2" }));
    // A local copy against it, by fingerprint: names only, never a value.
    let d = api.ok(Method::POST, "/environments/production/diff", Some(json!({ "dotenv": "A=10\nB=stale\nNEW=x\n" }))).await;
    assert_eq!((d["same"].clone(), d["changed"].clone(), d["added"].clone(), d["missing"].clone()), (json!(["A"]), json!(["B"]), json!(["NEW"]), json!([])));
    assert!(!d.to_string().contains("stale"), "{d}");
        // Deleted and restored, a key keeps one history.
    let versions = api.ok(Method::GET, "/environments/production/secrets/A/versions", None).await;
    assert_eq!(versions[0]["version"], 4);
    let changes = api.ok(Method::GET, "/environments/production/changes", None).await;
    assert_eq!(changes.as_array().unwrap().len(), 4);
    // After a leak: older values are purged for good; history keeps the rows, a rollback says so.
    let p = api.ok(Method::POST, "/environments/production/secrets/A/purge", None).await;
    assert_eq!(p["purged"], 2);
    let (s, _) = api.call(Method::GET, "/environments/production/secrets/A/versions/1/value", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let r = api.ok(Method::POST, "/environments/production/rollback", Some(json!({ "to": 1 }))).await;
    assert_eq!(r["warnings"], json!(["A's value at #1 was purged: it stays as it is now"]));
    // A retention purges only what's older than it, never a value in use.
    api.ok(Method::PATCH, "", Some(json!({ "history_days": 1 }))).await;
    let sec = api.secrets.clone();
    tokio::task::spawn_blocking(move || sec.sweep().unwrap()).await.unwrap();
    assert_eq!(api.values("production", "/").await["values"]["A"], "10");
    assert_eq!(api.ok(Method::GET, "", None).await["history_days"], 1);
    // Check-and-set: two writers read A at one version; the second's change is refused whole.
    let b = api.ok(Method::GET, "/environments/production/secrets/A", None).await["version"].as_i64().unwrap();
    api.ok(Method::PUT, "/environments/production/secrets/A", Some(json!({ "value": "first", "if_version": b }))).await;
    let (st, e) = api.call(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "D", "value": "4" }, { "op": "set", "key": "A", "value": "second", "if_version": b }] }))).await;
    assert!(st == StatusCode::CONFLICT && e["code"] == "stale" && e["error"].as_str().unwrap().contains("A changed since version"), "{e}");
    assert_eq!((api.values("production", "/").await["values"]["A"].clone(), api.values("production", "/").await["values"]["D"].clone()), (json!("first"), Value::Null), "nothing of the refused change");
    // 0: only if it doesn't exist yet.
    assert_eq!(api.call(Method::PUT, "/environments/production/secrets/A", Some(json!({ "value": "x", "if_version": 0 }))).await.0, StatusCode::CONFLICT);
    api.ok(Method::PUT, "/environments/production/secrets/NEWKEY", Some(json!({ "value": "x", "if_version": 0 }))).await;
    // Protected: a stale read is told so, not sent to a request; a request keeps the check.
    let now = api.ok(Method::GET, "/environments/production/secrets/A", None).await["version"].as_i64().unwrap();
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true }))).await;
    let (st, e) = api.call(Method::PUT, "/environments/production/secrets/A", Some(json!({ "value": "y", "if_version": now - 1 }))).await;
    assert!(st == StatusCode::CONFLICT && e["code"] == "stale", "{e}");
    let (st, e) = api.call(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "A", "value": "y", "if_version": now - 1 }] }))).await;
    assert!(st == StatusCode::CONFLICT && e["code"] == "stale", "{e}");
    // `if_seq` too (`roll secrets edit --request`): the environment changed after #1.
    let (st, e) = api.call(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "A", "value": "y" }], "if_seq": 1 }))).await;
    assert!(st == StatusCode::CONFLICT && e["code"] == "stale", "{e}");
    api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "A", "value": "y", "if_version": now }] }))).await;

    // A set without a value changes only a key that is there.
    api.set("staging", "TOKEN", "t0ken").await;
    // A wrong name, folder or type makes no empty key shadowing the real one: in a batch too.
    for (url, body) in [
        ("/environments/staging/secrets/TOKNE", json!({ "comment": "the api token" })),
        ("/environments/staging/secrets/TOKEN?path=/api", json!({ "comment": "the api token" })),
        ("/environments/staging/secrets/TOKEN", json!({ "comment": "the api token", "type": "personal" })),
        ("/environments/staging/changes", json!({ "ops": [{ "op": "set", "key": "TOKEN", "type": "personal", "tags": ["api"] }] })),
    ] {
        let method = if url.ends_with("/changes") { Method::POST } else { Method::PUT };
        let (s, v) = api.signed_in("root", true, method, &format!("/v1/secrets/projects/{}{url}", api.project), Some(body)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{url}: {v}");
        assert!(v.to_string().contains("a new secret needs a value"), "{v}");
    }
    assert_eq!(api.values("staging", "/").await["values"], json!({ "TOKEN": "t0ken" }));
    for path in ["/", "/api"] {
        let list = api.ok(Method::GET, &format!("/environments/staging/secrets?path={path}"), None).await;
        let own: Vec<_> = list.as_array().unwrap().iter().filter(|s| s["source"]["kind"] == "own").map(|s| (s["key"].clone(), s["type"].clone())).collect();
        assert_eq!(own, if path == "/" { vec![(json!("TOKEN"), json!("shared"))] } else { vec![] }, "{path}: {list}");
    }

    // On the key that's there, only its comment changes.
    api.ok(Method::PUT, "/environments/staging/secrets/TOKEN", Some(json!({ "comment": "the api token" }))).await;
    let s = api.ok(Method::GET, "/environments/staging/secrets/TOKEN", None).await;
    assert_eq!((s["comment"].as_str(), s["version"].as_i64()), (Some("the api token"), Some(2)));
    assert_eq!(api.values("staging", "/").await["values"], json!({ "TOKEN": "t0ken" }));
}

#[tokio::test]
async fn a_change_of_thousands_of_keys_keeps_every_version_and_the_audit_chain() {
    let api = Api::new().await;
    const N: usize = 3000;
    let dotenv: String = (0..N).map(|i| format!("K{i:04}=one-{i}\n")).collect();
    let imported = api.ok(Method::POST, "/environments/production/import", Some(json!({ "dotenv": dotenv }))).await;
    assert_eq!(imported["items"].as_array().unwrap().len(), N);
    // One change: the first third changed, the second third deleted, as many keys added (some in
    // a new folder), the last third untouched.
    let mut ops: Vec<Value> = (0..N / 3).map(|i| json!({ "op": "set", "key": format!("K{i:04}"), "value": format!("two-{i}") })).collect();
    ops.extend((N / 3..2 * N / 3).map(|i| json!({ "op": "delete", "key": format!("K{i:04}") })));
    ops.extend((0..N / 3).map(|i| json!({ "op": "set", "key": format!("N{i:04}"), "value": format!("new-{i}"), "path": if i % 2 == 0 { "/" } else { "/svc/api" } })));
    let second = api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": ops }))).await;
    let seq = second["change"]["seq"].as_i64().unwrap();
    let detail = api.ok(Method::GET, &format!("/environments/production/changes/{seq}"), None).await;
    let items = detail["items"].as_array().unwrap();
    let what = |w: &str| items.iter().filter(|i| i["what"][0] == w).count();
    assert_eq!((detail["keys"].as_i64(), what("changed"), what("deleted"), what("added")), (Some(N as i64), N / 3, N / 3, N / 3));
    assert!(items.iter().all(|i| i["what"][0] != "changed" || (i["from_fp"].is_string() && i["from_fp"] != i["to_fp"])), "{detail}");
    // Deleted keys come back with their history, in the same change as other new ones.
    let back: Vec<Value> = (N / 3..N / 3 + 10).map(|i| json!({ "op": "set", "key": format!("K{i:04}"), "value": format!("three-{i}") })).collect();
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": back }))).await;

    let root = api.values("production", "/").await["values"].clone();
    let folder = api.values("production", "/svc/api").await["values"].clone();
    assert_eq!((root["K0000"].as_str(), root["K1000"].as_str(), root["K1010"].as_str(), root["K2999"].as_str()), (Some("two-0"), Some("three-1000"), None, Some("one-2999")));
    assert_eq!((root["N0000"].as_str(), folder["N0001"].as_str()), (Some("new-0"), Some("new-1")));
    assert_eq!(root.as_object().unwrap().len(), N / 3 + 10 + N / 3 + N / 6);
    let versions = api.ok(Method::GET, "/environments/production/secrets/K1000/versions", None).await;
    let ops: Vec<(i64, &str)> = versions.as_array().unwrap().iter().map(|v| (v["version"].as_i64().unwrap(), v["op"].as_str().unwrap())).collect();
    assert_eq!(ops, [(3, "set"), (2, "delete"), (1, "set")]);
    assert_eq!(api.ok(Method::GET, "/environments/production/secrets/K1000/versions/1/value", None).await["value"], "one-1000");
    assert_eq!(api.ok(Method::GET, "/audit/verify", None).await["ok"], true);
}

#[tokio::test]
async fn references_imports_and_personal_values_resolve_and_cycles_are_reported() {
    let api = Api::new().await;
    api.set("production", "DB_HOST", "prod.db").await;
    api.ok(Method::PUT, "/environments/development/secrets/PASS?path=/db", Some(json!({ "value": "pw" }))).await;
    api.ok(
        Method::POST,
        "/environments/development/changes",
        Some(json!({ "ops": [
            { "op": "set", "key": "URL", "value": "postgres://u:${development.db.PASS}@${production.DB_HOST}/x" },
            { "op": "set", "key": "LITERAL", "value": "$${HOME}" },
            { "op": "set", "key": "A", "value": "${B}" },
            { "op": "set", "key": "B", "value": "${A}" },
        ] })),
    )
    .await;
    let v = api.values("development", "/").await;
    assert_eq!(v["values"]["URL"], "postgres://u:pw@prod.db/x");
    assert_eq!(v["values"]["LITERAL"], "${HOME}");
    // What a reference reaches moves the digest (roll run --watch, syncs), in another environment too.
    let before = api.ok(Method::GET, "/environments/development/digest", None).await["digest"].clone();
    // A values answer carries the same digest, taken before its read: a watch compares from it.
    let (_, with) = api.call(Method::GET, "/environments/development/values?digest=1", None).await;
    assert_eq!((with["digest"].clone(), api.values("development", "/").await.get("digest").cloned()), (before.clone(), None), "asked for (a watch)");
    // A watcher long-polls instead: unchanged, it holds until `wait` runs out; a change answers it
    // at once (well before its 30 s), with the new digest.
    let since = before.as_str().unwrap().to_string();
    let (router, project) = (api.router.clone(), api.project.clone());
    let waiting = tokio::spawn(async move {
        let started = std::time::Instant::now();
        let req = Request::get(format!("/v1/secrets/projects/{project}/environments/development/digest?since={since}&wait=30")).body(Body::empty()).unwrap();
        let resp = router.oneshot(req).await.unwrap();
        let body: Value = serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap()).unwrap();
        (body["digest"].clone(), started.elapsed())
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    api.set("production", "DB_HOST", "prod2.db").await;
    let (moved, took) = waiting.await.unwrap();
    assert!(moved != before && took < std::time::Duration::from_secs(10), "{moved} after {took:?}");
    assert_eq!(api.ok(Method::GET, "/environments/development/digest", None).await["digest"], moved);
    api.set("production", "DB_HOST", "prod.db").await;
    let problems: Vec<&str> = v["problems"].as_array().unwrap().iter().map(|p| p["problem"].as_str().unwrap()).collect();
    assert!(problems.iter().any(|p| p.starts_with("cycle: A → B → A")), "{problems:?}");
    let w = api.ok(Method::PUT, "/environments/development/secrets/X", Some(json!({ "value": "${staging.NOPE}" }))).await;
    assert_eq!(w["warnings"], json!(["X references staging.NOPE, which doesn't exist"]));

    // An import fills in what the folder doesn't set; the folder's own key wins.
    api.set("staging", "SHARED", "from-staging").await;
    api.set("staging", "URL", "staging-url").await;
    api.ok(Method::PUT, "/environments/development/imports?path=/", Some(json!([{ "environment": "staging", "path": "/" }]))).await;
    let v = api.values("development", "/").await;
    assert_eq!((v["values"]["SHARED"].as_str(), v["values"]["URL"].as_str()), (Some("from-staging"), Some("postgres://u:pw@prod.db/x")));
    let s = api.ok(Method::GET, "/environments/development/secrets/SHARED", None).await;
    assert_eq!(s["source"], json!({ "kind": "import", "environment": "staging", "path": "/" }));

    // A personal value replaces the shared one for its owner only: a person. Every admin's session
    // is the operator account, as the deployment's token is, and none of them reads another's.
    let admin = async |who: &str, method: Method, rest: &str, body: Option<Value>| api.signed_in(who, true, method, &format!("/v1/secrets/projects/{}{rest}", api.project), body).await;
    let shared_for = async |who: &str| admin(who, Method::GET, "/environments/staging/values", None).await.1["values"]["SHARED"].clone();
    let mine = Some(json!({ "value": "mine", "type": "personal" }));
    assert_eq!(admin("root", Method::PUT, "/environments/staging/secrets/SHARED", mine.clone()).await.0, StatusCode::OK);
    assert_eq!(shared_for("root").await, "mine");
    let (_, list) = admin("root", Method::GET, "/environments/staging/secrets", None).await;
    let rows: Vec<(Value, Value)> = list.as_array().unwrap().iter().filter(|r| r["key"] == "SHARED").map(|r| (r["type"].clone(), r["overridden"].clone())).collect();
    assert_eq!(rows, [(json!("shared"), json!(true)), (json!("personal"), json!(false))], "the list keeps the shared row the override replaces, just before it: {list}");
    assert_eq!(shared_for("eve").await, "from-staging", "another admin's session");
    assert_eq!(api.values("staging", "/").await["values"]["SHARED"], "from-staging", "the operator's token");
    let token = api.token(json!({ "name": "ci", "actions": ["read", "reveal"] }));
    let (_, v) = api.req(Method::GET, "/environments/staging/values", None, Some(token.as_str())).await;
    assert_eq!(v["values"]["SHARED"], "from-staging");
    let (s, file) = api.call(Method::GET, "/environments/staging/values?format=dotenv", None).await;
    assert!(s == StatusCode::OK && file.to_string().contains("from-staging") && !file.to_string().contains("mine"), "nor its .env download: {file}");
    let history = admin("eve", Method::GET, "/environments/staging/secrets/SHARED/versions?type=personal", None).await;
    assert_eq!(history.0, StatusCode::NOT_FOUND, "nor its history: {}", history.1);
    // The operator's token is nobody: it owns no personal value.
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/SHARED", mine).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("belongs to a signed-in person"), "{s} {e}");
    // One the operator account was given before personal values were people's is nobody's: no one
    // reads it, health lists it, and the operator's token deletes it.
    assert_eq!(admin("eve", Method::PUT, "/environments/staging/secrets/SHARED", Some(json!({ "value": "an-old-one", "type": "personal" }))).await.0, StatusCode::OK);
    api.db.write(|c| c.execute("UPDATE secrets SET owner = 'operator' WHERE owner = 'usr_eve'", ()).and_then(|_| c.execute("UPDATE versions SET owner = 'operator' WHERE owner = 'usr_eve'", ()))).unwrap();
    assert_eq!(shared_for("eve").await, "from-staging");
    assert_eq!(api.values("staging", "/").await["values"]["SHARED"], "from-staging");
    let unowned = || async { api.ok(Method::GET, "/health", None).await.as_array().unwrap().iter().filter(|f| f["issue"] == "operator_made" && f["key"] == "SHARED").count() };
    assert_eq!(unowned().await, 1);
    api.ok(Method::DELETE, "/environments/staging/secrets/SHARED?type=personal", None).await;
    assert_eq!((unowned().await, shared_for("root").await), (0, json!("mine")), "root's own stays");

    // A client its person signed in as themselves (`rlo_…`: the CLI after `roll login`) is them: it
    // reads their overrides and sets them. A token they made (`rlt_…`: CI's, a service's) never is,
    // nor is a connection they weren't asked about (an app their company's sign-in connected).
    let everything = || roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal, roll_secrets::Action::Write]);
    let made = api.gate.issue("ci", everything(), Some("usr_root"));
    let (cli, cli_id) = api.gate.grant("cli", everything(), Some("usr_root"));
    api.gate.signed_in(&cli, true);
    let (app, _) = api.gate.grant("the company's app", everything(), Some("usr_root"));
    api.gate.signed_in(&app, false);
    let shared_as = async |t: &str| api.req(Method::GET, "/environments/staging/values", None, Some(t)).await.1["values"]["SHARED"].clone();
    assert_eq!((shared_as(&cli).await, shared_as(&made).await, shared_as(&app).await), (json!("mine"), json!("from-staging"), json!("from-staging")));
    let personal = async |t: Option<&str>| api.req(Method::GET, "/v1/secrets/whoami", None, t).await.1["personal"].clone();
    assert_eq!((personal(Some(&cli)).await, personal(Some(&made)).await, personal(Some(&app)).await, personal(None).await), (json!(true), json!(false), json!(false), json!(false)), "what the dashboard offers its toggle by");
    let from_cli = Some(json!({ "value": "from-the-cli", "type": "personal" }));
    let (s, e) = api.req(Method::PUT, "/environments/staging/secrets/SHARED", from_cli.clone(), Some(&made)).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("roll login"), "the refusal says what to do: {s} {e}");
    let (s, set) = api.req(Method::PUT, "/environments/staging/secrets/SHARED", from_cli, Some(&cli)).await;
    assert_eq!((s, shared_for("root").await, shared_for("eve").await), (StatusCode::OK, json!("from-the-cli"), json!("from-staging")), "their session reads what their CLI set: {set}");

    // Its change is theirs alone: nobody else's change view, list or events feed has it.
    let seq = set["change"]["seq"].as_i64().unwrap();
    let change = async |who: &str, seq: i64| admin(who, Method::GET, &format!("/environments/staging/changes/{seq}"), None).await;
    let listed = async |who: &str, seq: i64| admin(who, Method::GET, "/environments/staging/changes", None).await.1.as_array().unwrap().iter().find(|c| c["seq"] == seq).cloned();
    let events = async |seq: i64| admin("eve", Method::GET, "/events?environment=staging", None).await.1["events"].as_array().unwrap().iter().filter(|e| e["data"]["change"] == seq).cloned().collect::<Vec<_>>();
    let (s, own) = change("root", seq).await;
    assert_eq!((s, &own["items"][0]["key"], &own["items"][0]["type"]), (StatusCode::OK, &json!("SHARED"), &json!("personal")));
    assert!(listed("root", seq).await.is_some());
    assert_eq!((change("eve", seq).await.0, listed("eve", seq).await, events(seq).await.len()), (StatusCode::NOT_FOUND, None, 0), "another person");
    assert_eq!(api.call(Method::GET, &format!("/environments/staging/changes/{seq}"), None).await.0, StatusCode::NOT_FOUND, "nor the operator's token");
    // A change that also wrote a shared key shows that key alone.
    let both = json!({ "ops": [{ "op": "set", "key": "OTHER", "value": "o" }, { "op": "set", "key": "SHARED", "value": "again", "type": "personal" }] });
    let (s, mixed) = api.req(Method::POST, "/environments/staging/changes", Some(both), Some(&cli)).await;
    let seq = mixed["change"]["seq"].as_i64().unwrap_or_else(|| panic!("{s} {mixed}"));
    let (_, seen) = change("eve", seq).await;
    assert_eq!((seen["keys"].clone(), seen["items"].as_array().unwrap().iter().map(|i| i["key"].as_str().unwrap()).collect::<Vec<_>>()), (json!(1), vec!["OTHER"]));
    assert_eq!((listed("eve", seq).await.unwrap()["keys"].clone(), change("root", seq).await.1["keys"].clone()), (json!(1), json!(2)));
    let heard = events(seq).await;
    assert!(heard.len() == 1 && heard[0]["key"] == "OTHER" && !heard[0].to_string().contains("SHARED"), "{heard:?}");

    // A revoked connection does nothing; what it set stays its person's.
    roll_secrets::Workloads::revoke(&*api.gate, &cli_id).unwrap();
    assert_eq!(api.req(Method::GET, "/environments/staging/values", None, Some(&cli)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(shared_for("root").await, "again");

    // The audit log names a personal write's key to its person alone: the change's row for it is
    // left out for everyone else (never masked: the chain covers every field of a row). The
    // deployment's own token reads every row, so its export verifies from end to end.
    let rows = async |who: Option<&str>| {
        let (_, a) = match who {
            Some(w) => admin(w, Method::GET, "/audit?env=staging", None).await,
            None => api.call(Method::GET, "/audit?env=staging", None).await,
        };
        a.as_array().unwrap().iter().filter(|r| r["summary"].as_str().unwrap().starts_with(&format!("#{seq} "))).map(|r| r["keys"].clone()).collect::<Vec<_>>()
    };
    assert_eq!((rows(Some("root")).await, rows(None).await), (vec![json!(["SHARED"]), json!(["OTHER"])], vec![json!(["SHARED"]), json!(["OTHER"])]), "its person, and the operator's token");
    assert_eq!(rows(Some("eve")).await, vec![json!(["OTHER"])], "another person: the shared key's row alone");
    let (_, made_sees) = api.req(Method::GET, "/audit?env=staging&key=SHARED", None, Some(&made)).await;
    assert!(made_sees.as_array().unwrap().iter().all(|r| !r["summary"].as_str().unwrap().starts_with(&format!("#{seq} "))), "nor a token its person made: {made_sees}");
    assert_eq!((api.ok(Method::GET, "/audit/verify", None).await["ok"].clone(), admin("eve", Method::GET, "/audit/verify", None).await.1["ok"].clone()), (json!(true), json!(true)), "the chain holds every row, whoever asks");

    // A rollback is of the shared keys and its caller's own overrides: another person's rollback
    // neither takes an override back nor names it, and their own does.
    let (_, newer) = admin("root", Method::PUT, "/environments/staging/secrets/SHARED", Some(json!({ "value": "newer", "type": "personal" }))).await;
    let to = json!({ "to": newer["change"]["seq"].as_i64().unwrap_or_else(|| panic!("{newer}")) - 1 });
    let (s, back) = admin("eve", Method::POST, "/environments/staging/rollback", Some(to.clone())).await;
    assert!(s.is_success() && back["items"] == json!([]) && back["change"].is_null(), "{s} {back}");
    assert_eq!(shared_for("root").await, "newer");
    let (_, back) = admin("root", Method::POST, "/environments/staging/rollback", Some(to)).await;
    assert_eq!((back["items"][0]["key"].as_str(), back["items"].as_array().map(Vec::len), shared_for("root").await), (Some("SHARED"), Some(1), json!("again")), "{back}");

    // A fingerprint tests a guess against a value, so it shows only where the caller may reveal
    // the key, decided key by key: in a change's items and its state, a key's versions, and a
    // write's own answer.
    let (reader, writer) = (api.token(json!({ "name": "reader", "actions": ["read"] })), api.token(json!({ "name": "writer", "actions": ["read", "write"] })));
    let two = json!({ "ops": [{ "op": "set", "key": "OTHER", "value": "o2" }, { "op": "set", "key": "THIRD", "value": "t" }] });
    let (_, wrote) = api.req(Method::POST, "/environments/staging/changes", Some(two), Some(&writer)).await;
    let seq = wrote["change"]["seq"].as_i64().unwrap_or_else(|| panic!("{wrote}"));
    assert!(wrote["items"].as_array().unwrap().iter().all(|i| i["from_fp"].is_null() && i["to_fp"].is_null()), "a writer who may not reveal: {wrote}");
    let mut reveals_other = roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Reveal]);
    reveals_other.keys = Some(vec!["OTHER".into()]);
    let (keyed, _) = api.gate.grant("keyed", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read]), None);
    let reads = api.gate.tokens.lock().unwrap()[&keyed].scope.0[0].clone();
    api.gate.tokens.lock().unwrap().get_mut(&keyed).expect("just made").scope = Arc::new(roll_auth::scope::Scope(vec![reads, reveals_other]));
    let shown = async |t: Option<&str>| {
        let (_, c) = api.req(Method::GET, &format!("/environments/staging/changes/{seq}?state=1"), None, t).await;
        let (_, versions) = api.req(Method::GET, "/environments/staging/secrets/THIRD/versions", None, t).await;
        let has = |list: &Value, key: &str, field: &str| list.as_array().unwrap_or_else(|| panic!("{c}")).iter().find(|i| i["key"] == key).is_some_and(|i| i[field].as_str().is_some_and(|fp| !fp.is_empty()));
        [has(&c["items"], "OTHER", "to_fp"), has(&c["items"], "THIRD", "to_fp"), has(&c["state"], "THIRD", "fp"), versions[0]["fp"].as_str().is_some_and(|fp| !fp.is_empty())]
    };
    assert_eq!((shown(None).await, shown(Some(&token)).await), ([true; 4], [true; 4]), "who may reveal");
    assert_eq!((shown(Some(&reader)).await, shown(Some(&writer)).await), ([false; 4], [false; 4]), "who may only read, or write");
    assert_eq!(shown(Some(&keyed)).await, [true, false, false, false], "key by key: a rule that reveals OTHER alone");

    // A personal value is no part of a change request: its reviewers would see it, and nothing
    // anyone else reads changes, so it needs no approval. Its person writes it directly, in a
    // protected environment too; a shared key there still goes through a request.
    api.ok(Method::PUT, "/environments/staging/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let personal_op = |value: &str| json!({ "op": "set", "key": "SHARED", "value": value, "type": "personal" });
    let own = json!({ "ops": [personal_op("in-protected")] });
    let (s, e) = admin("root", Method::POST, "/environments/staging/requests", Some(own.clone())).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().is_some_and(|e| e.contains("SHARED is a personal value") && e.contains("Set it directly")), "{s} {e}");
    let (s, e) = admin("root", Method::POST, "/environments/staging/changes", Some(own)).await;
    assert!(s.is_success(), "{s} {e}");
    assert_eq!((shared_for("root").await, shared_for("eve").await), (json!("in-protected"), json!("from-staging")));
    let (s, e) = admin("root", Method::PUT, "/environments/staging/secrets/OTHER", Some(json!({ "value": "needs-a-request" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")));
    // A request for both carries the shared key alone, and the personal one is written with it:
    // its reviewer reads neither the key nor a value of it.
    let both = json!({ "ops": [{ "op": "set", "key": "OTHER", "value": "proposed" }, personal_op("with-the-request")] });
    let (s, request) = admin("root", Method::POST, "/environments/staging/requests", Some(both)).await;
    let keys = |v: &Value| v.as_array().unwrap_or_else(|| panic!("{v}")).iter().map(|i| i["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!((s, keys(&request["items"]), shared_for("root").await), (StatusCode::CREATED, vec!["OTHER".to_string()], json!("with-the-request")), "{request}");
    let (_, values) = admin("eve", Method::GET, &format!("/environments/staging/requests/{}/values", request["id"].as_str().unwrap()), None).await;
    assert!(keys(&values) == ["OTHER"] && !values.to_string().contains("with-the-request"), "{values}");
}

#[tokio::test]
async fn ephemeral_environments_inherit_their_base_and_go_by_label_or_expiry() {
    let api = Api::new().await;
    api.set("staging", "API", "https://staging").await;
    api.set("staging", "DATABASE_URL", "postgres://staging").await;
    let e = api
        .ok(
            Method::POST,
            "/environments",
            Some(json!({ "slug": "pr-117", "base": "staging", "labels": { "pr": "117" }, "ttl_minutes": 60, "secrets": [{ "op": "set", "key": "DATABASE_URL", "value": "postgres://pr-117" }] })),
        )
        .await;
    assert_eq!((e["kind"].as_str(), e["base"].as_str()), (Some("ephemeral"), Some("staging")));
    assert_eq!(api.values("pr-117", "/").await["values"], json!({ "API": "https://staging", "DATABASE_URL": "postgres://pr-117" }));
    // The base changes; the preview follows.
    api.set("staging", "API", "https://staging-2").await;
    assert_eq!(api.values("pr-117", "/").await["values"]["API"], "https://staging-2");
    // A `no-inherit` key stays in its environment: the preview's values, resolve and digest go on
    // as if the base didn't have it, and only deleting the key takes the tag off.
    let digest = api.ok(Method::GET, "/environments/pr-117/digest", None).await["digest"].clone();
    api.ok(Method::PUT, "/environments/staging/secrets/SERVICE_DB", Some(json!({ "value": "postgres://fake-staging-service", "tags": ["no-inherit"] }))).await;
    assert_eq!(api.values("staging", "/").await["values"]["SERVICE_DB"], "postgres://fake-staging-service");
    assert!(api.values("pr-117", "/").await["values"].get("SERVICE_DB").is_none());
    let resolved = api.ok(Method::POST, "/environments/pr-117/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert!(resolved["values"].get("SERVICE_DB").is_none() && resolved["values"]["API"] == "https://staging-2", "{resolved}");
    assert_eq!(api.ok(Method::GET, "/environments/pr-117/digest", None).await["digest"], digest);
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/SERVICE_DB", Some(json!({ "tags": [] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("no-inherit for good"), "{e}");
    let grid = api.ok(Method::GET, "/grid", None).await;
    assert_eq!((grid["environments"].as_array().unwrap().len(), grid["previews"].as_i64()), (3, Some(1)));

    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-118", "base": "staging", "labels": { "pr": "118" } }))).await;
    let gone = api.ok(Method::DELETE, "/environments?label=pr=117", None).await;
    assert_eq!(gone["deleted"], json!(["pr-117"]));
    api.ok(Method::PATCH, "/environments/pr-118", Some(json!({ "expires_at": 1 }))).await;
    assert_eq!(api.secrets.sweep().unwrap().expired, 1);
    assert_eq!(slugs(&api.ok(Method::GET, "/environments", None).await), ["development", "staging", "production"]);

    // Ensuring one: created, then unchanged, then brought up to date in one change.
    let want = |db: &str, extra: bool| {
        let mut ops = vec![json!({ "op": "set", "key": "DATABASE_URL", "value": db })];
        if extra {
            ops.push(json!({ "op": "set", "key": "EXTRA", "value": "x" }));
        }
        json!({ "base": "staging", "labels": { "preview": "pv-1" }, "ttl_minutes": 60, "secrets": ops, "replace": true })
    };
    let (s, first) = api.call(Method::PUT, "/environments/pv-1", Some(want("postgres://pv-1", true))).await;
    assert_eq!((s, first["created"].as_bool()), (StatusCode::CREATED, Some(true)));
    let again = api.ok(Method::PUT, "/environments/pv-1", Some(want("postgres://pv-1", true))).await;
    assert_eq!((again["created"].as_bool(), again["change"].clone()), (Some(false), Value::Null), "ensuring what's there is no change");
    let ensured = api.ok(Method::GET, "/audit?action=environment.ensure", None).await;
    assert_eq!(ensured.as_array().map(Vec::len), Some(0), "nor an audit row, though \"an hour from now\" moved a little: {ensured}");
    let moved = api.ok(Method::PUT, "/environments/pv-1", Some(want("postgres://pv-1b", false))).await;
    assert_eq!(moved["change"]["keys"], 2, "one change: the new value, and EXTRA gone");
    assert_eq!(api.values("pv-1", "/").await["values"], json!({ "API": "https://staging-2", "DATABASE_URL": "postgres://pv-1b" }));
    let (s, e) = api.call(Method::PUT, "/environments/pv-1", Some(json!({ "base": "production" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("mismatch")));
}

#[tokio::test]
async fn a_preview_never_gets_a_value_of_a_resource_it_branched() {
    let api = Api::new().await;
    for r in ["assets", "logs"] {
        api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/{r}", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    }
    let link = |r: &str, field: &str, mode: &str| json!({ "kind": "bucket", "ref": r, "field": field, "mode": mode });
    api.ok(
        Method::POST,
        "/environments/staging/changes",
        Some(json!({ "ops": [
            { "op": "set", "key": "BUCKET_URL", "link": link("assets", "url", "live") },
            { "op": "set", "key": "AWS_SECRET_ACCESS_KEY", "link": link("assets", "secret_access_key", "managed") },
            { "op": "set", "key": "TEMP_KEY", "link": link("assets", "access_key_id", "dynamic") },
            { "op": "set", "key": "LOGS_URL", "link": link("logs", "url", "live") },
        ] })),
    )
    .await;
    api.fake.asked.lock().unwrap().clear();
    // roll previews ensures pv-1 over staging, naming what it branched; a key of its own reaching
    // a followed one by reference doesn't resolve either.
    let ensure = |branches: Option<Value>| {
        let mut b = json!({ "base": "staging", "labels": { "preview": "pv-1" }, "secrets": [{ "op": "set", "key": "MIRROR", "value": "${BUCKET_URL}" }], "replace": true });
        if let Some(l) = branches {
            b["branches"] = l;
        }
        b
    };
    let assets = json!([{ "kind": "bucket", "parent": "assets" }]);
    let made = api.ok(Method::PUT, "/environments/pv-1", Some(ensure(Some(assets.clone())))).await;
    assert_eq!(made["environment"]["branches"], assets);
    let followed = json!([
        { "name": "AWS_SECRET_ACCESS_KEY", "kind": "bucket", "parent": "assets", "field": "secret_access_key" },
        { "name": "BUCKET_URL", "kind": "bucket", "parent": "assets", "field": "url" },
        { "name": "TEMP_KEY", "kind": "bucket", "parent": "assets", "field": "access_key_id" },
    ]);
    let v = api.values("pv-1", "/").await;
    assert_eq!((v["values"]["LOGS_URL"].as_str(), v["values"].as_object().unwrap().len()), (Some("s3://logs?pw=0"), 2), "LOGS_URL and MIRROR: {v}");
    assert_eq!((v["followed"].clone(), v["problems"][0]["key"].as_str()), (followed.clone(), Some("MIRROR")));
    let r = api.ok(Method::POST, "/environments/pv-1/resolve", Some(json!({ "consumer": "preview:pv-1/web", "untrusted": true }))).await;
    assert_eq!((r["followed"].clone(), r["values"].get("BUCKET_URL"), r["leases"].clone()), (followed.clone(), None, json!([])));
    let sk = [7u8; 32];
    let sealed = api.ok(Method::POST, "/environments/pv-1/resolve", Some(json!({ "consumer": "preview:pv-1/web", "seal_to": roll_secrets::crypto::public_key(&sk) }))).await;
    assert_eq!((sealed["followed"].clone(), sealed["leases"].clone()), (followed, json!([])), "named in the clear, nothing issued");
    let (_, text) = api.call(Method::GET, "/environments/pv-1/values?format=dotenv", None).await;
    assert!(text.as_str().unwrap().contains("LOGS_URL=") && !text.as_str().unwrap().contains("BUCKET_URL=") && !text.as_str().unwrap().contains("s3://assets"), "{text}");
    let digest = api.ok(Method::GET, "/environments/pv-1/digest", None).await["digest"].clone();
    api.secrets.forget_live_fingerprints();
    assert_eq!(api.ok(Method::GET, "/environments/pv-1/digest", None).await["digest"], digest);
    let (s, e) = api.call(Method::GET, "/environments/pv-1/secrets/BUCKET_URL/value", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("followed")));
    assert!(api.fake.asked.lock().unwrap().iter().all(|r| r == "logs"), "the parent was never asked: {:?}", api.fake.asked.lock().unwrap());

    // An ensure without the field keeps the list; a standard environment has none.
    api.ok(Method::PUT, "/environments/pv-1", Some(ensure(None))).await;
    assert_eq!(api.ok(Method::GET, "/environments/pv-1", None).await["branches"], assets);
    let (s, _) = api.call(Method::PUT, "/environments/staging", Some(json!({ "branches": [] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // Nobody else changes the list: adding changes what previews fills, removing would hand the
    // preview's code the parent's values. The same list, or none, is fine.
    let t = api.token(json!({ "name": "ci", "actions": ["read", "reveal", "write"] }));
    let both = json!([{ "kind": "bucket", "parent": "assets" }, { "kind": "bucket", "parent": "logs" }]);
    let (s, _) = api.req(Method::PUT, "/environments/pv-1", Some(ensure(Some(both.clone()))), Some(&t)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = api.req(Method::PUT, "/environments/pv-2", Some(ensure(Some(both))), Some(&t)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = api.req(Method::PUT, "/environments/pv-1", Some(ensure(Some(json!([])))), Some(&t)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = api.req(Method::PUT, "/environments/pv-1", Some(ensure(Some(assets.clone()))), Some(&t)).await;
    assert_eq!(s, StatusCode::OK);
    assert!(api.values("pv-1", "/").await["values"].get("BUCKET_URL").is_none(), "still followed");
}

#[tokio::test]
async fn the_grid_flags_differences_and_promote_copies_them() {
    let api = Api::new().await;
    for (env, v) in [("development", "a"), ("staging", "a"), ("production", "b")] {
        api.set(env, "SAME_OR_NOT", v).await;
    }
    api.set("development", "NEW", "n").await;
    api.set("development", "OTHER", "o").await;
    // A required key nobody set yet is a row of its own, and reading values reports it.
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "STRIPE_KEY", "comment": "payments" }]))).await;
    let grid = api.ok(Method::GET, "/grid", None).await;
    let status: BTreeMap<&str, &str> = grid["rows"].as_array().unwrap().iter().map(|r| (r["key"].as_str().unwrap(), r["status"].as_str().unwrap())).collect();
    assert_eq!(status, BTreeMap::from([("NEW", "missing"), ("OTHER", "missing"), ("SAME_OR_NOT", "different"), ("STRIPE_KEY", "missing")]));
    assert_eq!(api.values("staging", "/").await["problems"], json!([{ "key": "STRIPE_KEY", "problem": "required, but staging doesn't set it" }]));
    assert!(!grid.to_string().contains("\"a\""), "no values in the grid");

    let cmp = api.ok(Method::GET, "/compare?from=development&to=staging", None).await;
    let rows: Vec<(&str, &str)> = cmp["rows"].as_array().unwrap().iter().map(|r| (r["key"].as_str().unwrap(), r["status"].as_str().unwrap())).collect();
    assert_eq!(rows, [("NEW", "only_from"), ("OTHER", "only_from"), ("SAME_OR_NOT", "same")]);
    // A dry run says what it would add and change, and which keys differ by design (a credential's
    // or an address's name, where the target has its own), writing nothing.
    for (key, dev, staging) in [("SESSION_SECRET", "dev-secret", "staging-secret"), ("API_URL", "http://localhost", "https://staging.example"), ("LOG_LEVEL", "debug", "info")] {
        api.set("development", key, dev).await;
        api.set("staging", key, staging).await;
    }
    let plan = api.ok(Method::POST, "/environments/staging/promote?from=development", Some(json!({ "dry_run": true }))).await;
    let rows: BTreeMap<&str, (&str, bool)> = plan["rows"].as_array().unwrap().iter().map(|r| (r["key"].as_str().unwrap(), (r["what"][0].as_str().unwrap(), r["per_environment"].is_string()))).collect();
    let by_design = BTreeMap::from([("API_URL", ("changed", true)), ("LOG_LEVEL", ("changed", false)), ("NEW", ("added", false)), ("OTHER", ("added", false)), ("SESSION_SECRET", ("changed", true))]);
    assert_eq!(rows, by_design, "{plan}");
    let secret = plan["rows"].as_array().unwrap().iter().find(|r| r["key"] == "SESSION_SECRET").unwrap();
    assert!(secret["from_fp"].is_string() && secret["to_fp"].is_string() && plan["request"] == false && !plan.to_string().contains("dev-secret"), "{plan}");
    assert!(api.values("staging", "/").await["values"].get("NEW").is_none(), "a dry run writes nothing");
    // The apply copies what was reviewed: a source key written since is a 409, and nothing moves.
    let expect = |keys: &[&str]| -> Value { plan["rows"].as_array().unwrap().iter().filter(|r| keys.contains(&r["key"].as_str().unwrap())).map(|r| (r["key"].as_str().unwrap().to_string(), r["source_stamp"].clone())).collect::<serde_json::Map<_, _>>().into() };
    api.set("development", "LOG_LEVEL", "trace").await;
    let (s, e) = api.call(Method::POST, "/environments/staging/promote?from=development", Some(json!({ "keys": ["LOG_LEVEL", "NEW"], "expect": expect(&["LOG_LEVEL", "NEW"]) }))).await;
    assert!(s == StatusCode::CONFLICT && e["code"] == "stale" && e.to_string().contains("LOG_LEVEL") && !e.to_string().contains("NEW"), "{s} {e}");
    assert_eq!(api.values("staging", "/").await["values"]["LOG_LEVEL"], "info");
    let p = api.ok(Method::POST, "/environments/staging/promote?from=development", Some(json!({ "keys": ["NEW"], "expect": expect(&["NEW"]) }))).await;
    assert_eq!(p["change"]["kind"], "promote");
    assert_eq!(api.values("staging", "/").await["values"]["NEW"], "n");
    // A target key written since the plan is a 409 too: the plan showed the older value.
    api.set("staging", "API_URL", "https://staging-2.example.test").await;
    let (s, e) = api.call(Method::POST, "/environments/staging/promote?from=development", Some(json!({ "keys": ["API_URL"], "expect": expect(&["API_URL"]) }))).await;
    assert!(s == StatusCode::CONFLICT && e["code"] == "stale" && e.to_string().contains("API_URL"), "{s} {e}");

    // Typed keys: a value that doesn't fit is refused by key (never echoed); one that only fits
    // once resolved is checked then, so roll run won't start with it.
    let (s, _) = api.call(Method::PUT, "/required", Some(json!([{ "key": "PORT", "type": "port" }, { "key": "REGION", "pattern": "[a-z]{2}-[a-z]+-[0-9" }]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a pattern that doesn't compile");
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "PORT", "type": "port" }, { "key": "REGION", "pattern": "[a-z]{2}-[a-z]+-[0-9]" }]))).await;
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/PORT", Some(json!({ "value": "eighty-eighty" }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("PORT must be a port (1–65535)")));
    let (s, _) = api.call(Method::POST, "/environments/staging/import", Some(json!({ "dotenv": "REGION=Europe\n" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    api.set("staging", "PORT", "8080").await;
    api.set("staging", "REGION", "eu-west-1").await;
    api.set("development", "WRONG", "not a port").await;
    api.set("development", "PORT", "${WRONG}").await;
    let problems = api.values("development", "/").await["problems"].clone();
    assert!(problems.as_array().unwrap().iter().any(|p| p["key"] == "PORT" && p["problem"] == "PORT must be a port (1–65535)"), "{problems}");
    // A password policy: a value too short, missing a class or using another is refused by key,
    // never echoed; a policy nobody could meet isn't taken.
    let (s, _) = api.call(Method::PUT, "/required", Some(json!([{ "key": "DB_PASSWORD", "password": { "length": 4 } }]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "8 characters at least");
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "PORT", "type": "port" }, { "key": "DB_PASSWORD", "password": { "length": 12, "classes": ["lower", "digit", "symbol"], "symbols": "-_" } }]))).await;
    for (value, why) in [("short-1", "DB_PASSWORD must be at least 12 characters"), ("no-digits-here", "DB_PASSWORD needs at least a digit"), ("Upper-case-1x", "DB_PASSWORD may only use a lowercase letter, a digit, a symbol")] {
        let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/DB_PASSWORD", Some(json!({ "value": value }))).await;
        assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some(why)), "{value}");
    }
    api.set("staging", "DB_PASSWORD", "lower-and-digit-9").await;
    assert_eq!(api.ok(Method::GET, "/required", None).await[0]["password"]["symbols"], "-_");
    // A type added after the values: the grid says which don't fit, to whoever may reveal them.
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "SAME_OR_NOT", "type": "int" }]))).await;
    let grid = api.ok(Method::GET, "/grid", None).await;
    let row = grid["rows"].as_array().unwrap().iter().find(|r| r["key"] == "SAME_OR_NOT").unwrap().clone();
    assert_eq!(row["cells"]["production"]["misfit"], "SAME_OR_NOT must be an integer");
}

#[tokio::test]
async fn protected_environments_take_change_requests_that_another_principal_approves() {
    let api = Api::new().await;
    api.set("production", "KEY", "old").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/KEY", Some(json!({ "value": "new" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")));

    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1, "notify_url": "https://hooks.example/T0/B0/secret-path" }))).await;
    let r = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "message": "rotate", "ops": [{ "op": "set", "key": "KEY", "value": "new" }] }))).await;
    let id = r["id"].as_str().unwrap();
    assert_eq!((r["state"].as_str(), r["items"][0]["what"].clone(), r["yours"].as_bool()), (Some("open"), json!(["changed"]), Some(true)));
    assert!(!r.to_string().contains("\"new\""), "a request never shows its values");
    let (s, _) = api.call(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // Its approvers hear about it, by key name only, from the sweeper; the environment shows the
    // URL's host, never the URL.
    let sec = api.secrets.clone();
    tokio::task::spawn_blocking(move || sec.sweep().unwrap()).await.unwrap();
    let notice = api.sent.0.lock().unwrap().iter().find(|b| b["request"]["id"] == id).cloned().unwrap();
    assert_eq!(notice["request"]["keys"], json!(["KEY"]));
    assert!(notice["text"].as_str().unwrap().contains("opened change request") && !notice.to_string().contains("\"new\""));
    let env = api.ok(Method::GET, "/environments/production", None).await;
    assert_eq!(env["notify"], "hooks.example");
    // An approver who may reveal sees what changes, the value now beside the one proposed.
    let v = api.ok(Method::GET, &format!("/environments/production/requests/{id}/values"), None).await;
    assert_eq!((v[0]["key"].as_str(), v[0]["now"].as_str(), v[0]["proposed"].as_str()), (Some("KEY"), Some("old"), Some("new")));
    let (s, _) = api.call(Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "the author doesn't approve their own request");

    // A review is a person's own signed-in call: never a token's.
    let token = api.token(json!({ "name": "lead", "actions": ["read", "admin", "write"] }));
    let (s, e) = api.req(Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" })), Some(&token)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{e}");
    api.member("lead", "admin", None).await;
    let (s, r) = api.as_member("lead", Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve", "comment": "ok" }))).await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("approved")));
    let r = api.ok(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert_eq!(r["state"], "applied");
    assert_eq!(api.values("production", "/").await["values"]["KEY"], "new");
    // Applied, it carries no value any more: what it wrote is in KEY's history, where purge
    // reaches it. A rejected request keeps its value (it can be reopened) until KEY is purged.
    let (s, _) = api.call(Method::GET, &format!("/environments/production/requests/{id}/values"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let ops: Vec<u8> = api.db.read(|c| c.query_row("SELECT ops FROM requests WHERE id = ?", [id], |r| r.get(0))).unwrap();
    assert!(serde_json::from_slice::<Value>(&ops).unwrap()[0]["value"].is_null());
    let turned_down = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "fake-leaked" }] }))).await["id"].as_str().unwrap().to_string();
    let (s, r) = api.as_member("lead", Method::POST, &format!("/environments/production/requests/{turned_down}/review"), Some(json!({ "verdict": "reject" }))).await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("rejected")), "{r}");
    api.ok(Method::POST, "/environments/production/secrets/KEY/purge", None).await;
    let (s, v) = api.call(Method::GET, &format!("/environments/production/requests/{turned_down}/values"), None).await;
    assert!(s == StatusCode::CONFLICT && !v.to_string().contains("fake-leaked"), "{s} {v}");

    // An admin can bypass, saying why, and the bypass is in the audit log with the reason.
    let r = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "newer" }] }))).await;
    let apply = format!("/environments/production/requests/{}/apply", r["id"].as_str().unwrap());
    for no_reason in [json!({ "bypass": true }), json!({ "bypass": true, "reason": "  " })] {
        let (s, e) = api.call(Method::POST, &apply, Some(no_reason)).await;
        assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("needs a reason"), "{e}");
    }
    api.ok(Method::POST, &apply, Some(json!({ "bypass": true, "reason": "the upstream key was revoked" }))).await;
    let audit = api.ok(Method::GET, "/audit?action=approval", None).await;
    assert_eq!((audit[0]["action"].as_str(), audit[0]["summary"].as_str().map(|s| s.ends_with("without approval: the upstream key was revoked"))), (Some("approval.bypass"), Some(true)), "{audit}");

    // One person is one approver: an admin's own token never adds a second approval to their
    // session's, nor approves a request they opened.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 2 }))).await;
    let own = api.gate.issue("root's own", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Write, roll_secrets::Action::Admin]), Some("usr_root"));
    let as_root = async |method: Method, path: String, body: Option<Value>| api.signed_in("root", true, method, &format!("/v1/secrets/projects/{}/environments/production{path}", api.project), body).await;
    let approve = json!({ "verdict": "approve" });
    let id = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "twice" }] }))).await["id"].as_str().unwrap().to_string();
    let (s, r) = as_root(Method::POST, format!("/requests/{id}/review"), Some(approve.clone())).await;
    assert_eq!((s, r["approvals"].as_i64()), (StatusCode::OK, Some(1)), "{r}");
    let (s, r) = api.req(Method::POST, &format!("/environments/production/requests/{id}/review"), Some(approve.clone()), Some(&own)).await;
    assert_eq!((s, r["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{r}");
    let (_, r) = as_root(Method::POST, "/requests".into(), Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "mine" }] }))).await;
    let mine = r["id"].as_str().unwrap().to_string();
    // It names the admin's person, not `operator`, and tells them it's theirs (no Approve).
    assert_eq!((r["by"].as_str(), r["author"].as_str(), r["yours"].as_bool()), (Some("usr_root"), Some("usr_root"), Some(true)), "{r}");
    assert_eq!(api.ok(Method::GET, &format!("/environments/production/requests/{mine}"), None).await["yours"], false);
    let (s, r) = api.req(Method::POST, &format!("/environments/production/requests/{mine}/review"), Some(approve.clone()), Some(&own)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{r}");
    // Nor does their session approve what a secret request their token made opens: it's theirs.
    let (_, ask) = api.req(Method::POST, "/environments/production/value-requests?path=/", Some(json!({ "keys": ["ASKED"] })), Some(&own)).await;
    let token = ask["token"].as_str().unwrap();
    let public = api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await.1["public_key"].as_str().unwrap().to_string();
    api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(answer(ask["id"].as_str().unwrap(), &public, &[("ASKED", "fake-asked")]))).await;
    let asked = api.ok(Method::GET, "/value-requests", None).await[0]["outcome"]["request"].as_str().unwrap().to_string();
    let (s, r) = as_root(Method::POST, format!("/requests/{asked}/review"), Some(approve)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{r}");
    for id in [id, mine, asked] {
        api.ok(Method::POST, &format!("/environments/production/requests/{id}/close"), None).await;
    }
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;

    // A promotion into it is a change request too, with the values the browser never had.
    api.set("staging", "KEY", "from-staging").await;
    let p = api.ok(Method::POST, "/environments/production/promote?from=staging", Some(json!({ "keys": ["KEY"] }))).await;
    assert_eq!((p["change"].clone(), p["request"]["state"].as_str()), (Value::Null, Some("open")));
    api.ok(Method::POST, &format!("/environments/production/requests/{}/apply", p["request"]["id"].as_str().unwrap()), Some(json!({ "bypass": true, "reason": "a test" }))).await;
    assert_eq!(api.values("production", "/").await["values"]["KEY"], "from-staging");
    // A folder's own change policy, in an environment that isn't protected: its keys change only
    // through approved requests; the rest of the environment as before.
    api.ok(Method::PUT, "/environments/staging/folder-policies?path=/payments", Some(json!({ "approvals": 1 }))).await;
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/STRIPE?path=/payments/eu", Some(json!({ "value": "sk_1" }))).await;
    assert!(s == StatusCode::CONFLICT && e["code"] == "approval_required" && e["error"].as_str().unwrap().contains("/payments"), "{e}");
    api.ok(Method::PUT, "/environments/staging/secrets/OTHER", Some(json!({ "value": "free" }))).await;
    let r = api.ok(Method::POST, "/environments/staging/requests", Some(json!({ "path": "/payments/eu", "ops": [{ "op": "set", "key": "STRIPE", "value": "sk_1" }] }))).await;
    assert_eq!(r["gates"], json!([{ "path": "/payments", "approvals": 1, "approval_ttl_days": 7, "approved": 0 }]));
    let id = r["id"].as_str().unwrap();
    let (s, r) = api.as_member("lead", Method::POST, &format!("/environments/staging/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("approved")));
    api.ok(Method::POST, &format!("/environments/staging/requests/{id}/apply"), None).await;
    assert_eq!(api.values("staging", "/payments/eu").await["values"]["STRIPE"], "sk_1");
    // Nor by deleting the folder, or one above it.
    for folder in ["/payments", "/payments/eu"] {
        let (s, e) = api.call(Method::DELETE, &format!("/environments/staging/folders?path={folder}"), None).await;
        assert!(s == StatusCode::CONFLICT && e["code"] == "approval_required", "{folder}: {e}");
    }

    // An open request behind 200 newer ones still lists under `state=open`, and paging with `next`
    // reaches every request once.
    let r = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "message": "rotate", "ops": [{ "op": "set", "key": "KEY", "value": "new" }] }))).await;
    let open = r["id"].as_str().unwrap().to_string();
    let id = open.clone();
    api.db
        .write(move |c| {
            for n in 1..=204i64 {
                c.execute("INSERT INTO requests (id, project_id, env_id, path, message, by, at, base_seq, state, ops, items, reviews, applied_seq, action) SELECT ?, project_id, env_id, path, message, by, at + ?, base_seq, 'applied', ops, items, reviews, 1, action FROM requests WHERE id = ?", code_sql::params![format!("req_applied{n:03}"), n, id.as_str()])?;
            }
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();

    let listed = api.ok(Method::GET, "/environments/production/requests?state=open", None).await;
    assert_eq!(listed.as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), [open.as_str()]);
    // A state no request has is a mistake, not an empty list.
    let (s, e) = api.call(Method::GET, "/environments/production/requests?state=opened", None).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("open, approved, rejected, applied, closed, stale"), "{s} {e}");

    let (mut seen, mut before) = (Vec::new(), String::new());
    loop {
        let page = api.ok(Method::GET, &format!("/environments/production/requests?limit=50{before}"), None).await;
        seen.extend(page["requests"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap().to_string()));
        match page["next"].as_str() {
            Some(next) => before = format!("&before={next}"),
            None => break,
        }
    }
    assert_eq!(seen.iter().collect::<std::collections::BTreeSet<_>>().len(), seen.len(), "each request once");
    assert_eq!(seen.iter().filter(|id| id.starts_with("req_applied")).count(), 204);
    assert!(seen.iter().rposition(|id| id.starts_with("req_applied")) < seen.iter().position(|id| *id == open), "newest first");
}

#[tokio::test]
async fn a_token_reaches_only_its_environments_folders_and_actions() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE?path=/api", Some(json!({ "value": "sk_live" }))).await;
    api.set("production", "ROOT", "r").await;
    // As `POST /v1/access/tokens` makes it from secrets' page; roll-access keeps it (expiry, client
    // addresses, revocation), secrets checks each second resource against it.
    let token = api.token(json!({ "environments": ["production"], "paths": ["/api"], "actions": ["read", "reveal"] }));
    let reads = api.secrets.metrics().unwrap().reads;
    let (s, v) = api.req(Method::GET, "/environments/production/values?path=/api", None, Some(&token)).await;
    assert_eq!(api.secrets.metrics().unwrap().reads, reads + 1, "rolld's metrics count each read");
    assert_eq!((s, v["values"]["STRIPE"].as_str()), (StatusCode::OK, Some("sk_live")));
    for (method, path, body) in [
        (Method::GET, "/environments/production/values?path=/", None),
        (Method::GET, "/environments/staging/values?path=/api", None),
        (Method::PUT, "/environments/production/secrets/STRIPE?path=/api", Some(json!({ "value": "x" }))),
    ] {
        let (s, _) = api.req(method.clone(), path, body, Some(&token)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path}");
    }
    let (_, who) = api.req(Method::GET, "/v1/secrets/whoami", None, Some(&token)).await;
    assert_eq!(who["project"].as_str(), Some(api.project.as_str()));
    // A token in a loop is told to slow down before it decrypts and audits without end; the
    // operator sets how far (600 a minute unless told).
    api.secrets.set_reads_per_minute(5);
    let mut refused = None;
    for _ in 0..6 {
        let (s, v) = api.req(Method::GET, "/environments/production/values?path=/api", None, Some(&token)).await;
        if s == StatusCode::TOO_MANY_REQUESTS {
            refused = Some(v["code"].clone());
            break;
        }
    }
    assert_eq!(refused, Some(json!("rate_limited")));
    api.secrets.set_reads_per_minute(600);
    let (s, _) = api.req(Method::GET, "/environments/production/values?path=/api", None, Some(&token)).await;
    assert_eq!(s, StatusCode::OK);
    // A project-wide read answers per environment; one about the project as a whole (other
    // environments' key names, shares, required keys) needs a rule over all of it.
    assert_eq!(api.req(Method::GET, "/environments", None, Some(&token)).await.0, StatusCode::OK);
    for path in ["/suggestions", "/shares", "/required"] {
        assert_eq!(api.req(Method::GET, path, None, Some(&token)).await.0, StatusCode::FORBIDDEN, "{path}");
    }
}

#[tokio::test]
async fn two_folders_linking_one_resource_get_credentials_of_their_own() {
    let api = Api::new().await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let link = |field: &str| json!({ "kind": "bucket", "ref": "assets", "field": field, "mode": "managed" });
    // Two services' folders link one bucket in one change, and a later write adds worker's secret:
    // each folder's pair is one access key, and the two folders' keys differ.
    api.ok(
        Method::POST,
        "/environments/production/changes",
        Some(json!({ "ops": [
            { "op": "set", "path": "/services/web", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") },
            { "op": "set", "path": "/services/web", "key": "AWS_SECRET_ACCESS_KEY", "link": link("secret_access_key") },
            { "op": "set", "path": "/services/worker", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") },
        ] })),
    )
    .await;
    api.ok(Method::PUT, "/environments/production/secrets/AWS_SECRET_ACCESS_KEY?path=/services/worker", Some(json!({ "link": link("secret_access_key") }))).await;
    let pair = |v: &Value| (v["values"]["AWS_ACCESS_KEY_ID"].as_str().unwrap_or_default().to_string(), v["values"]["AWS_SECRET_ACCESS_KEY"].as_str().unwrap_or_default().to_string());
    let of = |id: &str, secret: &str| (id.to_string(), secret.to_string());
    assert_eq!(pair(&api.values("production", "/services/web").await), of("AK1", "sk-1"));
    assert_eq!(pair(&api.values("production", "/services/worker").await), of("AK2", "sk-2"));
    // Rotating web's rewrites web's pair only, and retiring its previous key now ends that one.
    let r = api.ok(Method::POST, "/environments/production/secrets/AWS_SECRET_ACCESS_KEY/rotate?path=/services/web", None).await;
    assert_eq!(r["items"].as_array().unwrap().len(), 2, "{r}");
    assert_eq!(pair(&api.values("production", "/services/web").await), of("AK3", "sk-3"));
    assert_eq!(pair(&api.values("production", "/services/worker").await), of("AK2", "sk-2"));
    let retired = api.secrets.retire_previous_now(&api.project, "production", "/services/web", "AWS_SECRET_ACCESS_KEY", 1, "operator").unwrap();
    assert!(retired.revoked && *api.fake.live_keys.lock().unwrap() == ["AK2", "AK3"], "{retired:?}");

    // A credential two folders shared from before sharing was per folder (worker's rows on web's
    // AK3): worker's rotation moves worker alone, and AK3 stays live for web until web's own.
    api.db
        .write(|c| c.execute("UPDATE secrets SET link_state = (SELECT link_state FROM secrets WHERE path = '/services/web' AND key = 'AWS_ACCESS_KEY_ID') WHERE path = '/services/worker'", ()))
        .unwrap();
    api.ok(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate?path=/services/worker", None).await;
    assert_eq!(pair(&api.values("production", "/services/worker").await), of("AK4", "sk-4"));
    assert_eq!(pair(&api.values("production", "/services/web").await), of("AK3", "sk-3"));
    let held = api.secrets.retire_previous_now(&api.project, "production", "/services/worker", "AWS_ACCESS_KEY_ID", 1, "operator");
    assert!(matches!(held, Err(roll_secrets::Error::NotFound(_))), "web still holds it");
    assert!(api.fake.live_keys.lock().unwrap().contains(&"AK3".to_string()));
    api.ok(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate?path=/services/web", None).await;
    let retired = api.secrets.retire_previous_now(&api.project, "production", "/services/web", "AWS_ACCESS_KEY_ID", 2, "operator").unwrap();
    assert!(retired.revoked && !api.fake.live_keys.lock().unwrap().contains(&"AK3".to_string()), "{retired:?}");
}

#[tokio::test]
async fn a_delete_with_retire_now_ends_its_credential_at_once_and_a_plain_one_waits_out_the_grace() {
    let api = Api::new().await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    // As roll apps links: a 7-day grace, so a rotation keeps the old key working for its instances.
    let link = |field: &str| json!({ "kind": "bucket", "ref": "assets", "field": field, "mode": "managed", "options": { "grace_minutes": 7 * 24 * 60 } });
    let pair = |path: &str| json!([{ "op": "set", "path": path, "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") }, { "op": "set", "path": path, "key": "AWS_SECRET_ACCESS_KEY", "link": link("secret_access_key") }]);
    let ops: Vec<Value> = [pair("/services/web"), pair("/services/worker")].iter().flat_map(|p| p.as_array().unwrap().clone()).collect();
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": ops }))).await;
    api.ok(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate?path=/services/web", None).await;
    let live = || api.fake.live_keys.lock().unwrap().clone();
    assert_eq!(live(), ["AK1", "AK2", "AK3"], "web's AK1 in its grace, worker's AK2, web's AK3");

    // A plain delete: worker's key keeps working for its grace.
    let plain = json!({ "ops": [{ "op": "delete", "path": "/services/worker", "key": "AWS_ACCESS_KEY_ID" }, { "op": "delete", "path": "/services/worker", "key": "AWS_SECRET_ACCESS_KEY" }] });
    api.ok(Method::POST, "/environments/production/changes", Some(plain)).await;
    assert!(live().contains(&"AK2".to_string()));

    // retire_now on one key of web's pair: its other key still holds AK3, so it stays.
    api.ok(Method::DELETE, "/environments/production/secrets/AWS_ACCESS_KEY_ID?path=/services/web&retire_now=true", None).await;
    assert_eq!(live(), ["AK1", "AK2", "AK3"]);
    // The folder's delete takes the last holder: AK3 ends now, and AK1, still in its grace, too.
    api.ok(Method::DELETE, "/environments/production/folders?path=/services/web&retire_now=true", None).await;
    assert_eq!(live(), ["AK2"]);
    let audit = api.ok(Method::GET, "/audit?env=production", None).await;
    let ended: Vec<&Value> = audit.as_array().unwrap().iter().filter(|r| r["action"] == "secrets.rotate" && r["summary"].as_str().unwrap().contains("ended the credential")).collect();
    assert_eq!(ended.len(), 1, "{audit}");
    assert_eq!(ended[0]["keys"], json!(["AWS_SECRET_ACCESS_KEY"]), "the last holder, which the folder's delete took");
}

#[tokio::test]
async fn links_read_live_values_issue_managed_credentials_rotate_and_lease_dynamic_ones() {
    let api = Api::new().await;
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/BUCKET_URL", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "url", "mode": "live" } }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("bucket assets isn't in this project")));
    let place = format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project);
    api.ok(Method::PUT, &place, Some(json!({ "x": 0, "y": 0 }))).await;
    // On the canvas and linked nowhere: offered for every environment, under its usual keys.
    let offered = api.ok(Method::GET, "/suggestions", None).await;
    assert_eq!((offered[0]["ref"].as_str(), offered[0]["environments"].clone()), (Some("assets"), json!(["development", "staging", "production"])));
    assert_eq!(offered[0]["links"][1], json!({ "key": "AWS_ACCESS_KEY_ID", "field": "access_key_id", "mode": "managed" }));
    let link = |field: &str, mode: &str| json!({ "kind": "bucket", "ref": "assets", "field": field, "mode": mode });
    api.ok(
        Method::POST,
        "/environments/production/changes",
        Some(json!({ "ops": [
            { "op": "set", "key": "BUCKET_URL", "link": link("url", "live") },
            { "op": "set", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id", "managed") },
            { "op": "set", "key": "AWS_SECRET_ACCESS_KEY", "link": link("secret_access_key", "managed") },
        ] })),
    )
    .await;
    assert_eq!(api.ok(Method::GET, "/suggestions", None).await[0]["environments"], json!(["development", "staging"]), "linked in production now");
    // One credential for the pair; the live URL follows the resource.
    let v = api.values("production", "/").await["values"].clone();
    assert_eq!((v["AWS_ACCESS_KEY_ID"].as_str(), v["AWS_SECRET_ACCESS_KEY"].as_str(), v["BUCKET_URL"].as_str()), (Some("AK1"), Some("sk-1"), Some("s3://assets?pw=0")));
    // Rotating the resource's own credential moves the digest, so watches and deploys see it.
    let digest = api.ok(Method::GET, "/environments/production/digest", None).await["digest"].clone();
    api.ok(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=1");
    assert_ne!(api.ok(Method::GET, "/environments/production/digest", None).await["digest"], digest);
    // A rotation that failed after the product changed the password is one all the same: the
    // digest moves (syncs push the new URL), and the audit log has it.
    let digest = api.ok(Method::GET, "/environments/production/digest", None).await["digest"].clone();
    api.fake.rotate_fails.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(api.call(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None).await.0, StatusCode::BAD_GATEWAY);
    api.fake.rotate_fails.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_ne!(api.ok(Method::GET, "/environments/production/digest", None).await["digest"], digest);
    let audit = api.ok(Method::GET, "/audit?env=production&key=BUCKET_URL", None).await;
    assert!(audit.as_array().unwrap().iter().any(|r| r["action"] == "secrets.rotate" && r["summary"].as_str().unwrap().contains("may have changed")), "{audit}");
    // Asked again while one runs (a client the edge cut off), it answers that one with a 202
    // and starts none of its own.
    let (started, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
    *api.fake.rotate_held.lock().unwrap() = Some((started.0, go.1));
    let again = async {
        while started.1.try_recv().is_err() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let answer = api.call(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None).await;
        go.0.send(()).unwrap();
        answer
    };
    let ((first, _), (second, pending)) = tokio::join!(api.call(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None), again);
    assert_eq!((first, second, pending["pending"]["ref"].as_str()), (StatusCode::OK, StatusCode::ACCEPTED, Some("assets")), "{pending}");
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=3", "one rotation, not two");
    // A rotation whose node stopped midway may have changed the password: once its claim lapses,
    // the next one records it as a failure that may have changed it, as whoever asked it.
    let lapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 - 21 * 60_000;
    api.db
        .write(|c| c.execute("INSERT INTO live_rotations (kind, ref, by, started_at, project_id, env, path, key) VALUES ('bucket', 'assets', 'usr_crashed', ?, ?, 'production', '/', 'BUCKET_URL')", code_sql::params![lapsed, api.project.as_str()]))
        .unwrap();
    api.ok(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None).await;
    let audit = api.ok(Method::GET, "/audit?env=production&key=BUCKET_URL", None).await;
    assert!(audit.as_array().unwrap().iter().any(|r| r["actor"] == "usr_crashed" && r["summary"].as_str().unwrap().contains("didn't finish (its node stopped midway)")), "{audit}");

    // Rotation issues a new pair as one change; the old key works until its grace ends.
    let r = api.ok(Method::POST, "/environments/production/secrets/AWS_SECRET_ACCESS_KEY/rotate", None).await;
    assert_eq!(r["items"].as_array().unwrap().len(), 2);
    let v = api.values("production", "/").await["values"].clone();
    assert_eq!((v["AWS_ACCESS_KEY_ID"].as_str(), v["AWS_SECRET_ACCESS_KEY"].as_str()), (Some("AK2"), Some("sk-2")));
    assert_eq!(*api.fake.live_keys.lock().unwrap(), ["AK1", "AK2"]);
    // Of the linked keys, only the one whose field isn't a credential is plain (a log may show it).
    let all = api.values("production", "/").await;
    assert_eq!(all["plain"], json!(["AWS_ACCESS_KEY_ID"]), "{all}");
    // Each linked key names what it links (a consumer replacing some resources drops only theirs).
    let mut links = all["links"].as_array().cloned().unwrap_or_default();
    links.sort_by_key(|l| l["name"].as_str().unwrap_or_default().to_string());
    let of = |name: &str| json!({ "name": name, "kind": "bucket", "ref": "assets" });
    assert_eq!(links, [of("AWS_ACCESS_KEY_ID"), of("AWS_SECRET_ACCESS_KEY"), of("BUCKET_URL")], "{all}");
    let leases = api.ok(Method::GET, "/leases", None).await;
    assert_eq!(leases[0]["kind"], "retired");
    // Once everything runs on the new pair (roll apps), the old one goes now, before its grace
    // ends: asked of either key's previous version, as whoever made what asks.
    let retired = api.secrets.retire_previous_now(&api.project, "production", "/", "AWS_SECRET_ACCESS_KEY", 1, "operator").unwrap();
    assert!(retired.revoked && *api.fake.live_keys.lock().unwrap() == ["AK2"], "{retired:?}");

    // Dynamic: every resolve issues a fresh credential under a lease.
    api.ok(Method::PUT, "/environments/staging/secrets/TEMP_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic", "options": { "ttl_minutes": 1 } } }))).await;
    let a = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "app:web" }))).await;
    let b = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert_ne!(a["values"]["TEMP_KEY"], b["values"]["TEMP_KEY"]);
    assert_eq!(a["leases"].as_array().unwrap().len(), 1);
    // A long-running service renews its lease instead of restarting.
    let lease = a["leases"][0].as_str().unwrap();
    let before = api.ok(Method::GET, "/leases", None).await.as_array().unwrap().iter().find(|l| l["id"] == lease).unwrap()["expires_at"].as_i64().unwrap();
    // The answer says when each lease ends, as the lease list does: a consumer renews before then
    // without asking. The sealed form and a watcher's delta read say it too.
    assert_eq!(a["lease_ends"], json!({ lease: before }), "{a}");
    let (_sk, public) = roll_secrets::crypto::keypair();
    let sealed = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "app:web", "seal_to": public }))).await;
    let delta = api.ok(Method::POST, "/environments/staging/values/delta", Some(json!({}))).await;
    for answer in [&sealed, &delta] {
        let id = answer["leases"][0].as_str().unwrap();
        assert!(answer["lease_ends"][id].as_i64().is_some_and(|end| end >= before), "{answer}");
        api.call(Method::DELETE, &format!("/leases/{id}"), None).await;
    }
    let renewed = api.ok(Method::POST, &format!("/leases/{lease}/renew"), Some(json!({ "ttl_minutes": 120 }))).await;
    assert!(renewed["expires_at"].as_i64().unwrap() > before + 60 * 60_000);
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 3);
    // A reader ends its own lease (Terraform's ephemeral reads close theirs with a read token), but
    // not another's: that would drop a running service's credential.
    // A roll-access token reading staging, as rolld's gate passes its requests on.
    let reader = {
        use roll_auth::scope::{Action as A, Effect, Resources, Rule, Scope, Selector};
        let rule = Rule {
            product: "secrets".into(),
            resources: Resources::Some(vec![Selector::Project { project: api.project.clone() }]),
            environments: Some(vec!["staging".into()]),
            paths: None,
            unprotected: false,
            keys: None,
            hours: None,
            quota: None,
            within: None,
            actions: BTreeMap::from([(A::Read, Effect::Allow), (A::Reveal, Effect::Allow)]),
        };
        roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_tf".into(), name: "tf".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(Scope(vec![rule])) }
    };
    let as_reader = |method: Method, path: String, body: Option<Value>| {
        let mut req = Request::builder().method(method).uri(format!("/v1/secrets/projects/{}{path}", api.project)).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(reader.clone());
        let router = api.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let mine = as_reader(Method::POST, "/environments/staging/resolve".into(), Some(json!({ "consumer": "app:web" }))).await.1;
    let other = b["leases"][0].as_str().unwrap();
    assert_eq!(as_reader(Method::DELETE, format!("/leases/{other}"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(as_reader(Method::POST, format!("/leases/{other}/renew"), None).await.0, StatusCode::FORBIDDEN, "nor keep it alive");
    assert_eq!(as_reader(Method::DELETE, format!("/leases/{}", mine["leases"][0].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 3);
    // Whoever may delete there ends any.
    api.ok(Method::DELETE, &format!("/leases/{other}"), None).await;
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 2);
    // A reader that can't renew (External Secrets Operator) asks for none: the key is left out
    // (named in `dynamic`), no lease. With `strict`, a key that doesn't resolve fails the whole
    // read, so the reader keeps what it had instead of writing an empty value.
    // A required key left out that way is still set: not a problem.
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "TEMP_KEY" }]))).await;
    let pulled = api.ok(Method::GET, "/environments/staging/values?dynamic=false&strict=1", None).await;
    assert!(pulled["values"].get("TEMP_KEY").is_none() && pulled["dynamic"] == json!(["TEMP_KEY"]), "{pulled}");
    assert_eq!((pulled["leases"].as_array().map(Vec::len), api.fake.live_keys.lock().unwrap().len()), (Some(0), 2));
    // So does a service's resolve that can't renew (a preview's): no credential, no lease.
    let preview = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "preview:pr-7", "dynamic": false }))).await;
    assert!(preview["values"].get("TEMP_KEY").is_none() && preview["dynamic"] == json!(["TEMP_KEY"]) && preview["leases"] == json!([]), "{preview}");
    // Code nobody vetted never gets one, even asking: a fork's check acting for the project.
    let check = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "check:fork#1", "untrusted": true }))).await;
    assert!(check["values"].get("TEMP_KEY").is_none() && check["leases"] == json!([]), "{check}");
    // Nor through one key's reveal in an untrusted preview of staging (whoever asks).
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-dyn", "base": "staging" }))).await;
    let revealed = api.ok(Method::GET, "/environments/pr-dyn/secrets/TEMP_KEY/value", None).await;
    assert!(revealed["value"] == "" && revealed["problems"].to_string().contains("dynamic"), "a preview's reveal issues no dynamic credential: {revealed}");
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 2);
    api.set("staging", "BROKEN", "${NOPE}").await;
    let (s, e) = api.call(Method::GET, "/environments/staging/values?dynamic=false&strict=1", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("unresolved")), "{e}");
    // Dynamic keys asked for, and the read refused: what it issued is revoked, nothing outlives it.
    let (s, _) = api.call(Method::GET, "/environments/staging/values?strict=1", None).await;
    assert_eq!((s, api.fake.live_keys.lock().unwrap().len()), (StatusCode::CONFLICT, 2));
    api.ok(Method::DELETE, "/environments/staging/secrets/BROKEN", None).await;

    // An environment that goes takes its managed credentials with it.
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "tmp" }))).await;
    api.ok(Method::PUT, "/environments/tmp/secrets/KEY_ID", Some(json!({ "link": link("access_key_id", "managed") }))).await;
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 3);
    api.ok(Method::DELETE, "/environments/tmp", None).await;
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 2);

    // A cache revalidates with the digest: unchanged is a 304 that decrypts and issues nothing; a
    // change reads again; and a folder with a dynamic key always reads again (a
    // credential's lease ends without moving the digest), unless dynamic keys are left out.
    let get = |env: &str, query: &str, tag: Option<String>| {
        let mut r = Request::get(format!("/v1/secrets/projects/{}/environments/{env}/values?{query}", api.project));
        if let Some(t) = tag {
            r = r.header("if-none-match", format!("\"{t}\""));
        }
        let router = api.router.clone();
        async move {
            let resp = router.oneshot(r.body(Body::empty()).unwrap()).await.unwrap();
            (resp.status(), resp.headers().get("etag").map(|v| v.to_str().unwrap().trim_matches('"').to_string()))
        }
    };
    let audited = || -> i64 { api.db.read(|c| c.query_row("SELECT COUNT(*) FROM audit WHERE project_id = ?", [api.project.as_str()], |r| r.get(0))).unwrap() };
    api.set("development", "FLAG", "off").await;
    let (s, tag) = get("development", "digest=1", None).await;
    assert!(s == StatusCode::OK && tag.is_some());
    let before = audited();
    assert_eq!(get("development", "", tag.clone()).await, (StatusCode::NOT_MODIFIED, tag.clone()));
    // A revalidation is still a read for health and insights: one row a day per caller and folder.
    assert_eq!(audited(), before + 1);
    assert_eq!(get("development", "", tag.clone()).await.0, StatusCode::NOT_MODIFIED);
    assert_eq!(audited(), before + 1, "not again the same day");
    api.set("development", "NEW_FLAG", "on").await;
    let (s, moved) = get("development", "", tag.clone()).await;
    assert!(s == StatusCode::OK && moved.is_some() && moved != tag);
    // An admin's session too: its rows name its person (`usr_…`), not `operator`.
    let as_admin = || {
        let mut r = Request::get(format!("/v1/secrets/projects/{}/environments/development/values", api.project)).header("if-none-match", format!("\"{}\"", moved.as_deref().unwrap())).body(Body::empty()).unwrap();
        r.extensions_mut().insert(roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until: 0, session: "ses_root".into() });
        r.extensions_mut().insert(roll_auth::Operator);
        let router = api.router.clone();
        async move { router.oneshot(r).await.unwrap().status() }
    };
    let before = audited();
    assert_eq!((as_admin().await, as_admin().await), (StatusCode::NOT_MODIFIED, StatusCode::NOT_MODIFIED));
    assert_eq!(audited(), before + 1, "an admin's session revalidates once a day too");
    // A live link counts its value as the product answers: unchanged, a 304; changed by the product
    // itself (a password reset through it), the digest moves once the fingerprint is read again
    // (within seconds), and at once when the product says so.
    let (_, production) = get("production", "digest=1", None).await;
    assert_eq!(get("production", "", production.clone()).await.0, StatusCode::NOT_MODIFIED, "the live value is as it was");
    // A product that doesn't answer for a moment leaves the digest as it was.
    api.fake.down.store(true, std::sync::atomic::Ordering::Relaxed);
    api.secrets.forget_live_fingerprints();
    let held = api.ok(Method::GET, "/environments/production/digest", None).await;
    api.fake.down.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(held["digest"].as_str(), production.as_deref(), "a passing error moves nothing");
    *api.fake.password.lock().unwrap() += 1;
    api.secrets.forget_live_fingerprints();
    let (s, reset) = get("production", "", production.clone()).await;
    assert!(s == StatusCode::OK && reset != production, "a password reset in the product moves it");
    *api.fake.password.lock().unwrap() += 1;
    api.secrets.source_changed("bucket", "assets").unwrap();
    assert_eq!(get("production", "", reset).await.0, StatusCode::OK, "a product that says so moves it at once");
    let (_, staging) = get("staging", "dynamic=false&digest=1", None).await;
    assert_eq!(get("staging", "", staging.clone()).await.0, StatusCode::OK, "it holds a dynamic key");
    assert_eq!(get("staging", "dynamic=false", staging.clone()).await.0, StatusCode::NOT_MODIFIED);
}

#[tokio::test]
async fn values_are_sealed_for_services_and_never_appear_in_the_audit_log() {
    let api = Api::new().await;
    let imported = api.ok(Method::POST, "/environments/production/import", Some(json!({ "dotenv": "# stripe\nSTRIPE_KEY=sk_live_123\nexport PORT=8080\n" }))).await;
    assert_eq!(imported["items"].as_array().unwrap().len(), 2);
    let s = api.ok(Method::GET, "/environments/production/secrets/STRIPE_KEY", None).await;
    assert_eq!(s["comment"], "stripe");
    let (_, text) = api.call(Method::GET, "/environments/production/values?format=dotenv", None).await;
    assert_eq!(text, "PORT=8080\nSTRIPE_KEY=sk_live_123\n");

    let sk = [9u8; 32];
    let r = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web", "seal_to": roll_secrets::crypto::public_key(&sk) }))).await;
    assert!(!r.to_string().contains("sk_live_123"));
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(r["sealed"].clone()).unwrap();
    let plain = roll_secrets::crypto::open_sealed(&sk, r["context"].as_str().unwrap(), &sealed).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap()["STRIPE_KEY"], "sk_live_123");
    assert_eq!(r["context"], format!("roll-secrets:{}:production:app:web", api.project), "clients from before seal_version 2");

    let audit = api.ok(Method::GET, "/audit", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(&actions[..3], ["secrets.resolve", "secrets.export", "secrets.write"]);
    assert_eq!(audit[0]["summary"], "resolved 2 values for app:web");
    assert!(!audit.to_string().contains("sk_live_123"));

    // From seal_version 2 the box names the folder (in its one spelling): one sealed for another
    // folder of the environment doesn't open as this one.
    let ask = |path: &str| json!({ "consumer": "app:web", "path": path, "seal_to": roll_secrets::crypto::public_key(&sk), "seal_version": 2 });
    let (root, api_folder) = (api.ok(Method::POST, "/environments/production/resolve", Some(ask("/"))).await, api.ok(Method::POST, "/environments/production/resolve", Some(ask("/api/"))).await);
    assert_eq!(api_folder["context"], format!("roll-secrets:v2:{}:production:/api:app:web", api.project));
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(api_folder["sealed"].clone()).unwrap();
    assert!(roll_secrets::crypto::open_sealed(&sk, root["context"].as_str().unwrap(), &sealed).is_err());
    assert!(roll_secrets::crypto::open_sealed(&sk, api_folder["context"].as_str().unwrap(), &sealed).is_ok());

    // Other managers' JSON exports import too.
    let j = api.ok(Method::POST, "/environments/staging/import", Some(json!({ "json": [{ "key": "FROM_DOPPLER", "value": "d" }, { "key": "PORT", "value": 8080 }] }))).await;
    assert_eq!(j["items"].as_array().unwrap().len(), 2);
        // `replace` makes the folder match the file, deletions included, in one change.
    let r = api.ok(Method::POST, "/environments/production/import", Some(json!({ "dotenv": "STRIPE_KEY=sk_live_123\n", "replace": true }))).await;
    assert_eq!((r["items"][0]["key"].as_str(), r["items"][0]["what"][0].as_str()), (Some("PORT"), Some("deleted")));
    // It never blanks or deletes a key its caller can't reveal: an older `roll secrets edit`
    // wrote a sensitive key it wasn't shown as `KEY=`, and a file without it says nothing of it.
    api.ok(Method::PUT, "/environments/production/secrets/FAKE_SENSITIVE", Some(json!({ "value": "sk_test_fake", "tags": ["sensitive"] }))).await;
    for dotenv in ["STRIPE_KEY=sk_live_123\nFAKE_SENSITIVE=\nLOG_LEVEL=debug\n", "STRIPE_KEY=sk_live_123\n"] {
        let r = api.ok(Method::POST, "/environments/production/import", Some(json!({ "dotenv": dotenv, "replace": true }))).await;
        assert_eq!(r["kept"], json!(["FAKE_SENSITIVE"]), "{r}");
        assert!(r["warnings"].to_string().contains("FAKE_SENSITIVE"), "{r}");
    }
    let listed = api.ok(Method::GET, "/environments/production/secrets", None).await;
    let kept = listed.as_array().unwrap().iter().find(|s| s["key"] == "FAKE_SENSITIVE").unwrap();
    assert_eq!(kept["version"], 1, "{listed}");
}

/// A P-256 seal key (`roll-seal-v2-p256`, what a FIPS build seals with) gets a `v: 2` box that
/// opens only with that key, for what was asked; a key of neither format is refused before
/// anything is read.
#[tokio::test]
async fn a_resolve_sealed_to_a_p256_key_opens_with_it() {
    let api = Api::new().await;
    api.ok(Method::POST, "/environments/production/import", Some(json!({ "dotenv": "STRIPE_KEY=sk_live_123\n" }))).await;
    let sk = [7u8; 32];
    let public = roll_secrets::crypto::public_key_in(roll_secrets::crypto::SealFormat::P256, &sk);
    let r = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web", "path": "/", "seal_to": public, "seal_version": 2 }))).await;
    assert!(!r.to_string().contains("sk_live_123"));
    assert_eq!(r["context"], format!("roll-secrets:v2:{}:production:/:app:web", api.project));
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(r["sealed"].clone()).unwrap();
    assert_eq!((sealed.v, sealed.epk.len()), (2, 87));
    let plain = roll_secrets::crypto::open_sealed(&sk, r["context"].as_str().unwrap(), &sealed).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&plain).unwrap()["STRIPE_KEY"], "sk_live_123");
    assert!(roll_secrets::crypto::open_sealed(&[8u8; 32], r["context"].as_str().unwrap(), &sealed).is_err(), "another key");
    // A compressed point is neither format: refused, and nothing was read for it.
    let (status, _) = api.call(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web", "seal_to": &public[..44] }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert_eq!(audit.as_array().unwrap().iter().filter(|a| a["action"] == "secrets.resolve").count(), 1);
}

#[tokio::test]
async fn nothing_reaches_an_environment_its_caller_cannot_read() {
    let api = Api::new().await;
    api.set("production", "DB_PASSWORD", "prod-pw").await;
    api.set("development", "REF", "${production.DB_PASSWORD}").await;
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(json!([{ "environment": "production", "path": "/" }]))).await;
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-1", "base": "production" }))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true }))).await;

    // Checks, sandboxes and previews resolve as untrusted consumers, which may not touch protected
    // environments: not through a reference, an import or an ephemeral environment's base either.
    let body = || Some(json!({ "consumer": "check:acme/web#test", "untrusted": true }));
    let dev = api.ok(Method::POST, "/environments/development/resolve", body()).await;
    let staging = api.ok(Method::POST, "/environments/staging/resolve", body()).await;
    let preview = api.ok(Method::POST, "/environments/pr-1/resolve", body()).await;
    assert_eq!(dev["values"]["REF"], "${production.DB_PASSWORD}");
    assert_eq!(dev["problems"][0]["problem"], "production.DB_PASSWORD: no access to production");
    assert!(staging["values"].get("DB_PASSWORD").is_none() && preview["values"].get("DB_PASSWORD").is_none());
    let (s, _) = api.call(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "check:x", "untrusted": true }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // A preview's environment is untrusted itself: whoever reads it (an app's deploy as the
    // operator here) gets nothing from a protected base, unless it was made trusted.
    assert!(api.values("pr-1", "/").await["values"].get("DB_PASSWORD").is_none());
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-2", "base": "production", "trusted": true }))).await;
    assert_eq!(api.values("pr-2", "/").await["values"]["DB_PASSWORD"], "prod-pw");

    // A token for development can't make development an overlay of production, nor link a
    // resource (that's an admin's), nor see the fingerprint of what it can't reveal.
    let t = api.token(json!({ "name": "dev", "environments": ["development"], "actions": ["read", "reveal", "write", "delete"] }));
    let token = Some(t.as_str());
    // The token's own scope names development: deleting it is confirmed.
    let (s, _) = api.req(Method::DELETE, "/environments/development?confirm=development", None, token).await;
    assert_eq!(s, StatusCode::OK, "kept for the window");
    let (s, _) = api.req(Method::POST, "/environments", Some(json!({ "slug": "development", "base": "production" })), token).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let link = json!({ "link": { "kind": "bucket", "ref": "assets", "field": "url", "mode": "live" } });
    let (s, _) = api.req(Method::PUT, "/environments/development/secrets/URL", Some(link), token).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let reader = api.token(json!({ "name": "read", "actions": ["read"] }));
    let (_, list) = api.req(Method::GET, "/environments/staging/secrets", None, Some(reader.as_str())).await;
    assert_eq!(list[0]["fp"], "");
}

#[tokio::test]
async fn readers_share_a_folders_first_digest_only_with_the_same_permissions() {
    let api = Api::new().await;
    api.set("production", "DB_PASSWORD", "prod-pw").await;
    api.set("staging", "APP", "a").await;
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(json!([{ "environment": "production", "path": "/" }]))).await;
    // Staging through production's import for one, without it for the others.
    let wide = api.token(json!({ "name": "wide", "environments": ["staging", "production"], "actions": ["read", "reveal"] }));
    let narrow = api.token(json!({ "name": "narrow", "environments": ["staging"], "actions": ["read", "reveal"] }));
    let also = api.token(json!({ "name": "also", "environments": ["staging"], "actions": ["read", "reveal"] }));
    let digest = |token: String| {
        let api = &api;
        async move { api.req(Method::GET, "/environments/staging/digest", None, Some(&token)).await.1["digest"].as_str().unwrap().to_string() }
    };
    let (w, n) = (digest(wide.clone()).await, digest(narrow.clone()).await);
    assert_ne!(w, n);
    // A write elsewhere is a new state, and staging's digests come out as before: whoever computes
    // first after it, the others get their own, and the same permissions the same one.
    for round in 0..2 {
        api.set("development", "OTHER", &round.to_string()).await;
        let mut got = if round == 0 { vec![digest(wide.clone()).await, digest(narrow.clone()).await] } else { vec![digest(narrow.clone()).await, digest(wide.clone()).await] };
        if round == 1 {
            got.reverse();
        }
        got.push(digest(also.clone()).await);
        assert_eq!(got, [w.clone(), n.clone(), n.clone()], "round {round}");
    }
}

/// A scanner's budget is its token's, and each pusher's share of it: one pusher's spent minute is
/// refused (429, naming the budget and when it has room), counting nothing, while another pusher's
/// push through the same token goes on; and pushers made up one per call buy nothing past the
/// token's own budget (its calls here: its candidates are counted the same way, and spending them
/// takes 400,000 hashed candidates).
#[tokio::test]
async fn one_pusher_spends_its_share_and_made_up_pushers_only_the_tokens_budget() {
    let api = Api::new().await;
    use roll_secrets::leaks::{SCANS_PER_MINUTE, TOKEN_SCANS_PER_MINUTE};
    let scan = |pusher: &str| json!({ "candidates": [], "pusher": pusher, "refs": ["refs/heads/main"] });
    let minute = || api.db.now_ms().unwrap() / 60_000;
    // The budgets are a minute's: a run that crosses into the next minute is run again, with a
    // token of its own.
    for attempt in 0.. {
        let started = minute();
        let token = api.token(json!({ "name": format!("hook-{attempt}"), "actions": ["scan"] }));
        let mut shares = Vec::new();
        for _ in 0..SCANS_PER_MINUTE {
            shares.push(api.req(Method::POST, "/scan", Some(scan("alice")), Some(&token)).await.0);
        }
        let alice = api.req(Method::POST, "/scan", Some(scan("alice")), Some(&token)).await;
        let bob = api.req(Method::POST, "/scan", Some(scan("bob")), Some(&token)).await.0;
        // Each call names a new pusher: the token's minute is spent all the same.
        let mut made_up = Vec::new();
        for i in 0..TOKEN_SCANS_PER_MINUTE - SCANS_PER_MINUTE - 1 {
            made_up.push(api.req(Method::POST, "/scan", Some(scan(&format!("made-up-{i}"))), Some(&token)).await.0);
        }
        let again = api.req(Method::POST, "/scan", Some(scan("made-up-again")), Some(&token)).await;
        if minute() != started && attempt < 3 {
            continue;
        }
        assert!(shares.iter().chain(&made_up).all(|s| *s == StatusCode::OK), "{shares:?} {made_up:?}");
        let said = alice.1["error"].as_str().unwrap_or_default();
        assert!(alice.0 == StatusCode::TOO_MANY_REQUESTS && said.contains("for pusher alice") && said.contains("room again in"), "{alice:?}");
        assert_eq!(bob, StatusCode::OK, "bob's push isn't alice's");
        let said = again.1["error"].as_str().unwrap_or_default();
        assert!(again.0 == StatusCode::TOO_MANY_REQUESTS && said.contains("across every pusher its hook names"), "{again:?}");
        break;
    }
}

/// The candidates a scanner may try (what stops a scan token brute-forcing stored values through
/// `POST …/scan`): a pusher's half of its token's minute, the token's across every pusher it names.
/// The caps are lowered for the test; the constants are the defaults.
#[tokio::test]
async fn a_scanners_candidates_are_capped_per_pusher_and_per_token() {
    let api = Api::new().await;
    api.secrets.set_scan_candidates(100, 300);
    let scan = |pusher: &str, n: usize| json!({ "candidates": (0..n).map(|i| format!("fake-candidate-{i:08}")).collect::<Vec<_>>(), "pusher": pusher, "refs": ["refs/heads/main"] });
    let minute = || api.db.now_ms().unwrap() / 60_000;
    for attempt in 0.. {
        let started = minute();
        let token = api.token(json!({ "name": format!("hook-{attempt}"), "actions": ["scan"] }));
        let alice = api.req(Method::POST, "/scan", Some(scan("alice", 50)), Some(&token)).await.0;
        let alice_more = api.req(Method::POST, "/scan", Some(scan("alice", 1)), Some(&token)).await;
        let bob = api.req(Method::POST, "/scan", Some(scan("bob", 50)), Some(&token)).await.0;
        let carol = api.req(Method::POST, "/scan", Some(scan("carol", 1)), Some(&token)).await;
        if minute() != started && attempt < 3 {
            continue;
        }
        assert_eq!((alice, bob), (StatusCode::OK, StatusCode::OK));
        let said = alice_more.1["error"].as_str().unwrap_or_default();
        assert!(alice_more.0 == StatusCode::TOO_MANY_REQUESTS && said.contains("candidates tried a minute") && said.contains("for pusher alice"), "{alice_more:?}");
        let said = carol.1["error"].as_str().unwrap_or_default();
        assert!(carol.0 == StatusCode::TOO_MANY_REQUESTS && said.contains("across every pusher its hook names"), "{carol:?}");
        break;
    }
}

/// A login on the break-glass list is a pusher as one hook's token names it: `alice` is refused
/// until a hook has named alice, then bound to that hook's token (a scan-only one), not to a
/// reveal+scan token that named alice too, so that token can't break glass; the answer names the
/// hook's token; and the leak says the pusher is the hook's word.
#[tokio::test]
async fn a_break_glass_login_is_bound_to_the_hook_token_that_named_it() {
    let api = Api::new().await;
    let value = "fake-Kq8mZ3vT9xLr2WbN";
    api.set("production", "API_KEY", value).await;
    let (hook, other) = (api.token(json!({ "actions": ["scan"], "name": "git-hook" })), api.token(json!({ "actions": ["reveal", "scan"] })));
    let push = |breakglass: bool| json!({ "candidates": [value], "breakglass": breakglass, "pusher": "alice", "refs": ["refs/heads/main"] });
    let named = json!({ "candidates": [], "pusher": "alice", "refs": ["refs/heads/main"] });
    assert_eq!(api.req(Method::POST, "/scan", Some(named), Some(&other)).await.0, StatusCode::OK);
    let (s, e) = api.call(Method::PATCH, "", Some(json!({ "breakglass": ["alice"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only a token that may do more has named alice: {e}");
    assert_eq!(api.req(Method::POST, "/scan", Some(push(false)), Some(&hook)).await.0, StatusCode::OK);
    let set = api.ok(Method::PATCH, "", Some(json!({ "breakglass": ["alice"] }))).await;
    let bound = set["breakglass"][0].as_str().unwrap_or_default().to_string();
    let principal = bound.strip_prefix("alice@").filter(|t| t.starts_with("token:")).unwrap_or_else(|| panic!("{set}")).to_string();
    assert_eq!(set["breakglass"].as_array().map(Vec::len), Some(1), "only the hook that named alice: {set}");
    assert_eq!(set["breakglass_hooks"], json!({ principal.clone(): "git-hook" }), "{set}");

    let (s, e) = api.req(Method::POST, "/scan", Some(push(true)), Some(&other)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "another token naming alice isn't her hook: {e}");
    assert_eq!(api.req(Method::POST, "/scan", Some(push(true)), Some(&hook)).await.0, StatusCode::OK, "alice through her hook's token");
    let leaked = api.ok(Method::GET, "/audit?action=secrets.leaked", None).await;
    let summary = leaked[0]["summary"].as_str().unwrap_or_default();
    assert!(summary.contains(&format!("by alice (as {principal} says)")), "{leaked}");
    assert!(!leaked.to_string().contains(value), "never a value: {leaked}");
}

/// A hook's token is a hook as roll-access has it now, not as it was when it named a pusher: one
/// widened since (`PATCH /v1/access/tokens/{id}`, here `reveal`) binds no `breakglass alice`, and a
/// bare `alice` on a list set before logins were bound stops letting her through it.
#[tokio::test]
async fn a_hook_token_widened_after_naming_a_pusher_vouches_for_no_one() {
    let api = Api::new().await;
    let hook = api.token(json!({ "actions": ["scan"], "name": "git-hook" }));
    let push = |breakglass: bool| json!({ "candidates": [], "breakglass": breakglass, "pusher": "alice", "refs": ["refs/heads/main"] });
    assert_eq!(api.req(Method::POST, "/scan", Some(push(false)), Some(&hook)).await.0, StatusCode::OK);
    // A list from before logins were bound: a bare login, as an old server stored it.
    api.db.write(|c| c.execute("UPDATE projects SET breakglass = ? WHERE project_id = ?", [json!(["alice"]).to_string().as_str(), api.project.as_str()])).unwrap();
    assert_eq!(api.req(Method::POST, "/scan", Some(push(true)), Some(&hook)).await.0, StatusCode::OK, "alice through a scan-only hook");

    // The token gains reveal after naming alice.
    let rule = roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Scan, roll_secrets::Action::Reveal]);
    api.gate.tokens.lock().unwrap().get_mut(&hook).unwrap().scope = Arc::new(roll_auth::scope::Scope(vec![rule]));
    let (s, e) = api.req(Method::POST, "/scan", Some(push(true)), Some(&hook)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a token that may reveal vouches for no bare login: {e}");
    let (s, e) = api.call(Method::PATCH, "", Some(json!({ "breakglass": ["alice"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "nor binds one: {e}");
}

/// roll code's GitHub App checking a push to a repo on the project's canvas: a scanner of the
/// project and nothing more (a weak password inside a URL it knows is never tried), audited as the
/// installation with the pusher and ref, and a value it finds is a leak (`secrets.leaked`). A
/// scan-only token is told where, never the key; a short value is never found.
#[tokio::test]
async fn a_github_push_is_checked_by_a_scanner_and_a_value_found_is_a_leak() {
    let api = Api::new().await;
    let url = "postgres://app:hunter2@db.internal.example.com:5432/shop";
    let random = "Zq7vR2mXk9LpT4wB8nC1sD6fG3hJ5yUe";
    api.set("production", "DB_URL", url).await;
    api.set("production", "API_KEY", random).await;
    let push = roll_secrets::leaks::Push { breakglass: false, pusher: Some("octo".into()), refs: vec!["refs/heads/pay".into()] };
    let found = api.secrets.scan_pushed(&api.project, "acme/app", "github:7:acme/app", &[url.to_string(), random.to_string()], &push).unwrap();
    assert_eq!(found, [(1, roll_secrets::Leak { key: "API_KEY".into(), environment: "production".into(), path: "/".into() }, false)]);
    let scans = api.ok(Method::GET, "/audit?action=secrets.scan", None).await;
    assert_eq!(scans[0]["actor"], "github:7:acme/app");
    assert!(scans[0]["summary"].as_str().unwrap().contains("by octo (as github:7:acme/app says) to refs/heads/pay"), "{scans}");
    let leaked = api.ok(Method::GET, "/audit?action=secrets.leaked", None).await;
    assert_eq!(leaked[0]["keys"], json!(["API_KEY"]), "{leaked}");
    // Through the route, a scan-only token isn't told the key.
    let token = api.token(json!({ "actions": ["scan"] }));
    let (s, found) = api.req(Method::POST, "/scan", Some(json!({ "candidates": [url, random] })), Some(&token)).await;
    assert_eq!((s, found.clone()), (StatusCode::OK, json!([{ "index": 1, "environment": "production" }])), "{found}");
    // A short value is never found by its fingerprint.
    api.set("development", "PORT", "8080").await;
    let candidates = [random, "8080", "something-else"].map(String::from);
    assert_eq!(api.secrets.leaks(&api.project, &candidates).unwrap(), [roll_secrets::Leak { key: "API_KEY".into(), environment: "production".into(), path: "/".into() }]);
}

#[tokio::test]
async fn validity_checks_ask_each_provider_once_and_only_when_an_admin_turned_them_on() {
    let api = Api::new().await;
    let c = creds();
    let (roll_live, roll_decoy, roll_gone) = (api.gate.checksummed(false), api.gate.checksummed(true), roll_auth::credentials::new_secret("rlt_"));
    let probe = |v: &str| json!({ "value": v });
    let body = json!({ "credentials": [
        probe(&c.github_live), probe(&c.github_dead), probe(&c.github_moved), { "value": c.aws_id, "pair": c.aws_secret },
        probe(&c.stripe), probe(&c.slack), probe(&c.openai), probe(&c.anthropic), probe("not a credential at all"), probe(&c.github_live),
        probe(&roll_live), probe(&roll_decoy), probe(&roll_gone),
    ] });
    let asked = || api.sent.9.0.lock().unwrap().clone();
    // Off by default: nothing is asked.
    assert_eq!(api.ok(Method::GET, "", None).await["validity_checks"], "off");
    let v = api.ok(Method::POST, "/validity", Some(body.clone())).await;
    assert_eq!((v["validity_checks"].as_str(), v["results"].as_array().map(Vec::len)), (Some("off"), Some(0)));
    assert!(asked().is_empty());
    // Turning them on is an admin's.
    let writer = api.token(json!({ "actions": ["read", "write"] }));
    let (s, _) = api.req(Method::PATCH, "", Some(json!({ "validity_checks": "on" })), Some(&writer)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(api.ok(Method::PATCH, "", Some(json!({ "validity_checks": "on" }))).await["validity_checks"], "on");

    let v = api.ok(Method::POST, "/validity", Some(body.clone())).await;
    let r = |i: usize| (v["results"][i]["result"].as_str().unwrap(), v["results"][i]["account"].as_str(), v["results"][i]["rotator"].as_str());
    assert_eq!(r(0), ("live", Some("roll-fixture"), Some("github-app")));
    assert_eq!(r(1), ("invalid", None, None));
    assert_eq!(r(2), ("unknown", None, None), "a redirect isn't followed, so nothing is known");
    // An AWS key isn't tried (STS is what canaries alert on): its account is read from its id.
    let account = roll_auth::credentials::aws_account(&c.aws_id).unwrap();
    assert_eq!(r(3), ("unknown", Some(account.as_str()), None));
    assert_eq!([r(4).0, r(5).0, r(6).0, r(7).0], ["live"; 4]);
    assert_eq!(r(5).1, Some("T0ROLLFIX"));
    assert_eq!((r(8).0, v["results"][8]["why"].as_str()), ("unknown", Some("roll can't check this kind of credential")));
    assert_eq!(v["results"][9], v["results"][0], "a repeat is the first one's answer");
    // Every roll token gets one answer, never looked up: a real one and a decoy read the same,
    // byte for byte, but for their fingerprints.
    let same = |i: usize| {
        let mut a = v["results"][i].clone();
        a.as_object_mut().unwrap().remove("fingerprint");
        serde_json::to_vec(&a).unwrap()
    };
    assert_eq!((r(10), v["results"][10]["why"].as_str()), (("unknown", None, None), Some("a roll token: roll revokes it when it lands")));
    assert_eq!(same(10), same(11), "a real token and a decoy are told apart");
    assert_eq!(same(10), same(12));
    // One request per credential a provider was asked about, to its own host, carrying only the
    // credential: none to STS.
    let sent = asked();
    assert_eq!(sent.len(), 7, "{sent:?}");
    for (url, headers) in &sent {
        assert_ne!(url, "https://sts.amazonaws.com/");
        let allowed: &[&str] = if url == "https://api.anthropic.com/v1/models" { &["x-api-key", "anthropic-version"] } else { &["authorization", "accept"] };
        assert!(headers.iter().all(|h| allowed.contains(&h.as_str())), "{url}: {headers:?}");
    }
    // Kept: asking again asks nobody, and the answer is there by fingerprint.
    api.ok(Method::POST, "/validity", Some(body)).await;
    assert_eq!(asked().len(), 7);
    let fp = v["results"][0]["fingerprint"].as_str().unwrap();
    let kept = api.ok(Method::GET, &format!("/unstored/{fp}"), None).await;
    assert_eq!((kept["result"].as_str(), kept["kind"].as_str()), (Some("live"), Some("a GitHub token")));
    // Each check is audited with kind, fingerprint and result, never the value; roll's tokens and
    // the AWS key asked nobody, so they have none, and nothing is kept for them.
    let audit = api.ok(Method::GET, "/audit?action=secrets.validity", None).await;
    assert_eq!(audit.as_array().unwrap().len(), 7, "{audit}");
    let (s, _) = api.call(Method::GET, &format!("/unstored/{}", v["results"][11]["fingerprint"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "the decoy isn't kept");
    let text = api.ok(Method::GET, "/audit", None).await.to_string() + &v.to_string();
    assert!(text.contains(fp) && text.contains("a GitHub token") && text.contains("live"));
    for value in [&c.github_live, &c.aws_id, &c.aws_secret, &c.stripe, &c.slack, &c.openai, &c.anthropic, &roll_live, &roll_decoy] {
        assert!(!text.contains(value.as_str()), "a value got out");
    }
    assert!(!audit.to_string().contains(v["results"][11]["fingerprint"].as_str().unwrap()), "the decoy");
}

#[tokio::test]
async fn an_aws_key_is_tried_only_when_the_operator_allows_and_a_canary_never() {
    let api = Api::new().await;
    let c = creds();
    api.ok(Method::PATCH, "", Some(json!({ "validity_checks": "on" }))).await;
    // A canarytokens.org account's key, with a secret next to it.
    let canary = fake_aws_key_id(52_310_077_262);
    let body = json!({ "credentials": [{ "value": canary, "pair": c.aws_secret }, { "value": c.aws_id, "pair": c.aws_secret }, { "value": c.github_live }] });
    let operator = roll_secrets::validity::Canaries::parse(&format!("github:someone, {}", roll_auth::credentials::fingerprint(&c.github_live))).unwrap();
    api.secrets.set_validity_settings(roll_secrets::validity::Settings { aws_live: true, canaries: operator });
    let v = api.ok(Method::POST, "/validity", Some(body)).await;
    let r = |i: usize| (v["results"][i]["result"].as_str().unwrap(), v["results"][i]["account"].as_str());
    assert_eq!(r(0), ("unknown", Some("052310077262")));
    assert!(v["results"][0]["why"].as_str().unwrap().contains("canary"));
    assert_eq!(r(1), ("live", Some("123456789012")), "signed with the pair next to it");
    assert_eq!(r(2).0, "unknown", "a fingerprint the operator listed is never tried");
    // Only the allowed AWS key reached STS, and nothing reached GitHub.
    let sent: Vec<String> = api.sent.9.0.lock().unwrap().iter().map(|(u, _)| u.clone()).collect();
    assert_eq!(sent, ["https://sts.amazonaws.com/"]);
    assert!(roll_secrets::validity::Canaries::parse("aws").is_err() && roll_secrets::validity::Canaries::parse("sha256:short").is_err());
}

/// An AWS key id carrying `account` (the encoding `aws_account` reads), built here: no real key's
/// shape is in the repo.
fn fake_aws_key_id(account: u64) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bits = (account << 7) << 2;
    let head: String = (0..10).rev().map(|i| ALPHABET[((bits >> (i * 5)) & 31) as usize] as char).collect();
    format!("AKIA{head}ROLLFX")
}

#[tokio::test]
async fn a_shared_value_opens_as_many_times_as_allowed_and_the_server_never_holds_it() {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    let api = Api::new().await;
    // The client encrypts; the key would be in the link's #fragment.
    let (key, nonce) = ([3u8; 32], [5u8; 12]);
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).unwrap();
    let ct = cipher.encrypt(&nonce.into(), Payload { msg: b"hunter2-staging-db", aad: b"roll-share-v1" }).unwrap();
    let blob = B64.encode([&nonce[..], &ct].concat());
    let share = api.ok(Method::POST, "/shares", Some(json!({ "ciphertext": blob, "note": "the staging db", "views": 2, "ttl_minutes": 60 }))).await;
    let id = share["id"].as_str().unwrap();

    // Looking at the link uses nothing up; each open does, and the last one drops it.
    let (_, peek) = api.call(Method::GET, &format!("/v1/secrets/shares/{id}"), None).await;
    assert_eq!((peek["note"].as_str(), peek["views_left"].as_i64()), (Some("the staging db"), Some(2)));
    for _ in 0..2 {
        let (s, opened) = api.call(Method::POST, &format!("/v1/secrets/shares/{id}/open"), None).await;
        assert_eq!(s, StatusCode::OK);
        let raw = B64.decode(opened["ciphertext"].as_str().unwrap()).unwrap();
        let plain = cipher.decrypt(raw[..12].into(), Payload { msg: &raw[12..], aad: b"roll-share-v1" }).unwrap();
        assert_eq!(plain, b"hunter2-staging-db");
    }
    let (s, _) = api.call(Method::POST, &format!("/v1/secrets/shares/{id}/open"), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let list = api.ok(Method::GET, "/shares", None).await;
    assert_eq!((list[0]["open"].as_bool(), list[0]["views_left"].as_i64()), (Some(false), Some(0)));
    let audit = api.ok(Method::GET, "/audit?action=share", None).await;
    assert_eq!(audit.as_array().unwrap().len(), 3, "created and opened twice");

    // One `roll secrets share` made through `roll login` (her consented connection) is hers in
    // the dashboard too: a developer, she revokes it from her session. A token with no person
    // that may read the project can't.
    let p = api.project.clone();
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "ada@example.com", "role": "developer" }))).await;
    let invite = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.as_ada(Method::POST, &format!("/v1/workspace/invites/{invite}/accept"), None).await.0, StatusCode::OK);
    api.set("staging", "FAKE_KEY", "fake-value").await;
    let (cli, _) = api.gate.grant("roll login", roll_secrets::access::rule(&p, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), Some("usr_ada"));
    api.gate.signed_in(&cli, true);
    let (s, hers) = api.req(Method::POST, "/shares", Some(json!({ "ciphertext": blob, "from": { "environment": "staging", "path": "/", "key": "FAKE_KEY" } })), Some(&cli)).await;
    assert_eq!(s, StatusCode::CREATED, "{hers}");
    let revoke = format!("/v1/secrets/projects/{p}/shares/{}", hers["id"].as_str().unwrap());
    let reader = api.token(json!({ "name": "reader", "actions": ["read"] }));
    assert_eq!(api.req(Method::DELETE, &revoke, None, Some(&reader)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.as_ada(Method::DELETE, &revoke, None).await.0, StatusCode::NO_CONTENT);
}

/// docs/accounts.md, "Offboarding": a disabled person (an admin, SCIM) keeps their memberships,
/// but what they handed out ends anyway. Their one-time share refuses to open (it checks its
/// maker), and rolld's offboarding hook revokes their dynamic credential now, not at its TTL,
/// checking only the projects holding what they made: never root's unrelated project with root's
/// own open share. Enabled again, they get nothing back.
#[tokio::test]
async fn a_disabled_persons_share_refuses_to_open_and_their_leases_are_revoked() {
    use base64::Engine as _;
    let api = Api::new().await;
    let p = api.project.clone();
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "ada@example.com", "role": "admin" }))).await;
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.as_ada(Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/TEMP_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic" } }))).await;
    let at = |rest: &str| format!("/v1/secrets/projects/{p}{rest}");
    let (s, got) = api.as_ada(Method::POST, &at("/environments/staging/resolve"), Some(json!({ "consumer": "app:laptop" }))).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    let key = got["values"]["TEMP_KEY"].as_str().unwrap().to_string();
    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 40]);
    let (s, share) = api.as_ada(Method::POST, &at("/shares"), Some(json!({ "ciphertext": blob, "note": "for the contractor" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{share}");
    let open = format!("/v1/secrets/shares/{}/open", share["id"].as_str().unwrap());
    let (_, unrelated) = api.signed_in("root", true, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "root-shop" }))).await;
    let (s, e) = api.signed_in("root", true, Method::POST, &format!("/v1/secrets/projects/{}/shares", unrelated["id"].as_str().unwrap()), Some(json!({ "ciphertext": blob }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");

    *api.people.disabled.lock().unwrap() = true;
    assert_eq!(api.call(Method::POST, &open, None).await.0, StatusCode::NOT_FOUND, "a disabled maker's share ends unopened");
    assert!(api.fake.live_keys.lock().unwrap().contains(&key), "until the hook runs, the credential is live");
    let rechecks = api.secrets.metrics().unwrap().member_rechecks;
    api.secrets.person_offboarded("usr_ada").unwrap();
    assert_eq!(api.secrets.metrics().unwrap().member_rechecks, rechecks + 1, "only her own project is checked, not root's");
    assert!(!api.fake.live_keys.lock().unwrap().contains(&key), "revoked now, not at its TTL");
    let leases = api.ok(Method::GET, "/leases", None).await;
    assert!(leases.as_array().unwrap().iter().all(|l| !l["revoked_at"].is_null()), "{leases}");

    *api.people.disabled.lock().unwrap() = false;
    api.secrets.person_offboarded("usr_ada").unwrap();
    assert_eq!(api.call(Method::POST, &open, None).await.0, StatusCode::NOT_FOUND, "nothing comes back");
    assert!(!api.fake.live_keys.lock().unwrap().contains(&key));
}

/// A sync made again (the remedy for a stopped one, a Terraform replace, a restore) keeps updating
/// what its deleted predecessor made at the same place, so a rotated value still reaches it. The
/// team's own variable stays refused, another place adopts nothing, and two keys that are one name
/// at a platform that ignores case are refused (409) before anything is pushed.
#[tokio::test]
async fn a_sync_made_again_keeps_updating_what_its_predecessor_made() {
    let api = Api::new().await;
    api.set("staging", "DB_URL", "fake-db-1").await;
    api.set("staging", "STRIPE_KEY", "fake-stripe-1").await;
    api.set("staging", "THEIRS", "fake-roll-theirs").await;
    let make = |name: &str| json!({ "environment": "staging", "kind": "fake-store", "target": { "name": name } });
    let error_of = |listed: &Value, id: &Value| listed["syncs"].as_array().unwrap().iter().find(|s| s["id"] == *id).unwrap()["error"].as_str().unwrap_or_default().to_string();
    let first = api.ok(Method::POST, "/syncs", Some(make("ci"))).await;
    api.secrets.sweep().unwrap();
    assert_eq!((api.store.at("ci", "STRIPE_KEY").as_deref(), api.store.at("ci", "THEIRS").as_deref()), (Some("fake-stripe-1"), Some("their-value")));
    let first_id = first["id"].as_str().unwrap().to_string();
    api.ok(Method::DELETE, &format!("/syncs/{first_id}"), None).await;

    // Made again: it adopts what the first made there, so a rotation reaches the target.
    let again = api.ok(Method::POST, "/syncs", Some(make("ci"))).await;
    api.secrets.sweep().unwrap();
    api.set("staging", "STRIPE_KEY", "fake-stripe-2").await;
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!(api.store.at("ci", "STRIPE_KEY").as_deref(), Some("fake-stripe-2"), "the rotated value reached the target");
    assert_eq!(api.store.at("ci", "THEIRS").as_deref(), Some("their-value"), "never the team's own");
    let error = error_of(&api.ok(Method::GET, "/syncs", None).await, &again["id"]);
    assert!(error.contains("THEIRS: a variable of that name exists in the fake store and roll didn't make it") && !error.contains("STRIPE_KEY"), "{error}");
    let adopted = api.ok(Method::GET, "/audit?action=sync.adopt", None).await;
    assert!(adopted[0]["summary"].as_str().unwrap().contains(&format!("adopted 2 names that deleted sync {first_id} made")), "{adopted}");

    // Another place adopts nothing: where the team already has DB_URL, it stays theirs.
    api.ok(Method::DELETE, &format!("/syncs/{}", again["id"].as_str().unwrap()), None).await;
    api.store.held.lock().unwrap().insert(("ci-2".into(), "DB_URL".into()), "their-db".into());
    let elsewhere = api.ok(Method::POST, "/syncs", Some(make("ci-2"))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.store.at("ci-2", "DB_URL").as_deref(), Some("their-db"));
    assert!(error_of(&api.ok(Method::GET, "/syncs", None).await, &elsewhere["id"]).contains("DB_URL: a variable of that name exists"));

    // `db_url` and `DB_URL` are one variable there: removing one would delete the other's value.
    api.set("staging", "db_url", "fake-db-lower").await;
    for at in ["/syncs/preview", "/syncs"] {
        let (s, e) = api.call(Method::POST, at, Some(make("ci-3"))).await;
        assert_eq!((s, e["error"].as_str().map(|e| e.starts_with("DB_URL and db_url are one name at fake-store"))), (StatusCode::CONFLICT, Some(true)), "{at}: {e}");
    }
    api.secrets.sweep_due_syncs().unwrap();
    assert!(error_of(&api.ok(Method::GET, "/syncs", None).await, &elsewhere["id"]).starts_with("DB_URL and db_url are one name"), "a sync made before stops too");
    assert_eq!(api.store.at("ci-2", "DB_URL").as_deref(), Some("their-db"));
}

#[tokio::test]
async fn a_sync_pushes_each_change_once_removes_deleted_keys_and_is_audited() {
    let api = Api::new().await;
    api.set("staging", "DB_URL", "postgres://db").await;
    api.set("staging", "STRIPE_KEY", "sk_live_123").await;
    api.set("staging", "PLATFORM_TOKEN", "tok_platform_1").await;
    // Before it exists: what it would push (names only), its credential kept out.
    let p = api.ok(Method::POST, "/syncs/preview", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" }, "keys": ["DB_URL", "STRIPE_KEY", "TYPO"] }))).await;
    assert_eq!(p, json!({ "names": ["DB_URL", "STRIPE_KEY"], "credentials": ["PLATFORM_TOKEN"], "missing_credentials": [], "unknown_keys": ["TYPO"] }));
    // A name the platform keeps for itself (Supabase's SUPABASE_) is refused when it's made.
    let (s, e) = api.call(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "prefix": "FAKE_", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("FAKE_DB_URL: FAKE_ is the platform's")));
    let s = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    let id = s["id"].as_str().unwrap().to_string();
    assert!(s["signing_secret"].as_str().unwrap().starts_with("whsec_"), "shown once: {s}");
    let pushes = |n: usize| api.sync.pushes.lock().unwrap()[n].clone();

    api.secrets.sweep().unwrap();
    let (values, changed, removed) = pushes(0);
    assert_eq!(values["STRIPE_KEY"], "sk_live_123");
    assert_eq!(values["credential:PLATFORM_TOKEN"], "tok_platform_1", "the platform's token, resolved at push time");
    assert!(!values.contains_key("PLATFORM_TOKEN"), "and never pushed itself");
    assert_eq!((changed, removed.len()), (vec!["DB_URL".to_string(), "STRIPE_KEY".into()], 0));
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1, "an unchanged environment isn't pushed again");
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (0, 0), "nothing changed: nothing is due");

    // A change marks the project's syncs due: the pass rolld runs every couple of seconds pushes it,
    // without waiting for the sweep.
    api.set("staging", "DB_URL", "postgres://db2").await;
    api.ok(Method::DELETE, "/environments/staging/secrets/STRIPE_KEY", None).await;
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (1, 0));
    let (values, changed, removed) = pushes(1);
    assert_eq!((values.len(), changed, removed), (2, vec!["DB_URL".to_string()], vec!["STRIPE_KEY".to_string()]));

    let listed = api.ok(Method::GET, "/syncs", None).await;
    assert_eq!((listed["syncs"][0]["status"].as_str(), listed["syncs"][0]["synced"].as_u64()), (Some("ok"), Some(1)));
    assert!(listed["syncs"][0].get("signing_secret").is_none());
    let audit = api.ok(Method::GET, &format!("/audit?actor=sync:{id}"), None).await;
    assert_eq!(audit[0]["action"], "sync.push");
    assert_eq!(audit[0]["keys"], json!(["DB_URL", "STRIPE_KEY"]));
    assert_eq!(audit.as_array().unwrap().len(), 2);
    assert!(!audit.to_string().contains("sk_live_123") && !audit.to_string().contains("postgres://"));

    // Names by a template beyond `prefix` (checked when it's made, the platform's own names too),
    // and a key removed in roll kept at the target.
    let templated = |template: &str| json!({ "environment": "staging", "kind": "fake", "target": { "name": "y", "token_key": "PLATFORM_TOKEN" }, "keys": ["DB_URL", "GONE"], "template": template, "keep_removed": true });
    for bad in ["{{key}}{{key}}", "{{env}}_{{key}}", "{{prefix}} {{key}}", "FAKE_{{key}}"] {
        assert_eq!(api.call(Method::POST, "/syncs", Some(templated(bad))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    api.set("staging", "GONE", "fake-gone").await;
    let p = api.ok(Method::POST, "/syncs/preview", Some(templated("{{ENVIRONMENT}}__{{key}}"))).await;
    assert_eq!(p["names"], json!(["STAGING__DB_URL", "STAGING__GONE"]));
    let kept = api.ok(Method::POST, "/syncs", Some(templated("{{ENVIRONMENT}}__{{key}}"))).await;
    assert_eq!((&kept["template"], &kept["keep_removed"]), (&json!("{{ENVIRONMENT}}__{{key}}"), &json!(true)));
    let before = api.sync.pushes.lock().unwrap().len();
    api.secrets.sweep().unwrap();
    let mine = |from: usize| api.sync.pushes.lock().unwrap()[from..].iter().find(|(v, ..)| v.keys().any(|k| k.starts_with("STAGING__"))).cloned().unwrap();
    assert_eq!(mine(before).1, vec!["STAGING__DB_URL".to_string(), "STAGING__GONE".into()]);
    let before = api.sync.pushes.lock().unwrap().len();
    api.ok(Method::DELETE, "/environments/staging/secrets/GONE", None).await;
    api.secrets.sweep().unwrap();
    assert!(api.sync.pushes.lock().unwrap()[before..].iter().all(|(_, _, removed)| !removed.iter().any(|r| r == "STAGING__GONE")), "kept at the target");
    let listed = api.ok(Method::GET, "/syncs", None).await;
    let shown = listed["syncs"].as_array().unwrap().iter().find(|x| x["id"] == kept["id"]).unwrap().clone();
    assert_eq!(shown["synced"], 1, "its stamps forget it, so it's pushed again if it comes back: {shown}");
    api.ok(Method::DELETE, &format!("/syncs/{}", kept["id"].as_str().unwrap()), None).await;

    // A change that only comes through a reference is pushed too.
    api.set("production", "HOST", "db.one").await;
    api.set("staging", "REF", "${production.HOST}/x").await;
    api.secrets.sweep().unwrap();
    api.set("production", "HOST", "db.two").await;
    api.secrets.sweep().unwrap();
    let (values, changed, _) = api.sync.pushes.lock().unwrap().last().cloned().unwrap();
    assert_eq!((values["REF"].as_str(), changed), ("db.two/x", vec!["REF".to_string()]));

    // Deleting a sync's folder stops the sync: what it pushed stays at the target (an empty folder
    // would otherwise remove every name it pushed there), and it says why.
    api.ok(Method::PUT, "/environments/staging/secrets/WEB_KEY?path=/services/web", Some(json!({ "value": "fake-web-value" }))).await;
    let web = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "path": "/services/web", "kind": "fake", "target": { "name": "web" } }))).await;
    api.secrets.sweep().unwrap();
    let before = api.sync.pushes.lock().unwrap().len();
    assert!(api.sync.pushes.lock().unwrap()[before - 1].0.contains_key("WEB_KEY"), "pushed once");
    api.ok(Method::DELETE, "/environments/staging/folders?path=/services/web", None).await;
    api.secrets.sweep_due_syncs().unwrap();
    api.secrets.sweep().unwrap();
    assert!(api.sync.pushes.lock().unwrap()[before..].iter().all(|(_, _, removed)| !removed.contains(&"WEB_KEY".to_string())), "nothing removed at the target");
    let listed = api.ok(Method::GET, "/syncs", None).await;
    let paused = listed["syncs"].as_array().unwrap().iter().find(|s| s["id"] == web["id"]).unwrap().clone();
    assert!(paused["paused_why"].as_str().is_some_and(|w| w.contains("its folder /services/web was deleted")), "{paused}");
}

/// A sync's credential decides where its values go (whose account, whose team), so only whoever
/// may make the sync chooses it (the 75th review, 1.1): a `write`-only, key-scoped token that sets
/// it to its own account's gets nothing pushed with it, and the sync pauses for an admin, once.
/// An admin's own change pushes; and a credential that isn't the folder's own (an import, a
/// reference) is refused.
#[tokio::test]
async fn a_sync_pushes_only_with_a_credential_whoever_may_make_it_chose() {
    use roll_secrets::Action;
    let api = Api::new().await;
    api.set("production", "TOKEN", "fake-admins-token").await;
    api.set("production", "A", "fake-a-1").await;
    let sync = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "x", "token_key": "TOKEN" } }))).await;
    let id = sync["id"].as_str().unwrap().to_string();
    api.secrets.sweep().unwrap();
    let last = || api.sync.pushes.lock().unwrap().last().cloned().unwrap().0;
    assert_eq!(last()["credential:TOKEN"], "fake-admins-token");

    // CI's token may write TOKEN (to rotate it) but not make syncs: it points TOKEN at its own account.
    let mut rule = roll_secrets::access::rule(&api.project, Some(vec!["production".into()]), None, &[Action::Read, Action::Write]);
    rule.keys = Some(vec!["TOKEN".into()]);
    let ci = api.gate.issue("ci", rule, None);
    let (s, e) = api.req(Method::PUT, "/environments/production/secrets/TOKEN", Some(json!({ "value": "fake-attackers-token" })), Some(&ci)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let pushes = api.sync.pushes.lock().unwrap().len();
    for v in ["fake-a-2", "fake-a-3"] {
        api.set("production", "A", v).await;
        api.secrets.sweep_due_syncs().unwrap();
    }
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushes, "nothing goes out with the attacker's token");
    let shown = api.ok(Method::GET, "/syncs", None).await["syncs"][0].clone();
    let why = shown["paused_why"].as_str().unwrap_or_default();
    assert!(why.starts_with("TOKEN, the fake sync's credential, was changed by token:") && why.contains("an admin resumes it") && !why.contains("fake-attackers"), "{shown}");
    let failed = api.ok(Method::GET, &format!("/audit?actor=sync:{id}&action=sync.push"), None).await;
    assert_eq!(failed.as_array().unwrap().iter().filter(|r| r["summary"].as_str().unwrap().contains("failed")).count(), 1, "one row for the pause: {failed}");
    let health = api.ok(Method::GET, "/health", None).await.to_string();
    assert!(health.contains("sync_stopped") && health.contains("was changed by token:"), "{health}");

    // An admin sets it back and resumes it: it pushes with theirs. Their own later change pushes
    // with no pause, since they may make the sync.
    api.set("production", "TOKEN", "fake-admins-token-2").await;
    api.ok(Method::PATCH, &format!("/syncs/{id}"), Some(json!({ "paused": false }))).await;
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!((last()["credential:TOKEN"].as_str(), last()["A"].as_str()), ("fake-admins-token-2", "fake-a-3"));
    api.set("production", "TOKEN", "fake-admins-token-3").await;
    api.set("production", "A", "fake-a-4").await;
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!(last()["credential:TOKEN"], "fake-admins-token-3");

    // A credential imported from another folder, or a reference, is never the sync's own.
    api.set("staging", "SHARED_TOKEN", "fake-shared-token").await;
    api.ok(Method::PUT, "/environments/production/imports?path=/", Some(json!([{ "environment": "staging", "path": "/" }]))).await;
    let imported = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "y", "token_key": "SHARED_TOKEN" } }))).await;
    let p = api.ok(Method::POST, "/syncs/preview", Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "y", "token_key": "SHARED_TOKEN" } }))).await;
    assert_eq!(p["missing_credentials"], json!(["SHARED_TOKEN"]), "{p}");
    api.set("production", "REF_TOKEN", "${staging.SHARED_TOKEN}").await;
    let referenced = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "z", "token_key": "REF_TOKEN" } }))).await;
    api.secrets.sweep().unwrap();
    let listed = api.ok(Method::GET, "/syncs", None).await;
    let error_of = |s: &Value| listed["syncs"].as_array().unwrap().iter().find(|x| x["id"] == s["id"]).unwrap()["error"].as_str().unwrap_or_default().to_string();
    assert!(error_of(&imported).contains("SHARED_TOKEN (the fake sync's credential) comes from staging:/, which this folder imports"), "{listed}");
    assert!(error_of(&referenced).contains("REF_TOKEN (the fake sync's credential) is a reference"), "{listed}");
    assert!(!api.sync.pushes.lock().unwrap().iter().any(|(v, ..)| v.values().any(|v| v == "fake-shared-token")));
}

/// A failing sync waits longer after each failure, is audited (and sends `sync.failed`) once per
/// new error rather than per try, and pauses after a day of failing (the 75th review, 2.3).
#[tokio::test]
async fn a_failing_sync_backs_off_says_so_once_and_pauses_after_a_day() {
    let api = Api::new().await;
    api.set("staging", "A", "fake-a").await;
    let sync = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "down" } }))).await;
    let id = sync["id"].as_str().unwrap().to_string();
    let state = || {
        let (id, now) = (id.clone(), api.db.now_ms().unwrap());
        api.db.read(move |c| c.query_row("SELECT failures, retry_at - ?, paused_why FROM syncs WHERE id = ?", code_sql::params![now, id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?)))).unwrap()
    };
    // Its wait passes (as time would): the next try.
    let due = || {
        let id = id.clone();
        api.db.write(move |c| c.execute("UPDATE syncs SET retry_at = 0 WHERE id = ?", [&id])).unwrap();
    };
    let rows = async || api.ok(Method::GET, &format!("/audit?actor=sync:{id}"), None).await.as_array().unwrap().len();
    api.secrets.sweep().unwrap();
    let (n, wait, _) = state();
    assert!(n == 1 && (4 * 60_000..=5 * 60_000).contains(&wait), "{n} {wait}");
    due();
    api.secrets.sweep().unwrap();
    let (n, wait, _) = state();
    assert!(n == 2 && (9 * 60_000..=10 * 60_000).contains(&wait), "twice as long: {n} {wait}");
    assert_eq!(rows().await, 1, "the same error again isn't news");
    assert!(api.secrets.sweep_due_syncs().unwrap() == (0, 0), "nothing tries it before its wait");
    // A day of failing: paused, said once more.
    let id2 = id.clone();
    api.db.write(move |c| c.execute("UPDATE syncs SET retry_at = 0, failing_since = failing_since - 86400000 WHERE id = ?", [&id2])).unwrap();
    api.secrets.sweep().unwrap();
    let (_, _, paused) = state();
    assert!(paused.as_deref().is_some_and(|w| w.starts_with("failing since ") && w.contains("fake down: 503") && w.ends_with("an admin resumes it once it's fixed")), "{paused:?}");
    assert_eq!(rows().await, 2);
    let events = api.ok(Method::GET, "/events?kinds=sync.failed", None).await;
    assert_eq!(events["events"].as_array().unwrap().len(), 2, "{events}");
}

/// `POST …/syncs/{id}/run` queues a push of every key and answers at once (202, `queued`), and
/// `PUT …/syncs/{id}` edits a sync under its id: a new target starts afresh there, and what it made
/// at the old one waits for a sync made again to it (the 75th review, 2.5 and 2.7).
#[tokio::test]
async fn a_sync_runs_from_a_queue_and_is_edited_in_place() {
    let api = Api::new().await;
    api.set("staging", "DB_URL", "fake-db").await;
    api.set("staging", "STRIPE_KEY", "fake-stripe").await;
    let sync = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake-store", "target": { "name": "ci" } }))).await;
    let id = sync["id"].as_str().unwrap().to_string();
    api.secrets.sweep().unwrap();
    let mut worker = api.secrets.worker(roll_secrets::Sweep::Syncs);
    let (s, queued) = api.call(Method::POST, &format!("/syncs/{id}/run"), None).await;
    assert_eq!((s, &queued["queued"]), (StatusCode::ACCEPTED, &json!(true)), "{queued}");
    tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("Syncs worker woke");
    assert!(api.secrets.sweep_delay(roll_secrets::Sweep::Syncs).unwrap() < std::time::Duration::from_secs(1));
    api.secrets.sweep_due_syncs().unwrap();
    let shown = api.ok(Method::GET, "/syncs", None).await["syncs"][0].clone();
    assert!(shown.get("queued").is_none() && shown["status"] == "ok", "{shown}");
    let ran = api.ok(Method::GET, &format!("/audit?actor=sync:{id}&action=sync.push"), None).await;
    assert_eq!(ran[0]["keys"], json!(["DB_URL", "STRIPE_KEY"]), "every key: {ran}");

    // Edited: another target and fewer keys, the same id.
    let (s, e) = api.call(Method::PUT, &format!("/syncs/{id}"), Some(json!({ "target": { "name": "ci-2" }, "keys": ["DB_URL"], "prefix": "APP_" }))).await;
    assert_eq!((s, e["id"].as_str(), e["prefix"].as_str()), (StatusCode::OK, Some(id.as_str()), Some("APP_")), "{e}");
    assert_eq!(api.call(Method::PUT, &format!("/syncs/{id}"), Some(json!({ "target": {} }))).await.0, StatusCode::BAD_REQUEST, "checked as making it is");
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!((api.store.at("ci-2", "APP_DB_URL").as_deref(), api.store.at("ci-2", "APP_STRIPE_KEY")), (Some("fake-db"), None));
    assert_eq!(api.store.at("ci", "STRIPE_KEY").as_deref(), Some("fake-stripe"), "the old target keeps what it had");
    let edited = api.ok(Method::GET, "/audit?action=sync.update", None).await;
    assert!(edited[0]["summary"].as_str().unwrap().contains(&format!("edited fake-store sync {id}: its target, keys, prefix; the 2 names it made at the old target wait")), "{edited}");
    // A sync made again at the old target adopts what this one made there.
    api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake-store", "target": { "name": "ci" } }))).await;
    api.set("staging", "STRIPE_KEY", "fake-stripe-2").await;
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!(api.store.at("ci", "STRIPE_KEY").as_deref(), Some("fake-stripe-2"));

    // Editing another's sync is making it (the 76th review, 1.1): an admin who can't reveal its
    // folder can't point it at a target of theirs, and one who can becomes its maker.
    use roll_secrets::Action;
    let admin_only = api.gate.issue("admin only", roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[Action::Read, Action::Admin]), None);
    let (s, e) = api.req(Method::PUT, &format!("/syncs/{id}"), Some(json!({ "target": { "name": "theirs" } })), Some(&admin_only)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    api.secrets.sweep_due_syncs().unwrap();
    assert_eq!(api.store.at("theirs", "APP_DB_URL"), None);
    let full = api.gate.issue("full", roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[Action::Read, Action::Reveal, Action::Admin]), None);
    let (s, e) = api.req(Method::PUT, &format!("/syncs/{id}"), Some(json!({ "target": { "name": "ci-3" }, "keys": ["DB_URL"], "prefix": "APP_" })), Some(&full)).await;
    assert!(s == StatusCode::OK && e["created_by"].as_str().is_some_and(|b| b.starts_with("token:")), "{s} {e}");
    let edited = api.ok(Method::GET, "/audit?action=sync.update", None).await;
    assert!(edited[0]["summary"].as_str().unwrap().contains("its maker is now token:"), "{edited}");
}

/// roll apps' purge of a service's folder (`Secrets::delete_folder_as_maker`), and its moved
/// service's link keys (`Secrets::delete_keys_as_maker`): deleted where
/// whoever deleted the service may delete it now, as the folder-delete route does it (a sync on it
/// pauses, the audit entry names the purge); kept where they may not, or where it needs a change
/// request, and the answer names which, with no value.
#[tokio::test]
async fn a_folder_deleted_as_its_maker_goes_only_where_they_may_now() {
    use roll_secrets::Action;
    let api = Api::new().await;
    for env in ["staging", "production"] {
        api.ok(Method::PUT, &format!("/environments/{env}/secrets/WEB_KEY?path=/services/web"), Some(json!({ "value": "fake-web-value" }))).await;
    }
    let sync = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "path": "/services/web", "kind": "fake", "target": { "name": "web" } }))).await;
    let (_, id) = api.gate.grant("purger", roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[Action::Read, Action::Delete]), None);
    // A moved service's link keys (`Secrets::delete_keys_as_maker`): only the named keys go, as the
    // one who offered the move may delete them now; the rest of the folder stays, and a retry is safe.
    let (_, mover) = api.gate.grant("mover", roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[Action::Read, Action::Write, Action::Delete]), None);
    for env in ["staging", "production"] {
        api.ok(Method::PUT, &format!("/environments/{env}/secrets/WEB_LINK?path=/services/web"), Some(json!({ "value": "fake-link-value" }))).await;
    }
    let keys = ["WEB_LINK".to_string(), "NOT_THERE".to_string()];
    let by = format!("token:{mover}");
    assert_eq!(api.secrets.delete_keys_as_maker(&api.project, "staging", "/services/web", &keys, &by, "apps:move:svc_web", true).unwrap(), Ok(1));
    assert_eq!(api.secrets.delete_keys_as_maker(&api.project, "staging", "/services/web", &keys, &by, "apps:move:svc_web", true).unwrap(), Ok(0));
    let staging = api.values("staging", "/services/web").await;
    assert!(staging["values"].get("WEB_LINK").is_none() && staging["values"]["WEB_KEY"] == "fake-web-value", "{staging}");
    let refused = api.secrets.delete_keys_as_maker(&api.project, "production", "/services/web", &keys, &by, "apps:move:svc_web", true).unwrap();
    assert!(matches!(&refused, Err(k) if k.name() == "forbidden") && !format!("{refused:?}").contains("fake-link-value"), "{refused:?}");
    assert!(matches!(api.secrets.delete_keys_as_maker(&api.project, "production", "/services/web", &keys, "usr_gone", "apps:move:svc_web", true).unwrap(), Err(k) if k.name() == "forbidden"));
    assert_eq!(api.values("production", "/services/web").await["values"]["WEB_LINK"], "fake-link-value");
    let done = api.secrets.delete_folder_as_maker(&api.project, "/services/web", &format!("token:{id}"), "apps:purge:svc_web", false).unwrap();
    assert_eq!(done.deleted, ["staging"], "{done:?}");
    assert!(matches!(&done.kept[..], [k] if k.environment == "production" && k.kept.name() == "forbidden"), "{done:?}");
    assert!(!format!("{done:?}").contains("fake-web-value"), "never a value: {done:?}");
    let listed = api.ok(Method::GET, "/syncs", None).await;
    let paused = listed["syncs"].as_array().unwrap().iter().find(|s| s["id"] == sync["id"]).unwrap().clone();
    assert!(paused["paused_why"].as_str().is_some_and(|w| w.contains("its folder /services/web was deleted")), "{paused}");
    let audit = api.ok(Method::GET, "/audit?env=staging", None).await;
    assert!(audit.as_array().unwrap().iter().any(|r| r["action"] == "folder.delete" && r["actor"] == "apps:purge:svc_web"), "{audit}");
    // A maker that's gone keeps it; a protected environment keeps it for a change request.
    let gone = api.secrets.delete_folder_as_maker(&api.project, "/services/web", "usr_gone", "apps:purge:svc_web", false).unwrap();
    assert!(gone.deleted.is_empty() && gone.kept.iter().map(|k| (k.environment.as_str(), k.kept.name())).eq([("production", "forbidden")]), "{gone:?}");
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let held = api.secrets.delete_folder_as_maker(&api.project, "/services/web", "operator", "apps:purge:svc_web", false).unwrap();
    assert!(held.deleted.is_empty() && held.kept.iter().map(|k| (k.environment.as_str(), k.kept.name())).eq([("production", "approval_required")]), "{held:?}");
    assert_eq!(api.values("production", "/services/web").await["values"]["WEB_KEY"], "fake-web-value");
    // Nowhere left to delete it: nothing to say.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;
    let rest = api.secrets.delete_folder_as_maker(&api.project, "/services/web", "operator", "apps:purge:svc_web", false).unwrap();
    assert_eq!(rest.deleted, ["production"]);
    assert_eq!(api.secrets.delete_folder_as_maker(&api.project, "/services/web", "operator", "apps:purge:svc_web", false).unwrap(), roll_secrets::FolderDeleted::default());
}

#[tokio::test]
async fn a_certificate_sync_pushes_a_pki_keys_certificate_on_issue_and_each_rotation_to_the_same_target() {
    let api = Api::new().await;
    api.secrets.set_public_api("https://roll.example".into());
    // It signs in as a project AWS role, assumed for each push.
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "certs", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let link = json!({ "kind": "pki", "ref": ca["id"], "field": "certificate", "mode": "managed", "options": { "names": "api.svc.internal", "rotate_days": 7 } });
    api.ok(Method::PUT, "/environments/production/secrets/TLS_CERT", Some(json!({ "link": link }))).await;
    api.set("production", "PLAIN", "fake-plain-value").await;
    // Only one managed pki key of its own folder, never in an untrusted environment.
    let sync = |env: &str, keys: Value| json!({ "environment": env, "kind": "fake-cert", "target": { "role": "certs" }, "keys": keys });
    for keys in [json!(["PLAIN"]), json!(["TLS_CERT", "PLAIN"]), Value::Null] {
        let (s, e) = api.call(Method::POST, "/syncs", Some(sync("production", keys))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    }
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-1", "base": "production" }))).await;
    let (s, e) = api.call(Method::POST, "/syncs", Some(sync("pr-1", json!(["TLS_CERT"])))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("untrusted"), "{e}");
    let made = api.ok(Method::POST, "/syncs", Some(sync("production", json!(["TLS_CERT"])))).await;
    let id = made["id"].as_str().unwrap().to_string();

    // On issue: the certificate the key holds, its private key and chain.
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (1, 0));
    let pushes = || api.certs.pushes.lock().unwrap().clone();
    let first = pushes()[0].clone();
    assert_eq!(first.0, api.values("production", "/").await["values"]["TLS_CERT"].as_str().unwrap());
    assert!(first.1.starts_with("-----BEGIN PRIVATE KEY-----") && first.2 == ca["certificate"].as_str().unwrap(), "{first:?}");
    assert_eq!((first.3.as_deref(), first.4.as_deref().is_some_and(|k| k.starts_with("ASIA"))), (None, true));
    assert_eq!(api.ok(Method::GET, "/syncs", None).await["syncs"][0]["remote_id"], "arn:fake:1");
    api.secrets.sweep().unwrap();
    assert_eq!(pushes().len(), 1, "an unchanged certificate isn't pushed again");

    // On rotation: the new certificate, to the same target.
    api.ok(Method::POST, "/environments/production/secrets/TLS_CERT/rotate", None).await;
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (1, 0));
    let second = pushes()[1].clone();
    assert!(second.0 != first.0 && second.1 != first.1);
    assert_eq!(second.3.as_deref(), Some("arn:fake:1"), "replacing what the first push made");

    // The private keys reached only the platform: not the audit log, not the events.
    let audit = api.ok(Method::GET, &format!("/audit?actor=sync:{id}"), None).await;
    assert_eq!((audit[0]["action"].as_str(), audit[0]["keys"].clone()), (Some("sync.push"), json!(["TLS_CERT"])));
    let everything = format!("{}{}", api.ok(Method::GET, "/audit", None).await, api.ok(Method::GET, "/events", None).await);
    for key in [&first.1, &second.1] {
        let line = key.lines().nth(1).unwrap();
        assert!(!everything.contains(line), "a private key in the audit or events");
    }

    // A sensitive key's private key never leaves through a certificate sync: not through a sibling
    // that shares its credential, nor through a forced run of a sync on the key itself.
    let key_link = json!({ "kind": "pki", "ref": ca["id"], "field": "private_key", "mode": "managed", "options": { "names": "api.svc.internal", "rotate_days": 7 } });
    api.ok(Method::PUT, "/environments/production/secrets/TLS_KEY", Some(json!({ "link": key_link }))).await;
    let on_key = api.ok(Method::POST, "/syncs", Some(sync("production", json!(["TLS_KEY"])))).await;
    api.ok(Method::PUT, "/environments/production/secrets/TLS_KEY", Some(json!({ "tags": ["sensitive"] }))).await;
    let (s, e) = api.call(Method::POST, "/syncs", Some(sync("production", json!(["TLS_CERT"])))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("TLS_KEY, which is sensitive"), "{s} {e}");
    let pushed = pushes().len();
    for sync in [id.as_str(), on_key["id"].as_str().unwrap()] {
        api.call(Method::POST, &format!("/syncs/{sync}/run"), None).await;
    }
    assert_eq!(pushes().len(), pushed, "neither run sent the certificate");
    api.ok(Method::DELETE, &format!("/syncs/{}", on_key["id"].as_str().unwrap()), None).await;

    // Deleting it with remove=true deletes the certificate at the target first; while the target
    // refuses (in use), the sync stays with its error.
    api.certs.in_use.store(true, std::sync::atomic::Ordering::SeqCst);
    let (s, e) = api.call(Method::DELETE, &format!("/syncs/{id}?remove=true"), None).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("in use"), "{e}");
    let kept = api.ok(Method::GET, "/syncs", None).await;
    assert!(kept["syncs"][0]["id"] == id.as_str() && kept["syncs"][0]["error"].as_str().unwrap().contains("arn:fake:1"), "{kept}");
    api.certs.in_use.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(api.call(Method::DELETE, &format!("/syncs/{id}?remove=true"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(*api.certs.removed.lock().unwrap(), ["arn:fake:1"]);
    assert!(api.ok(Method::GET, "/syncs", None).await["syncs"].as_array().unwrap().is_empty());
    let audit = api.ok(Method::GET, "/audit?action=sync.delete", None).await.to_string();
    assert!(audit.contains(&format!("deleted fake-cert sync {id} and removed arn:fake:1 from the target")), "{audit}");
}

#[tokio::test]
async fn the_audit_log_exports_and_streams_to_a_sink_without_values() {
    let api = Api::new().await;
    api.set("production", "BEFORE", "x-secret-before").await;
    let (s, _) = api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "http://10.0.0.1/hook" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let sink = api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "https://siem.example/roll" }))).await;
    assert!(sink["secret"].as_str().unwrap().starts_with("whsec_"));
    // From now on: rows after the sink was made, once each, in order.
    let mut worker = api.secrets.worker(roll_secrets::Sweep::Sinks);
    api.set("production", "STRIPE_KEY", "sk_live_never_sent").await;
    tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("Sinks worker woke");
    assert!(api.secrets.sweep_delay(roll_secrets::Sweep::Sinks).unwrap() < code_sql::Worker::SAFETY, "wake when the first row settles");
    api.values("production", "/").await;
    // Rows go out once they've settled (a late commit can't be skipped).
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert!(api.sent.0.lock().unwrap().is_empty());
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || {
        s.sweep().unwrap();
        s.sweep().unwrap();
    })
    .await
    .unwrap();
    let sent = api.sent.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one batch, not delivered twice");
    let actions: Vec<&str> = sent[0]["events"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    // The sweep's signed digest of the log goes out as its own event.
    assert_eq!(actions, ["sink.create", "secrets.write", "secrets.export", "audit.digest"]);
    assert!(sent[0]["events"][3]["digest"].as_str().is_some_and(|d| d.split('.').count() == 3));
    assert!(!serde_json::to_string(&sent).unwrap().contains("sk_live_never_sent"));
    // A SIEM's own format with its token, sealed: never shown again, sent only with the batch.
    assert_eq!(api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "https://splunk.example:8088/services/collector/event", "format": "splunk" }))).await.0, StatusCode::BAD_REQUEST, "a token is needed");
    let splunk = api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "https://splunk.example:8088/services/collector/event", "format": "splunk", "token": "hec-token-1" }))).await;
    assert_eq!(splunk["format"], "splunk");
    assert!(!api.ok(Method::GET, "/audit/sinks", None).await.to_string().contains("hec-token-1") && !splunk.to_string().contains("hec-token-1"));
    api.set("production", "AFTER", "x-after").await;
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let sent = api.sent.0.lock().unwrap().clone();
    let to_splunk = sent.iter().find(|b| b["format"] == "splunk").expect("a splunk batch");
    assert_eq!(to_splunk["token"], "hec-token-1");
    assert!(to_splunk["events"].as_array().unwrap().iter().any(|e| e["action"] == "secrets.write"));
    // Or a roll bucket: of the project's own canvas only.
    let (s, _) = api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "bucket:audit-archive" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let p = api.project.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/audit-archive"), Some(json!({ "x": 0, "y": 0 }))).await;
    let bucket = api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "bucket:audit-archive" }))).await;
    assert_eq!(bucket["url"], "bucket:audit-archive");
    // A topic of a stream on the canvas, the same way.
    let (s, _) = api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "stream:st_x/audit" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/stream/st_x"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (s, _) = api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "stream:st_x/bad topic" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "stream:st_x/audit" }))).await;
    // An index of a search cluster on the canvas, the same way (and a name Elasticsearch takes).
    assert_eq!(api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "search:cl_x/roll-audit" }))).await.0, StatusCode::BAD_REQUEST);
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/search/cl_x"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert_eq!(api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "search:cl_x/Roll Audit" }))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api.call(Method::POST, "/audit/sinks", Some(json!({ "url": "search:cl_x/.security" }))).await.0, StatusCode::BAD_REQUEST, "a system index");
    api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "search:cl_x/roll-audit" }))).await;
    // Taken off the canvas later, it gets nothing more: checked at every delivery.
    api.ok(Method::DELETE, &format!("/v1/workspace/projects/{p}/resources/bucket/audit-archive"), None).await;
    api.set("production", "AFTER", "x").await;
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    let before = api.sent.0.lock().unwrap().len();
    let sw = api.secrets.clone();
    tokio::task::spawn_blocking(move || sw.sweep().unwrap()).await.unwrap();
    let sinks = api.ok(Method::GET, "/audit/sinks", None).await;
    let b = sinks.as_array().unwrap().iter().find(|x| x["id"] == bucket["id"]).unwrap();
    assert_eq!((b["status"].as_str(), b["error"].as_str().is_some_and(|e| e.contains("isn't on this project's canvas"))), (Some("error"), true), "{b}");
    assert_eq!(api.sent.0.lock().unwrap().iter().skip(before).filter(|x| x["sink"] == bucket["id"]).count(), 0);

    let sweep = || async {
        let s = api.secrets.clone();
        tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    };
    let id = sink["id"].as_str().unwrap().to_string();
    let batches = |id: &str| api.sent.0.lock().unwrap().iter().filter(|b| b["sink"] == id && b.get("test").is_none()).cloned().collect::<Vec<_>>();
    // Made with the operator's token, as an admin's session's were before sinks recorded the
    // person: health says so, by its host.
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "operator_made" && f["key"] == id.as_str() && f["detail"].as_str().unwrap().contains("siem.example")), "{health}");
    // A test event goes as a batch does, and says whether it was taken.
    let t = api.ok(Method::POST, &format!("/audit/sinks/{id}/test"), Some(json!({}))).await;
    assert_eq!(t["ok"], true, "{t}");
    assert!(api.sent.0.lock().unwrap().iter().any(|b| b["sink"] == id.as_str() && b["test"] == true && b["events"][0]["action"] == "sink.test"));
    // Paused, it holds its rows (after its own sink.pause); resumed, it takes them.
    assert_eq!(api.ok(Method::PATCH, &format!("/audit/sinks/{id}"), Some(json!({ "paused": true }))).await["status"], "paused");
    sweep().await;
    let held = batches(&id).len();
    api.set("production", "HELD", "x-held").await;
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    sweep().await;
    assert_eq!(batches(&id).last().unwrap()["events"].as_array().unwrap().last().unwrap()["action"], "sink.pause");
    assert_eq!(batches(&id).len(), held, "nothing after its pause");
    api.ok(Method::PATCH, &format!("/audit/sinks/{id}"), Some(json!({ "paused": false }))).await;
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    sweep().await;
    assert!(batches(&id).last().unwrap()["events"].as_array().unwrap().iter().any(|e| e["action"] == "secrets.write" && e["keys"] == json!(["HELD"])));
    // Deleted, it first takes every row up to its own sink.delete (the ones just written too,
    // without waiting for them to settle), then goes.
    api.set("production", "LAST", "x-last").await;
    api.ok(Method::DELETE, &format!("/audit/sinks/{id}"), None).await;
    let listed = api.ok(Method::GET, "/audit/sinks", None).await;
    assert_eq!(listed.as_array().unwrap().iter().find(|x| x["id"] == id.as_str()).unwrap()["status"], "closing");
    sweep().await;
    let last: Vec<String> = batches(&id).last().unwrap()["events"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap().to_string()).collect();
    assert_eq!(last[last.len() - 2..], ["secrets.write", "sink.delete"], "{last:?}");
    assert!(!api.ok(Method::GET, "/audit/sinks", None).await.to_string().contains(&id), "gone once it took them");
    // An endpoint that answers 429 with `Retry-After` isn't tried again before then, past the
    // first backoff's minute; a peer never asks for longer than the longest backoff, nor anything
    // but seconds or a date.
    let busy = api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "https://busy.example/roll" }))).await;
    api.set("production", "BUSY", "x-busy").await;
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    let before = api.db.now_ms().unwrap();
    sweep().await;
    let listed = api.ok(Method::GET, "/audit/sinks", None).await;
    let b = listed.as_array().unwrap().iter().find(|x| x["id"] == busy["id"]).unwrap();
    let wait = b["retry_at"].as_i64().unwrap() - before;
    assert!(b["status"] == "error" && (600_000..660_000).contains(&wait), "{b}");
    let now = api.db.now_ms().unwrap();
    let date = |ms: i64| httpdate::fmt_http_date(std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms as u64));
    use roll_secrets::sinks::retry_after;
    assert!(retry_after(&date(now + 90_000), now).is_some_and(|w| (89_000..=90_000).contains(&w)));
    assert_eq!((retry_after(&date(now - 90_000), now), retry_after(&date(now + 86_400_000), now)), (Some(0), Some(3_600_000)));
    assert_eq!((retry_after("99999999999999999999999", now), retry_after("soon", now), retry_after("-5", now)), (Some(3_600_000), None, None));

    let (_, csv) = api.call(Method::GET, "/audit?format=csv", None).await;
    let csv = csv.as_str().unwrap();
    assert!(csv.starts_with("id,at,actor,action,") && csv.contains("\"secrets.export\"") && !csv.contains("sk_live"));
}

#[tokio::test]
async fn the_audit_log_is_a_signed_chain_that_shows_an_edit_and_a_deletion_and_starts_again_at_retentions_anchor() {
    let api = Api::new().await;
    for k in ["A", "B", "C", "D"] {
        api.set("production", k, "v").await;
    }
    api.values("production", "/").await;
    let sweep = |keep_ms: i64| {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_audit_chain(keep_ms).unwrap()).await.unwrap() }
    };
    assert_eq!(sweep(i64::MAX / 2).await, 1, "a digest of the chain so far");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["from"].as_i64(), v["through"].as_i64(), v["head"].as_i64()), (Some(true), Some(1), Some(5), Some(6)), "{v}");

    // A row edited in the database, and put back.
    let p = api.project.clone();
    let summary = |c: &code_sql::Conn<'_>| c.query_row("SELECT summary FROM audit WHERE project_id = ? AND seq = 3", [p.as_str()], |r| r.get::<_, String>(0));
    let original = api.db.read(summary).unwrap();
    let edit = |to: &str| api.db.write(|c| c.execute("UPDATE audit SET summary = ? WHERE project_id = ? AND seq = 3", [to, p.as_str()])).unwrap();
    edit("nothing happened");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["seq"].as_i64(), v["broken"]["reason"].as_str()), (Some(false), Some(3), Some("edited")), "{v}");
    edit(&original);
    assert_eq!(api.ok(Method::GET, "/audit/verify", None).await["ok"], true);
    // A row deleted: a gap.
    api.db.write(|c| c.execute("DELETE FROM audit WHERE project_id = ? AND seq = 4", [p.as_str()])).unwrap();
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["broken"]["seq"].as_i64(), v["broken"]["reason"].as_str()), (Some(4), Some("missing")), "{v}");

    // Retention cuts at the digest, which the log then starts from; the cut's own digest says so.
    api.set("production", "E", "v").await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert_eq!(sweep(0).await, 1);
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["from"].as_i64(), v["through"].as_i64(), v["digests"].as_i64()), (Some(true), Some(6), Some(7), Some(2)), "{v}");

    // Rows cut from the end and the head put back on the digest before them: the head's MAC needs
    // the deployment key.
    api.set("production", "F", "v").await;
    api.db.write(|c| c.execute("DELETE FROM audit WHERE project_id = ? AND seq = 9", [p.as_str()])).unwrap();
    api.db.write(|c| c.execute("UPDATE audit_heads SET seq = 8, hash = (SELECT hash FROM audit WHERE project_id = ? AND seq = 8) WHERE project_id = ?", [p.as_str(), p.as_str()])).unwrap();
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["seq"].as_i64(), v["broken"]["reason"].as_str()), (Some(false), Some(8), Some("head")), "{v}");

    // The whole log and its head deleted: it doesn't start again as a new one.
    api.db.write(|c| {
        c.execute("DELETE FROM audit WHERE project_id = ?", [p.as_str()])?;
        c.execute("DELETE FROM audit_heads WHERE project_id = ?", [p.as_str()])
    })
    .unwrap();
    let (s, _) = api.call(Method::PUT, "/environments/production/secrets/G", Some(json!({ "value": "v" }))).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "nothing is written over a deleted log");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["reason"].as_str()), (Some(false), Some("head")), "{v}");
}

/// A deployment key that opens none of the store's data keys (a typo, a rotation without the key
/// before it) serves nothing: every route answers 503 saying why, and no digest or issuer key is
/// made under it.
#[tokio::test]
async fn a_wrong_deployment_key_serves_nothing_and_makes_no_keys() {
    let api = Api::new().await;
    api.set("staging", "KEY", "fake-value").await;
    let signing_keys = || api.db.read(|c| c.query_row("SELECT (SELECT COUNT(*) FROM audit_keys) + (SELECT COUNT(*) FROM oidc_keys)", (), |r| r.get::<_, i64>(0))).unwrap();
    let before = signing_keys();
    let opts = Options { keyring: Ok(Keyring::new(&"w".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, clouds: Some(roll_secrets::clouds::Clouds { issuer: ISSUER_URL.into(), tokens: api.clouds.clone() }), kms: None, sts: None, outside: None, directory: None, github: None, workloads: None, gateways: None };
    let wrong = Arc::new(Secrets::new(api.db.clone(), api.ws.clone(), opts).unwrap());
    for path in ["/v1/secrets/health".to_string(), format!("/v1/secrets/projects/{}/environments/staging/values", api.project)] {
        let resp = roll_secrets::router(wrong.clone()).oneshot(Request::get(&path).body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        assert!(String::from_utf8_lossy(&body).contains("opens none of the store's data keys"), "{path}");
    }
    assert_eq!(signing_keys(), before);
}

#[tokio::test]
async fn an_old_head_put_back_over_cut_rows_leaves_a_gap_that_verify_reports_from_then_on() {
    let api = Api::new().await;
    api.set("production", "A", "v").await;
    let (now, hour) = (api.db.now_ms().unwrap(), 3_600_000);
    let sweep = |at: i64| {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_audit_chain_at(i64::MAX / 2, at).unwrap()).await.unwrap() }
    };
    assert_eq!(sweep(now).await, 1);
    // A database writer copies the head...
    let p = api.project.clone();
    type Head = (i64, String, i64, i64, i64, i64, Option<String>);
    let copy: Head = api.db.read(|c| c.query_row("SELECT seq, hash, at, digest_seq, digest_at, start_seq, mac FROM audit_heads WHERE project_id = ?", [p.as_str()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))).unwrap();
    // ...roll writes more and signs it an hour later...
    api.set("production", "B", "v").await;
    assert_eq!(sweep(now + hour + 1).await, 1);
    api.set("production", "C", "v").await;
    // ...and they delete all of it, the digest too, and put the copy back. Its MAC holds.
    api.db.write(|c| c.execute("DELETE FROM audit WHERE project_id = ? AND seq > ?", code_sql::params![p, copy.0])).unwrap();
    let (seq, hash, at, digest_seq, digest_at, start, mac) = copy.clone();
    api.db.write(|c| c.execute("UPDATE audit_heads SET seq = ?, hash = ?, at = ?, digest_seq = ?, digest_at = ?, start_seq = ?, mac = ? WHERE project_id = ?", code_sql::params![seq, hash, at, digest_seq, digest_at, start, mac, p])).unwrap();
    assert_eq!(api.ok(Method::GET, "/audit/verify", None).await["ok"], true, "the copy passes until roll signs again");

    // Roll's next digest finds its newest one too old to vouch for what's after it, and says so;
    // verify reports the gap through later hours and later digests.
    assert_eq!(sweep(now + 3 * hour).await, 1);
    for later in [5, 9, 30] {
        let v = api.ok(Method::GET, "/audit/verify", None).await;
        assert_eq!((v["ok"].as_bool(), v["broken"]["reason"].as_str()), (Some(false), Some("gap")), "{v}");
        assert!(v["broken"]["seq"].as_i64().is_some_and(|s| s > copy.0), "{v}");
        assert_eq!(sweep(now + later * hour).await, 1);
    }
    assert_eq!(api.ok(Method::GET, "/audit/verify", None).await["broken"]["reason"], "gap");
}

#[tokio::test]
async fn a_signing_key_added_to_the_database_vouches_for_no_digest_and_isnt_published() {
    use base64::Engine as _;
    use roll_crypto::ring::signature::KeyPair as _;
    use roll_secrets::chain;
    let api = Api::new().await;
    api.set("production", "A", "v").await;
    api.set("production", "B", "v").await;
    sweep_chain(&api).await;

    // A database writer adds a digest key of their own, older than roll's so roll's still signs...
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let der = roll_crypto::ring::signature::Ed25519KeyPair::generate_pkcs8(&roll_crypto::ring::rand::SystemRandom::new()).unwrap();
    let pair = roll_crypto::ring::signature::Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
    let x = b64(pair.public_key().as_ref());
    api.db.write(|c| c.execute("INSERT INTO audit_keys (kid, sealed_dek, private, x, legacy, created_at) VALUES ('ak_theirs', 'v1:AAAA', ?, ?, '', 0)", code_sql::params![vec![0u8], x])).unwrap();
    // ...edits row #1, recomputes every hash after it and signs the digest again with that key.
    let p = api.project.clone();
    let mut rows: Vec<roll_secrets::AuditEntry> = serde_json::from_value(api.ok(Method::GET, "/audit", None).await).unwrap();
    rows.sort_by_key(|r| r.seq);
    let signed = rows.iter().find(|r| r.action == chain::DIGEST).and_then(|r| r.seq);
    let mut prev = String::new();
    for r in &mut rows {
        if r.seq == Some(1) {
            r.summary = "nothing happened".into();
        }
        if r.action == chain::DIGEST {
            let d = chain::Digest { project: p.clone(), seq: r.seq.unwrap() - 1, hash: prev.clone(), last_at: r.at, at: r.at, start: 1, gap: None };
            r.digest = Some(chain::sign("ak_theirs", &pair, &d));
        }
        prev = chain::link(&prev, &p, r);
        let (seq, hash, digest) = (r.seq.unwrap(), prev.clone(), r.digest.clone());
        let summary = r.summary.clone();
        api.db.write(|c| c.execute("UPDATE audit SET summary = ?, hash = ?, digest = ? WHERE project_id = ? AND seq = ?", code_sql::params![summary, hash, digest, p, seq])).unwrap();
    }
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["seq"].as_i64(), v["broken"]["reason"].as_str()), (Some(false), signed, Some("signature")), "{v}");
    // Nor is it published: the digest JWKS has roll's key alone.
    let jwks = api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await;
    assert!(kids(&jwks).len() == 1 && kids(&jwks)[0] != "ak_theirs", "{jwks}");
}

/// Sign every chain that's due (the sweeper's hourly digests).
async fn sweep_chain(api: &Api) -> usize {
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_audit_chain(i64::MAX / 2).unwrap()).await.unwrap()
}

/// The kids of a JWKS's `keys`.
fn kids(jwks: &Value) -> Vec<String> {
    jwks["keys"].as_array().unwrap().iter().map(|k| k["kid"].as_str().unwrap().to_string()).collect()
}

/// A JWS's header.
fn jws_header(jws: &str) -> Value {
    use base64::Engine as _;
    serde_json::from_slice(&base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(jws.split('.').next().unwrap()).unwrap()).unwrap()
}

/// The project's whole log, as an export has it, walked with nothing but `jwks` (as `audit verify
/// --file` does).
async fn verify_offline(api: &Api, jwks: &[Value]) -> roll_secrets::Verification {
    let mut rows: Vec<roll_secrets::AuditEntry> = serde_json::from_value(api.ok(Method::GET, "/audit?limit=10000", None).await).unwrap();
    rows.sort_by_key(|r| r.seq);
    walk_offline(&api.project, &rows, jwks)
}

fn walk_offline(project: &str, rows: &[roll_secrets::AuditEntry], jwks: &[Value]) -> roll_secrets::Verification {
    let keys = roll_secrets::chain::Keys::from_jwks(jwks);
    let mut walk = roll_secrets::chain::Walk::new(project, false);
    for r in rows {
        if !walk.push(r, &keys) {
            break;
        }
    }
    walk.finish()
}

/// Digests are signed by a key of their own (EdDSA), never the issuer's, and an export checks
/// against the digest JWKS saved earlier; the issuer's JWKS vouches for none of them.
#[tokio::test]
async fn new_digests_carry_the_digest_keys_kid_and_verify_offline_against_its_saved_jwks() {
    let api = Api::new().await;
    api.set("production", "A", "v").await;
    assert_eq!(sweep_chain(&api).await, 1);
    let rows = api.ok(Method::GET, "/audit", None).await;
    let digest = rows.as_array().unwrap().iter().find(|r| r["action"] == "audit.digest").unwrap()["digest"].as_str().unwrap().to_string();
    let header = jws_header(&digest);
    let saved = api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await;
    let issuer = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    assert_eq!((header["alg"].as_str(), header["kid"].as_str().map(String::from)), (Some("EdDSA"), kids(&saved).first().cloned()), "{header} {saved}");
    assert!(saved["keys"][0]["kty"] == "OKP" && !kids(&issuer).contains(&kids(&saved)[0]), "the digest key is no issuer key: {issuer}");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["through"].as_i64(), v.get("legacy"), v.get("pulled")), (Some(true), Some(1), None, None), "{v}");
    api.set("production", "B", "v").await;
    let offline = verify_offline(&api, &[saved]).await;
    assert!(offline.ok && offline.through == Some(1) && offline.head == Some(3), "{offline:?}");
    let issuers_only = verify_offline(&api, &[issuer]).await;
    assert_eq!(issuers_only.broken.map(|b| b.reason).as_deref(), Some("signature"));
}

/// A digest key that may have leaked is pulled: it vouches for nothing again, every log is signed
/// under the new key at once (which covers the pulled key's digests), an export taken before that
/// fails offline, and a database writer can't trust it back.
#[tokio::test]
async fn after_an_emergency_rotation_of_the_digest_key_its_digests_are_reported_and_need_a_later_good_digest() {
    let api = Api::new().await;
    api.set("production", "A", "v").await;
    sweep_chain(&api).await;
    let old = kids(&api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await)[0].clone();
    let mut before: Vec<roll_secrets::AuditEntry> = serde_json::from_value(api.ok(Method::GET, "/audit", None).await).unwrap();
    before.sort_by_key(|r| r.seq);
    let rotate = "/v1/secrets/audit/key/rotate";
    for (body, status) in [(json!({ "now": true }), StatusCode::BAD_REQUEST), (json!({ "now": true, "retire": "ak_nope" }), StatusCode::NOT_FOUND)] {
        assert_eq!(api.call(Method::POST, rotate, Some(body)).await.0, status);
    }
    let r = api.ok(Method::POST, rotate, Some(json!({ "now": true, "retire": old }))).await;
    let new = r["kid"].as_str().unwrap().to_string();
    assert!(new != old && r["signed"] == 1, "every log signed under the new key at once: {r}");
    let jwks = api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await;
    assert_eq!((kids(&jwks), jwks["pulled"][0]["kid"].as_str()), (vec![new.clone()], Some(old.as_str())), "{jwks}");
    // Online: the pulled key's digest is reported, covered by the next one under the new key.
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    let p = &v["pulled"][0];
    assert_eq!((v["ok"].as_bool(), p["kid"].as_str(), p["digests"].as_i64(), p["countersigned"].as_i64()), (Some(true), Some(old.as_str()), Some(1), v["through"].as_i64().map(|t| t + 1)), "{v}");
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "audit.key.rotate" && a["actor"] == "operator"), "{audit}");
    // Offline: an export from before the rotation has no later good digest, so it doesn't verify.
    let stale = walk_offline(&api.project, &before, std::slice::from_ref(&jwks));
    assert_eq!(stale.broken.map(|b| b.reason).as_deref(), Some("pulled"), "{:?}", stale.pulled);
    assert!(verify_offline(&api, &[jwks]).await.ok);
    // Its private half is gone, so un-pulling the row in the database makes it nobody's key.
    let o = old.clone();
    api.db.write(move |c| c.execute("UPDATE audit_keys SET pulled_at = NULL, retired_at = NULL WHERE kid = ?", [o.as_str()])).unwrap();
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["reason"].as_str()), (Some(false), Some("signature")), "{v}");
}

/// Digests an older roll signed with the issuer key still verify, marked legacy, against the
/// digest JWKS alone; the issuer key signs no digest after the digest key's first, and pulling the
/// issuer key leaves the log verified.
#[tokio::test]
async fn legacy_digests_still_verify_and_the_issuers_emergency_rotation_leaves_digests_alone() {
    let api = Api::new().await;
    // Before the upgrade: no digest key, and the issuer key signed the digests.
    api.db.write(|c| c.execute("DELETE FROM audit_keys", ())).unwrap();
    api.set("production", "A", "v").await;
    let s = api.secrets.clone();
    assert_eq!(tokio::task::spawn_blocking(move || s.sweep_audit_chain_as_before_the_digest_key(i64::MAX / 2).unwrap()).await.unwrap(), 1);
    let issuer = kids(&api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await)[0].clone();
    // The upgrade: the next digest is the digest key's, from the first hour.
    api.db.write(|c| c.execute("UPDATE audit_heads SET digest_at = 0", ())).unwrap();
    api.set("production", "B", "v").await;
    assert_eq!(sweep_chain(&api).await, 1);
    let jwks = api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await;
    assert_eq!(jwks["legacy"][0]["kid"].as_str(), Some(issuer.as_str()), "{jwks}");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["digests"].as_i64(), v["legacy"].clone()), (Some(true), Some(2), json!({ "signer": "issuer key", "digests": 1, "through": 1 })), "{v}");
    assert!(verify_offline(&api, &[jwks]).await.ok, "the digest JWKS carries the legacy keys");

    // The schedule retires the issuer key (the next one signs now): out of the JWKS, still on the
    // digests' legacy list. Pulling it (it may have leaked) needs no new key, and changes nothing
    // the log rests on: its digest is covered by the next.
    let through = v["through"].clone();
    let next = api.ok(Method::POST, "/v1/secrets/issuer/rotate", Some(json!({}))).await["kid"].as_str().unwrap().to_string();
    api.db.write(|c| c.execute("UPDATE oidc_keys SET signs_from = 0, retired_at = 2000 WHERE kid = ?", [issuer.as_str()])).unwrap();
    api.db.write(|c| c.execute("UPDATE oidc_keys SET signs_from = 1000 WHERE kid = ?", [next.as_str()])).unwrap();
    let p = api.ok(Method::POST, "/v1/secrets/issuer/rotate", Some(json!({ "now": true, "retire": issuer }))).await;
    assert_eq!((p["kid"].clone(), p["pulled"].as_str()), (Value::Null, Some(issuer.as_str())), "{p}");
    let jwks = api.ok(Method::GET, "/v1/secrets/audit/jwks", None).await;
    assert_eq!(jwks["legacy"], json!([]), "{jwks}");
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["through"].clone(), v["pulled"][0]["kid"].as_str()), (Some(true), through, Some(issuer.as_str())), "{v}");
    assert_eq!(api.call(Method::POST, "/v1/secrets/issuer/rotate", Some(json!({ "now": true, "retire": issuer }))).await.0, StatusCode::CONFLICT, "pulled once");

    // The issuer key signing now (made since the digest key) vouches for no digest.
    api.db.write(|c| c.execute("UPDATE audit_heads SET digest_at = 0", ())).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_audit_chain_as_before_the_digest_key(i64::MAX / 2).unwrap()).await.unwrap();
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!((v["ok"].as_bool(), v["broken"]["reason"].as_str()), (Some(false), Some("signature")), "{v}");
}

#[tokio::test]
async fn insights_show_when_each_key_was_last_read_and_changed() {
    let api = Api::new().await;
    api.set("production", "USED", "u").await;
    api.ok(Method::PUT, "/environments/production/secrets/IDLE?path=/old", Some(json!({ "value": "i" }))).await;
    api.values("production", "/").await;
    api.ok(Method::PATCH, "/environments/production", Some(json!({ "max_age_days": 90 }))).await;
    // A vendor's key that stops working in three days: flagged, and its date outlives a new value.
    let soon = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 3 * 86_400_000;
    api.ok(Method::PUT, "/environments/production/secrets/CERT", Some(json!({ "value": "c1", "expires_at": soon }))).await;
    let kept = api.ok(Method::PUT, "/environments/production/secrets/CERT", Some(json!({ "value": "c2" }))).await;
    assert_eq!(kept["secret"]["expires_at"].as_i64(), Some(soon));
    let i = api.ok(Method::GET, "/environments/production/insights", None).await;
    assert_eq!(i["max_age_days"], 90);
    let cert = &i["keys"][0];
    assert_eq!((cert["key"].as_str(), cert["expiring"].as_bool()), (Some("CERT"), Some(true)));
    let used = &i["keys"][1];
    assert_eq!((used["key"].as_str(), used["reads_30d"].as_i64(), used["last_read_by"].as_str(), used["stale"].as_bool()), (Some("USED"), Some(1), Some("operator"), Some(false)));
    let idle = api.ok(Method::GET, "/environments/production/insights?path=/old", None).await;
    assert_eq!((idle["keys"][0]["key"].as_str(), idle["keys"][0]["last_read_at"].clone()), (Some("IDLE"), Value::Null));

    // An environment with a limit and somewhere to say so is reminded of its stale keys, once a day.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "notify_url": "https://hooks.example/T0/B0/x" }))).await;
    // Production's value pasted into staging, where more people and less vetted code read it.
    api.set("staging", "USED", "u").await;
    let i = api.ok(Method::GET, "/environments/production/insights", None).await;
    assert_eq!((i["keys"][1]["key"].as_str(), i["keys"][1]["exposed_in"].clone(), i["keys"][0]["exposed_in"].clone()), (Some("USED"), json!(["staging"]), json!([])));
    api.db.write(|c| c.execute("UPDATE secrets SET updated_at = updated_at - 8640000000 WHERE key = 'USED'", ())).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || {
        s.sweep().unwrap();
        s.sweep().unwrap();
    })
    .await
    .unwrap();
    let sent = api.sent.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "one reminder a day");
    let findings: Vec<(&str, &str)> = sent[0]["findings"].as_array().unwrap().iter().map(|f| (f["issue"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    // Every finding there, worst first: USED's value is in staging too.
    assert_eq!(findings, [("exposed", "USED"), ("expiring", "CERT"), ("stale", "USED")]);
    assert!(sent[0]["text"].as_str().unwrap().starts_with("roll secrets: production has 1 exposed: USED (also in staging); 1 expiring: CERT (expires "), "{}", sent[0]["text"]);
    assert!(!sent[0].to_string().contains("\"u\"") && !sent[0].to_string().contains("\"c2\""), "names, never values");

    // A credential anyone could guess is flagged, to whoever may reveal it.
    api.set("staging", "DB_PASSWORD", "Password1").await;
    let weak = |v: &Value| v["keys"].as_array().unwrap().iter().find(|k| k["key"] == "DB_PASSWORD").map(|k| k["weak"].clone());
    let i = api.ok(Method::GET, "/environments/staging/insights", None).await;
    assert_eq!(weak(&i), Some(json!("a common password")));
    let token = api.token(json!({ "name": "lint", "actions": ["read"] }));
    let (_, i) = api.req(Method::GET, "/environments/staging/insights", None, Some(token.as_str())).await;
    assert_eq!(weak(&i), Some(Value::Null));
}

#[tokio::test]
async fn health_lists_every_finding_in_every_environment_worst_first() {
    let api = Api::new().await;
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "DB_PASSWORD", "value": "Password1" }, { "op": "set", "key": "CERT", "value": "c", "expires_at": 1000 }] }))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true }))).await;
    api.set("staging", "DB_PASSWORD", "Password1").await;
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "CERT", "owner": "@payments" }]))).await;
    let found = api.ok(Method::GET, "/health", None).await;
    let got: Vec<(&str, &str, &str)> = found.as_array().unwrap().iter().map(|f| (f["issue"].as_str().unwrap(), f["environment"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    assert_eq!(
        got,
        [
            ("expired", "production", "CERT"),
            ("missing", "development", "CERT"),
            ("missing", "staging", "CERT"),
            ("exposed", "production", "DB_PASSWORD"),
            ("weak", "staging", "DB_PASSWORD"),
            ("weak", "production", "DB_PASSWORD"),
        ]
    );
    assert_eq!(found[3]["detail"], "also in staging");
    // A required key's owner is who to ask.
    assert_eq!((found[0]["owner"].as_str(), found[1]["owner"].as_str(), found[3]["owner"].as_str()), (Some("@payments"), Some("@payments"), None));
    // It filters itself (roll-access lets environment-limited tokens in on that): a token for
    // staging hears only of staging.
    let t = api.token(json!({ "name": "ci", "environments": ["staging"], "actions": ["read", "reveal"] }));
    let (_, mine) = api.req(Method::GET, "/health", None, Some(t.as_str())).await;
    assert!(mine.as_array().unwrap().iter().all(|f| f["environment"] == "staging") && !mine.as_array().unwrap().is_empty(), "{mine}");
    // Keys no repository on the canvas mentions, when asked (roll code's search is a fake here).
    struct Code;
    impl roll_secrets::health::CodeRefs for Code {
        fn referenced(&self, repo: &str, keys: &[String]) -> Option<std::collections::BTreeSet<String>> {
            (repo == "acme/web").then(|| keys.iter().filter(|k| *k == "CERT").cloned().collect())
        }
        fn public(&self, _: &str) -> Option<String> {
            None
        }
    }
    api.secrets.set_code_refs(Arc::new(Code));
    let p = api.project.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/repo/acme%2Fweb"), Some(json!({ "x": 0, "y": 0 }))).await;
    let with_code = api.ok(Method::GET, "/health?code=1", None).await;
    let unreferenced: Vec<(&str, &str)> = with_code.as_array().unwrap().iter().filter(|f| f["issue"] == "unreferenced").map(|f| (f["environment"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    assert_eq!(unreferenced, [("staging", "DB_PASSWORD"), ("production", "DB_PASSWORD")]);
    // It says something about the repository's contents: never to a caller who can't read its code.
    let (s, _) = api.req(Method::GET, "/health?code=1", None, Some(t.as_str())).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    // Across projects: this one, with its findings.
    let all = api.ok(Method::GET, "/v1/secrets/findings", None).await;
    assert_eq!((all.as_array().map(Vec::len), all[0]["project"].as_str(), all[0]["findings"].as_array().map(Vec::len)), (Some(1), Some(api.project.as_str()), Some(6)));
    // Each project's Health is worked out once and kept until it changes, never as one caller's
    // answer: the staging token's comes from what the operator's just did, and holds only staging.
    let (_, theirs) = api.req(Method::GET, "/v1/secrets/findings", None, Some(t.as_str())).await;
    let theirs = theirs[0]["findings"].as_array().unwrap();
    assert!(!theirs.is_empty() && theirs.iter().all(|f| f["environment"] == "staging"), "{theirs:?}");
    // A server's credential under a name a framework sends to every browser: the write warns and
    // health flags it; a publishable key under the same prefix is left alone.
    let w = api.ok(Method::PUT, "/environments/development/secrets/NEXT_PUBLIC_STRIPE_KEY", Some(json!({ "value": "sk_live_51Hx9Q2aBcD7eFgH8iJkLmN" }))).await;
    assert!(w["warnings"][0].as_str().unwrap().starts_with("NEXT_PUBLIC_STRIPE_KEY: NEXT_PUBLIC_ keys go into the browser bundle (Next.js)"), "{w}");
    api.set("development", "NEXT_PUBLIC_STRIPE_PUBLISHABLE", "pk_live_51Hx9Q2aBcD7eFgH8iJkLmN").await;
    let public: Vec<String> = api.ok(Method::GET, "/health", None).await.as_array().unwrap().iter().filter(|f| f["issue"] == "public").map(|f| f["key"].as_str().unwrap().to_string()).collect();
    assert_eq!(public, ["NEXT_PUBLIC_STRIPE_KEY"]);
    // What kind of credential it is comes from the value: not for a caller who can't reveal it.
    let reader = api.token(json!({ "name": "reader", "actions": ["read"] }));
    let (_, seen) = api.req(Method::GET, "/health", None, Some(&reader)).await;
    let detail = seen.as_array().unwrap().iter().find(|f| f["issue"] == "public").map(|f| f["detail"].clone());
    assert_eq!(detail, Some(json!("NEXT_PUBLIC_ keys go into the browser bundle (Next.js), and this one holds a server credential")));
}

/// A reported leak is a lasting alert on Health and on its key's row, saying where it was found
/// and how to replace the value; it can be dismissed with a reason (audited, still listed, no
/// longer counted) and reopened, and it resolves on its own once the value changes.
#[tokio::test]
async fn a_leak_is_an_alert_until_its_value_changes() {
    let api = Api::new().await;
    api.set("staging", "WEBHOOK_SECRET", "FAKE-DEMO-ONLY-webhook-7f3k2q9").await;
    let report = |v: &str| json!({ "candidates": [v], "leaked": true });
    api.ok(Method::POST, "/leaks", Some(report("FAKE-DEMO-ONLY-webhook-7f3k2q9"))).await;
    let leaked = async || api.ok(Method::GET, "/health", None).await.as_array().unwrap().iter().find(|f| f["issue"] == "leaked").cloned();
    let f = leaked().await.expect("a leaked finding");
    assert_eq!((f["level"].as_str(), f["environment"].as_str(), f["key"].as_str(), f["leak"]["rotatable"].as_bool()), (Some("critical"), Some("staging"), Some("WEBHOOK_SECRET"), Some(false)), "{f}");
    assert!(f["leak"]["found"].as_str().unwrap().contains("reported published") && f["detail"].as_str().unwrap().contains("set a new value"), "{f}");
    let row = async || api.ok(Method::GET, "/environments/staging/insights", None).await["keys"][0]["leak"].clone();
    assert!(row().await.is_object());
    // Dismissed: still listed, saying why, audited, and off the row.
    let at = json!({ "issue": "leaked", "environment": "staging", "path": "/", "key": "WEBHOOK_SECRET" });
    let mut dismiss = at.clone();
    dismiss["reason"] = json!("revoked");
    dismiss["comment"] = json!("revoked at the vendor");
    assert_eq!(api.ok(Method::POST, "/health/dismiss", Some(dismiss)).await["reason"], "revoked");
    assert_eq!(leaked().await.unwrap()["dismissed"]["reason"], "revoked");
    assert!(row().await.is_null());
    let audit = api.ok(Method::GET, "/audit?action=health.dismiss", None).await;
    assert_eq!(audit[0]["keys"], json!(["WEBHOOK_SECRET"]), "{audit}");
    // Reopened, it counts again.
    api.ok(Method::POST, "/health/reopen", Some(at)).await;
    assert!(leaked().await.unwrap()["dismissed"].is_null());
    // A new value resolves it; that value leaking is a new alert.
    api.set("staging", "WEBHOOK_SECRET", "FAKE-DEMO-ONLY-webhook-new-8r2m").await;
    assert!(leaked().await.is_none() && row().await.is_null());
    api.ok(Method::POST, "/leaks", Some(report("FAKE-DEMO-ONLY-webhook-new-8r2m"))).await;
    assert!(leaked().await.is_some());
}

/// A plain key (configuration) isn't exposed or weak when production's value is also staging's,
/// a leak scan never matches it, and reads name it in `plain`; it's never also sensitive.
#[tokio::test]
async fn a_plain_key_is_not_exposed() {
    let api = Api::new().await;
    for env in ["staging", "production"] {
        api.ok(Method::PUT, &format!("/environments/{env}/secrets/APP_NAME"), Some(json!({ "value": "acme-shop-demo", "tags": ["plain"] }))).await;
        api.set(env, "DB_PASSWORD", "FAKE-DEMO-ONLY-db-k29xq").await;
    }
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true }))).await;
    let found = api.ok(Method::GET, "/health", None).await;
    let flagged: Vec<(&str, &str)> = found.as_array().unwrap().iter().filter(|f| f["environment"] == "production").map(|f| (f["issue"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    assert_eq!(flagged, [("exposed", "DB_PASSWORD")]);
    assert_eq!(api.ok(Method::POST, "/leaks", Some(json!({ "candidates": ["acme-shop-demo"] }))).await, json!([]));
    assert_eq!(api.values("staging", "/").await["plain"], json!(["APP_NAME"]));
    let (s, _) = api.call(Method::PUT, "/environments/staging/secrets/APP_NAME", Some(json!({ "tags": ["plain", "sensitive"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn health_flags_a_public_repository_whose_project_does_not_rotate_leaked_values() {
    // roll code's visibility is a fake here: every repository below is public.
    struct Code;
    impl roll_secrets::health::CodeRefs for Code {
        fn referenced(&self, _: &str, _: &[String]) -> Option<std::collections::BTreeSet<String>> {
            None
        }
        fn public(&self, repo: &str) -> Option<String> {
            Some(if repo == "acme/web" { "GitHub (acme/web)".into() } else { "roll code".into() })
        }
    }
    let api = Api::new().await;
    api.secrets.set_code_refs(Arc::new(Code));
    let flagged = |v: &Value| v.as_array().unwrap().iter().filter(|f| f["issue"] == "public_repo_no_leak_rotation").map(|f| f["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let p = api.project.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/repo/acme%2Fweb"), Some(json!({ "x": 0, "y": 0 }))).await;
    // leaks.rotate starts off: a value pushed there is world-readable, and nothing rotates it.
    let found = api.ok(Method::GET, "/health", None).await;
    assert_eq!(flagged(&found), ["acme/web"]);
    let detail = found.as_array().unwrap().iter().find(|f| f["issue"] == "public_repo_no_leak_rotation").unwrap()["detail"].as_str().unwrap().to_string();
    assert!(detail.contains("public on GitHub (acme/web)") && detail.contains("roll secrets leaks managed"), "{detail}");
    // Managed: a leaked managed key rotates at once, so nothing to say.
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    assert!(flagged(&api.ok(Method::GET, "/health", None).await).is_empty());
    // A person's canvas stands only for their own repositories: another owner's public one put
    // there says nothing about this project, ada's own does.
    let (_, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "mine" }))).await;
    let mine = mine["id"].as_str().unwrap().to_string();
    for repo in ["zed%2Fsite", "ada%2Fapp"] {
        let (s, _) = api.as_ada(Method::PUT, &format!("/v1/workspace/projects/{mine}/resources/repo/{repo}"), Some(json!({ "x": 0, "y": 0 }))).await;
        assert!(s.is_success());
    }
    let (s, found) = api.as_ada(Method::GET, &format!("/v1/secrets/projects/{mine}/health"), None).await;
    assert_eq!((s, flagged(&found)), (StatusCode::OK, vec!["ada/app".to_string()]));
}

#[tokio::test]
async fn a_scan_finds_values_only_its_caller_may_reveal() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live_51Hx9Q2abc").await;
    let text = json!({ "candidates": ["hello world", "sk_live_51Hx9Q2abc"] });
    let found = api.ok(Method::POST, "/leaks", Some(text.clone())).await;
    assert_eq!(found, json!([{ "index": 1, "key": "STRIPE_KEY", "environment": "production", "path": "/" }]));
    // Without reveal, a scan would be an oracle for guessing values: it finds nothing.
    let token = api.token(json!({ "name": "lint", "actions": ["read"] }));
    let (s, v) = api.req(Method::POST, "/leaks", Some(text), Some(token.as_str())).await;
    assert_eq!((s, v), (StatusCode::OK, json!([])));
    // Nor someone else's personal value, even to a caller who may reveal the folder: only its owner
    // ever sees it.
    let as_root = async |method: Method, rest: &str, body: Value| api.signed_in("root", true, method, &format!("/v1/secrets/projects/{}{rest}", api.project), Some(body)).await;
    assert_eq!(as_root(Method::PUT, "/environments/production/secrets/DB_PASSWORD", json!({ "value": "mine-only-7f3k2", "type": "personal" })).await.0, StatusCode::OK);
    let mine = json!({ "candidates": ["mine-only-7f3k2"] });
    let reveal = api.token(json!({ "name": "ci", "actions": ["read", "reveal"] }));
    let (_, v) = api.req(Method::POST, "/leaks", Some(mine.clone()), Some(reveal.as_str())).await;
    assert_eq!(v, json!([]));
    assert_eq!(api.ok(Method::POST, "/leaks", Some(mine.clone())).await, json!([]), "nor the operator's token, which every admin's session shares");
    assert_eq!(as_root(Method::POST, "/leaks", mine).await.1[0]["key"], "DB_PASSWORD", "its owner finds it");
    // A credential guard's scan (roll MCP, `X-Roll-Guard: 1`) is audited apart from a person's.
    let req = Request::builder().method(Method::POST).uri(format!("/v1/secrets/projects/{}/leaks", api.project)).header("content-type", "application/json").header("authorization", format!("Bearer {reveal}")).header("x-roll-guard", "1").body(Body::from(json!({ "candidates": ["sk_live_51Hx9Q2abc"] }).to_string())).unwrap();
    assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    let rows = api.ok(Method::GET, "/audit?action=secrets.guard", None).await;
    assert_eq!((rows.as_array().unwrap().len(), rows[0]["keys"].clone()), (1, json!(["STRIPE_KEY"])));
}

#[tokio::test]
async fn a_rotator_outside_roll_issues_and_rotates_a_keys_value() {
    let api = Api::new().await;
    let r = api.ok(Method::POST, "/rotators", Some(json!({ "name": "stripe", "url": "https://rotator.example/stripe?token=t" }))).await;
    assert!(r["secret"].as_str().unwrap().starts_with("whsec_") && r["host"] == "rotator.example", "{r}");
    let link = json!({ "kind": "rotator", "ref": r["id"], "field": "value", "mode": "managed" });
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE_KEY", Some(json!({ "link": link }))).await;
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "vendor-key-1");
    api.ok(Method::POST, "/environments/production/secrets/STRIPE_KEY/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "vendor-key-2");
    // The key it issues keeps it.
    let (s, _) = api.call(Method::DELETE, &format!("/rotators/{}", r["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // Moved and re-keyed in place: the next call goes to the new URL, signed with the new secret
    // (shown once), and the link carries on.
    let id = r["id"].as_str().unwrap();
    // Not while a retired key waits to be revoked through the old endpoint.
    assert_eq!(api.call(Method::PATCH, &format!("/rotators/{id}"), Some(json!({ "url": "https://rotator2.example/stripe" }))).await.0, StatusCode::CONFLICT);
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let sw = api.secrets.clone();
    tokio::task::spawn_blocking(move || sw.sweep().unwrap()).await.unwrap();
    let moved = api.ok(Method::PATCH, &format!("/rotators/{id}"), Some(json!({ "url": "https://rotator2.example/stripe" }))).await;
    assert_eq!(moved["host"], "rotator2.example");
    let rekeyed = api.ok(Method::POST, &format!("/rotators/{id}/rotate-secret"), None).await;
    let secret = rekeyed["secret"].as_str().unwrap().to_string();
    assert!(secret.starts_with("whsec_") && secret != r["secret"].as_str().unwrap());
    api.ok(Method::POST, "/environments/production/secrets/STRIPE_KEY/rotate", None).await;
    assert_eq!(api.sent.3.lock().unwrap().clone(), Some(("https://rotator2.example/stripe".to_string(), secret)));

    // A scheduled rotation and a revocation that fail show in health until they succeed.
    api.sent.2.store(true, std::sync::atomic::Ordering::Relaxed);
    let p = api.project.clone();
    api.db
        .write(move |c| {
            // Due now (rotate_days 1, issued long ago) and the retired key's grace over.
            let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'STRIPE_KEY'", [p.as_str()], |r| r.get(0))?;
            let mut state: Value = serde_json::from_str(&state).unwrap();
            state["issued_at"] = json!(0);
            c.execute("UPDATE secrets SET link_state = ?, link = replace(link, '\"mode\":\"managed\"', '\"mode\":\"managed\",\"options\":{\"rotate_days\":1}') WHERE project_id = ? AND key = 'STRIPE_KEY'", [state.to_string().as_str(), p.as_str()])?;
            c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ?", [p.as_str()])
        })
        .unwrap();
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    sweep().await;
    let health = api.ok(Method::GET, "/health", None).await;
    let issues: Vec<&str> = health.as_array().unwrap().iter().filter_map(|f| f["issue"].as_str()).collect();
    assert!(issues.contains(&"rotation_failing") && issues.contains(&"revoke_failing"), "{health}");
    assert!(health.to_string().contains("connection refused"), "the reason: {health}");
    // The rotations list says it too, per credential.
    let rot = api.ok(Method::GET, "/rotations", None).await;
    assert_eq!((rot[0]["keys"].clone(), rot[0]["kind"].as_str(), rot[0]["rotate_days"].as_u64()), (json!(["STRIPE_KEY"]), Some("rotator"), Some(1)), "{rot}");
    assert!(rot[0]["last_error"].as_str().unwrap().contains("connection refused"), "{rot}");
    api.sent.2.store(false, std::sync::atomic::Ordering::Relaxed);
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND revoked_at IS NULL", [p.as_str()])).unwrap();
    sweep().await;
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(!health.to_string().contains("failing"), "both cleared once they succeed: {health}");
    let rot = api.ok(Method::GET, "/rotations", None).await;
    assert!(rot[0]["last_error"].is_null() && rot[0]["next_due"].as_i64().unwrap() > rot[0]["issued_at"].as_i64().unwrap(), "{rot}");
    // A rotation window: a due rotation waits until it's open (UTC), and says when that is.
    let (s, _) = api.call(Method::PUT, "/environments/production/secrets/OTHER_KEY", Some(json!({ "link": { "kind": "rotator", "ref": r["id"], "field": "value", "mode": "managed", "options": { "rotate_window": "sun 02:00-04:00" } } }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a window goes with rotate_days");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let hhmm = |ms: i64| format!("{:02}:{:02}", ms.rem_euclid(86_400_000) / 3_600_000, ms.rem_euclid(3_600_000) / 60_000);
    let (closed, open) = (format!("daily {}-{}", hhmm(now + 3 * 3_600_000), hhmm(now + 5 * 3_600_000)), format!("daily {}-{}", hhmm(now - 1_800_000), hhmm(now + 5_400_000)));
    let window = |w: String| {
        let p = api.project.clone();
        api.db
            .write(move |c| {
                let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'STRIPE_KEY'", [p.as_str()], |r| r.get(0))?;
                let mut state: Value = serde_json::from_str(&state).unwrap();
                state["issued_at"] = json!(0);
                let link: String = c.query_row("SELECT link FROM secrets WHERE project_id = ? AND key = 'STRIPE_KEY'", [p.as_str()], |r| r.get(0))?;
                let mut link: Value = serde_json::from_str(&link).unwrap();
                link["options"]["rotate_window"] = json!(w);
                c.execute("UPDATE secrets SET link_state = ?, link = ? WHERE project_id = ? AND key = 'STRIPE_KEY'", [state.to_string().as_str(), link.to_string().as_str(), p.as_str()])
            })
            .unwrap();
    };
    window(closed.clone());
    let before = api.values("production", "/").await["values"]["STRIPE_KEY"].clone();
    sweep().await;
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], before, "due, but its window isn't open");
    let rot = api.ok(Method::GET, "/rotations", None).await;
    assert_eq!(rot[0]["rotate_window"].as_str(), Some(closed.as_str()));
    assert!(rot[0]["next_due"].as_i64().unwrap() > now + 2 * 3_600_000, "the window's next opening: {rot}");
    window(open);
    sweep().await;
    assert_ne!(api.values("production", "/").await["values"]["STRIPE_KEY"], before, "rotated inside its window");

    // One that tests what it issues: each new value is checked (signed like every call) before
    // it's served. A refusal revokes it at once, keeps the old value, and shows in health.
    let checked = api.ok(Method::POST, "/rotators", Some(json!({ "name": "checked", "url": "https://rotator.example/checked", "test": true }))).await;
    assert_eq!(checked["test"], true);
    let cid = checked["id"].as_str().unwrap();
    api.ok(Method::PUT, "/environments/production/secrets/CHECKED_KEY", Some(json!({ "link": { "kind": "rotator", "ref": cid, "field": "value", "mode": "managed" } }))).await;
    let kept = api.values("production", "/").await["values"]["CHECKED_KEY"].clone();
    let last = |n: usize| -> Vec<Value> { api.sent.0.lock().unwrap().iter().rev().take(n).rev().cloned().collect() };
    let calls = last(2);
    assert_eq!((calls[0]["action"].as_str(), calls[1]["action"].as_str(), &calls[1]["value"]), (Some("issue"), Some("test"), &kept));
    assert_eq!(kept, format!("vendor-key-{}", calls[1]["handle"]));
    api.ok(Method::PATCH, &format!("/rotators/{cid}"), Some(json!({ "url": "https://rotator.example/checked?refuse-tests" }))).await;
    let (s, e) = api.call(Method::POST, "/environments/production/secrets/CHECKED_KEY/rotate", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("test_failed")), "{e}");
    let calls = last(3);
    assert_eq!(calls.iter().map(|c| c["action"].as_str().unwrap()).collect::<Vec<_>>(), ["issue", "test", "revoke"]);
    assert_eq!(calls[2]["handle"], calls[1]["handle"], "the value the test refused is the one revoked");
    let refused = calls[1]["value"].as_str().unwrap().to_string();
    assert_eq!(api.values("production", "/").await["values"]["CHECKED_KEY"], kept, "the old value stays");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.to_string().contains("rotation_failing") && health.to_string().contains("test refused"), "{health}");
    let audit = api.ok(Method::GET, "/audit?action=secrets.rotator_test_failed", None).await;
    assert_eq!(audit.as_array().unwrap().len(), 1, "{audit}");
    assert!(!audit.to_string().contains(&refused) && !health.to_string().contains(&refused), "never the value: {audit}");
    // Gone again (its rotator with it) before the project goes.
    api.ok(Method::PATCH, &format!("/rotators/{cid}"), Some(json!({ "test": false }))).await;
    api.ok(Method::DELETE, "/environments/production/secrets/CHECKED_KEY", None).await;
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND revoked_at IS NULL", [p.as_str()])).unwrap();
    sweep().await;
    api.ok(Method::DELETE, &format!("/rotators/{cid}"), None).await;

    // The project goes while the rotator is down: what it issued is still revoked, by the
    // sweeper, which keeps the rotator (and the project's key) until then, past the purge.
    api.sent.2.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(delete_project(&api, "?confirm=shop", None).await.0, StatusCode::NO_CONTENT);
    let count = |table: &str| {
        let (sql, p) = (format!("SELECT COUNT(*) FROM {table} WHERE project_id = ?"), api.project.clone());
        api.db.read(move |c| c.query_row(&sql, [p.as_str()], |r| r.get::<_, i64>(0))).unwrap()
    };
    assert!(count("secrets") > 0, "kept for the recovery window");
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE projects SET purge_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!((count("rotators"), count("projects"), count("secrets")), (1, 1, 0));
    api.sent.2.store(false, std::sync::atomic::Ordering::Relaxed);
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let revoked: Vec<Value> = api.sent.0.lock().unwrap().iter().filter(|b| b["action"] == "revoke").map(|b| b["handle"].clone()).collect();
    assert!(revoked.contains(&json!(2)), "the key in use when the project went is revoked: {revoked:?}");
    assert_eq!((count("rotators"), count("projects"), count("leases")), (0, 0, 0));
}

#[tokio::test]
async fn a_github_app_gives_each_lease_a_narrowed_token_that_ends_with_it() {
    let api = Api::new().await;
    let key = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----";
    let (s, e) = api.call(Method::POST, "/github-apps", Some(json!({ "name": "deploy", "app_id": 1, "installation_id": 8, "private_key": key, "repositories": ["web", "api"], "permissions": { "contents": "write" } }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("Integration not found") && !e.to_string().contains("MIIE"), "{e}");
    let app = api.ok(Method::POST, "/github-apps", Some(json!({ "name": "deploy", "app_id": 1, "installation_id": 7, "private_key": key, "repositories": ["web", "api"], "permissions": { "contents": "write" } }))).await;
    assert!(app.get("private_key").is_none() && app["api_base"] == "https://api.github.com", "{app}");
    assert!(api.github.0.lock().unwrap().is_empty(), "the check's token is revoked at once");
    // Its private key is replaced in place, proven first (a token, revoked at once): one GitHub
    // refuses changes nothing, and the answer never has it.
    let at = format!("/github-apps/{}", app["id"].as_str().unwrap());
    let (s, e) = api.call(Method::PATCH, &at, Some(json!({ "private_key": "-----BEGIN EC PRIVATE KEY-----\nfake-ec\n-----END EC PRIVATE KEY-----" }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("Integration not found") && !e.to_string().contains("fake-ec"), "{e}");
    let replaced = api.ok(Method::PATCH, &at, Some(json!({ "private_key": "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEB\n-----END RSA PRIVATE KEY-----" }))).await;
    assert!(replaced.get("private_key").is_none() && replaced["installation_id"] == 7 && api.github.0.lock().unwrap().is_empty(), "{replaced}");
    let (s, e) = api.call(Method::POST, "/github-apps", Some(json!({ "name": "wide", "app_id": 1, "installation_id": 7, "private_key": key, "repositories": [], "permissions": {} }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "an App names the most its tokens may reach: {e}");

    let link = |options: Value| json!({ "kind": "github_app", "ref": app["id"], "field": "token", "mode": "dynamic", "options": options });
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/GITHUB_TOKEN", Some(json!({ "link": link(json!({ "ttl_minutes": 120 })) }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a lease can't outlive GitHub's hour: {e}");
    // A link narrows within the App's ceiling, never past it.
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/GITHUB_TOKEN", Some(json!({ "link": link(json!({ "permissions": { "administration": "write" } })) }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    let narrow = json!({ "repositories": ["web"], "permissions": { "contents": "read" } });
    api.ok(Method::PUT, "/environments/staging/secrets/GITHUB_TOKEN", Some(json!({ "link": link(narrow) }))).await;
    let a = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:release" }))).await;
    let token = a["values"]["GITHUB_TOKEN"].as_str().unwrap().to_string();
    let (repos, perms) = api.github.0.lock().unwrap()[&token].clone();
    assert_eq!((repos, perms["contents"].as_str()), (vec!["web".to_string()], "read"));
    let lease = a["leases"][0].as_str().unwrap();
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    assert!(!api.github.0.lock().unwrap().contains_key(&token), "ending the lease revoked the token");

    let (s, _) = api.call(Method::DELETE, &format!("/github-apps/{}", app["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its key keeps it");
}

#[tokio::test]
async fn a_saas_rotator_issues_and_revokes_vendor_keys() {
    let api = Api::new().await;
    // A credential the vendor refuses, or one that can't manage keys, isn't kept.
    for cred in ["SG.wrong", "SG.mail-only"] {
        let (s, e) = api.call(Method::POST, "/saas", Some(json!({ "name": "mail", "vendor": "sendgrid", "target": {}, "credential": cred }))).await;
        assert!(s == StatusCode::BAD_REQUEST && !e.to_string().contains(cred), "{cred}: {e}");
    }
    let sg = api.ok(Method::POST, "/saas", Some(json!({ "name": "mail", "vendor": "sendgrid", "target": { "scopes": ["mail.send"] }, "credential": "SG.admin" }))).await;
    let tw = api.ok(Method::POST, "/saas", Some(json!({ "name": "sms", "vendor": "twilio", "target": { "account_sid": TWILIO_SID }, "credential": "twilio-token" }))).await;
    assert_eq!((sg["vendor"].as_str(), sg["target"].clone()), (Some("sendgrid"), json!({ "scopes": ["mail.send"] })), "{sg}");
    let listed = api.ok(Method::GET, "/saas", None).await;
    let audit = api.ok(Method::GET, "/audit", None).await;
    for shown in [&sg, &tw, &listed, &audit] {
        assert!(!shown.to_string().contains("SG.admin") && !shown.to_string().contains("twilio-token"), "never the credential: {shown}");
    }
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "sso", "vendor": "okta", "target": { "domain": "10.0.0.1", "app_id": "0oa1" }, "credential": "t" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a tenant domain is a hostname");

    // Linking issues a key; the id and the secret of one key share it.
    let link = |r: &Value, field: &str| json!({ "link": { "kind": "saas", "ref": r["id"], "field": field, "mode": "managed" } });
    api.ok(Method::PUT, "/environments/production/secrets/SENDGRID_API_KEY", Some(link(&sg, "secret"))).await;
    api.ok(Method::PUT, "/environments/production/secrets/TWILIO_API_KEY", Some(link(&tw, "id"))).await;
    api.ok(Method::PUT, "/environments/production/secrets/TWILIO_API_SECRET", Some(link(&tw, "secret"))).await;
    let values = |v: Value| (v["values"]["SENDGRID_API_KEY"].clone(), v["values"]["TWILIO_API_KEY"].clone(), v["values"]["TWILIO_API_SECRET"].clone());
    assert_eq!(values(api.values("production", "/").await), (json!("SG.key-1"), json!("SK2"), json!("twilio-secret-2")));

    // Rotating issues a new one; the old one keeps working through the grace period.
    api.ok(Method::POST, "/environments/production/secrets/SENDGRID_API_KEY/rotate", None).await;
    api.ok(Method::POST, "/environments/production/secrets/TWILIO_API_SECRET/rotate", None).await;
    assert_eq!(values(api.values("production", "/").await), (json!("SG.key-3"), json!("SK4"), json!("twilio-secret-4")));
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk1", "SK2", "sgk3", "SK4"]);
    let (s, _) = api.call(Method::DELETE, &format!("/saas/{}", sg["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "a key it issues keeps it");

    // Once the grace period is over, the old keys are revoked at the vendor.
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk3", "SK4"]);
}

/// A SendGrid key managed by roll in production, and a check of roll code repo `acme/web`'s
/// change that adds `leaked`: what roll code learns of each match (key, rotatable by a person).
async fn sendgrid_in_production(api: &Api) {
    let sg = api.ok(Method::POST, "/saas", Some(json!({ "name": "mail", "vendor": "sendgrid", "target": { "scopes": ["mail.send"] }, "credential": "SG.admin" }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/SENDGRID_API_KEY", Some(json!({ "link": { "kind": "saas", "ref": sg["id"], "field": "secret", "mode": "managed" } }))).await;
}

async fn leak_in_code(api: &Api, leaked: &str) -> Vec<(String, bool)> {
    let (s, p, candidates) = (api.secrets.clone(), api.project.clone(), vec!["const port = 8080;".to_string(), leaked.to_string()]);
    tokio::task::spawn_blocking(move || s.leaks_in_code(&p, &candidates, "acme/web").unwrap()).await.unwrap().into_iter().map(|(_, l, rotatable)| (l.key, rotatable)).collect()
}

/// When a value leaks: with `leaks.rotate` off, the event says roll could rotate the key and a
/// person may (roll code's notice offers it), and nothing rotates; with `managed`, the next leak
/// rotates it at once, and the leaked key is revoked at SendGrid without a grace period, once.
#[tokio::test]
async fn a_leaked_managed_key_is_offered_for_rotation_or_rotated_at_once_without_grace() {
    let api = Api::new().await;
    sendgrid_in_production(&api).await;
    assert_eq!(api.ok(Method::GET, "", None).await["leaks"], json!({ "rotate": "off" }));
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    assert_eq!(leak_in_code(&api, "SG.key-1").await, [("SENDGRID_API_KEY".to_string(), true)]);
    let leaked = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked"), None).await;
    let data = &leaked["events"][0]["data"];
    assert_eq!((&data["repo"], &data["rotatable"], &data["rotating"]), (&json!("acme/web"), &json!(true), &Value::Null), "{leaked}");
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-1", "off: nothing rotates");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk1"]);

    let writer = api.token(json!({ "name": "ci", "actions": ["read", "write"] }));
    let (s, _) = api.req(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } })), Some(writer.as_str())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "an admin's setting");
    assert_eq!(api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await, json!({ "leaks": { "rotate": "managed" } }));
    // The same leak again (the change read anew, within the event's day): rotated now.
    assert_eq!(leak_in_code(&api, "SG.key-1").await, [("SENDGRID_API_KEY".to_string(), false)]);
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-2");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk2"], "the leaked key is revoked at once, no grace");
    // The old value matches nothing now: checked again, nothing else rotates.
    assert!(leak_in_code(&api, "SG.key-1").await.is_empty());
    assert_eq!(api.sent.5.lock().unwrap().made, 2);

    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked,rotation.succeeded"), None).await;
    let events = events["events"].as_array().unwrap();
    assert_eq!(events.iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["secret.leaked", "secret.leaked", "rotation.succeeded"]);
    assert_eq!(events[1]["data"]["rotating"], json!(["SENDGRID_API_KEY"]));
    let done = &events[2]["data"];
    assert_eq!((&done["via"], &done["grace_minutes"], &done["version"]), (&json!("leak"), &json!(0), &json!(2)), "{done}");
    let audit = api.ok(Method::GET, "/audit", None).await.to_string();
    assert!(!events.iter().any(|e| e.to_string().contains("SG.key")) && !audit.contains("SG.key"), "never a value");
}

/// A leak never rotates a key whose environment needs approvals: it opens a change request for
/// the rotation instead, and the event says so; applying the approved request rotates it with no
/// grace.
#[tokio::test]
async fn a_leaked_key_in_an_environment_with_approvals_gets_a_change_request_instead() {
    let api = Api::new().await;
    sendgrid_in_production(&api).await;
    // An approver is a member who may review there.
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{}/invites", api.project), Some(json!({ "email": "bob@example.com", "role": "admin" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("bob", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1, "approvers": ["operator", "usr_bob"] }))).await;
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    leak_in_code(&api, "SG.key-1").await;
    leak_in_code(&api, "SG.key-1").await;
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-1", "not rotated without the approvals");
    let open = api.ok(Method::GET, "/environments/production/requests?state=open", None).await;
    let open = open.as_array().unwrap();
    assert_eq!(open.len(), 1, "one request, however often the leak is found: {open:?}");
    let (id, r) = (open[0]["id"].as_str().unwrap(), &open[0]);
    assert_eq!((&r["action"], &r["items"][0]["key"], &r["items"][0]["what"], &r["by"]), (&json!("rotate"), &json!("SENDGRID_API_KEY"), &json!(["rotated"]), &json!("roll:leaks")), "{r}");
    let leaked = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked"), None).await;
    assert_eq!(leaked["events"][0]["data"]["requests"], json!([id]), "{leaked}");
    // Its approvers are mailed as any request's are: the key's name, never its value.
    let mails = Arc::new(FakeNotifier::default());
    api.secrets.set_notifier(mails.clone());
    api.secrets.sweep_notifications().unwrap();
    let sent = mails.mails.lock().unwrap().clone();
    assert!(sent.len() == 1 && sent[0].0 == "usr_bob" && sent[0].2.starts_with("SENDGRID_API_KEY's value leaked") && !format!("{sent:?}").contains("SG."), "{sent:?}");

    let (s, _) = api.call(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "not before its approvals");
    api.ok(Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    let r = api.ok(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert!(r["state"] == "applied" && r["applied_seq"].is_i64(), "{r}");
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-2");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk2"], "the leaked key is revoked at once");
}

/// An approved leak request whose key rotated meanwhile issues nothing: the credential it would
/// cut with no grace isn't the one that leaked.
#[tokio::test]
async fn a_leak_request_whose_key_rotated_meanwhile_is_applied_as_already_rotated() {
    let api = Api::new().await;
    sendgrid_in_production(&api).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    leak_in_code(&api, "SG.key-1").await;
    let open = api.ok(Method::GET, "/environments/production/requests?state=open", None).await;
    let id = open[0]["id"].as_str().unwrap().to_string();
    api.ok(Method::POST, "/environments/production/secrets/SENDGRID_API_KEY/rotate", None).await;
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk1", "sgk2"], "rotated by hand, with its grace");

    api.ok(Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    let r = api.ok(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert!(r["state"] == "applied" && r["outcome"].as_str().is_some_and(|o| o.starts_with("already rotated")) && r["applied_seq"].is_null(), "{r}");
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-2");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk1", "sgk2"], "nothing issued or revoked");
}

/// A live link stores no value, but its value as a digest last read it from the product is
/// matched: a leaked live URL is found (offered for rotation under `off`), and under `managed` its
/// resource's credential rotates, even when the node that claimed it stopped; the old value then
/// matches nothing. A report rotates it only for a caller that may rotate it through `…/rotate`
/// (`admin` there), and a queued rotation whose resource rotated meanwhile rotates nothing; one
/// whose key was relinked to another resource meanwhile fails, on health: nothing rotated it.
#[tokio::test]
async fn a_leaked_live_value_is_found_and_its_resource_rotated() {
    let api = Api::new().await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/BUCKET_URL", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "url", "mode": "live" } }))).await;
    api.ok(Method::GET, "/environments/production/digest", None).await;
    assert_eq!(leak_in_code(&api, "s3://assets?pw=0").await, [("BUCKET_URL".to_string(), true)]);
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    // Its rotation is the sweeper's: what found the leak (a change's read, the merge queue, a
    // land) answers while the product still rotates (roll apps' redeploys).
    let (started, go) = (std::sync::mpsc::channel(), std::sync::mpsc::channel());
    *api.fake.rotate_held.lock().unwrap() = Some((started.0, go.1));
    let mut worker = api.secrets.worker(roll_secrets::Sweep::Leaks);
    let found = tokio::time::timeout(std::time::Duration::from_secs(10), leak_in_code(&api, "s3://assets?pw=0")).await.expect("the leak's check waits for no rotation");
    assert_eq!(found, [("BUCKET_URL".to_string(), false)]);
    tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("Leaks worker woke");
    go.0.send(()).unwrap();
    // The node that claimed it stopped (21 minutes ago, before its product was asked): the
    // sweeper puts it back and rotates it.
    api.db.write(|c| c.execute("UPDATE leak_rotations SET state = 'claimed', at = at - 1260000 WHERE state = 'queued'", ())).unwrap();
    api.secrets.sweep_rotations().unwrap();
    drop(started.1);
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=1");
    assert!(leak_in_code(&api, "s3://assets?pw=0").await.is_empty(), "the old value matches nothing");

    // Reported published by a writer that isn't an admin: reported, not rotated, and it's told why.
    let report = |v: &str| json!({ "candidates": [v], "leaked": true });
    let past_the_cap = |api: &Api| api.db.write(|c| c.execute("UPDATE leak_rotations SET at = at - 7200000", ())).unwrap();
    api.ok(Method::GET, "/environments/production/digest", None).await;
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let writer = api.token(json!({ "name": "deploy", "actions": ["read", "reveal", "write"] }));
    let (s, found) = api.req(Method::POST, "/leaks", Some(report("s3://assets?pw=1")), Some(writer.as_str())).await;
    assert!(s == StatusCode::OK && found[0]["not_rotated"].as_str().is_some_and(|w| w.contains("`admin`")), "{found}");
    api.secrets.sweep_rotations().unwrap();
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=1", "a writer's report rotates no live link's resource");
    let leaked = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked"), None).await;
    let data = &leaked["events"][0]["data"];
    assert_eq!((&data["rotatable"], &data["rotating"], &data["reason"]), (&json!(true), &json!(false), &json!("the reporter may not rotate it")), "{leaked}");
    // An admin's report rotates it.
    past_the_cap(&api);
    let admin = api.token(json!({ "name": "ops", "actions": ["read", "reveal", "write", "admin"] }));
    let (_, found) = api.req(Method::POST, "/leaks", Some(report("s3://assets?pw=1")), Some(admin.as_str())).await;
    assert!(found[0]["not_rotated"].is_null(), "{found}");
    api.secrets.sweep_rotations().unwrap();
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=2");

    // Queued, then rotated by hand before the sweeper takes it: the leaked credential is gone
    // already, so nothing rotates twice.
    api.ok(Method::GET, "/environments/production/digest", None).await;
    past_the_cap(&api);
    api.req(Method::POST, "/leaks", Some(report("s3://assets?pw=2")), Some(admin.as_str())).await;
    api.ok(Method::POST, "/environments/production/secrets/BUCKET_URL/rotate", None).await;
    api.secrets.sweep_rotations().unwrap();
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://assets?pw=3", "rotated once, by hand");

    // Queued, then the key relinked to another bucket: the leaked one's credential still works,
    // so it isn't "already rotated", and the new bucket isn't rotated for it either.
    api.ok(Method::GET, "/environments/production/digest", None).await;
    past_the_cap(&api);
    api.req(Method::POST, "/leaks", Some(report("s3://assets?pw=3")), Some(admin.as_str())).await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/media", api.project), Some(json!({ "x": 1, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/BUCKET_URL", Some(json!({ "link": { "kind": "bucket", "ref": "media", "field": "url", "mode": "live" } }))).await;
    api.secrets.sweep_rotations().unwrap();
    assert_eq!(api.values("production", "/").await["values"]["BUCKET_URL"], "s3://media?pw=3", "nothing rotated");
    let state: String = api.db.read(|c| c.query_row("SELECT state FROM leak_rotations WHERE credential LIKE 'live:bucket:assets:%' ORDER BY at DESC LIMIT 1", (), |r| r.get(0))).unwrap();
    assert_eq!(state, "failed");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "rotation_failing" && f["key"] == "BUCKET_URL"), "{health}");
}

/// A report that text was published (`leaked: true`) rotates a managed key only for a caller
/// that could rotate it itself (`write`), and a key rotates for a leak at most once an hour.
#[tokio::test]
async fn a_reported_leak_rotates_only_for_a_writer_and_once_an_hour() {
    let api = Api::new().await;
    sendgrid_in_production(&api).await;
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let report = |value: &str| json!({ "candidates": [value], "leaked": true });

    let reader = api.token(json!({ "name": "ci", "actions": ["read", "reveal"] }));
    let (s, found) = api.req(Method::POST, "/leaks", Some(report("SG.key-1")), Some(reader.as_str())).await;
    assert_eq!((s, &found[0]["key"]), (StatusCode::OK, &json!("SENDGRID_API_KEY")), "{found}");
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-1", "a reader's report rotates nothing");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk1"]);

    let writer = api.token(json!({ "name": "deploy", "actions": ["read", "reveal", "write"] }));
    api.req(Method::POST, "/leaks", Some(report("SG.key-1")), Some(writer.as_str())).await;
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-2");
    assert_eq!(api.sent.5.lock().unwrap().live, ["sgk2"], "rotated at once, no grace");
    // The new value reported too, within the hour: held, and the event says why.
    api.req(Method::POST, "/leaks", Some(report("SG.key-2")), Some(writer.as_str())).await;
    assert_eq!(api.values("production", "/").await["values"]["SENDGRID_API_KEY"], "SG.key-2");
    assert_eq!(api.sent.5.lock().unwrap().made, 2);

    let leaked = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked"), None).await;
    let data: Vec<&Value> = leaked["events"].as_array().unwrap().iter().map(|e| &e["data"]).collect();
    assert_eq!(data.len(), 3, "{leaked}");
    assert_eq!((&data[0]["reported"], &data[0]["rotatable"], &data[0]["rotating"], &data[0]["reason"]), (&json!(true), &json!(true), &json!(false), &json!("the reporter may not rotate it")), "{leaked}");
    assert_eq!(data[1]["rotating"], json!(["SENDGRID_API_KEY"]));
    assert_eq!((&data[2]["rotating"], &data[2]["reason"]), (&json!(false), &json!("rotated within the hour")), "{leaked}");
}

/// Register `vendor` (a refused admin credential first, which isn't kept), link `key` to its
/// secret in production, managed with `options`, and answer the registration.
async fn key_vendor(api: &Api, vendor: &str, target: Value, credential: &str, key: &str, options: Value) -> Value {
    let wrong = "fake-wrong:admin";
    let (s, e) = api.call(Method::POST, "/saas", Some(json!({ "name": vendor, "vendor": vendor, "target": target, "credential": wrong }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains(vendor) && !e.to_string().contains(wrong), "{vendor}: {e}");
    let r = api.ok(Method::POST, "/saas", Some(json!({ "name": vendor, "vendor": vendor, "target": target, "credential": credential }))).await;
    assert!(!r.to_string().contains(credential) && !api.ok(Method::GET, "/audit", None).await.to_string().contains(credential), "never the credential: {r}");
    api.ok(Method::PUT, &format!("/environments/production/secrets/{key}"), Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "secret", "mode": "managed", "options": options } }))).await;
    r
}

/// The grace period over: the sweep revokes the retired keys.
async fn end_grace(api: &Api) {
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND revoked_at IS NULL", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
}

/// Vendors whose rotation is a new key and a revoke after the grace period (GitLab project access
/// tokens, not GitLab's rotate; Cloudflare tokens copying a template, not Cloudflare's roll;
/// Databricks tokens; Confluent API keys for the same owner and resource): linked, rotated, the old
/// key working until the grace period ends, then revoked at the vendor.
#[tokio::test]
async fn vendor_keys_rotate_and_the_old_one_is_revoked_after_the_grace_period() {
    let api = Api::new().await;
    // GitLab.
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "gl", "vendor": "gitlab", "target": { "host": "10.0.0.1", "project": "1", "scopes": ["api"] }, "credential": "x" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a self-managed host is a hostname");
    let target = json!({ "host": "gitlab.example.com", "project": "acme/web", "scopes": ["read_api"], "access_level": 20, "expires_days": 90 });
    key_vendor(&api, "gitlab", target, "fake-gitlab-admin", "GITLAB_TOKEN", json!({ "rotate_days": 60 })).await;
    assert_eq!(api.values("production", "/").await["values"]["GITLAB_TOKEN"], "fake-gitlab-token-1");
    assert_eq!(api.sent.10.bodies.lock().unwrap()[0]["access_level"], 20);

    // A new token, not GitLab's rotate: the old one keeps working through the grace period.
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    api.ok(Method::POST, "/environments/production/secrets/GITLAB_TOKEN/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["GITLAB_TOKEN"], "fake-gitlab-token-2");
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["1", "2"]);
    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=rotation.succeeded"), None).await;
    assert_eq!(events["events"][0]["key"], "GITLAB_TOKEN", "{events}");
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["2"]);

    // Cloudflare.
    reset_vendors(&api);
    key_vendor(&api, "cloudflare", json!({ "account_id": "rollfakeaccount", "template": "tmplrollfake" }), "fake-cf-admin", "CLOUDFLARE_API_TOKEN", json!({})).await;
    assert_eq!(api.values("production", "/").await["values"]["CLOUDFLARE_API_TOKEN"], "fake-cf-token-1");
    // A new token, not Cloudflare's roll: the old value keeps working through the grace period.
    api.ok(Method::POST, "/environments/production/secrets/CLOUDFLARE_API_TOKEN/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["CLOUDFLARE_API_TOKEN"], "fake-cf-token-2");
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["cftokfake1", "cftokfake2"]);
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["cftokfake2"]);

    // Databricks.
    reset_vendors(&api);
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "dbx", "vendor": "databricks", "target": { "host": "192.168.0.10" }, "credential": "x" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a workspace host is a hostname");
    key_vendor(&api, "databricks", json!({ "host": "dbc-rollfake.cloud.databricks.com", "lifetime_days": 30 }), "fake-dbx-admin", "DATABRICKS_TOKEN", json!({ "rotate_days": 16 })).await;
    assert_eq!(api.values("production", "/").await["values"]["DATABRICKS_TOKEN"], "fake-dbx-token-1");
    api.ok(Method::POST, "/environments/production/secrets/DATABRICKS_TOKEN/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["DATABRICKS_TOKEN"], "fake-dbx-token-2");
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["dbxtokfake1", "dbxtokfake2"]);
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["dbxtokfake2"]);

    // Confluent.
    reset_vendors(&api);
    let target = json!({ "owner": "sa-rollfake", "resource": "lkc-rollfake", "environment": "env-rollfake" });
    let r = key_vendor(&api, "confluent", target, "FAKECONFLUENTADMIN:fake-confluent-admin", "CONFLUENT_API_SECRET", json!({})).await;
    api.ok(Method::PUT, "/environments/production/secrets/CONFLUENT_API_KEY", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "id", "mode": "managed" } }))).await;
    let pair = |v: Value| (v["values"]["CONFLUENT_API_KEY"].clone(), v["values"]["CONFLUENT_API_SECRET"].clone());
    assert_eq!(pair(api.values("production", "/").await), (json!("CONFLUENTFAKE1"), json!("fake-confluent-secret-1")));
    api.ok(Method::POST, "/environments/production/secrets/CONFLUENT_API_SECRET/rotate", None).await;
    assert_eq!(pair(api.values("production", "/").await), (json!("CONFLUENTFAKE2"), json!("fake-confluent-secret-2")));
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["CONFLUENTFAKE2"]);
}

/// The fake vendors' keys and requests forgotten, as if the next vendor were the first.
fn reset_vendors(api: &Api) {
    api.sent.10.live.lock().unwrap().clear();
    api.sent.10.bodies.lock().unwrap().clear();
    api.sent.10.made.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[tokio::test]
async fn keys_a_vendor_ends_rotate_before_that_and_health_warns_of_them_and_of_the_admin_credential() {
    let api = Api::new().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let day = 86_400_000;
    let gitlab = |expires_days: u16, name: &str, credential_expires_at: Option<i64>| {
        let mut r = json!({ "name": name, "vendor": "gitlab", "target": { "host": "gitlab.example.com", "project": "acme/web", "scopes": ["read_api"], "expires_days": expires_days }, "credential": "fake-gitlab-admin" });
        if let Some(t) = credential_expires_at {
            r["credential_expires_at"] = json!(t);
        }
        r
    };
    let (s, e) = api.call(Method::POST, "/saas", Some(gitlab(90, "gl", Some(now - day)))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "an admin credential that has ended already: {e}");
    let gl = api.ok(Method::POST, "/saas", Some(gitlab(90, "gl", Some(now + 10 * day)))).await;
    assert_eq!(gl["credential_expires_at"], now + 10 * day);
    assert!(!gl.to_string().contains("fake-gitlab-admin"), "{gl}");
    let link = |r: &Value, options: Value| json!({ "link": { "kind": "saas", "ref": r["id"], "field": "secret", "mode": "managed", "options": options } });

    // GitLab ends each token after 90 days: a link rotates it two weeks before, or isn't made.
    for options in [json!({}), json!({ "rotate_days": 77 })] {
        let (s, e) = api.call(Method::PUT, "/environments/production/secrets/GITLAB_TOKEN", Some(link(&gl, options.clone()))).await;
        assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("at most 76"), "{options}: {e}");
    }
    assert!(api.sent.10.live.lock().unwrap().is_empty(), "nothing issued for a refused link");
    let set = api.ok(Method::PUT, "/environments/production/secrets/GITLAB_TOKEN", Some(link(&gl, json!({ "rotate_days": 76 })))).await;
    let ends = (time::OffsetDateTime::now_utc() + time::Duration::days(90)).date().midnight().assume_utc().unix_timestamp() * 1000;
    assert_eq!(set["secret"]["expires_at"].as_i64(), Some(ends), "the key carries GitLab's end: {set}");

    // A token that ends in ten days is listed two weeks ahead; one that ends in 90 isn't. The admin
    // credential ending in ten days is listed by the registration's name, never its value.
    let short = api.ok(Method::POST, "/saas", Some(gitlab(10, "gl-short", None))).await;
    api.ok(Method::PUT, "/environments/production/secrets/GITLAB_SHORT", Some(link(&short, json!({ "rotate_days": 5 })))).await;
    let health = api.ok(Method::GET, "/health", None).await;
    let expiring: Vec<(&str, &str)> = health.as_array().unwrap().iter().filter(|f| f["issue"] == "expiring").map(|f| (f["environment"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    assert_eq!(expiring, [("", "gl"), ("production", "GITLAB_SHORT")], "{health}");
    assert!(!health.to_string().contains("fake-gitlab"), "{health}");
}

#[tokio::test]
async fn a_saas_rotators_credential_is_replaced_in_place_and_the_next_rotation_uses_it() {
    let api = Api::new().await;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let day = 86_400_000;
    let target = json!({ "host": "gitlab.example.com", "project": "acme/web", "scopes": ["read_api"], "access_level": 20, "expires_days": 90 });
    let r = key_vendor(&api, "gitlab", target, "fake-gitlab-admin", "GITLAB_TOKEN", json!({ "rotate_days": 60 })).await;
    let at = format!("/saas/{}", r["id"].as_str().unwrap());
    let last_admin = || api.sent.10.gitlab_admins.lock().unwrap().last().cloned().unwrap();
    let expiring = |health: &Value| -> Vec<String> { health.as_array().unwrap().iter().filter(|f| f["issue"] == "expiring" && f["environment"] == "").map(|f| f["key"].as_str().unwrap().to_string()).collect() };

    // A credential the vendor refuses changes nothing: the old one stays, dated as it was.
    let (s, e) = api.call(Method::PATCH, &at, Some(json!({ "credential": "fake-gitlab-wrong", "credential_expires_at": now + 10 * day, "name": "gl-ops" }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("gitlab answered 401") && !e.to_string().contains("fake-gitlab-wrong"), "{e}");
    let kept = &api.ok(Method::GET, "/saas", None).await[0];
    assert!(kept["name"] == "gitlab" && kept.get("credential_expires_at").is_none(), "{kept}");
    api.ok(Method::POST, "/environments/production/secrets/GITLAB_TOKEN/rotate", None).await;
    assert_eq!(last_admin(), "fake-gitlab-admin");

    // A good one is checked, swapped in place (the link stays), and the next rotation uses it.
    let patched = api.ok(Method::PATCH, &at, Some(json!({ "credential": "fake-gitlab-admin-2", "credential_expires_at": now + 10 * day, "name": "gl-ops" }))).await;
    assert!(patched["id"] == r["id"] && patched["name"] == "gl-ops" && patched["credential_expires_at"] == now + 10 * day && !patched.to_string().contains("fake-gitlab-admin"), "{patched}");
    assert_eq!(expiring(&api.ok(Method::GET, "/health", None).await), ["gl-ops"], "health warns of the new credential's end");
    api.ok(Method::POST, "/environments/production/secrets/GITLAB_TOKEN/rotate", None).await;
    assert_eq!((last_admin().as_str(), api.values("production", "/").await["values"]["GITLAB_TOKEN"].clone()), ("fake-gitlab-admin-2", json!("fake-gitlab-token-3")));
    // Retired keys are revoked through the new credential too.
    end_grace(&api).await;
    assert_eq!((api.sent.10.live.lock().unwrap().clone(), last_admin()), (vec!["3".to_string()], "fake-gitlab-admin-2".to_string()));

    // Moving the date moves health; audited, never with the credential.
    api.ok(Method::PATCH, &at, Some(json!({ "credential_expires_at": now + 100 * day }))).await;
    assert!(expiring(&api.ok(Method::GET, "/health", None).await).is_empty());
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.to_string().contains("changed SaaS rotator gl-ops's credential expiry") && !audit.to_string().contains("fake-gitlab-admin-2"), "{audit}");
}

/// Replacing a registration's credential makes it the replacer's: a SaaS rotator's credential, or
/// a new admin URL for a database outside roll (it carries the admin password). Its links act at the
/// replacer's rights from then on: the old maker's removal no longer stops them, and the
/// replacer's does. A rename keeps the maker. A rotator works only while whoever registered it may
/// still manage the project.
#[tokio::test]
async fn a_new_credential_moves_a_registrations_maker_to_whoever_set_it() {
    let api = Api::new().await;
    let p = api.project.clone();
    for (handle, email) in [("cat", "cat@example.com"), ("bob", "bob@example.com")] {
        let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": email, "role": "admin" }))).await;
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        assert_eq!(api.signed_in(handle, false, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    }
    let target = json!({ "host": "gitlab.example.com", "project": "acme/web", "scopes": ["read_api"], "access_level": 20, "expires_days": 90 });
    let (s, r) = api.signed_in("cat", false, Method::POST, &format!("/v1/secrets/projects/{p}/saas"), Some(json!({ "name": "gl", "vendor": "gitlab", "target": target, "credential": "fake-gitlab-admin" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{r}");
    api.ok(Method::PUT, "/environments/production/secrets/GITLAB_TOKEN", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "secret", "mode": "managed", "options": { "rotate_days": 60 } } }))).await;
    let at = format!("/v1/secrets/projects/{p}/saas/{}", r["id"].as_str().unwrap());
    let rotate = || api.call(Method::POST, "/environments/production/secrets/GITLAB_TOKEN/rotate", None);
    let last_admin = || api.sent.10.gitlab_admins.lock().unwrap().last().cloned().unwrap();

    // Bob swaps in his own credential: the registration is his now, and a rename keeps it so.
    let (s, b) = api.signed_in("bob", false, Method::PATCH, &at, Some(json!({ "credential": "fake-gitlab-admin-2" }))).await;
    assert!(s.is_success() && b["created_by"] == "usr_bob", "{s} {b}");
    let renamed = api.ok(Method::PATCH, &at, Some(json!({ "name": "gl-ops" }))).await;
    assert_eq!(renamed["created_by"], "usr_bob", "{renamed}");
    // The same for an outside database's admin URL.
    let new = json!({ "name": "billing", "url": "postgres://admin:hunter2@db.example:5432/app", "roles": ["app_blue", "app_green"] });
    let (s, d) = api.signed_in("cat", false, Method::POST, &format!("/v1/secrets/projects/{p}/outside-databases"), Some(new)).await;
    assert!(s == StatusCode::CREATED && d["created_by"] == "usr_cat", "{s} {d}");
    api.ok(Method::PUT, "/environments/production/secrets/DB_PASSWORD", Some(json!({ "link": { "kind": "outside_database", "ref": d["id"], "field": "password", "mode": "managed" } }))).await;
    let db_at = format!("/v1/secrets/projects/{p}/outside-databases/{}", d["id"].as_str().unwrap());
    let (s, b) = api.signed_in("bob", false, Method::PATCH, &db_at, Some(json!({ "url": "postgres://admin:hunter2@db.example:5432/app?sslmode=require" }))).await;
    assert!(s.is_success() && b["created_by"] == "usr_bob", "{s} {b}");
    let audit = api.ok(Method::GET, "/audit", None).await.to_string();
    assert!(audit.contains("maker moved from usr_cat to usr_bob") && !audit.contains("fake-gitlab-admin-2") && !audit.contains("hunter2"), "{audit}");
    assert_eq!(audit.matches("maker moved from usr_cat to usr_bob").count(), 2, "{audit}");
    // A GitHub App's private key too (as a cluster's token, a Snowflake or Atlas credential and a
    // directory's bind password).
    let key = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----";
    let (s, app) = api.signed_in("cat", false, Method::POST, &format!("/v1/secrets/projects/{p}/github-apps"), Some(json!({ "name": "deploy", "app_id": 1, "installation_id": 7, "private_key": key, "repositories": ["web"], "permissions": { "contents": "read" } }))).await;
    assert!(s == StatusCode::CREATED && app["created_by"] == "usr_cat", "{s} {app}");
    let (s, b) = api.signed_in("bob", false, Method::PATCH, &format!("/v1/secrets/projects/{p}/github-apps/{}", app["id"].as_str().unwrap()), Some(json!({ "private_key": key }))).await;
    assert!(s.is_success() && b["created_by"] == "usr_bob", "{s} {b}");

    // A rotator Cat registered (a URL outside roll that chooses a key's value).
    let (s, rot) = api.signed_in("cat", false, Method::POST, &format!("/v1/secrets/projects/{p}/rotators"), Some(json!({ "name": "stripe", "url": "https://rotator.example/stripe" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{rot}");
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE_KEY", Some(json!({ "link": { "kind": "rotator", "ref": rot["id"], "field": "value", "mode": "managed" } }))).await;
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "vendor-key-1");

    // Cat leaves: nothing of hers acts here any more (her rotator stops choosing values at once),
    // and Bob's credential keeps rotating.
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{p}/members/usr_cat"), None).await.0, StatusCode::NO_CONTENT);
    let (s, e) = rotate().await;
    assert!(s.is_success(), "{s} {e}");
    assert_eq!(last_admin(), "fake-gitlab-admin-2");
    let (s, e) = api.call(Method::POST, "/environments/production/secrets/STRIPE_KEY/rotate", None).await;
    assert!(!s.is_success() && e.to_string().contains("usr_cat"), "{s} {e}");
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "vendor-key-1", "the old value stands");
    // Bob leaves: his credential stops acting through roll at once.
    let issued = api.values("production", "/").await["values"]["GITLAB_TOKEN"].clone();
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{p}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    let (s, e) = rotate().await;
    assert!(!s.is_success() && e.to_string().contains("usr_bob"), "{s} {e}");
    assert_eq!(api.values("production", "/").await["values"]["GITLAB_TOKEN"], issued, "the old value stands");
    let (s, e) = api.call(Method::POST, "/environments/production/secrets/DB_PASSWORD/rotate", None).await;
    assert!(!s.is_success() && e.to_string().contains("usr_bob"), "{s} {e}");
}

#[tokio::test]
async fn openai_service_account_keys_rotate_and_a_leaked_one_is_revoked_at_once() {
    let api = Api::new().await;
    key_vendor(&api, "openai", json!({ "project_id": "proj_rollfake" }), "fake-openai-admin", "OPENAI_API_KEY", json!({})).await;
    assert_eq!(api.values("production", "/").await["values"]["OPENAI_API_KEY"], "fake-openai-key-1");
    api.ok(Method::PUT, "/environments/production/secrets/OPENAI_SERVICE_ACCOUNT_ID", Some(json!({ "link": { "kind": "saas", "ref": api.ok(Method::GET, "/saas", None).await[0]["id"], "field": "id", "mode": "managed" } }))).await;
    assert_eq!(api.values("production", "/").await["values"]["OPENAI_SERVICE_ACCOUNT_ID"], "svc_acct_fake1", "one service account for both keys");

    // A leak: rotate, then end the retired key's lease instead of waiting out the grace period.
    api.ok(Method::POST, "/environments/production/secrets/OPENAI_API_KEY/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["OPENAI_API_KEY"], "fake-openai-key-2");
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["svc_acct_fake1", "svc_acct_fake2"]);
    let leases = api.ok(Method::GET, "/leases", None).await;
    let retired = leases.as_array().unwrap().iter().find(|l| l["kind"] == "retired" && l["revoked_at"].is_null()).unwrap();
    api.ok(Method::DELETE, &format!("/leases/{}", retired["id"].as_str().unwrap()), None).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), ["svc_acct_fake2"], "deleting the service account revoked its key");
}

#[tokio::test]
async fn datadog_keys_rotate_and_a_refused_rotation_is_rotation_failed() {
    let api = Api::new().await;
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "dd", "vendor": "datadog", "target": { "site": "datadog.attacker.example", "key": "api" }, "credential": "a:b" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only Datadog's own sites");
    key_vendor(&api, "datadog", json!({ "site": "datadoghq.eu", "key": "api" }), "fake-dd-api:fake-dd-app", "DD_API_KEY", json!({})).await;
    assert_eq!(api.values("production", "/").await["values"]["DD_API_KEY"], "fake-dd-api_keys-1");
    // Application keys of the credential's user, with the scopes asked for.
    let app = api.ok(Method::POST, "/saas", Some(json!({ "name": "dd-app", "vendor": "datadog", "target": { "site": "datadoghq.eu", "key": "application", "scopes": ["dashboards_read"] }, "credential": "fake-dd-api:fake-dd-app" }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/DD_APP_KEY", Some(json!({ "link": { "kind": "saas", "ref": app["id"], "field": "secret", "mode": "managed" } }))).await;
    assert_eq!(api.values("production", "/").await["values"]["DD_APP_KEY"], "fake-dd-application_keys-2");
    assert_eq!(api.sent.10.bodies.lock().unwrap()[1]["data"]["attributes"]["scopes"], json!(["dashboards_read"]));

    api.ok(Method::POST, "/environments/production/secrets/DD_API_KEY/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["DD_API_KEY"], "fake-dd-api_keys-3");
    end_grace(&api).await;
    let first = "00000000-0000-0000-0000-000000000001";
    assert!(!api.sent.10.live.lock().unwrap().iter().any(|k| k == first), "the old API key is deleted");

    // The admin key revoked at Datadog: the scheduled rotation fails, and says so.
    api.sent.10.refuse.store(true, std::sync::atomic::Ordering::Relaxed);
    let p = api.project.clone();
    api.db
        .write(move |c| {
            let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'DD_API_KEY'", [p.as_str()], |r| r.get(0))?;
            let mut state: Value = serde_json::from_str(&state).unwrap();
            state["issued_at"] = json!(0);
            c.execute("UPDATE secrets SET link_state = ?, link = replace(link, '\"mode\":\"managed\"', '\"mode\":\"managed\",\"options\":{\"rotate_days\":1}') WHERE project_id = ? AND key = 'DD_API_KEY'", [state.to_string().as_str(), p.as_str()])
        })
        .unwrap();
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=rotation.failed"), None).await;
    assert_eq!(events["events"][0]["key"], "DD_API_KEY", "{events}");
    assert!(events.to_string().contains("datadog answered 403"), "{events}");
    assert_eq!(api.values("production", "/").await["values"]["DD_API_KEY"], "fake-dd-api_keys-3", "the key in use stays");
    let failing = async || api.ok(Method::GET, "/health", None).await.as_array().unwrap().iter().filter(|f| f["issue"] == "rotation_failing" && f["key"] == "DD_API_KEY").count();
    assert_eq!(failing().await, 1);
    // Given up on: unlinked and set by hand, nothing is failing any more.
    api.sent.10.refuse.store(false, std::sync::atomic::Ordering::Relaxed);
    api.ok(Method::PUT, "/environments/production/secrets/DD_API_KEY", Some(json!({ "value": "fake-static-dd-key", "link": null }))).await;
    assert_eq!(failing().await, 0);
}

#[tokio::test]
async fn a_key_read_only_through_an_import_isnt_unread() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/secrets/SENTRY_DSN?path=/shared", Some(json!({ "value": "https://fake-dsn@sentry.example/1" }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/OLD_TOKEN?path=/old", Some(json!({ "value": "fake-old-token" }))).await;
    api.ok(Method::PUT, "/environments/staging/imports?path=/api", Some(json!([{ "environment": "staging", "path": "/shared" }]))).await;
    // The api folder's service reads it; nobody reads /shared itself, nor /old.
    let token = api.token(json!({ "name": "api", "environments": ["staging"], "actions": ["read", "reveal"] }));
    let (s, v) = api.req(Method::GET, "/environments/staging/values?path=/api", None, Some(token.as_str())).await;
    assert!(s == StatusCode::OK && v["values"]["SENTRY_DSN"].is_string(), "{s} {v}");
    // Both set long ago.
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE secrets SET updated_at = updated_at - 8640000000 WHERE project_id = ?", [p.as_str()])).unwrap();
    let unread: Vec<String> = api.ok(Method::GET, "/health", None).await.as_array().unwrap().iter().filter(|f| f["issue"] == "unread").map(|f| format!("{}:{}", f["path"].as_str().unwrap(), f["key"].as_str().unwrap())).collect();
    assert_eq!(unread, ["/old:OLD_TOKEN"], "a key read through an import is read");
    // Insights in its own folder say when, too.
    let i = api.ok(Method::GET, "/environments/staging/insights?path=/shared", None).await;
    assert!(i["keys"].as_array().unwrap().iter().any(|k| k["key"] == "SENTRY_DSN" && k["last_read_at"].is_i64()), "{i}");
}

#[tokio::test]
async fn sonarqube_tokens_rotate_and_the_old_one_is_revoked_after_the_grace_period() {
    let api = Api::new().await;
    for (target, why) in [
        (json!({ "host": "10.0.0.1" }), "a server's host is a hostname"),
        (json!({ "kind": "project_analysis", "project": "acme-web" }), "SonarQube Cloud has user tokens only"),
        (json!({ "host": "sonar.example.com", "kind": "project_analysis" }), "a project analysis token names its project"),
    ] {
        let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "sq", "vendor": "sonarqube", "target": target, "credential": "x" }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}");
    }
    let target = json!({ "host": "sonar.example.com", "kind": "project_analysis", "project": "acme:web", "expires_days": 90 });
    key_vendor(&api, "sonarqube", target, "fake-sonar-admin", "SONAR_TOKEN", json!({ "rotate_days": 60 })).await;
    assert_eq!(api.values("production", "/").await["values"]["SONAR_TOKEN"], "squ_fakesonar1");
    let body = api.sent.10.bodies.lock().unwrap()[0].clone();
    assert!(body["type"] == "PROJECT_ANALYSIS_TOKEN" && body["projectKey"] == "acme:web" && body["expirationDate"].as_str().is_some_and(|d| d.len() == 10), "{body}");

    // Each token has a name of its own (SonarQube revokes by name); the old one lasts the grace period.
    api.ok(Method::POST, "/environments/production/secrets/SONAR_TOKEN/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["SONAR_TOKEN"], "squ_fakesonar2");
    let live = api.sent.10.live.lock().unwrap().clone();
    assert!(live.len() == 2 && live[0] != live[1], "{live:?}");
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), [live[1].clone()]);

    // SonarQube Cloud, the default host: user tokens.
    let cloud = api.ok(Method::POST, "/saas", Some(json!({ "name": "sq-cloud", "vendor": "sonarqube", "credential": "fake-sonar-admin" }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/SONAR_CLOUD_TOKEN", Some(json!({ "link": { "kind": "saas", "ref": cloud["id"], "field": "secret", "mode": "managed" } }))).await;
    assert_eq!(api.values("production", "/").await["values"]["SONAR_CLOUD_TOKEN"], "squ_fakesonar3");
    assert_eq!(api.sent.10.bodies.lock().unwrap()[2]["type"], "USER_TOKEN");
}

#[tokio::test]
async fn salesforce_consumer_secrets_rotate_and_the_old_one_ends_when_the_new_one_is_promoted() {
    let api = Api::new().await;
    let target = |app: &str, consumer: &str| json!({ "domain": "acme-rollfake.my.salesforce.com", "app_id": app, "consumer_id": consumer });
    let admin = "FAKESFADMINKEY:fake-sf-admin-secret";
    for (t, why) in [
        (json!({ "domain": "10.0.0.1", "app_id": "0xIRollFakeApp1", "consumer_id": "888RollFakeCon1" }), "a My Domain host is a hostname"),
        (target("RollFakeApp1xyz", "888RollFakeCon1"), "an external client app's id starts 0x"),
    ] {
        let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "sf", "vendor": "salesforce", "target": t, "credential": admin }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}");
    }
    // Rotating the app roll signs in as would end roll's own credential.
    let (s, e) = api.call(Method::POST, "/saas", Some(json!({ "name": "sf", "vendor": "salesforce", "target": target("0xIRollFakeAdmn", "888RollFakeAdmn"), "credential": admin }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("the app roll signs in as"), "{e}");

    let r = key_vendor(&api, "salesforce", target("0xIRollFakeApp1", "888RollFakeCon1"), admin, "SALESFORCE_CLIENT_SECRET", json!({ "rotate_days": 14 })).await;
    api.ok(Method::PUT, "/environments/production/secrets/SALESFORCE_CLIENT_ID", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "id", "mode": "managed", "options": { "rotate_days": 14 } } }))).await;
    let values = |v: Value| (v["values"]["SALESFORCE_CLIENT_ID"].clone(), v["values"]["SALESFORCE_CLIENT_SECRET"].clone());
    assert_eq!(values(api.values("production", "/").await), (json!("FAKESFKEY1"), json!("fake-sf-secret-1")));
    // Staged beside the app's credential from before roll: both sign in.
    assert_eq!(api.sent.10.salesforce.lock().unwrap().working(), ["FAKESFKEY0", "FAKESFKEY1"]);

    // The next rotation promotes the first key (ending the one from before roll) and stages a new
    // one; the old key works through the grace period, and promoting the new one ends it.
    for n in [2, 3] {
        api.ok(Method::POST, "/environments/production/secrets/SALESFORCE_CLIENT_SECRET/rotate", None).await;
        assert_eq!(values(api.values("production", "/").await), (json!(format!("FAKESFKEY{n}")), json!(format!("fake-sf-secret-{n}"))));
        assert_eq!(api.sent.10.salesforce.lock().unwrap().working(), [format!("FAKESFKEY{}", n - 1), format!("FAKESFKEY{n}")]);
        end_grace(&api).await;
        assert_eq!(api.sent.10.salesforce.lock().unwrap().working(), [format!("FAKESFKEY{n}")]);
    }
}

#[tokio::test]
async fn jenkins_api_tokens_are_verified_before_the_old_one_is_revoked() {
    let api = Api::new().await;
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "ci", "vendor": "jenkins", "target": { "host": "jenkins.example.com:8443", "user": "roll-bot" }, "credential": "x" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a controller's host is a hostname");
    key_vendor(&api, "jenkins", json!({ "host": "jenkins.example.com", "user": "roll-bot" }), "fake-jenkins-admin", "JENKINS_API_TOKEN", json!({})).await;
    assert_eq!(api.values("production", "/").await["values"]["JENKINS_API_TOKEN"], "fake-jenkins-token-1");
    let first = "00000000-0000-4000-8000-000000000001";
    let second = "00000000-0000-4000-8000-000000000002";
    api.ok(Method::POST, "/environments/production/secrets/JENKINS_API_TOKEN/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["JENKINS_API_TOKEN"], "fake-jenkins-token-2");
    assert_eq!(*api.sent.10.live.lock().unwrap(), [first, second]);
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), [second]);

    // A new token that doesn't sign in is taken back: the token in use stays, and the scheduled
    // rotation is rotation.failed.
    api.sent.10.jenkins_unverified.store(true, std::sync::atomic::Ordering::Relaxed);
    let p = api.project.clone();
    api.db
        .write(move |c| {
            let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'JENKINS_API_TOKEN'", [p.as_str()], |r| r.get(0))?;
            let mut state: Value = serde_json::from_str(&state).unwrap();
            state["issued_at"] = json!(0);
            c.execute("UPDATE secrets SET link_state = ?, link = replace(link, '\"mode\":\"managed\"', '\"mode\":\"managed\",\"options\":{\"rotate_days\":1}') WHERE project_id = ? AND key = 'JENKINS_API_TOKEN'", [state.to_string().as_str(), p.as_str()])
        })
        .unwrap();
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=rotation.failed"), None).await;
    assert!(events["events"][0]["key"] == "JENKINS_API_TOKEN" && events.to_string().contains("jenkins answered 401 verifying the new token"), "{events}");
    assert_eq!(api.values("production", "/").await["values"]["JENKINS_API_TOKEN"], "fake-jenkins-token-2", "the token in use stays");
    assert_eq!(*api.sent.10.live.lock().unwrap(), [second], "the unverified token was revoked");
}

#[tokio::test]
async fn prisma_cloud_access_keys_are_verified_and_the_old_one_is_deleted_after_the_grace_period() {
    let api = Api::new().await;
    let (s, _) = api.call(Method::POST, "/saas", Some(json!({ "name": "pc", "vendor": "prismacloud", "target": { "api": "api.prismacloud.example", "service_account": "roll-ci" }, "credential": "a:b" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only Prisma Cloud's own API hosts");
    let target = json!({ "api": "api2.eu.prismacloud.io", "service_account": "roll-ci", "expires_days": 90 });
    let r = key_vendor(&api, "prismacloud", target, "FAKEPRISMAADMIN:fake-prisma-admin", "PRISMA_CLOUD_SECRET_KEY", json!({ "rotate_days": 60 })).await;
    api.ok(Method::PUT, "/environments/production/secrets/PRISMA_CLOUD_ACCESS_KEY", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "id", "mode": "managed", "options": { "rotate_days": 60 } } }))).await;
    let pair = |v: Value| (v["values"]["PRISMA_CLOUD_ACCESS_KEY"].clone(), v["values"]["PRISMA_CLOUD_SECRET_KEY"].clone());
    let (first, second) = ("00000000-0000-4000-9000-000000000001", "00000000-0000-4000-9000-000000000002");
    assert_eq!(pair(api.values("production", "/").await), (json!(first), json!("fake-prisma-secret-1")));
    let body = api.sent.10.bodies.lock().unwrap()[0].clone();
    assert!(body["serviceAccountName"] == "roll-ci" && body["expiresOn"].as_i64().is_some_and(|t| t > code_sql::now_ms()), "{body}");
    // The new key signed in before it was kept; the old one works through the grace period.
    api.ok(Method::POST, "/environments/production/secrets/PRISMA_CLOUD_SECRET_KEY/rotate", None).await;
    assert_eq!(pair(api.values("production", "/").await), (json!(second), json!("fake-prisma-secret-2")));
    assert!(api.sent.10.prisma.lock().unwrap().sessions.iter().any(|s| s.ends_with(second)), "the new key was checked");
    assert_eq!(*api.sent.10.live.lock().unwrap(), [first, second]);
    end_grace(&api).await;
    assert_eq!(*api.sent.10.live.lock().unwrap(), [second]);
}

/// Paddle's model: the registration is the key itself, each rotation is made with it and replaces
/// it there, and Paddle ends the old secret after the grace roll asks for (none for a leak).
#[tokio::test]
async fn paddle_keys_rotate_themselves_and_a_leaked_one_ends_at_once() {
    let api = Api::new().await;
    let other = concat!("pdl_", "sdbx_", "apikey_", "01jrollfakeotherkey000000a_x");
    let (s, e) = api.call(Method::POST, "/saas", Some(json!({ "name": "paddle", "vendor": "paddle", "target": { "api_key_id": PADDLE_KEY_ID }, "credential": other }))).await;
    assert!(s == StatusCode::BAD_REQUEST && !e.to_string().contains(other), "the credential is the key the target names: {e}");
    let r = key_vendor(&api, "paddle", json!({ "api_key_id": PADDLE_KEY_ID }), &paddle_secret(0), "PADDLE_API_KEY", json!({})).await;
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/PADDLE_API_KEY_ID", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "id", "mode": "managed", "options": { "grace_minutes": 2000 } } }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("1440"), "Paddle keeps an old secret a day at most: {e}");
    let paddle = || {
        let p = api.sent.10.paddle.lock().unwrap();
        (p.current.clone(), p.old.clone(), p.bodies.iter().map(|b| b["grace_period_seconds"].as_u64().unwrap()).collect::<Vec<_>>())
    };
    // Linking rotated the registered key with itself, and checking the new secret activated it:
    // the old one has the link's hour of grace at Paddle.
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(1));
    assert_eq!(paddle(), (paddle_secret(1), Some((paddle_secret(0), 3600)), vec![3600]));

    // The next rotation is made with the key the registration holds now.
    api.ok(Method::POST, "/environments/production/secrets/PADDLE_API_KEY/rotate", None).await;
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(2));
    assert_eq!(paddle(), (paddle_secret(2), Some((paddle_secret(1), 3600)), vec![3600, 3600]));
    // Nothing to revoke after the grace period: Paddle ends the old secret by itself.
    end_grace(&api).await;
    assert_eq!(paddle().0, paddle_secret(2));

    // A leak (leaks.rotate managed): rotated with no grace, so the leaked secret ends at once.
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let writer = api.token(json!({ "name": "deploy", "actions": ["read", "reveal", "write"] }));
    api.req(Method::POST, "/leaks", Some(json!({ "candidates": [paddle_secret(2)], "leaked": true })), Some(writer.as_str())).await;
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(3));
    assert_eq!(paddle(), (paddle_secret(3), Some((paddle_secret(2), 0)), vec![3600, 3600, 0]));
    let audit = api.ok(Method::GET, "/audit", None).await.to_string();
    assert!(!audit.contains("fakesecret"), "never a key: {audit}");
}

/// A leak's rotation that read the key before a scheduled one stored its new secret, and rotates
/// after it: Paddle keeps only the newest secret (the leak gives the one before none), so that's
/// the one the key ends with, not the one Paddle is ending.
#[tokio::test]
async fn paddle_rotations_at_once_leave_the_key_on_the_secret_paddle_keeps() {
    let api = Api::new().await;
    let admin = api.token(json!({ "name": "admin", "actions": ["admin"] }));
    let maker = admin.replace("rlt_test", "tok_");
    let (s, r) = api.req(Method::POST, "/saas", Some(json!({ "name": "paddle", "vendor": "paddle", "target": { "api_key_id": PADDLE_KEY_ID }, "credential": paddle_secret(0) })), Some(admin.as_str())).await;
    assert!(s.is_success(), "{r}");
    api.ok(Method::PUT, "/environments/production/secrets/PADDLE_API_KEY", Some(json!({ "link": { "kind": "saas", "ref": r["id"], "field": "secret", "mode": "managed", "options": { "rotate_days": 1 } } }))).await;
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(1));
    let p = api.project.clone();
    api.db
        .write(move |c| {
            let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'PADDLE_API_KEY'", [p.as_str()], |r| r.get(0))?;
            let mut state: Value = serde_json::from_str(&state).unwrap();
            state["issued_at"] = json!(0);
            c.execute("UPDATE secrets SET link_state = ? WHERE project_id = ? AND key = 'PADDLE_API_KEY'", [state.to_string().as_str(), p.as_str()])
        })
        .unwrap();
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let writer = api.token(json!({ "name": "deploy", "actions": ["read", "reveal", "write"] }));

    // The leak's rotation reads the key and waits; the scheduled one (due) rotates and is stored;
    // then the leak's goes on.
    let (held, go) = Pause::arm(&api.gate.pause, &maker);
    let leak = api.req(Method::POST, "/leaks", Some(json!({ "candidates": [paddle_secret(1)], "leaked": true })), Some(writer.as_str()));
    let scheduled = async {
        Pause::reached(held).await;
        let s = api.secrets.clone();
        tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
        assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(2), "the scheduled rotation was stored");
        go.send(()).unwrap();
    };
    let ((s, scanned), ()) = tokio::join!(leak, scheduled);
    assert!(s.is_success(), "{scanned}");
    let (graces, current, old) = {
        let p = api.sent.10.paddle.lock().unwrap();
        (p.bodies.iter().map(|b| b["grace_period_seconds"].as_u64().unwrap()).collect::<Vec<_>>(), p.current.clone(), p.old.clone())
    };
    assert_eq!(graces, [3600, 3600, 0], "linked, scheduled, then the leak's");
    assert_eq!((current, old), (paddle_secret(3), Some((paddle_secret(2), 0))));
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], paddle_secret(3), "the key Paddle keeps");

    // A loser replaces only the credential it raced with: a value set by hand after the winner's
    // write stays, and the loser is stale.
    let (held, go) = Pause::arm(&api.gate.pause, &maker);
    let rotate = || api.call(Method::POST, "/environments/production/secrets/PADDLE_API_KEY/rotate", None);
    let meanwhile = async {
        Pause::reached(held).await;
        assert!(rotate().await.0.is_success(), "the winner");
        api.ok(Method::PUT, "/environments/production/secrets/PADDLE_API_KEY", Some(json!({ "value": "set-by-hand" }))).await;
        go.send(()).unwrap();
    };
    let ((s, e), ()) = tokio::join!(rotate(), meanwhile);
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!(api.values("production", "/").await["values"]["PADDLE_API_KEY"], "set-by-hand");
}

#[tokio::test]
async fn a_database_outside_roll_hands_out_logins_in_turn_and_per_lease() {
    let api = Api::new().await;
    // A password with a # unencoded: parsers disagree on where it ends, so it's refused, never
    // shown as the host.
    let (s, e) = api.call(Method::POST, "/outside-databases", Some(json!({ "name": "x", "url": "postgres://admin:abc#def@db.example/app", "roles": ["app_blue", "app_green"] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && !e.to_string().contains("abc"), "{e}");
    let new = json!({ "name": "billing", "url": "postgres://admin:hunter2@db.example:5432/app?sslmode=require", "roles": ["app_blue", "app_green"], "group": "app_rw" });
    let d = api.ok(Method::POST, "/outside-databases", Some(new)).await;
    assert_eq!((d["host"].as_str(), d.get("url")), (Some("db.example:5432"), None), "the admin URL stays sealed: {d}");
    let link = |field: &str| json!({ "kind": "outside_database", "ref": d["id"], "field": field, "mode": "managed" });
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "DB_USER", "link": link("username") }, { "op": "set", "key": "DB_PASSWORD", "link": link("password") }] }))).await;
    let login = || async {
        let v = api.values("production", "/").await["values"].clone();
        (v["DB_USER"].as_str().unwrap().to_string(), v["DB_PASSWORD"].as_str().unwrap().to_string())
    };
    let password = |role: &str| api.outside.0.lock().unwrap().get(role).cloned();
    let blue = login().await;
    assert_eq!((blue.0.as_str(), password("app_blue")), ("app_blue", Some(blue.1.clone())));

    // Each rotation hands out the other role; the one in use keeps working through the grace.
    // It rewrites DB_USER too, so a token that may write DB_PASSWORD alone may not rotate it (told
    // how many keys share the login, not which). One that may write both, but read neither, hears
    // only of the key it rotated.
    let writer = |keys: &[&str]| {
        let mut rule = roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Write]);
        rule.keys = Some(keys.iter().map(|k| k.to_string()).collect());
        api.gate.grant("writer", rule, None).0
    };
    let rotate = || api.call(Method::POST, "/environments/production/secrets/DB_PASSWORD/rotate", None);
    let (s, e) = api.req(Method::POST, "/environments/production/secrets/DB_PASSWORD/rotate", None, Some(&writer(&["DB_PASSWORD"]))).await;
    assert!(s == StatusCode::FORBIDDEN && e.to_string().contains("1 other key") && !e.to_string().contains("DB_USER"), "{s} {e}");
    assert_eq!(login().await, blue, "refused before anything was issued");
    let (s, r) = api.req(Method::POST, "/environments/production/secrets/DB_PASSWORD/rotate", None, Some(&writer(&["DB_PASSWORD", "DB_USER"]))).await;
    assert!(s.is_success(), "{r}");
    assert_eq!(r["items"].as_array().unwrap().iter().map(|i| i["key"].as_str().unwrap()).collect::<Vec<_>>(), ["DB_PASSWORD"], "{r}");
    let green = login().await;
    assert_eq!((green.0.as_str(), password("app_green"), password("app_blue")), ("app_green", Some(green.1.clone()), Some(blue.1.clone())));
    // Both roles are taken (green in use, blue in its grace): another rotation waits, resetting
    // nothing, even once the issue's own short hold on green is over.
    let id = d["id"].as_str().unwrap().to_string();
    let unhold = || {
        let id = id.clone();
        api.db
            .write(move |c| {
                let s: String = c.query_row("SELECT state FROM outside_dbs WHERE id = ?", [id.as_str()], |r| r.get(0))?;
                let mut v: Value = serde_json::from_str(&s).unwrap();
                v["held"] = json!({});
                c.execute("UPDATE outside_dbs SET state = ? WHERE id = ?", [v.to_string().as_str(), id.as_str()])
            })
            .unwrap()
    };
    unhold();
    assert_eq!(rotate().await.0, StatusCode::CONFLICT);
    assert_eq!((login().await, password("app_blue")), (green.clone(), Some(blue.1.clone())));
    // Blue's grace ends: its password goes, and it's free again.
    let expire = |cond: &'static str| {
        let p = api.project.clone();
        api.db.write(move |c| c.execute(&format!("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND {cond}"), [p.as_str()])).unwrap();
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    expire("1 = 1").await;
    assert_ne!(password("app_blue"), Some(blue.1.clone()));
    // A rotation the server refused changes nothing, and the next one takes the free role.
    api.outside.1.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(!rotate().await.0.is_success());
    api.outside.1.store(false, std::sync::atomic::Ordering::Relaxed);
    assert_eq!((login().await, password("app_green")), (green.clone(), Some(green.1.clone())));
    assert!(rotate().await.0.is_success());
    let blue2 = login().await;
    assert_eq!((blue2.0.as_str(), password("app_green")), ("app_blue", Some(green.1.clone())));
    // A retirement that comes late (blue's first) doesn't undo blue's reissue.
    let (p, late) = (api.project.clone(), json!({ "kind": "outside_database", "ref": d["id"], "field": "username", "mode": "managed" }).to_string());
    api.db
        .write(move |c| {
            c.execute(
                "INSERT INTO leases (id, project_id, env_id, key, kind, link, handle, consumer, issued_at, expires_at, revoked_at) VALUES ('lse_late', ?, '', '', 'retired', ?, '{\"role\":\"app_blue\",\"generation\":1}', 'test', 0, 1, NULL)",
                [p.as_str(), late.as_str()],
            )
        })
        .unwrap();
    expire("id = 'lse_late'").await;
    assert_eq!(password("app_blue"), Some(blue2.1.clone()));
    // Its two roles serve one environment.
    let (s, v) = api.call(Method::PUT, "/environments/staging/secrets/DB_USER", Some(json!({ "link": link("username") }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "{v}");

    // Dynamic: each resolve is a login of its own in the group, valid until its lease ends (the
    // server enforces it), renewed with the lease, dropped when it ends.
    let dynamic = |field: &str| json!({ "kind": "outside_database", "ref": d["id"], "field": field, "mode": "dynamic", "options": { "ttl_minutes": 15 } });
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "TMP_USER", "link": dynamic("username") }, { "op": "set", "key": "TMP_PASSWORD", "link": dynamic("password") }] }))).await;
    let a = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:report" }))).await;
    let b = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:report" }))).await;
    let user = a["values"]["TMP_USER"].as_str().unwrap().to_string();
    assert_ne!(user, b["values"]["TMP_USER"].as_str().unwrap());
    assert_eq!(password(&user).as_deref(), a["values"]["TMP_PASSWORD"].as_str());
    let (group, until) = api.outside.2.lock().unwrap()[&user].clone();
    let lease = a["leases"][0].as_str().unwrap();
    let expires = api.ok(Method::GET, "/leases", None).await.as_array().unwrap().iter().find(|l| l["id"] == lease).unwrap()["expires_at"].as_i64().unwrap();
    assert!(group == "app_rw" && until > expires && until <= expires + 10 * 60_000, "{group} {until} {expires}");
    let renewed = api.ok(Method::POST, &format!("/leases/{lease}/renew"), Some(json!({ "ttl_minutes": 120 }))).await;
    assert!(api.outside.2.lock().unwrap()[&user].1 > renewed["expires_at"].as_i64().unwrap());
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    assert_eq!(password(&user), None);

    let (s, _) = api.call(Method::DELETE, &format!("/outside-databases/{}", d["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its keys keep it");

    // The admin's own password rotates to one nobody knows but roll, which keeps using it; the
    // registration is edited in place (a name, a URL whose password changed elsewhere), links intact.
    let id = d["id"].as_str().unwrap();
    api.ok(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await;
    let admin = api.outside.0.lock().unwrap()["admin"].clone();
    assert!(admin.len() == 40 && admin != "hunter2");
    assert!(api.ok(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await["host"] == "db.example:5432", "a second rotation logs in with the first's password");
    assert_ne!(api.outside.0.lock().unwrap()["admin"], admin);
    // The server takes a new password but its reply is lost: roll keeps the one that logs in.
    api.outside.3.store(true, std::sync::atomic::Ordering::Relaxed);
    api.ok(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await;
    api.outside.3.store(false, std::sync::atomic::Ordering::Relaxed);
    api.ok(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await;
    // Lost reply and an unreachable server: roll keeps both URLs. Another rotation meanwhile is
    // refused (the first may still land), and the next use that finds only the new one logging in
    // finishes the rotation.
    let set = |flag: &std::sync::atomic::AtomicBool, on: bool| flag.store(on, std::sync::atomic::Ordering::Relaxed);
    set(&api.outside.3, true);
    set(&api.outside.4, true);
    assert!(!api.call(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await.0.is_success());
    set(&api.outside.3, false);
    set(&api.outside.4, false);
    assert_eq!(api.call(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await.0, StatusCode::CONFLICT, "another rotation is in flight");
    let lease = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:report" }))).await;
    assert!(password(lease["values"]["TMP_USER"].as_str().unwrap()).is_some(), "issuing finished the interrupted rotation");
    api.ok(Method::POST, &format!("/outside-databases/{id}/rotate-admin"), None).await;
    // Its logins live on this server: it moves to another only once nothing links to it.
    let (s, e) = api.call(Method::PATCH, &format!("/outside-databases/{id}"), Some(json!({ "url": "postgres://admin:x@other.example/app" }))).await;
    assert!(s == StatusCode::CONFLICT && !e.to_string().contains(":x@"), "{e}");
    // A password changed elsewhere: the registration takes the new URL, checked first.
    api.outside.0.lock().unwrap().insert("admin".into(), "reset".into());
    let (s, _) = api.call(Method::PATCH, &format!("/outside-databases/{id}"), Some(json!({ "url": "postgres://admin:wrong@db.example:5432/app" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a URL that doesn't log in isn't kept");
    let renamed = api.ok(Method::PATCH, &format!("/outside-databases/{id}"), Some(json!({ "name": "billing-eu", "url": "postgres://admin:reset@db.example:5432/app" }))).await;
    assert_eq!((renamed["name"].as_str(), renamed["host"].as_str()), (Some("billing-eu"), Some("db.example:5432")));
    let lease = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:report" }))).await;
    assert!(password(lease["values"]["TMP_USER"].as_str().unwrap()).is_some(), "its links carry on through the new URL");
}

#[tokio::test]
async fn a_kubernetes_cluster_issues_short_lived_service_account_tokens() {
    let api = Api::new().await;
    let (s, _) = api.call(Method::POST, "/kubernetes", Some(json!({ "name": "prod", "api_url": KUBE, "token": "not-the-admin-token", "namespaces": ["ci"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "the API server must take the admin token");
    let k = api.ok(Method::POST, "/kubernetes", Some(json!({ "name": "prod", "api_url": format!("{KUBE}/"), "ca_pem": KUBE_CA, "token": "fake-admin-token", "namespaces": ["ci"] }))).await;
    assert_eq!((k["api_url"].as_str(), k["has_ca"].as_bool()), (Some(KUBE), Some(true)), "{k}");

    // Dynamic only, naming the service account; a token that can't be revoked has a short lease.
    let link = |field: &str, ttl: u64| json!({ "kind": "kubernetes", "ref": k["id"], "field": field, "mode": "dynamic", "options": { "namespace": "ci", "service_account": "deployer", "audiences": ["vault"], "ttl_minutes": ttl } });
    let (s, _) = api.call(Method::PUT, "/environments/staging/secrets/KUBE_TOKEN", Some(json!({ "link": link("token", 7 * 24 * 60) }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a week-long token is refused");
    let ops: Vec<Value> = [("KUBE_TOKEN", "token"), ("KUBE_API_URL", "api_url"), ("KUBE_CA", "ca")].iter().map(|(key, field)| json!({ "op": "set", "key": key, "link": link(field, 20) })).collect();
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": ops }))).await;

    // A resolve issues one token for the three keys, for the lease's TTL and the audiences, through the cluster's CA.
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await;
    assert_eq!((r["values"]["KUBE_TOKEN"].as_str(), r["values"]["KUBE_API_URL"].as_str(), r["values"]["KUBE_CA"].as_str()), (Some("fake-sa-token-1"), Some(KUBE), Some(KUBE_CA)), "{r}");
    let asked: Vec<Value> = api.sent.0.lock().unwrap().iter().filter_map(|b| b.get("kube").cloned()).collect();
    assert_eq!(asked, [json!({ "ca": KUBE_CA, "request": { "apiVersion": "authentication.k8s.io/v1", "kind": "TokenRequest", "spec": { "expirationSeconds": 1200, "audiences": ["vault"] } } })]);
    let lease_id = r["leases"][0].as_str().unwrap().to_string();
    let leases = api.ok(Method::GET, "/leases", None).await;
    let lease = leases.as_array().unwrap().iter().find(|l| l["id"] == lease_id.as_str()).unwrap().clone();
    assert_eq!(lease["expires_at"].as_i64().unwrap() - lease["issued_at"].as_i64().unwrap(), 20 * 60_000, "{lease}");

    // Code nobody vetted gets none, and no request reaches the cluster.
    let check = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "check:fork#1", "untrusted": true }))).await;
    assert!(check["values"].get("KUBE_TOKEN").is_none() && check["leases"] == json!([]), "{check}");
    assert_eq!(api.sent.0.lock().unwrap().iter().filter(|b| b.get("kube").is_some()).count(), 1);

    // Its admin token is replaced in place, checked with the API server first: one it refuses
    // changes nothing, and the reach stays.
    let at = format!("/kubernetes/{}", k["id"].as_str().unwrap());
    assert_eq!(api.call(Method::PATCH, &at, Some(json!({ "token": "not-the-admin-token" }))).await.0, StatusCode::BAD_REQUEST);
    let replaced = api.ok(Method::PATCH, &at, Some(json!({ "token": "fake-admin-token-2" }))).await;
    assert_eq!(replaced["namespaces"], json!(["ci"]), "{replaced}");
    assert!(api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await["values"]["KUBE_TOKEN"].is_string(), "its links issue with the new token");

    // Ending the lease can't end the token: the audit row says so.
    api.ok(Method::DELETE, &format!("/leases/{lease_id}"), None).await;
    let listed = api.ok(Method::GET, "/kubernetes", None).await;
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.to_string().contains("works until it expires"), "{audit}");
    for shown in [&k, &listed, &audit] {
        assert!(!shown.to_string().contains("fake-admin-token") && !shown.to_string().contains("fake-cluster-ca"), "never the admin token or the CA: {shown}");
    }
    let (s, _) = api.call(Method::DELETE, &format!("/kubernetes/{}", k["id"].as_str().unwrap()), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its keys keep it");
}

#[tokio::test]
async fn a_kubernetes_link_with_role_rules_makes_a_service_account_per_lease_and_deletes_it() {
    let api = Api::new().await;
    let k = api.ok(Method::POST, "/kubernetes", Some(json!({ "name": "prod", "api_url": KUBE, "token": "fake-admin-token", "namespaces": ["ci", "flaky"], "cluster_wide": true }))).await;
    let rules = json!([{ "apiGroups": [""], "resources": ["pods", "pods/log"], "verbs": ["get", "list"] }, { "apiGroups": ["apps"], "resources": ["deployments"], "verbs": ["patch"], "resourceNames": ["web"] }]);
    let link = |options: Value| json!({ "link": { "kind": "kubernetes", "ref": k["id"], "field": "token", "mode": "dynamic", "options": options } });

    // One or the other: an existing account, or rules for one made per lease; rules are Kubernetes'.
    for (options, why) in [
        (json!({ "namespace": "ci", "service_account": "deployer", "role_rules": rules }), "exclusive"),
        (json!({ "namespace": "ci", "service_account": "deployer", "cluster_wide": true }), "cluster_wide needs rules"),
        (json!({ "namespace": "ci", "role_rules": [{ "apiGroups": [""], "resources": ["pods"], "verbs": ["GET"] }] }), "verbs are lowercase"),
        (json!({ "namespace": "ci", "role_rules": [{ "apiGroups": [""], "resources": ["pods"], "verbs": ["get"], "nonResourceURLs": ["/healthz"] }] }), "only the four fields"),
        (json!({ "namespace": "ci", "role_rules": [] }), "at least one rule"),
        (json!({ "namespace": "prod", "role_rules": rules }), "a namespace the cluster doesn't allow"),
    ] {
        let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/KUBE_TOKEN", Some(link(options))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{why}: {e}");
    }

    // A resolve makes the account, its Role and RoleBinding, labelled with the lease, then a token for it.
    api.ok(Method::PUT, "/environments/staging/secrets/KUBE_TOKEN", Some(link(json!({ "namespace": "ci", "role_rules": rules, "ttl_minutes": 20 })))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await;
    let lease = r["leases"][0].as_str().unwrap().to_string();
    let name = format!("roll-{}", lease.strip_prefix("lse_").unwrap());
    assert!(r["values"]["KUBE_TOKEN"].as_str().unwrap().starts_with("fake-sa-token-"), "{r}");
    let rbac = "/apis/rbac.authorization.k8s.io/v1";
    let made = |kept: &[Value]| kube_objects(kept).into_iter().collect::<Vec<_>>();
    let expected = [format!("/api/v1/namespaces/ci/serviceaccounts/{name}"), format!("{rbac}/namespaces/ci/rolebindings/{name}"), format!("{rbac}/namespaces/ci/roles/{name}")];
    assert_eq!(made(&api.sent.0.lock().unwrap()), expected);
    let bodies: Vec<Value> = api.sent.0.lock().unwrap().iter().filter_map(|b| b["kube_obj"].get("body").cloned()).collect();
    for b in &bodies {
        assert_eq!(b["metadata"]["labels"], json!({ "app.kubernetes.io/managed-by": "roll-secrets", "roll.sh/lease": lease }), "{b}");
    }
    assert_eq!((bodies[1]["kind"].as_str(), &bodies[1]["rules"]), (Some("Role"), &rules));
    assert_eq!(bodies[2]["roleRef"], json!({ "apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": name }));
    assert_eq!(bodies[2]["subjects"], json!([{ "kind": "ServiceAccount", "name": name, "namespace": "ci" }]));

    // Revoking deletes them, binding first: the token ends with its account.
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    let deleted: Vec<String> = api.sent.0.lock().unwrap().iter().filter_map(|b| b["kube_obj"]["delete"].as_str().map(String::from)).collect();
    assert_eq!(deleted, [expected[1].clone(), expected[2].clone(), expected[0].clone()]);
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(!audit.to_string().contains("works until it expires"), "{audit}");

    // Cluster-wide: a ClusterRole and a ClusterRoleBinding.
    api.ok(Method::PUT, "/environments/staging/secrets/KUBE_TOKEN", Some(link(json!({ "namespace": "ci", "role_rules": rules, "cluster_wide": true })))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await;
    let name = format!("roll-{}", r["leases"][0].as_str().unwrap().strip_prefix("lse_").unwrap());
    assert_eq!(made(&api.sent.0.lock().unwrap()), [format!("/api/v1/namespaces/ci/serviceaccounts/{name}"), format!("{rbac}/clusterrolebindings/{name}"), format!("{rbac}/clusterroles/{name}")]);
    api.ok(Method::DELETE, &format!("/leases/{}", r["leases"][0].as_str().unwrap()), None).await;
    assert!(made(&api.sent.0.lock().unwrap()).is_empty());

    // A step that fails deletes what the issue made, and names the step and the status; no token.
    api.ok(Method::PUT, "/environments/staging/secrets/KUBE_TOKEN", Some(link(json!({ "namespace": "flaky", "role_rules": rules })))).await;
    let tokens_before = api.sent.0.lock().unwrap().iter().filter(|b| b.get("kube").is_some()).count();
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await;
    assert!(r["values"].get("KUBE_TOKEN").is_none_or(|v| v == "") && r["leases"] == json!([]), "{r}");
    let problem = r["problems"][0]["problem"].as_str().unwrap();
    assert!(problem.contains("403 to creating the RoleBinding") && problem.contains("create on rolebindings") && !problem.contains("couldn't delete"), "{problem}");
    {
        let kept = api.sent.0.lock().unwrap();
        assert!(kube_objects(&kept).is_empty(), "the account and the role are deleted again");
        assert_eq!(kept.iter().filter(|b| b["kube_obj"]["delete"].as_str().is_some_and(|p| p.contains("/namespaces/flaky/"))).count(), 2);
        assert_eq!(kept.iter().filter(|b| b.get("kube").is_some()).count(), tokens_before, "no token asked for");
    }

    // A project admin narrows the cluster: a link outside it is refused at its next issue.
    api.ok(Method::PATCH, &format!("/kubernetes/{}", k["id"].as_str().unwrap()), Some(json!({ "namespaces": ["ci"] }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:deploy" }))).await;
    assert!(r["problems"][0]["problem"].as_str().unwrap().contains("doesn't allow namespace flaky"), "{r}");
    // One registered before allowlists reaches anywhere: health says so.
    api.db.write(|c| c.execute("UPDATE kubernetes_clusters SET namespaces = NULL", ())).unwrap();
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "kubernetes_unscoped" && f["key"] == "prod"), "{health}");
}

#[tokio::test]
async fn a_directory_hands_out_accounts_in_turn_and_a_user_per_lease() {
    let api = Api::new().await;
    let (blue, green, base, group) = ("cn=app-blue,ou=svc,dc=example,dc=com", "cn=app-green,ou=svc,dc=example,dc=com", "ou=roll,dc=example,dc=com", "cn=readers,ou=groups,dc=example,dc=com");
    for dn in [blue, green, base, group] {
        api.directory.entries.lock().unwrap().insert(dn.into(), ("set-by-hand".into(), vec![], String::new()));
    }
    let new = |pw: &str| json!({ "name": "corp", "url": "ldaps://ldap.example:636", "bind_dn": "cn=roll,dc=example,dc=com", "bind_password": pw, "flavor": "openldap", "user_base_dn": base, "managed_accounts": [blue, green], "groups": [group] });
    // Registering binds once to prove the credentials; a refusal says why, never the password.
    let (s, e) = api.call(Method::POST, "/directories", Some(new("fake-wrong-pw"))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("invalid credentials") && !e.to_string().contains("fake-wrong-pw"), "{e}");
    let d = api.ok(Method::POST, "/directories", Some(new("fake-bind-pw"))).await;
    assert_eq!(api.directory.binds.load(std::sync::atomic::Ordering::Relaxed), 2);
    let id = d["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("dir_") && d.get("bind_password").is_none(), "{d}");

    // Managed: two accounts take turns; the one in use keeps its password through the grace.
    let link = |field: &str| json!({ "kind": "directory", "ref": id, "field": field, "mode": "managed" });
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "LDAP_BIND_DN", "link": link("username") }, { "op": "set", "key": "LDAP_PASSWORD", "link": link("password") }] }))).await;
    let login = || async {
        let v = api.values("production", "/").await["values"].clone();
        (v["LDAP_BIND_DN"].as_str().unwrap().to_string(), v["LDAP_PASSWORD"].as_str().unwrap().to_string())
    };
    let first = login().await;
    assert_eq!((first.0.as_str(), api.directory.password(blue)), (blue, Some(first.1.clone())));
    let rotate = || api.call(Method::POST, "/environments/production/secrets/LDAP_PASSWORD/rotate", None);
    assert!(rotate().await.0.is_success());
    let second = login().await;
    assert_eq!((second.0.as_str(), api.directory.password(green), api.directory.password(blue)), (green, Some(second.1.clone()), Some(first.1.clone())));
    let unhold = || {
        let id = id.clone();
        api.db
            .write(move |c| {
                let s: String = c.query_row("SELECT state FROM directories WHERE id = ?", [id.as_str()], |r| r.get(0))?;
                let mut v: Value = serde_json::from_str(&s).unwrap();
                v["held"] = json!({});
                c.execute("UPDATE directories SET state = ? WHERE id = ?", [v.to_string().as_str(), id.as_str()])
            })
            .unwrap()
    };
    unhold();
    assert_eq!(rotate().await.0, StatusCode::CONFLICT, "blue is still in its grace");
    let expire = || {
        let p = api.project.clone();
        api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND kind = 'retired'", [p.as_str()])).unwrap();
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    expire().await;
    assert_ne!(api.directory.password(blue), Some(first.1.clone()), "its grace over, blue's password is one nobody knows");
    assert_eq!(api.directory.password(green), Some(second.1.clone()));

    // Dynamic: each lease is a user of its own under the base, in the groups, named after the
    // lease; ending the lease deletes it.
    let dynamic = |field: &str| json!({ "kind": "directory", "ref": id, "field": field, "mode": "dynamic", "options": { "ttl_minutes": 15 } });
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "TMP_DN", "link": dynamic("username") }, { "op": "set", "key": "TMP_PASSWORD", "link": dynamic("password") }] }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    let lease = r["leases"][0].as_str().unwrap().to_string();
    let user = r["values"]["TMP_DN"].as_str().unwrap().to_string();
    assert_eq!(user, format!("cn=roll-{lease},{base}"));
    let (pw, groups, description) = api.directory.entries.lock().unwrap()[&user].clone();
    assert!(Some(pw.as_str()) == r["values"]["TMP_PASSWORD"].as_str() && groups == [group] && description.contains(&lease), "{groups:?} {description}");
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    assert!(api.directory.password(&user).is_none());
    // A user made halfway (its group refused) is deleted again; nothing is handed out.
    api.directory.fail_groups.store(true, std::sync::atomic::Ordering::Relaxed);
    let failed = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    api.directory.fail_groups.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(failed["leases"] == json!([]) && !api.directory.entries.lock().unwrap().keys().any(|dn| dn.starts_with("cn=roll-")), "{failed}");
    // Code nobody vetted gets no user at all.
    let check = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "check:fork#1", "untrusted": true }))).await;
    assert!(check["values"].get("TMP_PASSWORD").is_none() && check["leases"] == json!([]), "{check}");
    assert!(!api.directory.entries.lock().unwrap().keys().any(|dn| dn.starts_with("cn=roll-")));

    // Active Directory's logins also have an account name and a UPN (OpenLDAP's don't).
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/LDAP_UPN", Some(json!({ "link": link("upn") }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("only Active Directory"), "{e}");
    let svc = "cn=svc-reports,ou=svc,dc=example,dc=com";
    api.directory.entries.lock().unwrap().insert(svc.into(), ("set-by-hand".into(), vec![], String::new()));
    let ad = api.ok(Method::POST, "/directories", Some(json!({ "name": "ad", "url": "ldaps://ldap.example:636", "bind_dn": "cn=roll,dc=example,dc=com", "bind_password": "fake-bind-pw", "flavor": "active_directory", "user_base_dn": base, "managed_accounts": [svc] }))).await;
    // "Link a resource" offers what each directory issues: an account name and a UPN only on AD.
    let targets = api.ok(Method::GET, "/links", None).await;
    let fields = |r: &str| targets.as_array().unwrap().iter().find(|t| t["ref"] == r).unwrap()["fields"].as_array().unwrap().iter().map(|f| f["field"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!((fields(&id), fields(ad["id"].as_str().unwrap())), (vec!["username".to_string(), "password".into()], vec!["username".to_string(), "password".into(), "upn".into(), "account_name".into()]));
    let ad_link = |field: &str, mode: &str| json!({ "kind": "directory", "ref": ad["id"], "field": field, "mode": mode, "options": if mode == "dynamic" { json!({ "ttl_minutes": 15 }) } else { json!({}) } });
    let ops = |mode: &str| {
        let ops: Vec<Value> = ["username", "password", "upn", "account_name"].iter().map(|f| json!({ "op": "set", "key": format!("AD_{}_{}", mode.to_uppercase(), f.to_uppercase()), "link": ad_link(f, mode) })).collect();
        json!({ "ops": ops })
    };
    api.ok(Method::POST, "/environments/production/changes", Some(ops("managed"))).await;
    let v = api.values("production", "/").await["values"].clone();
    assert_eq!((v["AD_MANAGED_USERNAME"].as_str(), v["AD_MANAGED_ACCOUNT_NAME"].as_str(), v["AD_MANAGED_UPN"].as_str()), (Some(svc), Some("svc-reports"), Some("svc-reports@corp.example")));
    api.ok(Method::POST, "/environments/staging/changes", Some(ops("dynamic"))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    let lease = r["leases"].as_array().unwrap().iter().map(|l| l.as_str().unwrap()).find(|l| r["values"]["AD_DYNAMIC_USERNAME"].as_str().unwrap().contains(l)).unwrap();
    let sam = format!("roll-{}", &lease[4..19]);
    assert_eq!((r["values"]["AD_DYNAMIC_ACCOUNT_NAME"].as_str(), r["values"]["AD_DYNAMIC_UPN"].as_str()), (Some(sam.as_str()), Some(format!("{sam}@example.com").as_str())));

    // The bind password is replaced in place, bound with first: one the directory refuses changes
    // nothing, and the next rotation binds with the new one.
    let (s, e) = api.call(Method::PATCH, &format!("/directories/{id}"), Some(json!({ "bind_password": "fake-wrong-pw" }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("invalid credentials") && !e.to_string().contains("fake-wrong-pw"), "{e}");
    api.ok(Method::PATCH, &format!("/directories/{id}"), Some(json!({ "bind_password": "fake-bind-pw-2" }))).await;
    assert!(rotate().await.0.is_success());

    // The bind password is in no answer and no audit row.
    let listed = api.ok(Method::GET, "/directories", None).await;
    let audit = api.ok(Method::GET, "/audit", None).await;
    let p = api.project.clone();
    let rows: Vec<String> = api.db.read(move |c| c.query("SELECT summary || keys || action FROM audit WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    assert!(audit.to_string().contains("directory.add") && !format!("{listed}{audit}{rows:?}").contains("fake-bind-pw"));
    // In use, it can't go.
    let (s, _) = api.call(Method::DELETE, &format!("/directories/{id}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its keys keep it");
}

#[tokio::test]
async fn a_snowflake_account_rotates_key_slots_in_turn_and_makes_a_user_per_lease() {
    use rsa::pkcs8::{DecodePrivateKey, EncodePrivateKey};
    let api = Api::new().await;
    let sf = &api.sent.6;
    // Throwaway keys made for this test.
    let pem = |k: &rsa::RsaPrivateKey| k.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap().to_string();
    let admin = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    let stranger = rsa::RsaPrivateKey::new(&mut rand::thread_rng(), 2048).unwrap();
    sf.trust(&admin);
    sf.users.lock().unwrap().insert("SVC_APP".into(), SnowflakeUser { keys: [Some("set-by-hand".into()), None], ..Default::default() });
    *sf.roles.lock().unwrap() = vec!["ANALYST".into(), "LOADER".into()];
    let new = |key: &str, account: &str, roles: Value| json!({ "name": "warehouse", "account": account, "admin_user": "roll_admin", "admin_role": "roll_admin", "admin_private_key": key, "managed_user": "svc_app", "roles": roles });
    // The account and every name are checked before anything is sent; a refused sign-in says so,
    // never the key.
    for (body, why) in [(new(&pem(&admin), "evil.example/x", json!([])), "account"), (new(&pem(&admin), "myorg-acct", json!(["accountadmin"])), "ACCOUNTADMIN"), (new(&pem(&admin), "myorg-acct", json!(["x\" OR 1=1"])), "unquoted")] {
        let (s, e) = api.call(Method::POST, "/snowflake-accounts", Some(body)).await;
        assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains(why), "{e}");
    }
    assert!(sf.statements.lock().unwrap().is_empty());
    let (s, e) = api.call(Method::POST, "/snowflake-accounts", Some(new(&pem(&stranger), "myorg-acct", json!(["analyst"])))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("refused roll's sign-in") && !e.to_string().contains("PRIVATE KEY"), "{e}");
    let a = api.ok(Method::POST, "/snowflake-accounts", Some(new(&pem(&admin), "myorg-acct", json!(["analyst", "loader"])))).await;
    let id = a["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("sfa_") && a.get("admin_private_key").is_none() && a["admin_key_fp"] == snowflake_public(&admin).1 && a["managed_user"] == "SVC_APP" && a["roles"] == json!(["ANALYST", "LOADER"]), "{a}");
    // The admin key is replaced in place, signed in with first: one Snowflake refuses changes
    // nothing; from then on roll signs in with the new one (the fake trusts only it).
    let (s, e) = api.call(Method::PATCH, &format!("/snowflake-accounts/{id}"), Some(json!({ "admin_private_key": pem(&stranger) }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("refused roll's sign-in") && !e.to_string().contains("PRIVATE KEY"), "{e}");
    sf.trust(&stranger);
    let replaced = api.ok(Method::PATCH, &format!("/snowflake-accounts/{id}"), Some(json!({ "admin_private_key": pem(&stranger) }))).await;
    assert_eq!(replaced["admin_key_fp"], snowflake_public(&stranger).1, "{replaced}");

    // Managed: the two key slots take turns. The first slot holds a key set by hand, so roll's
    // first key goes in the second, and the hand-set one keeps working.
    let link = |field: &str| json!({ "kind": "snowflake", "ref": id, "field": field, "mode": "managed" });
    let (s, e) = api.call(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "SNOWFLAKE_PASSWORD", "link": link("password") }] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("private_key"), "a key-pair account has no password: {e}");
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "SNOWFLAKE_USER", "link": link("user") }, { "op": "set", "key": "SNOWFLAKE_ACCOUNT", "link": link("account") }, { "op": "set", "key": "SNOWFLAKE_PRIVATE_KEY", "link": link("private_key") }] }))).await;
    let public_of = |pem: &str| snowflake_public(&rsa::RsaPrivateKey::from_pkcs8_pem(pem).unwrap()).0;
    let login = || async {
        let v = api.values("production", "/").await["values"].clone();
        assert_eq!((v["SNOWFLAKE_USER"].as_str(), v["SNOWFLAKE_ACCOUNT"].as_str()), (Some("SVC_APP"), Some("myorg-acct")));
        public_of(v["SNOWFLAKE_PRIVATE_KEY"].as_str().unwrap())
    };
    let slots = || sf.users.lock().unwrap()["SVC_APP"].keys.clone();
    let first = login().await;
    assert_eq!(slots(), [Some("set-by-hand".to_string()), Some(first.clone())]);
    let rotate = || api.call(Method::POST, "/environments/production/secrets/SNOWFLAKE_PRIVATE_KEY/rotate", None);
    assert!(rotate().await.0.is_success());
    let second = login().await;
    assert_eq!(slots(), [Some(second.clone()), Some(first.clone())], "the first key keeps working through its grace");
    // The rotation's hold on its slot ends (it lasts two minutes).
    let unhold = id.clone();
    api.db
        .write(move |c| {
            let s: String = c.query_row("SELECT state FROM snowflake_accounts WHERE id = ?", [unhold.as_str()], |r| r.get(0))?;
            let mut v: Value = serde_json::from_str(&s).unwrap();
            v["held"] = json!({});
            c.execute("UPDATE snowflake_accounts SET state = ? WHERE id = ?", [v.to_string().as_str(), unhold.as_str()])
        })
        .unwrap();
    assert_eq!(rotate().await.0, StatusCode::CONFLICT, "the second slot is still in its grace");
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND kind = 'retired'", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!(slots(), [Some(second.clone()), None], "its grace over, the old key's slot is cleared");

    // Dynamic: each lease is a user of its own, named after it, with the link's roles (the first
    // its default); ending the lease drops it.
    let dynamic = |field: &str, roles: Value| json!({ "kind": "snowflake", "ref": id, "field": field, "mode": "dynamic", "options": { "ttl_minutes": 15, "roles": roles } });
    let (s, e) = api.call(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "TMP_USER", "link": dynamic("user", json!(["sysadmin"])) }] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("SYSADMIN"), "only the account's roles: {e}");
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "TMP_USER", "link": dynamic("user", json!(["loader"])) }, { "op": "set", "key": "TMP_KEY", "link": dynamic("private_key", json!(["loader"])) }] }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    let lease = r["leases"][0].as_str().unwrap().to_string();
    let user = r["values"]["TMP_USER"].as_str().unwrap().to_string();
    assert_eq!(user, format!("ROLL_{}", lease.to_uppercase()));
    let made = sf.users.lock().unwrap()[&user].clone();
    assert_eq!((made.keys[0].clone(), made.default_role.as_deref(), made.roles.clone(), made.days), (Some(public_of(r["values"]["TMP_KEY"].as_str().unwrap())), Some("LOADER"), vec!["LOADER".to_string()], Some(1)));
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    assert!(!sf.users.lock().unwrap().contains_key(&user));
    // A user made halfway (its grant refused) is dropped again; nothing is handed out.
    sf.fail_grants.store(true, std::sync::atomic::Ordering::Relaxed);
    let failed = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    sf.fail_grants.store(false, std::sync::atomic::Ordering::Relaxed);
    assert!(failed["leases"] == json!([]) && !sf.users.lock().unwrap().keys().any(|u| u.starts_with("ROLL_")), "{failed}");
    // Code nobody vetted gets no user at all.
    let check = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "check:fork#1", "untrusted": true }))).await;
    assert!(check["values"].get("TMP_KEY").is_none() && check["leases"] == json!([]), "{check}");
    assert!(!sf.users.lock().unwrap().keys().any(|u| u.starts_with("ROLL_")));

    // The admin key is in no answer, audit row or statement.
    let listed = api.ok(Method::GET, "/snowflake-accounts", None).await;
    let audit = api.ok(Method::GET, "/audit", None).await;
    let p = api.project.clone();
    let rows: Vec<String> = api.db.read(move |c| c.query("SELECT summary || keys || action FROM audit WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    let statements = sf.statements.lock().unwrap().join("\n");
    assert!(audit.to_string().contains("snowflake.add") && !format!("{listed}{audit}{rows:?}{statements}").contains("PRIVATE KEY"));
    // In use, it can't go.
    let (s, _) = api.call(Method::DELETE, &format!("/snowflake-accounts/{id}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its keys keep it");
}

#[tokio::test]
async fn an_atlas_project_rotates_two_users_in_turn_and_makes_a_user_per_lease() {
    let api = Api::new().await;
    let atlas = &api.sent.7;
    // A throwaway secret for the fake service account.
    const SECRET: &str = "mdb_sa_sk_FakeOnlyForThisTest0123456789";
    *atlas.secret.lock().unwrap() = SECRET.into();
    for u in ["app_a", "app_b"] {
        let user = json!({ "username": u, "databaseName": "admin", "roles": [{ "roleName": "readWrite", "databaseName": "shop" }], "scopes": [{ "name": "Cluster0", "type": "CLUSTER" }] });
        atlas.users.lock().unwrap().insert(u.into(), (user, "set-by-hand".into()));
    }
    let tokens = || atlas.token_requests.load(std::sync::atomic::Ordering::Relaxed);
    let new = |secret: &str, users: Value, roles: Value| json!({ "name": "shop-atlas", "group_id": ATLAS_GROUP, "client_id": ATLAS_CLIENT, "client_secret": secret, "managed_users": users, "roles": roles });
    // Every name is checked before anything is sent.
    for (body, why) in [
        (new(SECRET, json!(["app_a"]), json!([])), "two"),
        (new(SECRET, json!(["app_a", "app_b"]), json!(["atlasAdmin@admin"])), "atlasAdmin"),
        (new(SECRET, json!(["app_a", "app_b"]), json!(["read"])), "role@db"),
        (json!({ "name": "x", "group_id": "../../orgs", "client_id": ATLAS_CLIENT, "client_secret": SECRET, "roles": ["read@shop"] }), "group_id"),
    ] {
        let (s, e) = api.call(Method::POST, "/atlas-projects", Some(body)).await;
        assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains(why), "{e}");
    }
    assert!(atlas.calls.lock().unwrap().is_empty());
    // A wrong secret gets no token: the answer has Atlas's code, never a secret.
    let (s, e) = api.call(Method::POST, "/atlas-projects", Some(new("mdb_sa_sk_wrong", json!(["app_a", "app_b"]), json!(["read@shop"])))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("invalid_client") && !e.to_string().contains("mdb_sa_sk_wrong"), "{e}");
    let (s, e) = api.call(Method::POST, "/atlas-projects", Some(new(SECRET, json!(["app_a", "app_c"]), json!(["read@shop"])))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("no database user app_c"), "{e}");
    let a = api.ok(Method::POST, "/atlas-projects", Some(new(SECRET, json!(["app_a", "app_b"]), json!(["read@shop", "readWrite@shop.orders"])))).await;
    let id = a["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("atl_") && a.get("client_secret").is_none() && a["client_id"] == ATLAS_CLIENT && a["group_id"] == ATLAS_GROUP && a["managed_users"] == json!(["app_a", "app_b"]), "{a}");
    assert_eq!(tokens(), 3, "each registration took a token of its own, kept nowhere");

    // Managed: the two users take turns, each rotation setting the idle one's password.
    let link = |field: &str, options: Value| json!({ "kind": "mongodb_atlas", "ref": id, "field": field, "mode": "managed", "options": options });
    let set = |ops: Vec<(&str, Value)>| json!({ "ops": ops.into_iter().map(|(k, l)| json!({ "op": "set", "key": k, "link": l })).collect::<Vec<_>>() });
    for (l, why) in [(link("password", json!({ "grace_minutes": 1 })), "grace_minutes"), (link("connection_string", json!({})), "cluster option"), (link("password", json!({ "cluster": "Nope" })), "CLUSTER_NOT_FOUND")] {
        let (s, e) = api.call(Method::POST, "/environments/production/changes", Some(set(vec![("MONGODB_PASSWORD", l)]))).await;
        assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains(why), "{e}");
    }
    // A Flex cluster isn't under clusters: its own route gives the connection string.
    let on = json!({ "cluster": "Flex0" });
    api.ok(Method::POST, "/environments/production/changes", Some(set(vec![("MONGODB_USERNAME", link("username", on.clone())), ("MONGODB_PASSWORD", link("password", on.clone())), ("MONGODB_URL", link("connection_string", on.clone()))]))).await;
    let login = || async {
        let v = api.values("production", "/").await["values"].clone();
        assert_eq!(v["MONGODB_URL"], "mongodb+srv://flex0.fghij.mongodb.net");
        (v["MONGODB_USERNAME"].as_str().unwrap().to_string(), v["MONGODB_PASSWORD"].as_str().unwrap().to_string())
    };
    let (user, first) = login().await;
    assert!(user == "app_a" && atlas.password("app_a") == Some(first.clone()) && first.len() == 32 && first.bytes().all(|b| b.is_ascii_alphanumeric()), "{user}");
    let rotate = || api.call(Method::POST, "/environments/production/secrets/MONGODB_PASSWORD/rotate", None);
    assert!(rotate().await.0.is_success());
    let (user, second) = login().await;
    assert!(user == "app_b" && atlas.password("app_b") == Some(second.clone()), "{user}");
    assert_eq!(atlas.password("app_a"), Some(first.clone()), "the first login keeps working through its grace");
    // The rotation's hold on its user ends (it lasts two minutes).
    let unhold = id.clone();
    api.db
        .write(move |c| {
            let s: String = c.query_row("SELECT state FROM atlas_projects WHERE id = ?", [unhold.as_str()], |r| r.get(0))?;
            let mut v: Value = serde_json::from_str(&s).unwrap();
            v["held"] = json!({});
            c.execute("UPDATE atlas_projects SET state = ? WHERE id = ?", [v.to_string().as_str(), unhold.as_str()])
        })
        .unwrap();
    assert_eq!(rotate().await.0, StatusCode::CONFLICT, "app_a is still in its grace");
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ? AND kind = 'retired'", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let retired = atlas.password("app_a").unwrap();
    assert!(retired != first && retired != second, "its grace over, app_a's password is one nobody knows");
    assert_eq!(atlas.users.lock().unwrap()["app_a"].0["scopes"], json!([{ "name": "Cluster0", "type": "CLUSTER" }]), "a rotation keeps the user's scopes");
    assert_eq!(tokens(), 4, "one token served every call since");

    // Dynamic: a user per lease with the link's roles, on the link's cluster only, which Atlas
    // deletes after the lease (plus ten minutes) even if roll doesn't.
    let dynamic = |field: &str, roles: Value| json!({ "kind": "mongodb_atlas", "ref": id, "field": field, "mode": "dynamic", "options": { "ttl_minutes": 15, "roles": roles, "cluster": "Cluster0" } });
    let (s, e) = api.call(Method::POST, "/environments/staging/changes", Some(set(vec![("TMP_USER", dynamic("username", json!(["dbAdmin@shop"])))]))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("dbAdmin@shop"), "only the project's roles: {e}");
    let orders = json!(["readWrite@shop.orders"]);
    api.ok(Method::POST, "/environments/staging/changes", Some(set(vec![("TMP_USER", dynamic("username", orders.clone())), ("TMP_PASSWORD", dynamic("password", orders.clone())), ("TMP_URL", dynamic("connection_string", orders.clone()))]))).await;
    // Atlas revokes the cached token: roll takes a new one, once.
    atlas.tokens.lock().unwrap().clear();
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await;
    assert_eq!(tokens(), 5);
    let lease = r["leases"][0].as_str().unwrap().to_string();
    let user = r["values"]["TMP_USER"].as_str().unwrap().to_string();
    assert!(user == format!("roll_{lease}") && r["values"]["TMP_URL"] == "mongodb+srv://cluster0.abcde.mongodb.net", "{r}");
    let (made, pw) = atlas.users.lock().unwrap()[&user].clone();
    assert_eq!(Some(pw.as_str()), r["values"]["TMP_PASSWORD"].as_str());
    assert_eq!((made["roles"].clone(), made["scopes"].clone()), (json!([{ "roleName": "readWrite", "databaseName": "shop", "collectionName": "orders" }]), json!([{ "name": "Cluster0", "type": "CLUSTER" }])));
    let after = |u: &str| FakeAtlas::date_ms(&atlas.users.lock().unwrap()[u].0["deleteAfterDate"]).unwrap() - code_sql::now_ms();
    assert!((24 * 60_000..=26 * 60_000).contains(&after(&user)), "the lease's 15 minutes and ten more");
    // Renewing moves Atlas's date too.
    api.ok(Method::POST, &format!("/leases/{lease}/renew"), Some(json!({ "ttl_minutes": 120 }))).await;
    assert!((129 * 60_000..=131 * 60_000).contains(&after(&user)));
    // Ending the lease deletes the user.
    api.ok(Method::DELETE, &format!("/leases/{lease}"), None).await;
    assert!(!atlas.users.lock().unwrap().contains_key(&user));
    // Code nobody vetted gets no user at all.
    let check = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "check:fork#1", "untrusted": true }))).await;
    assert!(check["values"].get("TMP_PASSWORD").is_none() && check["leases"] == json!([]), "{check}");
    assert!(!atlas.users.lock().unwrap().keys().any(|u| u.starts_with("roll_")));

    // Its secret is replaced in place, used first: one Atlas refuses changes nothing, and once
    // Atlas drops the cached token, roll takes the next with the new secret.
    const NEXT: &str = "mdb_sa_sk_FakeOnlyForThisTestNext01234567";
    *atlas.secret.lock().unwrap() = NEXT.into();
    let (s, e) = api.call(Method::PATCH, &format!("/atlas-projects/{id}"), Some(json!({ "client_secret": SECRET }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("invalid_client") && !e.to_string().contains(SECRET), "{e}");
    api.ok(Method::PATCH, &format!("/atlas-projects/{id}"), Some(json!({ "client_secret": NEXT }))).await;
    atlas.tokens.lock().unwrap().clear();
    assert!(api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "job:sync" }))).await["values"]["TMP_USER"].is_string());

    // The service account's secret is in no answer, audit row, request body to the API, or path.
    let listed = api.ok(Method::GET, "/atlas-projects", None).await;
    let audit = api.ok(Method::GET, "/audit", None).await;
    let p = api.project.clone();
    let rows: Vec<String> = api.db.read(move |c| c.query("SELECT summary || keys || action FROM audit WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    let sent = format!("{:?}{:?}", atlas.bodies.lock().unwrap(), atlas.calls.lock().unwrap());
    assert!(audit.to_string().contains("atlas.add") && ![SECRET, NEXT].iter().any(|x| format!("{listed}{audit}{rows:?}{sent}").contains(x)));
    // In use, it can't go.
    let (s, _) = api.call(Method::DELETE, &format!("/atlas-projects/{id}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "its keys keep it");
}

#[tokio::test]
async fn a_cloud_account_trusts_one_projects_token() {
    use base64::Engine;
    let api = Api::new().await;
    let doc = api.ok(Method::GET, "/v1/secrets/oidc/.well-known/openid-configuration", None).await;
    assert_eq!((doc["issuer"].as_str(), doc["jwks_uri"].as_str()), (Some(ISSUER_URL), Some(format!("{ISSUER_URL}/jwks").as_str())));
    let gcp = json!({ "name": "analytics", "cloud": "gcp", "audience": "//iam.googleapis.com/projects/1234/locations/global/workloadIdentityPools/roll/providers/roll", "service_account": "reports@shop-prod.iam.gserviceaccount.com" });
    // An outage proves nothing about the trust: the account isn't taken until the cloud answers.
    api.clouds.down.store(true, std::sync::atomic::Ordering::Relaxed);
    let (s, e) = api.call(Method::POST, "/cloud-accounts", Some(gcp.clone())).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("couldn't tell"), "{e}");
    api.clouds.down.store(false, std::sync::atomic::Ordering::Relaxed);
    // A pool that takes any of roll's projects (another customer's, say) is refused.
    let (s, e) = api.call(Method::POST, "/cloud-accounts", Some(gcp.clone())).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains(&format!("roll-secrets:{}", api.project)), "{e}");
    *api.clouds.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    let g = api.ok(Method::POST, "/cloud-accounts", Some(gcp)).await;
    let a = api.ok(Method::POST, "/cloud-accounts", Some(json!({ "name": "infra", "cloud": "azure", "tenant": "contoso.onmicrosoft.com", "client_id": "11111111-2222-3333-4444-555555555555" }))).await;
    // Each resolve gets a token of its own, from a token roll signed for this project.
    for (key, kind, acct) in [("GOOGLE_OAUTH_ACCESS_TOKEN", "gcp", &g), ("AZURE_ACCESS_TOKEN", "azure", &a)] {
        api.ok(Method::PUT, &format!("/environments/production/secrets/{key}"), Some(json!({ "link": { "kind": kind, "ref": acct["id"], "field": "access_token", "mode": "dynamic", "options": { "ttl_minutes": 15 } } }))).await;
    }
    let one = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "job:report" }))).await;
    let two = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "job:report" }))).await;
    assert!(one["values"]["GOOGLE_OAUTH_ACCESS_TOKEN"].as_str().unwrap().starts_with("ya29.") && one["values"]["AZURE_ACCESS_TOKEN"].is_string());
    assert_ne!(one["values"]["GOOGLE_OAUTH_ACCESS_TOKEN"], two["values"]["GOOGLE_OAUTH_ACCESS_TOKEN"]);
    // What the cloud got verifies against roll's published keys, and names this project.
    let jwt = api.clouds.seen.lock().unwrap().last().unwrap().clone();
    let b64 = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
    let parts: Vec<&str> = jwt.split('.').collect();
    let (header, claims): (Value, Value) = (serde_json::from_slice(&b64(parts[0])).unwrap(), serde_json::from_slice(&b64(parts[1])).unwrap());
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    let key = jwks["keys"].as_array().unwrap().iter().find(|k| k["kid"] == header["kid"]).expect("the signing key is published");
    let public = roll_crypto::ring::signature::RsaPublicKeyComponents { n: b64(key["n"].as_str().unwrap()), e: b64(key["e"].as_str().unwrap()) };
    public.verify(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, format!("{}.{}", parts[0], parts[1]).as_bytes(), &b64(parts[2])).expect("roll's signature");
    assert_eq!((claims["iss"].as_str(), claims["sub"].clone(), header["alg"].as_str()), (Some(ISSUER_URL), json!(format!("roll-secrets:{}", api.project)), Some("RS256")));
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 300);
    // An account a key links to stays, and a lease can't outlive its token.
    assert_eq!(api.call(Method::DELETE, &format!("/cloud-accounts/{}", g["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT);
    let (s, _) = api.call(Method::PUT, "/environments/production/secrets/LONG_TOKEN", Some(json!({ "link": { "kind": "gcp", "ref": g["id"], "field": "access_token", "mode": "dynamic", "options": { "ttl_minutes": 120 } } }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // The deployment key rotates: the issuer's key is resealed with the new one (health says when
    // the previous key can go), and keeps signing once the previous key is gone.
    let reopen = |current: &str, previous: Option<&str>| {
        let opts = Options { keyring: Ok(Keyring::new(current, previous).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, clouds: Some(roll_secrets::clouds::Clouds { issuer: ISSUER_URL.into(), tokens: api.clouds.clone() }), kms: None, sts: None, outside: None, directory: None, github: None, workloads: None, gateways: None };
        Secrets::new(api.db.clone(), api.ws.clone(), opts).unwrap()
    };
    let (old, new) = ("k".repeat(32), "n".repeat(32));
    let rotated = reopen(&new, Some(&old));
    let p = api.project.clone();
    // Any request reseals its project's key; the sweeper reseals the rest, the issuer's among them.
    let s = tokio::task::spawn_blocking(move || {
        rotated.cloud_accounts(&p, &roll_secrets::Caller::operator()).unwrap();
        rotated.sweep().unwrap();
        rotated.health().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(s["resealed"], "all", "{s}");
    let after = Arc::new(reopen(&new, None));
    let (a, acct) = (after.clone(), g["id"].as_str().unwrap().to_string());
    let jwks = tokio::task::spawn_blocking(move || a.oidc_jwks().unwrap()).await.unwrap();
    assert_eq!(jwks["keys"].as_array().unwrap().len(), 1, "the same key, still published");
    let a = after.clone();
    tokio::task::spawn_blocking(move || a.links().get("gcp").unwrap().issue(&acct, "token", &serde_json::from_value(json!({ "kind": "gcp", "ref": "x", "field": "access_token", "mode": "dynamic" })).unwrap(), "after", Some(15)).map(|_| ()))
        .await
        .unwrap()
        .expect("signing with the resealed key");
}

#[tokio::test]
async fn a_projects_ca_signs_short_lived_certificates_for_its_names_only() {
    use x509_parser::prelude::*;
    let api = Api::new().await;
    api.secrets.set_public_api("https://roll.example".into());
    // Never for a top-level or public domain: it would sign every name under it.
    for public in ["com", "co.uk"] {
        assert_eq!(api.call(Method::POST, "/cas", Some(json!({ "name": "wide", "domains": ["svc.internal", public] }))).await.0, StatusCode::BAD_REQUEST, "{public}");
    }
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let ca_pem = ca["certificate"].as_str().unwrap().to_string();
    let link = |field: &str, mode: &str, names: Value| json!({ "kind": "pki", "ref": ca["id"], "field": field, "mode": mode, "options": { "names": names, "ttl_minutes": 60, "rotate_days": 7 } });
    // Each resolve gets a certificate of its own, signed by the CA, for the link's names.
    let names = json!(["api.svc.internal"]);
    let ops: Vec<Value> = [("certificate", "TLS_CERT"), ("private_key", "TLS_KEY"), ("ca", "TLS_CA")].iter().map(|(f, k)| json!({ "op": "set", "key": k, "link": link(f, "dynamic", names.clone()) })).collect();
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": ops }))).await;
    let r = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:api" }))).await;
    let (cert, key, chain) = (r["values"]["TLS_CERT"].as_str().unwrap(), r["values"]["TLS_KEY"].as_str().unwrap(), r["values"]["TLS_CA"].as_str().unwrap());
    assert!(key.starts_with("-----BEGIN PRIVATE KEY-----") && chain == ca_pem);
    let (_, ca_der) = parse_x509_pem(ca_pem.as_bytes()).unwrap();
    let (_, ca_cert) = parse_x509_certificate(&ca_der.contents).unwrap();
    let (_, der) = parse_x509_pem(cert.as_bytes()).unwrap();
    let (_, leaf) = parse_x509_certificate(&der.contents).unwrap();
    leaf.verify_signature(Some(ca_cert.public_key())).expect("signed by the project's CA");
    let sans: Vec<String> = leaf.subject_alternative_name().unwrap().unwrap().value.general_names.iter().map(|n| format!("{n}")).collect();
    assert_eq!(sans, ["DNSName(api.svc.internal)"]);
    let life = leaf.validity().not_after.timestamp() - leaf.validity().not_before.timestamp();
    assert!((3900..=4000).contains(&life), "the lease's TTL plus five minutes: {life}");
    // The CA is limited to its domains and no IP addresses, so trusting it trusts nothing else.
    let nc = ca_cert.name_constraints().unwrap().unwrap().value;
    assert_eq!(nc.permitted_subtrees.as_ref().map(Vec::len), Some(1));
    assert_eq!(nc.excluded_subtrees.as_ref().map(Vec::len), Some(2));
    // A name outside its domains is refused; managed certificates live twice their rotation.
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/WEB_CERT", Some(json!({ "link": link("certificate", "managed", json!("web.example.com")) }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("doesn't sign for web.example.com"), "{e}");
    // A managed certificate rotates before it ends, or isn't taken.
    for options in [json!({ "names": "web.svc.internal" }), json!({ "names": "web.svc.internal", "rotate_days": 60 })] {
        let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/WEB_CERT", Some(json!({ "link": { "kind": "pki", "ref": ca["id"], "field": "certificate", "mode": "managed", "options": options } }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    }
    api.ok(Method::PUT, "/environments/staging/secrets/WEB_CERT", Some(json!({ "link": link("certificate", "managed", json!("web.svc.internal, *.web.svc.internal")) }))).await;
    let stored = api.values("staging", "/").await["values"]["WEB_CERT"].as_str().unwrap().to_string();
    let (_, der) = parse_x509_pem(stored.as_bytes()).unwrap();
    let (_, managed) = parse_x509_certificate(&der.contents).unwrap();
    assert_eq!((managed.validity().not_after.timestamp() - managed.validity().not_before.timestamp()) / 86_400, 14);
    // A managed certificate re-issues only while whoever linked it may still: once their token is
    // revoked, a rotation (asked, or the schedule's) issues nothing and stays on Health.
    use roll_secrets::Action::{Admin, Read, Write};
    let (linker, linker_id) = api.gate.grant("linker", roll_secrets::access::rule(&api.project, None, None, &[Read, Write, Admin]), None);
    let (s, e) = api.req(Method::PUT, "/environments/development/secrets/DEV_CERT", Some(json!({ "link": link("certificate", "managed", json!("dev.svc.internal")) })), Some(&linker)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    api.ok(Method::POST, "/environments/development/secrets/DEV_CERT/rotate", None).await;
    roll_secrets::Workloads::revoke(&*api.gate, &linker_id).unwrap();
    let (s, e) = api.call(Method::POST, "/environments/development/secrets/DEV_CERT/rotate", None).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("may no longer link it"), "{s} {e}");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "rotation_failing" && f["key"] == "DEV_CERT"), "{health}");
    // A CSR: its key stays with the device; only its key and names are taken, never what else it
    // asks for (here, to be a CA itself and to sign code).
    let device = rcgen::KeyPair::generate().unwrap();
    let csr = |names: &[&str]| {
        let mut p = rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
        p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        p.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::CodeSigning];
        p.serialize_request(&device).unwrap().pem().unwrap()
    };
    let at = format!("/cas/{}/sign", ca["id"].as_str().unwrap());
    let sign = |csr: String, days: u32| api.call(Method::POST, &at, Some(json!({ "csr": csr, "days": days })));
    let (s, signed) = sign(csr(&["sensor-7.svc.internal"]), 3).await;
    assert_eq!(s, StatusCode::OK, "{signed}");
    let (_, der) = parse_x509_pem(signed["certificate"].as_str().unwrap().as_bytes()).unwrap();
    let (_, leaf) = parse_x509_certificate(&der.contents).unwrap();
    leaf.verify_signature(Some(ca_cert.public_key())).expect("signed by the project's CA");
    assert_eq!(leaf.public_key().subject_public_key.data.as_ref(), rcgen::PublicKeyData::der_bytes(&device), "the device's own key");
    assert!(!leaf.is_ca() && !leaf.extended_key_usage().unwrap().unwrap().value.code_signing, "not what the CSR asked beyond its names");
    assert_eq!((leaf.validity().not_after.timestamp() - leaf.validity().not_before.timestamp()) / 86_400, 3);
    assert_eq!(sign(csr(&["sensor-7.example.com"]), 3).await.0, StatusCode::BAD_REQUEST, "a name outside the CA's domains");
    assert_eq!(sign(csr(&["sensor-7.svc.internal"]), 91).await.0, StatusCode::BAD_REQUEST, "longer than the CA allows");
    // Revoking: a lost device's certificate by hand, a lease's when it ends. The CA's CRL (public)
    // lists both, and every certificate names where it is.
    let id = ca["id"].as_str().unwrap();
    let crl_url = format!("https://roll.example/v1/secrets/crl/{id}");
    assert!(der.contents.windows(crl_url.len()).any(|w| w == crl_url.as_bytes()), "the CRL distribution point");
    let listed = api.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert!(listed.as_array().unwrap().iter().any(|c| c["serial"] == signed["serial"] && c["source"] == "csr") && listed.as_array().unwrap().iter().any(|c| c["source"] == "link"), "{listed}");
    let revoke_at = format!("/cas/{id}/revoke");
    let revoke = |serial: Value| api.call(Method::POST, &revoke_at, Some(json!({ "serial": serial })));
    assert_eq!(revoke(signed["serial"].clone()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(revoke(json!("00")).await.0, StatusCode::NOT_FOUND);
    // A CRL fetched now is kept a minute; a revocation still shows in the next one.
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/crl/{id}?format=pem"), None).await.0, StatusCode::OK);
    let lease_cert = parse_x509_pem(cert.as_bytes()).unwrap().1;
    let lease_serial = parse_x509_certificate(&lease_cert.contents).unwrap().1.raw_serial().to_vec();
    assert_eq!(api.call(Method::DELETE, &format!("/leases/{}", r["leases"][0].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    let (s, crl) = api.call(Method::GET, &format!("/v1/secrets/crl/{id}?format=pem"), None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, pem) = parse_x509_pem(crl.as_str().unwrap().as_bytes()).unwrap();
    let (_, crl) = parse_x509_crl(&pem.contents).unwrap();
    crl.verify_signature(ca_cert.public_key()).expect("signed by the CA");
    let revoked: Vec<Vec<u8>> = crl.iter_revoked_certificates().map(|r| r.raw_serial().to_vec()).collect();
    assert!(revoked.contains(&leaf.raw_serial().to_vec()) && revoked.contains(&lease_serial), "both revoked: {revoked:?}");
    // A CA whose revocations still matter keeps serving them: it can't be deleted until they end.
    let devices = api.ok(Method::POST, "/cas", Some(json!({ "name": "devices", "domains": ["dev.internal"] }))).await;
    let dev_id = devices["id"].as_str().unwrap();
    let one = api.ok(Method::POST, &format!("/cas/{dev_id}/sign"), Some(json!({ "csr": csr(&["d1.dev.internal"]), "days": 2 }))).await;
    // A lost device's key: revoked with RFC 5280's reason, which the listing, the CRL and OCSP carry.
    assert_eq!(api.call(Method::POST, &format!("/cas/{dev_id}/revoke"), Some(json!({ "serial": one["serial"], "reason": "certificateHold" }))).await.0, StatusCode::BAD_REQUEST, "a revocation is for good");
    assert_eq!(api.call(Method::POST, &format!("/cas/{dev_id}/revoke"), Some(json!({ "serial": one["serial"], "reason": "keyCompromise" }))).await.0, StatusCode::NO_CONTENT);
    let listed = api.ok(Method::GET, &format!("/cas/{dev_id}/certificates"), None).await;
    assert_eq!(listed.as_array().unwrap().iter().find(|c| c["serial"] == one["serial"]).unwrap()["reason"], "keyCompromise", "{listed}");
    let (s, e) = api.call(Method::DELETE, &format!("/cas/{dev_id}"), None).await;
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("revocation list"), "{e}");
    // A CSR's certificate ending within two weeks is health's to say (nothing renews it); a
    // revoked one isn't.
    let d2 = api.ok(Method::POST, &format!("/cas/{dev_id}/sign"), Some(json!({ "csr": csr(&["d2.dev.internal"]), "days": 5 }))).await;
    let health = api.ok(Method::GET, "/health", None).await;
    let ending: Vec<&Value> = health.as_array().unwrap().iter().filter(|f| f["issue"] == "certificate_expiring").collect();
    assert_eq!(ending.iter().map(|f| (f["key"].as_str().unwrap(), f["path"].as_str().unwrap())).collect::<Vec<_>>(), [("d2.dev.internal", "devices")], "{health}");
    // OCSP, beside the CRL: one revoked and one good certificate, answered and signed by the CA.
    {
        use der::{Decode, Encode};
        let ca_pem = devices["certificate"].as_str().unwrap();
        let (_, pem) = parse_x509_pem(ca_pem.as_bytes()).unwrap();
        let ca = x509_cert::Certificate::from_der(&pem.contents).unwrap();
        let sha1 = |b: &[u8]| der::asn1::OctetString::new(roll_crypto::ring::digest::digest(&roll_crypto::ring::digest::SHA1_FOR_LEGACY_USE_ONLY, b).as_ref().to_vec()).unwrap();
        let (name_hash, key_hash) = (sha1(&ca.tbs_certificate.subject.to_der().unwrap()), sha1(ca.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes()));
        let ask = |serial: &str| x509_ocsp::Request {
            req_cert: x509_ocsp::CertId {
                hash_algorithm: x509_cert::spki::AlgorithmIdentifierOwned { oid: der::oid::ObjectIdentifier::new_unwrap("1.3.14.3.2.26"), parameters: None },
                issuer_name_hash: name_hash.clone(),
                issuer_key_hash: key_hash.clone(),
                serial_number: x509_cert::serial_number::SerialNumber::new(&(0..serial.len()).step_by(2).map(|i| u8::from_str_radix(&serial[i..i + 2], 16).unwrap()).collect::<Vec<_>>()).unwrap(),
            },
            single_request_extensions: None,
        };
        let request = x509_ocsp::OcspRequest { tbs_request: x509_ocsp::TbsRequest { version: Default::default(), requestor_name: None, request_list: vec![ask(one["serial"].as_str().unwrap()), ask(d2["serial"].as_str().unwrap())], request_extensions: None }, optional_signature: None };
        let req = Request::builder().method(Method::POST).uri(format!("/v1/secrets/ocsp/{dev_id}")).body(Body::from(request.to_der().unwrap())).unwrap();
        let resp = api.router.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let answer = x509_ocsp::OcspResponse::from_der(&bytes).unwrap();
        let basic = x509_ocsp::BasicOcspResponse::from_der(answer.response_bytes.unwrap().response.as_bytes()).unwrap();
        let statuses: Vec<&str> = basic.tbs_response_data.responses.iter().map(|r| match r.cert_status { x509_ocsp::CertStatus::Good(_) => "good", x509_ocsp::CertStatus::Revoked(_) => "revoked", x509_ocsp::CertStatus::Unknown(_) => "unknown" }).collect();
        assert_eq!(statuses, ["revoked", "good"]);
        let x509_ocsp::CertStatus::Revoked(info) = &basic.tbs_response_data.responses[0].cert_status else { unreachable!() };
        assert_eq!(info.revocation_reason, Some(x509_cert::ext::pkix::CrlReason::KeyCompromise), "the reason given");
        let public = ca.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes();
        roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1, public).verify(&basic.tbs_response_data.to_der().unwrap(), basic.signature.raw_bytes()).expect("signed by the CA");
    }
    // A CA a key links to stays.
    assert_eq!(api.call(Method::DELETE, &format!("/cas/{}", ca["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT);
    // Signing asks what linking asks: `write` on the one of a CA's environments the request names
    // is enough for it (an identity kept for certificates writes nothing else), on another isn't,
    // and a CA that lists none still takes `write` on the whole project.
    let staging_ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "staging-mesh", "domains": ["stg.internal"], "environments": ["staging"] }))).await;
    let staging_at = format!("/cas/{}/sign", staging_ca["id"].as_str().unwrap());
    let staging = api.token(json!({ "name": "certs", "environments": ["staging"], "actions": ["write"] }));
    let production = api.token(json!({ "name": "other", "environments": ["production"], "actions": ["write"] }));
    let (s, e) = api.req(Method::POST, &staging_at, Some(json!({ "csr": csr(&["a.stg.internal"]), "days": 2, "environment": "staging" })), Some(&staging)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (s, e) = api.req(Method::POST, &staging_at, Some(json!({ "csr": csr(&["b.stg.internal"]), "days": 2 })), Some(&staging)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "naming no environment, the whole project's: {e}");
    let (s, e) = api.req(Method::POST, &staging_at, Some(json!({ "csr": csr(&["b.stg.internal"]), "days": 2, "environment": "staging" })), Some(&production)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    let (s, e) = api.req(Method::POST, &staging_at, Some(json!({ "csr": csr(&["b.stg.internal"]), "days": 2, "environment": "production" })), Some(&production)).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("signs for staging only"), "{s} {e}");
    let (s, e) = api.req(Method::POST, &format!("/cas/{dev_id}/sign"), Some(json!({ "csr": csr(&["d3.dev.internal"]), "days": 2, "environment": "staging" })), Some(&staging)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "a CA for every environment: {e}");
    // A login kept for certificates holds a rule naming its CA (`sign_cas`, `ca:<id>`): it signs
    // under that CA, not another, and reads or writes no value anywhere.
    let staging_id = staging_ca["id"].as_str().unwrap().to_string();
    let signer = api.gate.issue("signer", roll_secrets::access::sign_rule(&api.project, None, std::slice::from_ref(&staging_id)), None);
    let (s, e) = api.req(Method::POST, &staging_at, Some(json!({ "csr": csr(&["c.stg.internal"]), "days": 2, "environment": "staging" })), Some(&signer)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (s, e) = api.req(Method::POST, &format!("/cas/{dev_id}/sign"), Some(json!({ "csr": csr(&["d4.dev.internal"]), "days": 2 })), Some(&signer)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "another CA: {e}");
    assert_eq!(api.req(Method::GET, "/environments/staging/values", None, Some(&signer)).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.req(Method::PUT, "/environments/staging/secrets/FAKE_KEY", Some(json!({ "value": "not-a-secret" })), Some(&signer)).await.0, StatusCode::FORBIDDEN);
    let audit = api.ok(Method::GET, "/audit?action=ca.sign", None).await;
    assert!(audit.to_string().contains(&format!("staging-mesh ({staging_id}) signed a CSR for c.stg.internal")), "{audit}");
    // An identity makes such logins (the CA by id), beside reading values or alone.
    let made = api.ok(Method::POST, "/identities", Some(json!({ "name": "certs", "kind": "machine", "environments": ["staging"], "actions": ["read", "reveal"], "sign_cas": [staging_id] }))).await;
    assert_eq!(made["sign_cas"], json!([staging_id]));
    let (s, _) = api.call(Method::POST, "/identities", Some(json!({ "name": "certs2", "kind": "machine", "paths": ["/api"], "actions": [], "sign_cas": [staging_id] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a signer alone has no folders");
}

/// One EST request (RFC 7030) through the router: HTTP Basic when given, a base64 body.
async fn est_call(router: &Router, method: Method, path: &str, basic: Option<(&str, &str)>, body: Option<String>) -> (StatusCode, axum::http::HeaderMap, String) {
    use base64::Engine;
    let mut req = Request::builder().method(method).uri(path).header("content-type", "application/pkcs10");
    if let Some((user, password)) = basic {
        req = req.header("authorization", format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))));
    }
    let resp = router.clone().oneshot(req.body(body.map_or(Body::empty(), Body::from)).unwrap()).await.unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8_lossy(&bytes).into())
}

/// The certificates (DER) in an EST answer: a base64 certs-only CMS SignedData.
fn est_certs(body: &str) -> Vec<Vec<u8>> {
    use base64::Engine;
    // One DER element: its tag, content and what follows it.
    fn read(b: &[u8]) -> (u8, &[u8], &[u8]) {
        let (tag, first) = (b[0], b[1] as usize);
        let (len, at) = if first < 0x80 { (first, 2) } else { (b[2..2 + (first & 0x7f)].iter().fold(0usize, |n, x| n << 8 | *x as usize), 2 + (first & 0x7f)) };
        (tag, &b[at..at + len], &b[at + len..])
    }
    let der = base64::engine::general_purpose::STANDARD.decode(body.split_whitespace().collect::<String>()).unwrap();
    let (tag, info, _) = read(&der);
    assert_eq!(tag, 0x30);
    let (_, oid, rest) = read(info);
    assert_eq!(oid, [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02], "signedData");
    let (_, explicit, _) = read(rest);
    let (_, signed, _) = read(explicit);
    let (_, _version, rest) = read(signed);
    let (_, _digests, rest) = read(rest);
    let (_, _content, rest) = read(rest);
    let (tag, mut certs, rest) = read(rest);
    assert_eq!(tag, 0xa0, "certificates [0]");
    assert_eq!(read(rest).0, 0x31, "signerInfos, empty");
    let mut out = vec![];
    while !certs.is_empty() {
        let (_, _, next) = read(certs);
        out.push(certs[..certs.len() - next.len()].to_vec());
        certs = next;
    }
    out
}

#[tokio::test]
async fn a_device_enrols_and_reenrolls_over_est_only_with_a_live_binding() {
    use base64::Engine;
    use x509_parser::prelude::*;
    let api = Api::new().await;
    api.secrets.set_public_api("https://roll.example".into());
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "devices", "domains": ["dev.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    let ca_der = parse_x509_pem(ca["certificate"].as_str().unwrap().as_bytes()).unwrap().1.contents;
    let ca_cert = parse_x509_certificate(&ca_der).unwrap().1;
    let settings = api.ok(Method::GET, &format!("/cas/{id}/est"), None).await;
    assert_eq!((settings["base"].as_str().unwrap(), settings["well_known"].as_str().unwrap()), (&*format!("https://roll.example/v1/secrets/est/{id}"), &*format!("https://roll.example/.well-known/est/{id}")));
    let base = format!("/v1/secrets/est/{id}");
    let well_known = format!("/.well-known/est/{id}");

    // cacerts takes no credential, at the RFC's path too: the CA's certificate, certs-only.
    let (s, h, body) = est_call(&api.router, Method::GET, &format!("{well_known}/cacerts"), None, None).await;
    assert_eq!((s, h["content-type"].to_str().unwrap(), h["content-transfer-encoding"].to_str().unwrap()), (StatusCode::OK, "application/pkcs7-mime; smime-type=certs-only", "base64"));
    assert_eq!(est_certs(&body), std::slice::from_ref(&ca_der));

    // A binding for the printers on one floor, two enrolments at most.
    let made = api.ok(Method::POST, &format!("/cas/{id}/est/bindings"), Some(json!({ "label": "floor-3", "names": ["printers.dev.internal"], "max_uses": 2 }))).await;
    let (user, password) = (made["username"].as_str().unwrap().to_string(), made["password"].as_str().unwrap().to_string());
    let me = Some((user.as_str(), password.as_str()));
    let csr = |key: &rcgen::KeyPair, name: &str| base64::engine::general_purpose::STANDARD.encode(rcgen::CertificateParams::new(vec![name.to_string()]).unwrap().serialize_request(key).unwrap().der());
    let device = rcgen::KeyPair::generate().unwrap();

    let (s, h, _) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), None, Some(csr(&device, "p1.printers.dev.internal"))).await;
    assert_eq!((s, h.get("www-authenticate").is_some()), (StatusCode::UNAUTHORIZED, true), "no credentials");
    let (s, _, _) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), Some((&user, "fake-wrong-password")), Some(csr(&device, "p1.printers.dev.internal"))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "a wrong password");
    // A name outside the binding's is refused, and takes no use.
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), me, Some(csr(&device, "laptop.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("printers.dev.internal") && !e.contains(&password), "{s} {e}");

    // Enrolled: the device's own key, its name, signed by the CA.
    let (s, h, body) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), me, Some(csr(&device, "p1.printers.dev.internal"))).await;
    assert_eq!((s, h["content-type"].to_str().unwrap()), (StatusCode::OK, "application/pkcs7-mime; smime-type=certs-only"), "{body}");
    let issued = est_certs(&body);
    let leaf = parse_x509_certificate(&issued[0]).unwrap().1;
    leaf.verify_signature(Some(ca_cert.public_key())).expect("signed by the project's CA");
    assert_eq!(leaf.public_key().subject_public_key.data.as_ref(), rcgen::PublicKeyData::der_bytes(&device), "the device's own key");

    // A new binding renews onto the same key only: the CSR's signature proves the device holds the
    // old certificate's key, which a password alone doesn't. A new key is refused, naming the rule.
    let rekeyed = rcgen::KeyPair::generate().unwrap();
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{well_known}/simplereenroll"), me, Some(csr(&rekeyed, "p1.printers.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("same key only"), "{s} {e}");
    // Reenrolled with its key: the same names as a live certificate the binding enrolled, no use
    // taken. A name it never enrolled isn't a renewal.
    let (s, _, body) = est_call(&api.router, Method::POST, &format!("{well_known}/simplereenroll"), me, Some(csr(&device, "p1.printers.dev.internal"))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    let renewed = parse_x509_certificate(&est_certs(&body)[0]).unwrap().1.public_key().subject_public_key.data.to_vec();
    assert_eq!(renewed, rcgen::PublicKeyData::der_bytes(&device));
    // What it renewed ends there, revoked as superseded: a lineage has one live certificate. With
    // the renewal revoked too, the first certificate isn't renewed a second time.
    let p1 = |listed: &Value| listed.as_array().unwrap().iter().filter(|c| c["names"] == json!(["p1.printers.dev.internal"])).cloned().collect::<Vec<_>>();
    let both = p1(&api.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await);
    let (old, new): (Vec<_>, Vec<_>) = both.iter().partition(|c| c["revoked_at"].is_i64());
    assert_eq!((old.len(), old[0]["reason"].as_str(), new.len()), (1, Some("superseded"), 1), "{both:?}");
    api.ok(Method::POST, &format!("/cas/{id}/revoke"), Some(json!({ "serial": new[0]["serial"] }))).await;
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simplereenroll"), me, Some(csr(&device, "p1.printers.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("not renewed before"), "{s} {e}");
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simplereenroll"), me, Some(csr(&rekeyed, "p9.printers.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("simpleenroll"), "{s} {e}");

    // The cap: a second enrolment, then none.
    let (s, _, _) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), me, Some(csr(&device, "p2.printers.dev.internal"))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), me, Some(csr(&device, "p3.printers.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("all 2"), "{s} {e}");
    // An admin lets the binding renew onto a new key (as bindings made before same-key were): the
    // password is then the only proof.
    let edited = api.ok(Method::PATCH, &format!("/cas/{id}/est/bindings/{user}"), Some(json!({ "renew_same_key": false }))).await;
    assert_eq!(edited["renew_same_key"], false);
    let (s, _, body) = est_call(&api.router, Method::POST, &format!("{base}/simplereenroll"), me, Some(csr(&rekeyed, "p2.printers.dev.internal"))).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(parse_x509_certificate(&est_certs(&body)[0]).unwrap().1.public_key().subject_public_key.data.as_ref(), rcgen::PublicKeyData::der_bytes(&rekeyed));
    let listed = api.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert_eq!(listed.as_array().unwrap().iter().filter(|c| c["source"] == "est").count(), 4, "{listed}");
    assert_eq!(api.ok(Method::GET, &format!("/cas/{id}/est"), None).await["bindings"][0]["uses"], 2, "a reenroll takes no use");

    // Revoked: its next request is refused, a renewal too.
    assert_eq!(api.call(Method::DELETE, &format!("/cas/{id}/est/bindings/{user}"), None).await.0, StatusCode::NO_CONTENT);
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simplereenroll"), me, Some(csr(&rekeyed, "p1.printers.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("revoked"), "{s} {e}");

    // Wrong passwords lock a binding to further wrong ones for a while; its right one still works.
    let other = api.ok(Method::POST, &format!("/cas/{id}/est/bindings"), Some(json!({ "label": "floor-4" }))).await;
    let (user, password) = (other["username"].as_str().unwrap(), other["password"].as_str().unwrap());
    for _ in 0..10 {
        assert_eq!(est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), Some((user, "fake-wrong-password")), Some(csr(&device, "p4.dev.internal"))).await.0, StatusCode::UNAUTHORIZED);
    }
    let (s, h, _) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), Some((user, "fake-wrong-password")), Some(csr(&device, "p4.dev.internal"))).await;
    assert_eq!((s, h.get("retry-after").is_some()), (StatusCode::TOO_MANY_REQUESTS, true));
    let (s, _, _) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), Some((user, password)), Some(csr(&device, "p4.dev.internal"))).await;
    assert_eq!(s, StatusCode::OK, "the right password isn't locked out");

    // A binding is a one-time code by default: its second enrolment is refused, and a leaked code
    // enrols nothing more. Its device still renews: a reenroll takes no use.
    assert_eq!(other["max_uses"], 1, "{other}");
    let (s, _, e) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), Some((user, password)), Some(csr(&device, "p5.dev.internal"))).await;
    assert!(s == StatusCode::FORBIDDEN && e.contains("all 1"), "{s} {e}");
    let (s, _, body) = est_call(&api.router, Method::POST, &format!("{base}/simplereenroll"), Some((user, password)), Some(csr(&device, "p4.dev.internal"))).await;
    assert_eq!(s, StatusCode::OK, "a spent one-time binding renews its device: {body}");

    // A fleet's codes in one call: a list, each its own working one-time binding, audited once.
    let batch = api.ok(Method::POST, &format!("/cas/{id}/est/bindings"), Some(json!({ "label": "line-2", "names": ["sensors.dev.internal"], "days": 7, "count": 3 }))).await;
    let codes = batch.as_array().unwrap();
    assert_eq!(codes.len(), 3, "{batch}");
    for (i, code) in codes.iter().enumerate() {
        assert_eq!((code["max_uses"].as_i64(), code["names"].clone(), code["expires_at"].clone()), (Some(1), codes[0]["names"].clone(), codes[0]["expires_at"].clone()));
        let me = Some((code["username"].as_str().unwrap(), code["password"].as_str().unwrap()));
        let (s, _, body) = est_call(&api.router, Method::POST, &format!("{base}/simpleenroll"), me, Some(csr(&device, &format!("s{i}.sensors.dev.internal")))).await;
        assert_eq!(s, StatusCode::OK, "{body}");
    }
    let audit = api.ok(Method::GET, "/audit", None).await;
    let added: Vec<&Value> = audit.as_array().unwrap().iter().filter(|r| r["action"] == "ca.est.add" && r["summary"].as_str().unwrap().contains("3 one-time EST bindings")).collect();
    assert_eq!(added.len(), 1, "{audit}");
    assert_eq!(api.call(Method::POST, &format!("/cas/{id}/est/bindings"), Some(json!({ "count": 2, "reusable": true }))).await.0, StatusCode::BAD_REQUEST, "a batch is one-time codes");
}

#[tokio::test]
async fn an_intermediate_ca_issues_under_the_customers_own_root() {
    use x509_parser::prelude::*;
    let api = Api::new().await;
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "under-root", "intermediate": true, "domains": ["svc.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    assert_eq!((ca["status"].as_str(), ca["certificate"].as_str()), (Some("pending"), Some("")));
    let csr_pem = ca["csr"].as_str().unwrap();
    // A throwaway offline root (obviously fake) signs the CSR roll answered, as a customer's would.
    let root_key = rcgen::KeyPair::generate().unwrap();
    let mut root = rcgen::CertificateParams::default();
    root.distinguished_name.push(rcgen::DnType::CommonName, "Example Fake Offline Root");
    root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    root.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
    let root_cert = root.self_signed(&root_key).unwrap();
    let root_issuer = rcgen::Issuer::from_params(&root, &root_key);
    let (_, csr_der) = parse_x509_pem(csr_pem.as_bytes()).unwrap();
    let (_, csr) = x509_parser::certification_request::X509CertificationRequest::from_der(&csr_der.contents).unwrap();
    csr.verify_signature().expect("the CSR is signed with the CA's key");
    let wanted = csr.requested_extensions().unwrap().any(|e| matches!(e, ParsedExtension::NameConstraints(_)));
    assert!(wanted, "the CSR asks for the CA's name constraints");
    let spki = rcgen::SubjectPublicKeyInfo::from_der(csr.certification_request_info.subject_pki.raw).unwrap();
    let intermediate = |days: i64, permitted: &str| {
        let mut p = rcgen::CertificateParams::default();
        p.distinguished_name.push(rcgen::DnType::CommonName, "roll intermediate");
        p.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Constrained(0));
        p.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign, rcgen::KeyUsagePurpose::CrlSign];
        let any_ip = vec![rcgen::GeneralSubtree::IpAddress(rcgen::CidrSubnet::V4([0; 4], [0; 4])), rcgen::GeneralSubtree::IpAddress(rcgen::CidrSubnet::V6([0; 16], [0; 16]))];
        p.name_constraints = Some(rcgen::NameConstraints { permitted_subtrees: vec![rcgen::GeneralSubtree::DnsName(permitted.into())], excluded_subtrees: any_ip });
        p.not_after = ::time::OffsetDateTime::now_utc() + ::time::Duration::days(days);
        p.use_authority_key_identifier_extension = true;
        p
    };
    let chain_at = format!("/cas/{id}/chain");
    // A pending CA signs nothing; a certificate for another key isn't installed.
    let device = rcgen::KeyPair::generate().unwrap();
    let leaf_csr = rcgen::CertificateParams::new(vec!["api.prod.svc.internal".to_string()]).unwrap().serialize_request(&device).unwrap().pem().unwrap();
    let (s, e) = api.call(Method::POST, &format!("/cas/{id}/sign"), Some(json!({ "csr": leaf_csr }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("waiting for its certificate"), "{e}");
    let other = rcgen::KeyPair::generate().unwrap();
    let wrong = intermediate(30, "svc.internal").signed_by(&other, &root_issuer).unwrap();
    let (s, e) = api.call(Method::PUT, &chain_at, Some(json!({ "certificate": wrong.pem(), "chain": root_cert.pem() }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("isn't for this CA's key"), "{e}");
    // The root signs narrower names than asked, for 30 days: the CA keeps the narrower names.
    let inter = intermediate(30, "prod.svc.internal").signed_by(&spki, &root_issuer).unwrap();
    let (s, e) = api.call(Method::PUT, &chain_at, Some(json!({ "certificate": inter.pem() }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("doesn't reach a self-signed root"), "{e}");
    // A signer that dropped the CSR's name constraints (AWS's plain subordinate templates, openssl
    // ca's default) is refused, saying so; an admin takes it for a root that constrains elsewhere,
    // and the CA says so. Each install is checked again.
    let mut bare = intermediate(30, "svc.internal");
    bare.name_constraints = None;
    let bare = bare.signed_by(&spki, &root_issuer).unwrap();
    let (s, e) = api.call(Method::PUT, &chain_at, Some(json!({ "certificate": bare.pem(), "chain": root_cert.pem() }))).await;
    let why = e["error"].as_str().unwrap_or_default();
    assert!(s == StatusCode::BAD_REQUEST && why.contains("has no name constraints") && why.contains("copy_extensions = copy") && why.contains("unconstrained: true"), "{e}");
    let loose = api.ok(Method::PUT, &chain_at, Some(json!({ "certificate": bare.pem(), "chain": root_cert.pem(), "unconstrained": true }))).await;
    assert_eq!((loose["status"].as_str(), &loose["unconstrained"]), (Some("active"), &json!(true)));
    let audit = api.ok(Method::GET, "/audit?action=ca.chain", None).await.to_string();
    assert!(audit.contains("no name constraints within those domains (unconstrained: true)"), "{audit}");
    let (s, _) = api.call(Method::PUT, &chain_at, Some(json!({ "certificate": bare.pem(), "chain": root_cert.pem() }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a renewal without name constraints asks again");
    // DNS constraints alone leave every IP address unconstrained (BR 7.1.2.5): refused, with the
    // whole openssl line.
    let mut dns_only = intermediate(30, "svc.internal");
    dns_only.name_constraints.as_mut().unwrap().excluded_subtrees.clear();
    let dns_only = dns_only.signed_by(&spki, &root_issuer).unwrap();
    let (s, e) = api.call(Method::PUT, &chain_at, Some(json!({ "certificate": dns_only.pem(), "chain": root_cert.pem() }))).await;
    let why = e["error"].as_str().unwrap_or_default();
    assert!(s == StatusCode::BAD_REQUEST && why.contains("permits every IP address") && why.contains("permitted;DNS:svc.internal,excluded;IP:0.0.0.0/0.0.0.0,excluded;IP:0:0:0:0:0:0:0:0/0:0:0:0:0:0:0:0"), "{e}");
    let ca = api.ok(Method::PUT, &chain_at, Some(json!({ "certificate": inter.pem(), "chain": root_cert.pem() }))).await;
    assert_eq!((ca["status"].as_str(), ca["domains"].clone(), &ca["unconstrained"]), (Some("active"), json!(["prod.svc.internal"]), &json!(false)));
    assert!(ca.get("csr").is_none() && ca["ca_chain"].as_str().unwrap().ends_with(&root_cert.pem()));
    // A leaf never outlives the intermediate, and comes with the chain.
    let (s, e) = api.call(Method::POST, &format!("/cas/{id}/sign"), Some(json!({ "csr": leaf_csr, "days": 60 }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("its own certificate ends"), "{e}");
    let signed = api.ok(Method::POST, &format!("/cas/{id}/sign"), Some(json!({ "csr": leaf_csr }))).await;
    let ders: Vec<Vec<u8>> = x509_parser::pem::Pem::iter_from_buffer(signed["ca_chain"].as_str().unwrap().as_bytes()).map(|p| p.unwrap().contents).collect();
    assert_eq!(ders.len(), 2);
    let (_, leaf_pem) = parse_x509_pem(signed["certificate"].as_str().unwrap().as_bytes()).unwrap();
    let leaf = rustls_pki_types::CertificateDer::from(leaf_pem.contents);
    let root_der = rustls_pki_types::CertificateDer::from(root_cert.der().to_vec());
    let anchors = [webpki::anchor_from_trusted_cert(&root_der).unwrap()];
    let through = [rustls_pki_types::CertificateDer::from(ders[0].clone())];
    let ee = webpki::EndEntityCert::try_from(&leaf).unwrap();
    ee.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, &anchors, &through, rustls_pki_types::UnixTime::now(), webpki::KeyUsage::server_auth(), None, None).expect("the leaf verifies against the root through roll's intermediate");
    // A link's certificate carries the chain too.
    let link = json!({ "kind": "pki", "ref": id, "field": "ca_chain", "mode": "dynamic", "options": { "names": ["web.prod.svc.internal"], "ttl_minutes": 60 } });
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "TLS_CA_CHAIN", "link": link }] }))).await;
    let r = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert_eq!(r["values"]["TLS_CA_CHAIN"], signed["ca_chain"]);
}

/// Another source of bound hosts (`Secrets::set_bound_hosts`), for bindings placeholders refuse to
/// make: a CA refuses them too.
#[derive(Default)]
struct FakeBound(Mutex<BTreeMap<String, BTreeMap<String, std::collections::BTreeSet<String>>>>);

impl roll_secrets::intercept::BoundHosts for FakeBound {
    fn bound_hosts(&self, consumer: &str) -> roll_secrets::Result<BTreeMap<String, std::collections::BTreeSet<String>>> {
        Ok(self.0.lock().unwrap().get(consumer).cloned().unwrap_or_default())
    }
}

#[tokio::test]
async fn a_renewed_root_keeps_its_old_leaves_verifying() {
    use x509_parser::prelude::*;
    let api = Api::new().await;
    api.secrets.set_public_api("https://roll.example".into());
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "mesh", "domains": ["svc.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    let device = rcgen::KeyPair::generate().unwrap();
    let csr = rcgen::CertificateParams::new(vec!["api.svc.internal".to_string()]).unwrap().serialize_request(&device).unwrap().pem().unwrap();
    let sign_at = format!("/cas/{id}/sign");
    let sign = || api.ok(Method::POST, &sign_at, Some(json!({ "csr": csr, "days": 30 })));
    let der = |pem: &str| x509_parser::pem::Pem::iter_from_buffer(pem.as_bytes()).map(|p| rustls_pki_types::CertificateDer::from(p.unwrap().contents)).collect::<Vec<_>>();
    // Whether `leaf` verifies for a client that trusts `root` alone, given `through`.
    let verifies = |leaf: &str, root: &str, through: &str| {
        let (leaf, root, through) = (der(leaf).remove(0), der(root).remove(0), der(through));
        let anchors = [webpki::anchor_from_trusted_cert(&root).unwrap()];
        let ee = webpki::EndEntityCert::try_from(&leaf).unwrap();
        ee.verify_for_usage(webpki::ALL_VERIFICATION_ALGS, &anchors, &through, rustls_pki_types::UnixTime::now(), webpki::KeyUsage::server_auth(), None, None).is_ok()
    };
    let first_root = ca["certificate"].as_str().unwrap().to_string();
    let old_leaf = sign().await["certificate"].as_str().unwrap().to_string();

    // The same key: a new certificate (a new serial, the same subject), and the old leaf verifies
    // against it.
    let same = api.ok(Method::POST, &format!("/cas/{id}/renew"), Some(json!({}))).await;
    let same_root = same["certificate"].as_str().unwrap().to_string();
    assert!(same_root != first_root && same["generation"] == 1 && same.get("cross_signed").is_none(), "{same}");
    assert!(verifies(&old_leaf, &same_root, ""), "the same key verifies what it signed");

    // A new key: cross-signed both ways, the old key kept for its leaves.
    let new = api.ok(Method::POST, &format!("/cas/{id}/renew"), Some(json!({ "rekey": true }))).await;
    let new_root = new["certificate"].as_str().unwrap().to_string();
    let (cross_new, cross_old) = (new["cross_signed"].as_str().unwrap(), new["previous"][0]["cross_signed"].as_str().unwrap());
    assert_eq!((new["generation"].clone(), new["previous"][0]["certificate"].as_str()), (json!(2), Some(same_root.as_str())));
    assert!(verifies(&old_leaf, &same_root, ""), "clients that pinned the old root: its leaves until they end");
    assert!(!verifies(&old_leaf, &new_root, ""), "the new key didn't sign it");
    assert!(verifies(&old_leaf, &new_root, cross_old), "clients that moved: through the old root as the new key signed it");
    let signed = sign().await;
    let new_leaf = signed["certificate"].as_str().unwrap();
    assert_eq!(signed["ca_chain"].as_str().unwrap(), format!("{cross_new}{same_root}"), "served while the old root lasts");
    assert!(verifies(new_leaf, &new_root, ""), "clients that moved");
    assert!(verifies(new_leaf, &same_root, signed["ca_chain"].as_str().unwrap()), "clients that pinned the old root, through ca_chain");
    // Each key signs its own leaves' CRL: a new leaf names the new key's (`?g=2`).
    let (_, leaf) = parse_x509_pem(new_leaf.as_bytes()).unwrap();
    let (_, leaf) = parse_x509_certificate(&leaf.contents).unwrap();
    assert!(format!("{:?}", leaf.extensions()).contains(&format!("https://roll.example/v1/secrets/crl/{id}?g=2")));
    for (g, root) in [(None, &same_root), (Some(2), &new_root)] {
        let crl = api.secrets.crl(&id, g).unwrap();
        let (_, crl) = parse_x509_crl(&crl).unwrap();
        let (_, root) = parse_x509_pem(root.as_bytes()).unwrap();
        let (_, root) = parse_x509_certificate(&root.contents).unwrap();
        crl.verify_signature(root.public_key()).expect("signed by the key whose leaves it lists");
    }
    let audit = api.ok(Method::GET, "/audit", None).await.to_string();
    assert!(audit.contains("renewed root CA mesh on the same key") && audit.contains("renewed root CA mesh with a new key (its key 2)"), "{audit}");

    // A backup carries the older key while its root lasts: restored, each key still signs its own
    // leaves' CRL, and the cross-signed bridge comes back with it.
    let secret = [7u8; 32];
    let b = api.ok(Method::POST, "/backup", Some(json!({ "recipient": roll_secrets::crypto::public_key(&secret) }))).await;
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(b["sealed"].clone()).unwrap();
    let archive: Value = serde_json::from_slice(&roll_secrets::crypto::open_sealed(&secret, b["context"].as_str().unwrap(), &sealed).unwrap()).unwrap();
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "restored" }))).await;
    let to = |p: &str| format!("/v1/secrets/projects/{}{p}", other["id"].as_str().unwrap());
    api.ok(Method::POST, &to("/restore"), Some(archive)).await;
    let back = api.ok(Method::GET, &to("/cas"), None).await;
    let back = back.as_array().unwrap().iter().find(|c| c["name"] == "mesh").unwrap().clone();
    assert_eq!((back["generation"].clone(), back["cross_signed"].as_str(), back["previous"][0]["certificate"].as_str()), (json!(2), Some(cross_new), Some(same_root.as_str())), "{back}");
    let restored = back["id"].as_str().unwrap();
    for (g, root) in [(None, &same_root), (Some(2), &new_root)] {
        let crl = api.secrets.crl(restored, g).unwrap();
        let (_, crl) = parse_x509_crl(&crl).unwrap();
        let (_, root) = parse_x509_pem(root.as_bytes()).unwrap();
        let (_, root) = parse_x509_certificate(&root.contents).unwrap();
        crl.verify_signature(root.public_key()).expect("restored: signed by the key whose leaves it lists");
    }

    // An older key that no longer opens (a damaged row) is left out: the CA still signs with its
    // current key.
    let damaged = id.clone();
    api.db.write(move |c| c.execute("UPDATE ca_previous SET private_key = ? WHERE ca_id = ?", code_sql::params![b"not a sealed key".to_vec(), damaged])).unwrap();
    let still = sign().await;
    assert!(verifies(still["certificate"].as_str().unwrap(), &new_root, ""), "the current key signs on: {still}");
    // And health says which key doesn't open, so someone renews with a new key.
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "ca_key_unopened" && f["key"] == "mesh" && f["detail"].as_str().unwrap().contains("key 1")), "{health}");
}

#[tokio::test]
async fn an_interception_ca_names_only_its_consumers_bound_hosts_and_ends_with_it() {
    use roll_secrets::Error;
    use std::time::Duration;
    let api = Api::new().await;
    let s = &api.secrets;
    let consumer = "sandbox:sbx_1";
    assert!(matches!(s.intercept_ca(consumer, None), Err(Error::NotFound(_))), "no placeholders, no CA");
    // Placeholders' own bindings: the consumer's live placeholders' keys' hosts. It ends with them.
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY", Some(json!({ "value": "sk_test_fake_ca_1" }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com", "*.stripe.dev"] }))).await;
    api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": consumer, "placeholders": true }))).await;
    let real = s.intercept_ca(consumer, None).unwrap();
    assert_eq!(real.hosts, ["*.stripe.dev", "api.stripe.com"]);
    assert_eq!(s.end_consumer(consumer).unwrap(), 1);
    assert!(!s.intercept_ca_live(&real.id).unwrap());
    assert!(matches!(s.intercept_ca(consumer, None), Err(Error::NotFound(_))), "its placeholders ended");
    let bound = Arc::new(FakeBound::default());
    let bind = |consumer: &str, hosts: &[&str]| {
        bound.0.lock().unwrap().insert(consumer.into(), BTreeMap::from([(api.project.clone(), hosts.iter().map(|h| h.to_string()).collect())]));
    };
    bind(consumer, &["api.stripe.com", "*.example.com"]);
    assert!(s.set_bound_hosts(bound.clone()));
    assert!(matches!(s.intercept_ca("sandbox:other", None), Err(Error::NotFound(_))), "a consumer with no placeholders");
    // The hosts are the bindings', and the TTL is a day at most.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    let ca = s.intercept_ca(consumer, Some(Duration::from_secs(7 * 86_400))).unwrap();
    assert!((now + 86_400_000 - 60_000..=now + 86_400_000 + 60_000).contains(&ca.expires_at), "{}", ca.expires_at - now);
    assert_eq!(ca.hosts, ["*.example.com", "api.stripe.com"]);
    assert!(ca.cert_pem.starts_with("-----BEGIN CERTIFICATE-----") && ca.key.expose().starts_with("-----BEGIN PRIVATE KEY-----"));
    assert!(!format!("{ca:?}").contains("PRIVATE KEY"));
    // Asking again mints a new one, never the same key.
    let again = s.intercept_ca(consumer, None).unwrap();
    assert!(again.id != ca.id && again.key.expose() != ca.key.expose());
    assert!(s.intercept_ca_live(&ca.id).unwrap() && s.intercept_ca_live(&again.id).unwrap() && !s.intercept_ca_live("ica_nope").unwrap());
    // Audited with the consumer, hosts and expiry; never the key.
    let audit = api.ok(Method::GET, "/audit?action=secrets.intercept_ca", None).await.to_string();
    assert!(audit.contains(&format!("interception CA {} for sandbox:sbx_1: *.example.com, api.stripe.com, until 20", ca.id)), "{audit}");
    assert!(!audit.contains("PRIVATE KEY"));
    // Ending the consumer ends both, with a revocation row, and the proxy's next check drops them.
    assert_eq!(s.end_intercept_cas(consumer, "the sandbox stopped").unwrap(), 2);
    assert!(!s.intercept_ca_live(&ca.id).unwrap() && !s.intercept_ca_live(&again.id).unwrap());
    assert_eq!(s.end_intercept_cas(consumer, "again").unwrap(), 0);
    let ended = api.ok(Method::GET, "/audit?action=secrets.intercept_ca.end", None).await.to_string();
    assert!(ended.contains(&format!("ended interception CA {} for sandbox:sbx_1: the sandbox stopped", ca.id)), "{ended}");
    // A binding a CA must never name is refused, not narrowed.
    for wide in ["*.co.uk", "*", "10.0.0.1"] {
        bind("sandbox:sbx_2", &["api.stripe.com", wide]);
        assert!(matches!(s.intercept_ca("sandbox:sbx_2", None), Err(Error::BadRequest(_))), "{wide}");
    }
}

/// Placeholders' own bindings, counting each time they're read.
struct CountedBound {
    secrets: std::sync::Weak<Secrets>,
    reads: std::sync::atomic::AtomicUsize,
}

impl roll_secrets::intercept::BoundHosts for CountedBound {
    fn bound_hosts(&self, consumer: &str) -> roll_secrets::Result<BTreeMap<String, std::collections::BTreeSet<String>>> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        roll_secrets::intercept::BoundHosts::bound_hosts(&*self.secrets.upgrade().unwrap(), consumer)
    }
}

/// A consumer's hosts shrinking (a placeholder revoked, a binding taken off) ends its CAs that name a
/// host it lost, with a revocation row; the next one names only the hosts it still has. Growing
/// (a placeholder for another key, a binding widened) leaves its CAs standing but not live, and
/// the next one names every host. A connection's check reads one row, never the bindings.
#[tokio::test]
async fn an_interception_ca_ends_when_its_consumer_loses_one_of_its_hosts() {
    use roll_secrets::Error;
    use std::sync::atomic::Ordering;
    let api = Api::new().await;
    let s = &api.secrets;
    let counted = Arc::new(CountedBound { secrets: Arc::downgrade(s), reads: Default::default() });
    assert!(s.set_bound_hosts(counted.clone()));
    let consumer = "sandbox:sbx_1";
    for (key, host) in [("STRIPE_KEY", "api.stripe.com"), ("GITHUB_TOKEN", "api.github.com")] {
        api.ok(Method::PUT, &format!("/environments/staging/secrets/{key}"), Some(json!({ "value": format!("fake_{key}_value_0001") }))).await;
        api.ok(Method::PUT, &format!("/environments/staging/secrets/{key}/hosts"), Some(json!({ "hosts": [host] }))).await;
    }
    api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": consumer, "placeholders": true }))).await;
    let old = s.intercept_ca(consumer, None).unwrap();
    assert_eq!(old.hosts, ["api.github.com", "api.stripe.com"]);
    let listed = api.ok(Method::GET, "/placeholders", None).await;
    let stripe = listed.as_array().unwrap().iter().find(|p| p["key"] == "STRIPE_KEY").unwrap_or_else(|| panic!("{listed}"))["id"].as_str().unwrap().to_string();
    // Revoked by its id however many newer ones another consumer has (the 76th review, 2.4).
    let p = api.project.clone();
    api.db
        .write(move |c| {
            for n in 0..1000 {
                c.execute(
                    "INSERT INTO placeholders (id, hash, project_id, env_id, path, key, secret_id, consumer, issued_by, untrusted, issued_at, expires_at)
                     SELECT ?, ?, project_id, env_id, path, 'FILLER', secret_id, 'sandbox:sbx_other', issued_by, 0, issued_at + 1, expires_at FROM placeholders WHERE project_id = ? AND key = 'STRIPE_KEY'",
                    code_sql::params![format!("ph_filler_{n}"), format!("filler-{n}"), p],
                )?;
            }
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();
    assert!(!api.ok(Method::GET, "/placeholders", None).await.to_string().contains(&stripe), "past the newest 1,000");
    assert!(api.call(Method::DELETE, &format!("/placeholders/{stripe}"), None).await.0.is_success());
    // Ended by the revocation itself (before the proxy's next check), with its row.
    let ended = api.ok(Method::GET, "/audit?action=secrets.intercept_ca.end", None).await.to_string();
    assert!(ended.contains(&format!("ended interception CA {} for sandbox:sbx_1: api.stripe.com no longer bound", old.id)), "{ended}");
    assert!(!s.intercept_ca_live(&old.id).unwrap());
    let new = s.intercept_ca(consumer, None).unwrap();
    assert_eq!(new.hosts, ["api.github.com"]);
    // The other key's binding taken off: that one ends too, and nothing is left to intercept.
    assert!(api.call(Method::DELETE, "/environments/staging/secrets/GITHUB_TOKEN/hosts", None).await.0.is_success());
    assert_eq!(s.end_intercept_cas(consumer, "again").unwrap(), 0, "already ended");
    assert!(!s.intercept_ca_live(&new.id).unwrap());
    assert!(matches!(s.intercept_ca(consumer, None), Err(Error::NotFound(_))));

    // Another consumer holding only STRIPE_KEY's placeholder.
    let grows = "sandbox:sbx_2";
    api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": grows, "placeholders": true }))).await;
    let first = s.intercept_ca(grows, None).unwrap();
    assert_eq!(first.hosts, ["api.stripe.com"]);
    // Connections check its row, never the bindings.
    let reads = counted.reads.load(Ordering::SeqCst);
    for _ in 0..50 {
        assert!(s.intercept_ca_stands(&first.id).unwrap() && s.intercept_ca_live(&first.id).unwrap());
    }
    assert_eq!(counted.reads.load(Ordering::SeqCst), reads, "no connection read the bindings");
    // GITHUB_TOKEN bound again and a placeholder of it issued: the CA doesn't name api.github.com,
    // so it stops being live, but still stands for api.stripe.com (nothing ended).
    api.ok(Method::PUT, "/environments/staging/secrets/GITHUB_TOKEN/hosts", Some(json!({ "hosts": ["api.github.com"] }))).await;
    api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": grows, "placeholders": true }))).await;
    assert!(!s.intercept_ca_live(&first.id).unwrap() && s.intercept_ca_stands(&first.id).unwrap());
    let both = s.intercept_ca(grows, None).unwrap();
    assert_eq!(both.hosts, ["api.github.com", "api.stripe.com"]);
    assert!(s.intercept_ca_live(&both.id).unwrap());
    // A binding the consumer already holds a placeholder of, widened: stale too.
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com", "files.stripe.com"] }))).await;
    assert!(!s.intercept_ca_live(&both.id).unwrap() && s.intercept_ca_stands(&both.id).unwrap());
    assert_eq!(s.intercept_ca(grows, None).unwrap().hosts, ["api.github.com", "api.stripe.com", "files.stripe.com"]);
    let ended = api.ok(Method::GET, "/audit?action=secrets.intercept_ca.end", None).await.to_string();
    assert!(!ended.contains(&first.id) && !ended.contains(&both.id), "growing ends nothing: {ended}");
    // The key deleted: its hosts go, and the CAs naming them end at their next check.
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "delete", "key": "GITHUB_TOKEN" }] }))).await;
    assert!(!s.intercept_ca_stands(&both.id).unwrap());
}

#[tokio::test]
async fn an_ssh_ca_signs_short_lived_user_certificates_for_its_principals() {
    use base64::Engine;
    use ed25519_dalek::Verifier;
    let api = Api::new().await;
    let ca = api.ok(Method::POST, "/ssh-cas", Some(json!({ "name": "ops", "principals": ["deploy", "ubuntu"], "max_hours": 8 }))).await;
    let ca_pub = ca["public_key"].as_str().unwrap();
    assert!(ca_pub.starts_with("ssh-ed25519 AAAA"), "{ca_pub}");
    // Critical options too (as Vault's roles take them): where it logs in from, and the one command.
    let link = |field: &str, principals: &str| json!({ "kind": "ssh", "ref": ca["id"], "field": field, "mode": "dynamic", "options": { "principals": principals, "ttl_minutes": 30, "source_address": "10.0.0.0/8", "force_command": "/usr/local/bin/deploy" } });
    // A login the CA doesn't sign for is refused when it's linked, and so is an address that isn't one.
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/ROOT_CERT", Some(json!({ "link": link("certificate", "root") }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("doesn't sign for root"), "{e}");
    let mut anywhere = link("certificate", "deploy");
    anywhere["options"]["source_address"] = json!("everywhere");
    assert_eq!(api.call(Method::PUT, "/environments/production/secrets/ANY_CERT", Some(json!({ "link": anywhere }))).await.0, StatusCode::BAD_REQUEST);
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "SSH_CERT", "link": link("certificate", "deploy") }, { "op": "set", "key": "SSH_KEY", "link": link("private_key", "deploy") }] }))).await;
    let r = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "job:release" }))).await;
    let (cert, key) = (r["values"]["SSH_CERT"].as_str().unwrap(), r["values"]["SSH_KEY"].as_str().unwrap());
    assert!(key.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----"));
    // The certificate: signed by the CA's key over everything before its signature, for `deploy`,
    // for the lease's TTL plus five minutes.
    let blob = base64::engine::general_purpose::STANDARD.decode(cert.split(' ').nth(1).unwrap()).unwrap();
    fn take(b: &[u8], p: &mut usize) -> Vec<u8> {
        let n = u32::from_be_bytes(b[*p..*p + 4].try_into().unwrap()) as usize;
        let s = b[*p + 4..*p + 4 + n].to_vec();
        *p += 4 + n;
        s
    }
    let mut p = 0usize;
    assert_eq!(take(&blob, &mut p), b"ssh-ed25519-cert-v01@openssh.com");
    take(&blob, &mut p); // nonce
    take(&blob, &mut p); // the user's key
    p += 8 + 4; // serial, type
    take(&blob, &mut p); // key id
    assert_eq!(&take(&blob, &mut p)[4..], b"deploy");
    let (after, before) = (u64::from_be_bytes(blob[p..p + 8].try_into().unwrap()), u64::from_be_bytes(blob[p + 8..p + 16].try_into().unwrap()));
    assert_eq!(before - after, 36 * 60, "the lease's TTL plus five minutes, and a minute of skew");
    p += 16;
    let mut critical = vec![];
    for (name, value) in [("force-command", "/usr/local/bin/deploy"), ("source-address", "10.0.0.0/8")] {
        for part in [name.as_bytes().to_vec(), [&(value.len() as u32).to_be_bytes()[..], value.as_bytes()].concat()] {
            critical.extend_from_slice(&(part.len() as u32).to_be_bytes());
            critical.extend_from_slice(&part);
        }
    }
    assert_eq!(take(&blob, &mut p), critical, "the link's critical options");
    for _ in 0..2 {
        take(&blob, &mut p); // extensions, reserved
    }
    let signer = take(&blob, &mut p);
    let signed_to = p;
    let sig = take(&blob, &mut p);
    let ca_key = base64::engine::general_purpose::STANDARD.decode(ca_pub.split(' ').nth(1).unwrap()).unwrap();
    assert_eq!(signer, ca_key, "signed by the project's CA");
    let public = ed25519_dalek::VerifyingKey::from_bytes(ca_key[ca_key.len() - 32..].try_into().unwrap()).unwrap();
    public.verify(&blob[..signed_to], &ed25519_dalek::Signature::from_slice(&sig[sig.len() - 64..]).unwrap()).expect("the CA's signature");
    assert_eq!(api.call(Method::DELETE, &format!("/ssh-cas/{}", ca["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT);
    // Linking the CA asks what sign-user does, on the whole project: an admin of development alone
    // (a token, an elevation to one environment) can't mint production's logins through a link of
    // their own, nor take over the project admin's link by editing its key.
    let dev = api.token(json!({ "name": "dev", "environments": ["development"], "actions": ["read", "reveal", "write", "admin"] }));
    let (s, e) = api.req(Method::PUT, "/environments/development/secrets/SSH_KEY", Some(json!({ "link": link("private_key", "deploy") })), Some(&dev)).await;
    assert!(s == StatusCode::FORBIDDEN && e.to_string().contains("on the whole project"), "{s} {e}");
    api.ok(Method::PUT, "/environments/development/secrets/SSH_KEY", Some(json!({ "link": link("private_key", "deploy") }))).await;
    assert_eq!(api.req(Method::PUT, "/environments/development/secrets/SSH_KEY", Some(json!({ "comment": "mine now" })), Some(&dev)).await.0, StatusCode::FORBIDDEN);
    // A CA its admin names development for: linked there by development's writers, and nowhere else.
    let dev_ca = api.ok(Method::POST, "/ssh-cas", Some(json!({ "name": "dev-boxes", "principals": ["ubuntu"], "environments": ["development"] }))).await;
    let dev_link = json!({ "kind": "ssh", "ref": dev_ca["id"], "field": "private_key", "mode": "dynamic", "options": { "principals": ["ubuntu"] } });
    let (s, e) = api.req(Method::PUT, "/environments/development/secrets/BOX_KEY", Some(json!({ "link": dev_link })), Some(&dev)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/BOX_KEY", Some(json!({ "link": dev_link }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("links only in development"), "{e}");
    // Host certificates: a server's own key signed for names under the CA's host domains, and the
    // known_hosts line that trusts them.
    for public in ["com", "co.uk"] {
        assert_eq!(api.call(Method::POST, "/ssh-cas", Some(json!({ "name": "wide", "principals": [], "host_domains": [public] }))).await.0, StatusCode::BAD_REQUEST, "{public}");
    }
    let hosts = api.ok(Method::POST, "/ssh-cas", Some(json!({ "name": "fleet", "principals": [], "host_domains": ["svc.internal"] }))).await;
    let hosts_pub = hosts["public_key"].as_str().unwrap();
    assert_eq!(hosts["known_hosts"], format!("@cert-authority *.svc.internal,svc.internal {hosts_pub}"));
    let server = ed25519_dalek::SigningKey::from_bytes(&[5u8; 32]);
    let mut server_blob = vec![];
    for part in [&b"ssh-ed25519"[..], &server.verifying_key().to_bytes()[..]] {
        server_blob.extend_from_slice(&(part.len() as u32).to_be_bytes());
        server_blob.extend_from_slice(part);
    }
    let line = format!("ssh-ed25519 {} root@db1", base64::engine::general_purpose::STANDARD.encode(&server_blob));
    let sign_at = format!("/ssh-cas/{}/sign-host", hosts["id"].as_str().unwrap());
    let sign = |hosts: Value| api.call(Method::POST, &sign_at, Some(json!({ "public_key": line, "hosts": hosts, "days": 30 })));
    assert_eq!(sign(json!(["db1.example.com"])).await.0, StatusCode::BAD_REQUEST, "a name outside its domains");
    let (s, signed) = sign(json!(["db1.svc.internal"])).await;
    assert_eq!(s, StatusCode::OK, "{signed}");
    let blob = base64::engine::general_purpose::STANDARD.decode(signed["certificate"].as_str().unwrap().split(' ').nth(1).unwrap()).unwrap();
    let mut p = 0usize;
    assert_eq!(take(&blob, &mut p), b"ssh-ed25519-cert-v01@openssh.com");
    take(&blob, &mut p); // nonce
    assert_eq!(take(&blob, &mut p), server.verifying_key().to_bytes(), "the server's own key");
    p += 8;
    assert_eq!(u32::from_be_bytes(blob[p..p + 4].try_into().unwrap()), 2, "a host certificate");
    p += 4;
    take(&blob, &mut p); // key id
    assert_eq!(&take(&blob, &mut p)[4..], b"db1.svc.internal");
    p += 16;
    for _ in 0..3 {
        take(&blob, &mut p);
    }
    let signer = take(&blob, &mut p);
    let signed_to = p;
    let sig = take(&blob, &mut p);
    let fleet_key = base64::engine::general_purpose::STANDARD.decode(hosts_pub.split(' ').nth(1).unwrap()).unwrap();
    assert_eq!(signer, fleet_key);
    ed25519_dalek::VerifyingKey::from_bytes(fleet_key[fleet_key.len() - 32..].try_into().unwrap()).unwrap().verify(&blob[..signed_to], &ed25519_dalek::Signature::from_slice(&sig[sig.len() - 64..]).unwrap()).expect("the CA's signature");
    // A person's own key (in an agent, on a token): a user certificate for logins the CA allows.
    let user_at = format!("/ssh-cas/{}/sign-user", ca["id"].as_str().unwrap());
    assert_eq!(api.call(Method::POST, &user_at, Some(json!({ "public_key": line, "principals": ["root"] }))).await.0, StatusCode::BAD_REQUEST);
    let mine = api.ok(Method::POST, &user_at, Some(json!({ "public_key": line, "principals": ["deploy"], "ttl_minutes": 30 }))).await;
    let blob = base64::engine::general_purpose::STANDARD.decode(mine["certificate"].as_str().unwrap().split(' ').nth(1).unwrap()).unwrap();
    let mut p = 0usize;
    take(&blob, &mut p);
    take(&blob, &mut p);
    assert_eq!(take(&blob, &mut p), server.verifying_key().to_bytes(), "the person's own key");
    p += 8;
    assert_eq!(u32::from_be_bytes(blob[p..p + 4].try_into().unwrap()), 1, "a user certificate");
    // A CA for CI insists on its critical options: what doesn't give them gets the CA's, an
    // address may only narrow them, and another command is refused.
    let ci = api.ok(Method::POST, "/ssh-cas", Some(json!({ "name": "ci", "principals": ["deploy"], "source_address": ["10.0.0.0/8"], "force_command": "/usr/local/bin/deploy" }))).await;
    let ci_at = format!("/ssh-cas/{}/sign-user", ci["id"].as_str().unwrap());
    let sign = |extra: Value| {
        let mut body = json!({ "public_key": line, "principals": ["deploy"] });
        body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        api.call(Method::POST, &ci_at, Some(body))
    };
    let (s, plain) = sign(json!({})).await;
    assert_eq!(s, StatusCode::OK, "{plain}");
    let blob = base64::engine::general_purpose::STANDARD.decode(plain["certificate"].as_str().unwrap().split(' ').nth(1).unwrap()).unwrap();
    assert!(blob.windows(10).any(|w| w == b"10.0.0.0/8") && blob.windows(21).any(|w| w == b"/usr/local/bin/deploy"), "the CA's own options");
    assert_eq!(sign(json!({ "source_address": ["10.1.0.0/16"] })).await.0, StatusCode::OK);
    assert_eq!(sign(json!({ "source_address": ["192.168.0.0/16"] })).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(sign(json!({ "force_command": "/bin/sh" })).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_sensitive_keys_value_reaches_only_roll_s_runtimes() {
    let api = Api::new().await;
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "PAYMENTS_KEY", "value": "sk_live_sensitive", "tags": ["sensitive"] }, { "op": "set", "key": "WRAPPED", "value": "Bearer ${PAYMENTS_KEY}" }] }))).await;
    // Not to a person or a token: left out of values (named in `withheld`), refused on its own, not
    // carried by a reference, not in history.
    let v = api.values("production", "/").await;
    assert!(v["values"].get("PAYMENTS_KEY").is_none() && v["withheld"] == json!(["PAYMENTS_KEY"]), "{v}");
    assert!(v["problems"].to_string().contains("PAYMENTS_KEY is sensitive"), "{v}");
    assert_eq!(api.call(Method::GET, "/environments/production/secrets/PAYMENTS_KEY/value", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.call(Method::GET, "/environments/production/secrets/PAYMENTS_KEY/versions/1/value", None).await.0, StatusCode::FORBIDDEN);
    // Sensitive is for good.
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/PAYMENTS_KEY", Some(json!({ "tags": [] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("sensitive for good"), "{e}");
    // roll's own runtimes (apps, previews, checks) get it, and the reference resolves for them.
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let got = tokio::task::spawn_blocking(move || s.values(&p, "production", "/", true, Some("app:web"), &roll_secrets::Caller::consumer("app:web")).unwrap()).await.unwrap();
    assert_eq!((got.values["PAYMENTS_KEY"].expose(), got.values["WRAPPED"].expose()), ("sk_live_sensitive", "Bearer sk_live_sensitive"));
    // …and are told which values never to show, a key that holds one through a reference too.
    assert_eq!(got.sensitive, ["PAYMENTS_KEY", "WRAPPED"]);
    // A sandbox's or a check's resolve isn't a runtime's.
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let sandbox = tokio::task::spawn_blocking(move || s.values(&p, "production", "/", true, Some("sandbox:x"), &roll_secrets::Caller::consumer("sandbox:x").not_runtime()).unwrap()).await.unwrap();
    assert!(!sandbox.values.contains_key("PAYMENTS_KEY"));
    // Nor is anyone's read of an untrusted preview: roll apps deploying a fork's preview doesn't
    // get its unprotected base's sensitive key.
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY", Some(json!({ "value": "sk_test_sensitive", "tags": ["sensitive"] }))).await;
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pv-7", "base": "staging" }))).await;
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let preview = tokio::task::spawn_blocking(move || s.values(&p, "pv-7", "/", true, Some("app:web"), &roll_secrets::Caller::consumer("app:web")).unwrap()).await.unwrap();
    assert!(!preview.values.contains_key("STRIPE_KEY") && preview.withheld == ["STRIPE_KEY"], "{:?}", preview.withheld);

    // Tagging a key that already has a value: its older versions hold the value too, so none shows.
    api.ok(Method::PUT, "/environments/staging/secrets/OLD_KEY", Some(json!({ "value": "sk_live_old" }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/OLD_KEY", Some(json!({ "tags": ["sensitive"] }))).await;
    assert_eq!(api.call(Method::GET, "/environments/staging/secrets/OLD_KEY/versions/1/value", None).await.0, StatusCode::FORBIDDEN);
    // No test of a guess: the leak scan, a local file and another environment's copy don't say.
    assert_eq!(api.ok(Method::POST, "/leaks", Some(json!({ "candidates": ["sk_live_old"] }))).await, json!([]));
    api.ok(Method::PUT, "/environments/development/secrets/OLD_KEY", Some(json!({ "value": "sk_live_old" }))).await;
    let cmp = api.ok(Method::GET, "/compare?from=development&to=staging", None).await;
    assert_eq!(cmp["rows"].as_array().unwrap().iter().find(|r| r["key"] == "OLD_KEY").unwrap()["status"], "hidden");

    // Moved to another folder by the server, sensitive as it is: its value is never read out (no
    // reveal audited), its version goes on, and its history goes with it.
    let reveals = api.ok(Method::GET, "/audit?action=secrets.reveal", None).await.as_array().unwrap().len();
    let v1 = api.ok(Method::GET, "/environments/production/secrets/PAYMENTS_KEY", None).await["version"].as_i64().unwrap();
    let moved = api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "move", "key": "PAYMENTS_KEY", "to": "/payments", "if_version": v1 }] }))).await;
    assert!(moved["items"].to_string().contains("moved from /"), "{moved}");
    assert_eq!(api.ok(Method::GET, "/environments/production/secrets/PAYMENTS_KEY?path=/payments", None).await["version"].as_i64(), Some(v1 + 1));
    assert_eq!(api.call(Method::GET, "/environments/production/secrets/PAYMENTS_KEY", None).await.0, StatusCode::NOT_FOUND, "gone from where it was");
    let history = api.ok(Method::GET, "/environments/production/secrets/PAYMENTS_KEY/versions?path=/payments", None).await;
    assert_eq!(history.as_array().map(Vec::len), Some(v1 as usize + 1), "{history}");
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let got = tokio::task::spawn_blocking(move || s.values(&p, "production", "/payments", true, Some("app:web"), &roll_secrets::Caller::consumer("app:web")).unwrap()).await.unwrap();
    assert_eq!(got.values["PAYMENTS_KEY"].expose(), "sk_live_sensitive");
    assert_eq!(api.ok(Method::GET, "/audit?action=secrets.reveal", None).await.as_array().unwrap().len(), reveals, "nothing revealed to move it");

    // 64th review: a move needs `reveal` where the key is (write and delete never add up to
    // reading it).
    api.set("production", "PLAIN_KEY", "fake-plain").await;
    let writer = api.token(json!({ "name": "pusher", "actions": ["read", "write", "delete"] }));
    let (s, e) = api.req(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "move", "key": "PLAIN_KEY", "to": "/ci" }] })), Some(&writer)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    // …and a decoy's move answers as any key's: a probe whose second op fails can't tell one.
    api.ok(Method::POST, "/environments/production/decoys", Some(json!({ "key": "LEGACY_DEPLOY_TOKEN", "kind": "rlt" }))).await;
    let probe = |k: &str| json!({ "ops": [{ "op": "move", "key": k, "to": "/probe" }, { "op": "delete", "key": "NO_SUCH_KEY_X" }] });
    let decoy = api.call(Method::POST, "/environments/production/changes", Some(probe("LEGACY_DEPLOY_TOKEN"))).await;
    assert_eq!(decoy, api.call(Method::POST, "/environments/production/changes", Some(probe("PLAIN_KEY"))).await, "a decoy's move answers as any key's");
    // …and an approved move moves what was approved: its source changed since, it's stale.
    api.ok(Method::PUT, "/environments/staging/folder-policies?path=/payments", Some(json!({ "approvals": 1 }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/DB_URL?path=/tmp", Some(json!({ "value": "fake-approved" }))).await;
    let r = api.ok(Method::POST, "/environments/staging/requests", Some(json!({ "path": "/tmp", "ops": [{ "op": "move", "key": "DB_URL", "to": "/payments" }] }))).await;
    let id = r["id"].as_str().unwrap().to_string();
    api.member("lead", "admin", None).await;
    let (s, r) = api.as_member("lead", Method::POST, &format!("/environments/staging/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("approved")), "{r}");
    api.ok(Method::PUT, "/environments/staging/secrets/DB_URL?path=/tmp", Some(json!({ "value": "fake-swapped" }))).await;
    let (s, e) = api.call(Method::POST, &format!("/environments/staging/requests/{id}/apply"), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("stale")), "{e}");
}

#[tokio::test]
async fn a_totp_key_hands_out_its_current_code_to_whoever_may_reveal_it() {
    let api = Api::new().await;
    // RFC 6238's own SHA1 test seed (`12345678901234567890`, base32), 8 digits.
    const SEED: &str = "otpauth://totp/roll:ci?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8";
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "REGISTRY_TOTP", "type": "totp" }]))).await;
    // A malformed seed is refused by its rule, never echoed.
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/REGISTRY_TOTP", Some(json!({ "value": "otpauth://totp/roll:ci?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9" }))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("REGISTRY_TOTP must be a TOTP seed (an otpauth://totp/ URI or base32): digits must be 6–8")));
    api.set("production", "REGISTRY_TOTP", SEED).await;
    api.set("production", "PLAIN", "not-a-seed").await;

    // The code for the step that ends at `expires_at`, as RFC 6238 computes it.
    let t = roll_secrets::totp::parse(SEED).unwrap();
    assert_eq!(t.code_at(59).as_str(), "94287082", "RFC 6238, Appendix B");
    let c = api.ok(Method::GET, "/environments/production/secrets/REGISTRY_TOTP/totp", None).await;
    let expires = c["expires_at"].as_i64().unwrap();
    assert!(expires > code_sql::now_ms() && expires <= code_sql::now_ms() + 30_000, "{expires}");
    let code = c["code"].as_str().unwrap().to_string();
    assert_eq!(code, t.code_at(expires as u64 / 1000 - 30).as_str());
    assert_eq!(api.call(Method::GET, "/environments/production/secrets/PLAIN/totp", None).await.0, StatusCode::BAD_REQUEST);

    // It's a credential: `reveal` on the folder, as a reveal; `read` alone isn't enough.
    let read = api.token(json!({ "environments": ["production"], "paths": ["/"], "actions": ["read"] }));
    assert_eq!(api.req(Method::GET, "/environments/production/secrets/REGISTRY_TOTP/totp", None, Some(&read)).await.0, StatusCode::FORBIDDEN);
    let reveal = api.token(json!({ "environments": ["production"], "paths": ["/"], "actions": ["read", "reveal"] }));
    let (s, c) = api.req(Method::GET, "/environments/production/secrets/REGISTRY_TOTP/totp", None, Some(&reveal)).await;
    assert!(s == StatusCode::OK && c["code"].as_str().is_some_and(|c| c.len() == 8), "{s} {c}");

    // A read that asks for codes gets `<KEY>_CODE` beside the seed (`roll run --totp-codes`).
    let v = api.ok(Method::GET, "/environments/production/values?codes=1", None).await;
    assert!(v["values"]["REGISTRY_TOTP_CODE"].as_str().is_some_and(|c| c.len() == 8) && v["values"].get("PLAIN_CODE").is_none(), "{v}");
    assert!(api.values("production", "/").await["values"].get("REGISTRY_TOTP_CODE").is_none());

    // Audited as `secrets.totp`, the code nowhere in it.
    let audit = api.ok(Method::GET, "/audit?action=secrets.totp", None).await;
    let rows = audit.as_array().unwrap();
    assert!(rows.len() == 2 && rows.iter().all(|r| r["summary"] == "made a one-time code of REGISTRY_TOTP" && r["keys"] == json!(["REGISTRY_TOTP"])), "{audit}");
    for r in rows {
        let mut r = r.clone();
        r.as_object_mut().unwrap().retain(|k, _| !["id", "at", "seq"].contains(&k.as_str()));
        assert!(!r.to_string().contains(&code), "{r}");
    }

    // A service checks a code a person typed without holding the seed: `{valid}`, nothing else.
    // Write on the key, not reveal (it's a guessing oracle, and never answers a code); each code
    // is accepted once; wrong ones lock the seed, a right one too then.
    let a = &api;
    let verify = move |code: String, token: Option<String>| async move { a.req(Method::POST, "/environments/production/secrets/REGISTRY_TOTP/totp/verify", Some(json!({ "code": code })), token.as_deref()).await };
    let now = code_sql::now_ms() as u64 / 1000;
    let right = t.code_at(now).to_string();
    assert_eq!(verify(right.clone(), Some(reveal.clone())).await.0, StatusCode::FORBIDDEN);
    let writer = api.token(json!({ "environments": ["production"], "paths": ["/"], "actions": ["write"] }));
    assert_eq!(verify(right.clone(), Some(writer.clone())).await, (StatusCode::OK, json!({ "valid": true })));
    assert_eq!(verify(right.clone(), Some(writer.clone())).await, (StatusCode::OK, json!({ "valid": false })), "a code is accepted once");
    assert_eq!(verify("12ab".into(), Some(writer.clone())).await.0, StatusCode::BAD_REQUEST);
    for _ in 0..5 {
        assert_eq!(verify("00000000".into(), Some(writer.clone())).await, (StatusCode::OK, json!({ "valid": false })));
    }
    let (s, e) = verify(t.code_at(now + 30).to_string(), Some(writer.clone())).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::TOO_MANY_REQUESTS, Some("rate_limited")), "{e}");
    // Untrusted code never checks against a protected environment's seed.
    let untrusted = api.secrets.untrusted(&api.project, &roll_secrets::Caller::operator()).unwrap();
    let asked: roll_secrets::totp::VerifyCode = serde_json::from_value(json!({ "code": right })).unwrap();
    let refused = api.secrets.verify_totp(&api.project, "production", "/", "REGISTRY_TOTP", &asked, &untrusted).unwrap_err();
    assert!(matches!(refused, roll_secrets::Error::Forbidden(_) | roll_secrets::Error::NotFound(_)), "{refused}");
    let audit = api.ok(Method::GET, "/audit?action=secrets.totp_verify", None).await;
    let said: Vec<&str> = audit.as_array().unwrap().iter().map(|r| r["summary"].as_str().unwrap()).collect();
    assert_eq!(said.len(), 7, "{audit}");
    assert!(said.contains(&"checked a one-time code of REGISTRY_TOTP: already used") && !audit.to_string().contains(&right), "{audit}");

    // A new comment is the same seed: the lock holds (it was a writer's way to more guesses).
    api.ok(Method::PUT, "/environments/production/secrets/REGISTRY_TOTP", Some(json!({ "comment": "the registry's second factor" }))).await;
    assert_eq!(verify(t.code_at(now + 30).to_string(), Some(writer.clone())).await.0, StatusCode::TOO_MANY_REQUESTS, "a comment resets nothing");
    // A new seed starts afresh: the old one's lock and last code don't hold it (the 76th review, 2.5).
    const SEED_2: &str = "otpauth://totp/roll:ci?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=6";
    api.set("production", "REGISTRY_TOTP", SEED_2).await;
    let t2 = roll_secrets::totp::parse(SEED_2).unwrap();
    assert_eq!(verify(t2.code_at(now).to_string(), Some(writer.clone())).await, (StatusCode::OK, json!({ "valid": true })));
}

#[tokio::test]
async fn an_encryption_key_encrypts_for_apps_and_never_leaves_roll() {
    use base64::Engine;
    let b64 = |s: &[u8]| base64::engine::general_purpose::STANDARD.encode(s);
    let api = Api::new().await;
    let k = api.ok(Method::POST, "/transit", Some(json!({ "name": "cards" }))).await;
    assert_eq!(k["latest_version"], 1);
    assert!(!api.ok(Method::GET, "/transit", None).await.to_string().contains("\"key\""), "no key material in a listing");
    // Encrypt bound to a context; it opens under that context only.
    let one = api.ok(Method::POST, "/transit/cards/encrypt", Some(json!({ "plaintext": b64(b"4111 1111 1111 1111"), "context": "order:42" }))).await;
    let ct = one["ciphertext"].as_str().unwrap().to_string();
    assert!(ct.starts_with("roll:v1:"), "{ct}");
    let open = |ct: &str, context: &str| api.call(Method::POST, "/transit/cards/decrypt", Some(json!({ "ciphertext": ct, "context": context })));
    assert_eq!(open(&ct, "order:42").await.1["plaintext"], b64(b"4111 1111 1111 1111"));
    assert_eq!(open(&ct, "order:43").await.0, StatusCode::BAD_REQUEST);
    // Rotation: new ciphertexts use v2, old ones still open, rewrap moves them without the plaintext.
    assert_eq!(api.ok(Method::POST, "/transit/cards/rotate", None).await["latest_version"], 2);
    // A batch answers per item: a ciphertext of another key fails alone, saying why but never what it held.
    let foreign = api.ok(Method::POST, "/transit", Some(json!({ "name": "other" }))).await;
    assert_eq!(foreign["name"], "other");
    let stray = api.ok(Method::POST, "/transit/other/encrypt", Some(json!({ "plaintext": b64(b"not a card at all"), "context": "order:42" }))).await["ciphertext"].as_str().unwrap().to_string();
    let re = api.ok(Method::POST, "/transit/cards/rewrap", Some(json!({ "items": [{ "ciphertext": ct, "context": "order:42" }, { "ciphertext": stray, "context": "order:42" }] }))).await;
    let ct2 = re["items"][0]["ciphertext"].as_str().unwrap().to_string();
    assert!(ct2.starts_with("roll:v2:") && open(&ct2, "order:42").await.1["plaintext"] == b64(b"4111 1111 1111 1111"));
    let err = re["items"][1]["error"].as_str().unwrap();
    assert!(err.contains("doesn't open") && !err.contains(&stray) && re["items"][1].get("ciphertext").is_none(), "{re}");
    let both = api.ok(Method::POST, "/transit/cards/decrypt", Some(json!({ "items": [{ "ciphertext": ct2, "context": "order:42" }, { "ciphertext": stray, "context": "order:42" }] }))).await;
    assert_eq!((both["items"][0]["plaintext"].as_str(), both["items"][1]["error"].is_string()), (Some(b64(b"4111 1111 1111 1111").as_str()), true), "{both}");
    assert_eq!(open(&stray, "order:42").await.0, StatusCode::BAD_REQUEST, "one item alone is still a 400");
    let audit = api.ok(Method::GET, "/audit", None).await.to_string();
    assert!(audit.contains("failed to rewrap 1 of 2 ciphertexts with cards") && audit.contains("decrypted 1 of 2 ciphertexts with cards; 1 failed"), "{audit}");
    assert_eq!(api.call(Method::DELETE, "/transit/other?confirm=other", None).await.0, StatusCode::NO_CONTENT);
    // Retiring v1: what it encrypted no longer opens.
    api.ok(Method::PATCH, "/transit/cards", Some(json!({ "min_decrypt_version": 2 }))).await;
    let (s, e) = open(&ct, "order:42").await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("retired"), "{e}");
    // A data key for local envelope encryption: its ciphertext opens to it.
    let dk = api.ok(Method::POST, "/transit/cards/datakey", Some(json!({}))).await;
    assert_eq!(base64::engine::general_purpose::STANDARD.decode(dk["plaintext"].as_str().unwrap()).unwrap().len(), 32);
    assert_eq!(api.call(Method::POST, "/transit/cards/decrypt", Some(json!({ "ciphertext": dk["ciphertext"] }))).await.1["plaintext"], dk["plaintext"]);
    // Signatures: by the newest version, checked here or by anyone with the public key.
    let sig = api.ok(Method::POST, "/transit/cards/sign", Some(json!({ "input": b64(b"invoice 7") }))).await["signature"].as_str().unwrap().to_string();
    assert!(sig.starts_with("roll:v2:"), "{sig}");
    let check = |input: &[u8], sig: &str| api.ok(Method::POST, "/transit/cards/verify", Some(json!({ "items": [{ "input": b64(input), "signature": sig }] })));
    assert_eq!(check(b"invoice 7", &sig).await["items"][0]["valid"], true);
    assert_eq!(check(b"invoice 8", &sig).await["items"][0]["valid"], false);
    assert_eq!(check(b"invoice 7", &sig.replace("roll:v2:", "roll:v9:")).await["items"][0]["valid"], false, "an unknown version doesn't verify");
    let public = api.ok(Method::GET, "/transit/cards/public", None).await;
    let raw = base64::engine::general_purpose::STANDARD.decode(public[1]["public_key"].as_str().unwrap()).unwrap();
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(&sig["roll:v2:".len()..]).unwrap();
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ED25519, raw).verify(b"invoice 7", &bytes).expect("a stock Ed25519 check passes");
    // HMACs: stable for one input (a blind index), checked only by writers.
    let mac = |input: &[u8]| api.ok(Method::POST, "/transit/cards/hmac", Some(json!({ "input": b64(input) })));
    let m = mac(b"ada@example.com").await["hmac"].clone();
    assert_eq!(mac(b"ada@example.com").await["hmac"], m);
    assert_ne!(mac(b"bob@example.com").await["hmac"], m);
    assert_eq!(api.ok(Method::POST, "/transit/cards/hmac/verify", Some(json!({ "input": b64(b"ada@example.com"), "hmac": m }))).await["valid"], true);
    // A backup carries the key: restored into another project, it still opens what it encrypted.
    let secret = [9u8; 32];
    let b = api.ok(Method::POST, "/backup", Some(json!({ "recipient": roll_secrets::crypto::public_key(&secret) }))).await;
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(b["sealed"].clone()).unwrap();
    let archive: Value = serde_json::from_slice(&roll_secrets::crypto::open_sealed(&secret, b["context"].as_str().unwrap(), &sealed).unwrap()).unwrap();
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "restored" }))).await;
    let to = |p: &str| format!("/v1/secrets/projects/{}{p}", other["id"].as_str().unwrap());
    api.ok(Method::POST, &to("/restore"), Some(archive)).await;
    let back = api.call(Method::POST, &to("/transit/cards/decrypt"), Some(json!({ "ciphertext": ct2, "context": "order:42" }))).await;
    assert_eq!(back.1["plaintext"], b64(b"4111 1111 1111 1111"), "{back:?}");
    assert_eq!(api.ok(Method::POST, &to("/transit/cards/sign"), Some(json!({ "input": b64(b"invoice 7") }))).await["signature"], sig.as_str(), "and signs as it did");
    // A key brought from Vault: Vault's own ciphertexts (aes256-gcm96, no AAD) open under the
    // version that was Vault's, and rewrap into roll's form.
    let vault_ct = |key: &[u8; 32], plain: &[u8]| {
        use aes_gcm::aead::{Aead, KeyInit};
        let nonce = [7u8; 12];
        let mut raw = nonce.to_vec();
        raw.extend(aes_gcm::Aes256Gcm::new_from_slice(key).unwrap().encrypt(aes_gcm::Nonce::from_slice(&nonce), plain).unwrap());
        raw
    };
    let (k1, k2) = ([3u8; 32], [4u8; 32]);
    // A key roll made takes no brought version: whoever brought it would know every later one.
    assert_eq!(api.call(Method::POST, "/transit/cards/rotate", Some(json!({ "key": b64(&k1) }))).await.0, StatusCode::CONFLICT, "not into a key roll made");
    assert_eq!(api.ok(Method::GET, "/transit", None).await[0]["latest_version"], 2, "and no version was added");
    assert_eq!(api.call(Method::POST, "/transit", Some(json!({ "name": "legacy", "key": b64(&[1u8; 16]) }))).await.0, StatusCode::BAD_REQUEST, "not 32 bytes");
    let made = api.ok(Method::POST, "/transit", Some(json!({ "name": "legacy", "key": b64(&k1), "vault_version": 1 }))).await;
    assert_eq!((made["versions"][0]["imported"].clone(), made["versions"][0]["vault_version"].clone()), (json!(true), json!(1)));
    api.ok(Method::POST, "/transit/legacy/rotate", Some(json!({ "key": b64(&k2), "vault_version": 2 }))).await;
    for (key, n, plain) in [(&k1, 1, &b"from vault v1"[..]), (&k2, 2, &b"from vault v2"[..])] {
        let ct = format!("vault:v{n}:{}", b64(&vault_ct(key, plain)));
        assert_eq!(api.ok(Method::POST, "/transit/legacy/decrypt", Some(json!({ "ciphertext": ct }))).await["plaintext"], b64(plain));
        let moved = api.ok(Method::POST, "/transit/legacy/rewrap", Some(json!({ "ciphertext": ct }))).await["ciphertext"].as_str().unwrap().to_string();
        assert!(moved.starts_with("roll:v2:"), "{moved}");
        assert_eq!(api.ok(Method::POST, "/transit/legacy/decrypt", Some(json!({ "ciphertext": moved }))).await["plaintext"], b64(plain));
    }
    let wrong = format!("vault:v1:{}", b64(&vault_ct(&k2, b"x")));
    assert_eq!(api.call(Method::POST, "/transit/legacy/decrypt", Some(json!({ "ciphertext": wrong }))).await.0, StatusCode::BAD_REQUEST);
    // Deleting makes everything unreadable for good: only with the name repeated.
    assert_eq!(api.call(Method::DELETE, "/transit/cards", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api.call(Method::DELETE, "/transit/cards?confirm=cards", None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(open(&ct2, "order:42").await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn rsa_and_ecdsa_keys_sign_for_jwt_tooling_across_a_rotation() {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
    let b64 = |s: &[u8]| STANDARD.encode(s);
    let api = Api::new().await;
    let raw = |sig: &Value| URL_SAFE_NO_PAD.decode(sig.as_str().unwrap().rsplit(':').next().unwrap()).unwrap();
    // The public key from …/public, as an outside verifier holds it (SPKI's key bits).
    let public = |all: &Value, v: usize| {
        let spki = STANDARD.decode(all[v - 1]["public_key"].as_str().unwrap()).unwrap();
        let (_, info) = <x509_parser::x509::SubjectPublicKeyInfo as x509_parser::prelude::FromDer<_>>::from_der(&spki).unwrap();
        info.subject_public_key.data.to_vec()
    };
    let token = b"eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJ0ZXN0In0";
    let k = api.ok(Method::POST, "/transit", Some(json!({ "name": "jwt-rsa", "type": "rsa-2048" }))).await;
    assert_eq!((k["type"].as_str(), &k["auto_rotate_period"]), (Some("rsa-2048"), &json!(0)));
    // RS256 and PS256 signatures, each checked by ring (another implementation than roll's aws-lc)
    // against the exported public key: what a JWT library does.
    let rs = api.ok(Method::POST, "/transit/jwt-rsa/sign", Some(json!({ "input": b64(token), "signature_algorithm": "pkcs1v15" }))).await["signature"].clone();
    let ps = api.ok(Method::POST, "/transit/jwt-rsa/sign", Some(json!({ "input": b64(token), "hash_algorithm": "sha2-512" }))).await["signature"].clone();
    let pk = api.ok(Method::GET, "/transit/jwt-rsa/public", None).await;
    assert_eq!((pk[0]["jwk"]["kty"].as_str(), pk[0]["jwk"]["kid"].as_str()), (Some("RSA"), Some("jwt-rsa:v1")));
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, public(&pk, 1)).verify(token, &raw(&rs)).expect("RS256");
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::RSA_PSS_2048_8192_SHA512, public(&pk, 1)).verify(token, &raw(&ps)).expect("PS512, PSS being the default");
    // OAEP from outside (the rsa crate, with the context as its label) opens in roll.
    let outside = {
        use rsa::pkcs8::DecodePublicKey;
        let key = rsa::RsaPublicKey::from_public_key_pem(pk[0]["pem"].as_str().unwrap()).unwrap();
        key.encrypt(&mut rand::thread_rng(), rsa::Oaep::new_with_label::<roll_crypto::sha2::Sha256, _>("order:42"), b"a data key").unwrap()
    };
    let opened = api.ok(Method::POST, "/transit/jwt-rsa/decrypt", Some(json!({ "ciphertext": format!("roll:v1:{}", URL_SAFE_NO_PAD.encode(&outside)), "context": "order:42" }))).await;
    assert_eq!(opened["plaintext"], b64(b"a data key"));
    let (s, _) = api.call(Method::POST, "/transit/jwt-rsa/encrypt", Some(json!({ "plaintext": b64(&[0u8; 191]) }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "past OAEP's limit for 2048 bits");
    // Across a rotation the old signature still verifies, the new one is v2's, and retiring v1
    // stops it.
    assert_eq!(api.ok(Method::POST, "/transit/jwt-rsa/rotate", None).await["latest_version"], 2);
    let check = |sig: Value, how: Value| {
        let mut body = json!({ "input": b64(token), "signature": sig });
        body.as_object_mut().unwrap().extend(how.as_object().unwrap().clone());
        api.ok(Method::POST, "/transit/jwt-rsa/verify", Some(body))
    };
    assert_eq!(check(rs.clone(), json!({ "signature_algorithm": "pkcs1v15" })).await["valid"], true);
    assert_eq!(check(rs.clone(), json!({})).await["valid"], false, "checked as PSS, it isn't one");
    let rs2 = api.ok(Method::POST, "/transit/jwt-rsa/sign", Some(json!({ "input": b64(token), "signature_algorithm": "pkcs1v15" }))).await["signature"].clone();
    assert!(rs2.as_str().unwrap().starts_with("roll:v2:"));
    let pk = api.ok(Method::GET, "/transit/jwt-rsa/public", None).await;
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, public(&pk, 2)).verify(token, &raw(&rs2)).expect("v2's key");
    api.ok(Method::PATCH, "/transit/jwt-rsa", Some(json!({ "min_decrypt_version": 2 }))).await;
    assert_eq!(check(rs, json!({ "signature_algorithm": "pkcs1v15" })).await["valid"], false, "a retired version");

    // ECDSA P-256: ES256 as a JWS carries it (r ‖ s) and as DER.
    api.ok(Method::POST, "/transit", Some(json!({ "name": "jwt-ec", "type": "ecdsa-p256" }))).await;
    let jws = api.ok(Method::POST, "/transit/jwt-ec/sign", Some(json!({ "input": b64(token), "marshaling_algorithm": "jws" }))).await["signature"].clone();
    let der = api.ok(Method::POST, "/transit/jwt-ec/sign", Some(json!({ "input": b64(token) }))).await["signature"].clone();
    let pk = api.ok(Method::GET, "/transit/jwt-ec/public", None).await;
    let jwk = &pk[0]["jwk"];
    assert_eq!((jwk["crv"].as_str(), jwk["alg"].as_str(), raw(&jws).len()), (Some("P-256"), Some("ES256"), 64));
    let point = [vec![4u8], URL_SAFE_NO_PAD.decode(jwk["x"].as_str().unwrap()).unwrap(), URL_SAFE_NO_PAD.decode(jwk["y"].as_str().unwrap()).unwrap()].concat();
    assert_eq!(point, public(&pk, 1), "the JWK and the PEM are the same key");
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P256_SHA256_FIXED, &point).verify(token, &raw(&jws)).expect("ES256 (JWS)");
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1, &point).verify(token, &raw(&der)).expect("ES256 (DER)");
    api.ok(Method::POST, "/transit/jwt-ec/rotate", None).await;
    let verify = |sig: &Value, m: &str| api.ok(Method::POST, "/transit/jwt-ec/verify", Some(json!({ "input": b64(token), "signature": sig, "marshaling_algorithm": m })));
    assert_eq!((verify(&jws, "jws").await["valid"].clone(), verify(&der, "asn1").await["valid"].clone()), (json!(true), json!(true)), "v1's, after the rotation");
    // What a key of each type doesn't do is a 400 that says so.
    for (path, body) in [
        ("/transit/jwt-ec/encrypt", json!({ "plaintext": b64(b"x") })),
        ("/transit/jwt-ec/hmac", json!({ "input": b64(b"x") })),
        ("/transit/jwt-ec/sign", json!({ "input": b64(b"x"), "signature_algorithm": "pss" })),
        ("/transit/jwt-rsa/sign", json!({ "input": b64(b"x"), "hash_algorithm": "sha1" })),
        ("/transit", json!({ "name": "brought", "type": "rsa-2048", "key": b64(&[1u8; 32]) })),
    ] {
        assert_eq!(api.call(Method::POST, path, Some(body)).await.0, StatusCode::BAD_REQUEST, "{path}");
    }
    let aes = api.ok(Method::POST, "/transit", Some(json!({ "name": "plain" }))).await;
    assert_eq!(aes["type"], "aes256-gcm96");
    assert_eq!(api.call(Method::POST, "/transit/plain/sign", Some(json!({ "input": b64(b"x"), "hash_algorithm": "sha2-256" }))).await.0, StatusCode::BAD_REQUEST, "Ed25519 takes no options");
    assert!(!api.ok(Method::GET, "/transit", None).await.to_string().contains("PRIVATE KEY"));
}

#[tokio::test]
async fn an_encryption_key_rotates_on_its_schedule() {
    let api = Api::new().await;
    assert_eq!(api.call(Method::POST, "/transit", Some(json!({ "name": "tokens", "auto_rotate_period": "30m" }))).await.0, StatusCode::BAD_REQUEST, "an hour at least, as Vault's");
    let k = api.ok(Method::POST, "/transit", Some(json!({ "name": "tokens", "type": "ecdsa-p256", "auto_rotate_period": "24h" }))).await;
    assert_eq!(k["auto_rotate_period"], 86_400);
    let next = k["next_rotation"].as_i64().unwrap();
    assert_eq!(next, k["versions"][0]["created_at"].as_i64().unwrap() + 86_400_000);
    assert_eq!(api.secrets.sweep_transit_rotations().unwrap(), 0, "not due");
    // A day on: due. Another node's claim holds it off; once that's the sweeper's own, it rotates.
    let back = |ms: i64, claim: Option<i64>| api.db.write(move |c| c.execute("UPDATE transit_keys SET next_rotation = next_rotation - ?, rotate_claim = ?", code_sql::params![ms, claim]));
    back(86_400_001, Some(api.db.now_ms().unwrap())).unwrap();
    assert_eq!(api.secrets.sweep_transit_rotations().unwrap(), 0, "claimed by another node");
    back(0, None).unwrap();
    assert_eq!(api.secrets.sweep_transit_rotations().unwrap(), 1);
    let k = api.ok(Method::GET, "/transit", None).await[0].clone();
    assert_eq!(k["latest_version"], 2);
    assert!(k["next_rotation"].as_i64().unwrap() > next, "the next is a period from now");
    assert_eq!(api.secrets.sweep_transit_rotations().unwrap(), 0, "once");
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.to_string().contains("rotated encryption key tokens on its schedule (every 1 day), version 2"), "{audit}");
    // Off, and back on by duration in seconds.
    let k = api.ok(Method::PATCH, "/transit/tokens", Some(json!({ "auto_rotate_period": 0 }))).await;
    assert!(k["auto_rotate_period"] == 0 && k.get("next_rotation").is_none(), "{k}");
    assert_eq!(api.ok(Method::PATCH, "/transit/tokens", Some(json!({ "auto_rotate_period": 7200 }))).await["auto_rotate_period"], 7200);
    // A scheduled rotation that fails waits before it's tried again, and health says so (the 76th
    // review, 2.6).
    api.db.write(|c| c.execute("UPDATE transit_keys SET versions = 'damaged', next_rotation = 0", ())).unwrap();
    for _ in 0..2 {
        assert_eq!(api.secrets.sweep_transit_rotations().unwrap(), 0);
    }
    let (failures, next): (i64, i64) = api.db.read(|c| c.query_row("SELECT rotate_failures, next_rotation FROM transit_keys", (), |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
    assert!(failures == 1 && next > api.db.now_ms().unwrap() + 3_000_000, "{failures} {next}");
    let found = api.secrets.project_health(&api.project, &roll_secrets::Caller::operator(), false).unwrap();
    assert!(found.iter().any(|f| f.key == "tokens" && f.detail.contains("scheduled rotation failed")), "{found:?}");
}

#[tokio::test]
async fn reads_unlike_the_reader_are_alerted() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/production/secrets/API_KEY", Some(json!({ "value": "fake-alert-value" }))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "notify_url": "https://hooks.example/T0/B0/x" }))).await;
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    sweep().await;
    // Reads as the audit log records them: a CI token from its usual address, then another; a
    // person revealing values one by one.
    let read = |actor: &str, action: &str, ip: &str| {
        let (p, actor, action, ip) = (api.project.clone(), actor.to_string(), action.to_string(), ip.to_string());
        api.db
            .write(move |c| {
                c.execute(
                    "INSERT INTO audit (project_id, at, actor, action, env, path, keys, summary, ip) VALUES (?, (SELECT COALESCE(MAX(at), 0) + 1 FROM audit), ?, ?, 'production', '/', '[\"API_KEY\"]', '', ?)",
                    code_sql::params![p, actor, action, ip],
                )
            })
            .unwrap();
    };
    read("token:tok_ci", "secrets.resolve", "10.0.0.1");
    read("token:tok_ci", "secrets.resolve", "10.0.0.1");
    for _ in 0..30 {
        read("alice", "secrets.reveal", "10.0.0.9");
    }
    read("token:tok_ci", "secrets.resolve", "203.0.113.7");
    sweep().await;
    sweep().await;
    let sent = api.sent.0.lock().unwrap().clone();
    // Notices queued in one sweep go out in no particular order.
    let mut alerts: Vec<Value> = sent.iter().map(|n| n["alert"].clone()).collect();
    alerts.sort_by_key(|a| a["kind"].as_str().map(String::from));
    assert_eq!(alerts, vec![json!({ "kind": "many_reveals", "actor": "alice", "count": 30 }), json!({ "kind": "new_address", "actor": "token:tok_ci", "ip": "203.0.113.7" })], "{sent:?}");
    // The audit log keeps them too: the environment's activity, and audit sinks.
    let logged = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    assert_eq!(logged.as_array().map(Vec::len), Some(2), "{logged}");

    // Admin accounts' sessions act as the operator, but the log names each one's person, so
    // their reveals are counted apart: 29 each is no alert (58 between them), and a 30th is its
    // person's alone.
    let reveal = async |admin: &str| {
        let (s, v) = api.signed_in(admin, true, Method::GET, &format!("/v1/secrets/projects/{}/environments/production/secrets/API_KEY/value", api.project), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    };
    for _ in 0..29 {
        reveal("root").await;
        reveal("kim").await;
    }
    sweep().await;
    assert_eq!(api.sent.0.lock().unwrap().len(), 2, "no admin has revealed 30");
    reveal("root").await;
    sweep().await;
    let sent = api.sent.0.lock().unwrap().clone();
    assert_eq!((sent.len(), &sent[2]["alert"]), (3, &json!({ "kind": "many_reveals", "actor": "usr_root", "count": 30 })), "{sent:?}");
    let kims = api.ok(Method::GET, "/audit?actor=usr_kim&action=secrets.reveal", None).await;
    assert_eq!((kims.as_array().map(Vec::len), &kims[0]["as_operator"]), (Some(29), &json!(true)), "{kims}");
}

/// A decoy key (docs/secrets.md, "Decoys") reads like any other key, and using its token raises
/// `decoy_used`: the audit log, health first, and the environment's notify URL. Never the value.
/// Deleting a decoy key, or giving it a value of its own, ends the decoy: its token is revoked after
/// the write.
#[tokio::test]
async fn a_decoy_key_reads_as_any_other_and_its_use_is_alerted() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/policy", Some(json!({ "protected": false, "notify_url": "https://hooks.example/T0/B0/x" }))).await;
    let made = api.ok(Method::POST, "/environments/staging/decoys", Some(json!({ "key": "LEGACY_DEPLOY_TOKEN", "kind": "rlt", "path": "/ci" }))).await;
    assert_eq!((made["key"].as_str(), made["decoy"]["kind"].as_str(), made["decoy"]["uses"].as_i64()), (Some("LEGACY_DEPLOY_TOKEN"), Some("rlt"), Some(0)), "{made}");
    // Only a new key, and only the kinds roll can watch.
    assert_eq!(api.call(Method::POST, "/environments/staging/decoys", Some(json!({ "key": "LEGACY_DEPLOY_TOKEN", "kind": "rlt", "path": "/ci" }))).await.0, StatusCode::CONFLICT);
    assert_eq!(api.call(Method::POST, "/environments/staging/decoys", Some(json!({ "key": "OLD_AWS_KEY", "kind": "aws" }))).await.0, StatusCode::BAD_REQUEST);
    // Its value is a roll token like any other, in the values a deploy reads.
    let value = api.ok(Method::GET, "/environments/staging/secrets/LEGACY_DEPLOY_TOKEN/value?path=/ci", None).await["value"].as_str().unwrap().to_string();
    assert!(value.starts_with("rlt_"), "{value}");
    assert_eq!(api.ok(Method::GET, "/environments/staging/values?path=/ci", None).await["values"]["LEGACY_DEPLOY_TOKEN"], value);
    // Whoever found it tries it: refused as an unknown token is.
    assert_eq!(api.req(Method::GET, "/v1/secrets/whoami", None, Some(&value)).await.0, StatusCode::UNAUTHORIZED);
    let health = api.ok(Method::GET, "/health", None).await;
    assert_eq!((health[0]["issue"].as_str(), health[0]["key"].as_str(), health[0]["path"].as_str()), (Some("decoy_used"), Some("LEGACY_DEPLOY_TOKEN"), Some("/ci")), "{health}");
    assert!(health[0]["detail"].as_str().unwrap().contains("203.0.113.7"), "{health}");
    let logged = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    assert_eq!((logged[0]["action"].as_str(), logged[0]["ip"].as_str(), logged[0]["environment"].as_str()), (Some("secrets.alert.decoy_used"), Some("203.0.113.7"), Some("staging")), "{logged}");
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let sent = api.sent.0.lock().unwrap().clone();
    let alert = sent.iter().find(|n| n["alert"]["kind"] == "decoy_used").unwrap_or_else(|| panic!("{sent:?}"));
    assert_eq!((alert["alert"]["key"].as_str(), alert["alert"]["ip"].as_str()), (Some("LEGACY_DEPLOY_TOKEN"), Some("203.0.113.7")));
    // Never the value, anywhere it was told.
    for told in [json!(sent).to_string(), logged.to_string(), health.to_string()] {
        assert!(!told.contains(&value), "{told}");
    }
    // A second try within the hour is counted, not told again.
    api.req(Method::GET, "/v1/secrets/whoami", None, Some(&value)).await;
    let listed = api.ok(Method::GET, "/environments/staging/secrets?path=/ci", None).await;
    assert_eq!(listed[0]["decoy"]["uses"], 2, "{listed}");
    assert_eq!(api.ok(Method::GET, "/audit?action=secrets.alert", None).await.as_array().map(Vec::len), Some(1));

    // Deleting one, or giving it a value of its own.
    let decoys = || api.gate.decoys.lock().unwrap().clone();
    let before = decoys();
    let live = |id: &str| api.gate.tokens.lock().unwrap().values().any(|g| &*g.id == id);
    api.ok(Method::POST, "/environments/development/decoys", Some(json!({ "key": "OLD_CI_TOKEN", "kind": "rlt" }))).await;
    api.ok(Method::POST, "/environments/development/decoys", Some(json!({ "key": "SPARE_TOKEN", "kind": "rlt" }))).await;
    let ids: Vec<String> = decoys().into_iter().filter(|id| !before.contains(id)).collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.iter().all(|id| live(id)));
    api.ok(Method::DELETE, "/environments/development/secrets/OLD_CI_TOKEN", None).await;
    api.ok(Method::PUT, "/environments/development/secrets/SPARE_TOKEN", Some(json!({ "value": "an-ordinary-value-now" }))).await;
    assert!(ids.iter().all(|id| !live(id)), "{ids:?}");
    let listed = api.ok(Method::GET, "/environments/development/secrets", None).await;
    assert!(listed[0].get("decoy").is_none(), "{listed}");
}

/// Only the project's admins, signed in or the operator, can tell a key is a decoy. To any token,
/// an admin's too (an agent on roll MCP), it answers as any other key does: listings, the key,
/// health, the audit log and its export, the sinks and notify URLs the token set, and the daily
/// reminder. No audit row marks the plant, and no token plants one. The session sees where it was
/// last used (the route pattern and the address); nothing else does.
#[tokio::test]
async fn only_an_admins_session_can_tell_a_key_is_a_decoy() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE_KEY", Some(json!({ "value": "sk_test_not_a_real_key_0000" }))).await;
    let dev = api.token(json!({ "actions": ["read", "reveal", "write", "delete"] }));
    let admin = api.token(json!({ "actions": ["read", "reveal", "write", "delete", "admin"] }));
    let (s, token_sink) = api.req(Method::POST, "/audit/sinks", Some(json!({ "url": "https://siem.example/token" })), Some(&admin)).await;
    assert!(s.is_success(), "{s} {token_sink}");
    let operator_sink = api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "https://siem.example/operator" }))).await;
    // Production's channel, set by the admin token, with a staleness limit.
    let by = format!("token:{}", api.gate.tokens.lock().unwrap()[&admin].id);
    api.notify_set_by_token("production", json!({ "protected": false, "notify_url": "https://hooks.example/T0/B0/token" }), &by).await;
    api.ok(Method::PATCH, "/environments/production", Some(json!({ "max_age_days": 90 }))).await;
    // Planted from an admin's session: the person behind it owns it (and is mailed), not the operator.
    let base = format!("/v1/secrets/projects/{}", api.project);
    let (s, planted) = api.signed_in("root", true, Method::POST, &format!("{base}/environments/production/decoys"), Some(json!({ "key": "BACKUP_DB_TOKEN", "kind": "rlt" }))).await;
    assert!(s.is_success(), "{s} {planted}");
    // Used once.
    let (_, value) = api.req(Method::GET, "/environments/production/secrets/BACKUP_DB_TOKEN/value", None, Some(&dev)).await;
    let value = value["value"].as_str().unwrap().to_string();
    assert_eq!(api.gate.tokens.lock().unwrap()[&value].user.as_deref(), Some("usr_root"));
    api.req(Method::GET, "/v1/secrets/whoami", None, Some(&value)).await;
    for t in [&dev, &admin] {
        assert_eq!(api.req(Method::POST, "/environments/production/decoys", Some(json!({ "key": "OTHER", "kind": "rlt" })), Some(t)).await.0, StatusCode::FORBIDDEN);
        let (_, listed) = api.req(Method::GET, "/environments/production/secrets", None, Some(t)).await;
        let shape = |key: &str| listed.as_array().unwrap().iter().find(|s| s["key"] == key).unwrap().as_object().unwrap().keys().cloned().collect::<Vec<_>>();
        assert_eq!(shape("BACKUP_DB_TOKEN"), shape("STRIPE_KEY"), "{listed}");
        let (_, one) = api.req(Method::GET, "/environments/production/secrets/BACKUP_DB_TOKEN", None, Some(t)).await;
        assert!(one.get("decoy").is_none(), "{one}");
        let (_, health) = api.req(Method::GET, "/health", None, Some(t)).await;
        assert!(!health.to_string().contains("decoy") && !health.to_string().contains("203.0.113.7"), "{health}");
        let (_, audit) = api.req(Method::GET, "/audit", None, Some(t)).await;
        assert!(!audit.to_string().contains("decoy"), "{audit}");
        let (_, export) = api.req(Method::GET, "/audit?format=jsonl", None, Some(t)).await;
        assert!(export.as_str().is_some_and(|e| e.contains("BACKUP_DB_TOKEN") && !e.contains("decoy")), "{export}");
    }
    // No row marks the plant, even for the operator: the key's write is as any new key's (but for
    // its change's number).
    let all = api.ok(Method::GET, "/audit", None).await;
    let rows = all.as_array().unwrap();
    assert!(!rows.iter().any(|r| r["action"] == "secrets.decoy"), "{all}");
    let write = |key: &str| rows.iter().rev().find(|r| r["keys"] == json!([key])).map(|r| (r["action"].clone(), r["summary"].as_str().unwrap().split_once(' ').unwrap().1.to_string())).unwrap();
    assert_eq!(write("BACKUP_DB_TOKEN"), write("STRIPE_KEY"), "{all}");
    // An admin's session, as the operator, sees it all: who planted it on the key, its use.
    let (_, listed) = api.signed_in("root", true, Method::GET, &format!("{base}/environments/production/secrets"), None).await;
    let decoy = listed.as_array().unwrap().iter().find(|s| s["key"] == "BACKUP_DB_TOKEN").unwrap()["decoy"].clone();
    assert_eq!((decoy["uses"].as_i64(), decoy["created_by"].as_str(), decoy["created_at"].is_i64()), (Some(1), Some("usr_root"), true), "{listed}");
    assert_eq!((decoy["used_ip"].as_str(), decoy["used_route"].as_str(), decoy["used_endpoint"].as_str(), decoy["used_at"].is_i64()), (Some("203.0.113.7"), Some("/v1/secrets/whoami"), None, true), "{decoy}");
    let (_, health) = api.signed_in("root", true, Method::GET, &format!("{base}/health"), None).await;
    assert_eq!(health[0]["issue"], "decoy_used", "{health}");
    assert_eq!(health[0]["decoy"], decoy, "{health}");
    assert!(health[0]["detail"].as_str().unwrap().contains("from 203.0.113.7 calling /v1/secrets/whoami"), "{health}");
    for told in [listed.to_string(), health.to_string()] {
        assert!(!told.contains(&value), "{told}");
    }
    let (_, audit) = api.signed_in("root", true, Method::GET, &format!("{base}/audit"), None).await;
    assert!(audit.to_string().contains("secrets.alert.decoy_used"), "{audit}");
    // A member's session sees them only where their role manages the project (docs/members.md).
    let p = api.project.clone();
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "cat@example.com", "role": "developer" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("cat", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    let cat_sees = || async {
        let (s, listed) = api.signed_in("cat", false, Method::GET, &format!("{base}/environments/production/secrets"), None).await;
        assert!(s.is_success(), "{listed}");
        listed.as_array().unwrap().iter().find(|s| s["key"] == "BACKUP_DB_TOKEN").unwrap().get("decoy").is_some()
    };
    assert!(!cat_sees().await, "a developer's session is told nothing");
    assert_eq!(api.call(Method::PATCH, &format!("/v1/workspace/projects/{p}/members/usr_cat"), Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
    assert!(cat_sees().await, "an admin's session is");
    // Both keys past the limit; a day of sweeps: sinks, notices, the reminder.
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    api.db.write(|c| c.execute("UPDATE secrets SET updated_at = updated_at - 8640000000", ())).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || {
        s.sweep().unwrap();
        s.sweep().unwrap();
    })
    .await
    .unwrap();
    let sent = api.sent.0.lock().unwrap().clone();
    let actions = |sink: &Value| -> Vec<String> {
        sent.iter().filter(|b| b["sink"] == sink["id"]).flat_map(|b| b["events"].as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap().to_string())).collect()
    };
    let (theirs, ours) = (actions(&token_sink), actions(&operator_sink));
    assert!(ours.iter().any(|a| a == "secrets.alert.decoy_used"), "{ours:?}");
    assert!(theirs.iter().any(|a| a == "secrets.write") && !theirs.iter().any(|a| a.contains("decoy")), "{theirs:?}");
    // The token's channel hears nothing of the decoy, and its reminder calls both keys stale.
    let notices: Vec<&Value> = sent.iter().filter(|b| b.get("sink").is_none()).collect();
    assert!(!json!(notices).to_string().contains("decoy") && !json!(notices).to_string().contains("/v1/secrets/whoami"), "{notices:?}");
    let reminder = notices.iter().find(|n| n["findings"].is_array()).unwrap_or_else(|| panic!("{notices:?}"));
    let mut stale: Vec<&str> = reminder["findings"].as_array().unwrap().iter().filter(|f| f["issue"] == "stale").map(|f| f["key"].as_str().unwrap()).collect();
    stale.sort();
    assert_eq!(stale, ["BACKUP_DB_TOKEN", "STRIPE_KEY"], "{reminder}");
}

/// A Postgres decoy is a role of a database on the canvas whose logins roll Postgres refuses: a
/// login (as its proxy reports it) raises `decoy_used` in health and the audit log, and deleting
/// the key drops the role.
#[tokio::test]
async fn a_postgres_decoy_is_a_role_whose_login_is_alerted_and_that_goes_with_its_key() {
    let api = Api::new().await;
    let plant = |resource: Option<&str>| json!({ "key": "LEGACY_DATABASE_URL", "kind": "postgres", "resource": resource });
    let (s, e) = api.call(Method::POST, "/environments/production/decoys", Some(plant(Some("prj_fakepg")))).await;
    assert_eq!((s, e["error"].as_str()), (StatusCode::BAD_REQUEST, Some("postgres prj_fakepg isn't in this project")));
    assert_eq!(api.call(Method::POST, "/environments/production/decoys", Some(plant(None))).await.0, StatusCode::BAD_REQUEST);
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/postgres/prj_fakepg", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let made = api.ok(Method::POST, "/environments/production/decoys", Some(plant(Some("prj_fakepg")))).await;
    assert_eq!(made["decoy"]["kind"], "postgres", "{made}");
    let value = api.ok(Method::GET, "/environments/production/secrets/LEGACY_DATABASE_URL/value", None).await["value"].as_str().unwrap().to_string();
    assert!(value.starts_with("postgres://roll_fakedecoy0:"), "{value}");
    let handle = api.pg.0.lock().unwrap().first().cloned().expect("a decoy role");

    // roll Postgres' proxy refused a login as the role and said so (rolld's `tell_postgres_decoys`).
    let s = api.secrets.clone();
    let h = handle.clone();
    let used = tokio::task::spawn_blocking(move || (s.decoy_used("postgres", &h, Some("198.51.100.23"), "ep_fake"), s.decoy_used("rlt", &h, None, "/"))).await.unwrap();
    assert_eq!((used.0.unwrap(), used.1.unwrap()), (true, false), "another kind's handle isn't this decoy");
    let health = api.ok(Method::GET, "/health", None).await;
    assert_eq!((health[0]["issue"].as_str(), health[0]["key"].as_str()), (Some("decoy_used"), Some("LEGACY_DATABASE_URL")), "{health}");
    assert!(health[0]["detail"].as_str().unwrap().contains("from 198.51.100.23 on Postgres endpoint ep_fake"), "{health}");
    let d = &health[0]["decoy"];
    assert_eq!((d["used_endpoint"].as_str(), d["used_route"].as_str(), d["used_ip"].as_str(), d["uses"].as_i64()), (Some("ep_fake"), None, Some("198.51.100.23"), Some(1)), "{health}");
    let logged = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    assert_eq!((logged[0]["action"].as_str(), logged[0]["ip"].as_str()), (Some("secrets.alert.decoy_used"), Some("198.51.100.23")), "{logged}");
    assert!(logged[0]["summary"].as_str().unwrap().contains("Postgres endpoint ep_fake"), "{logged}");
    for told in [logged.to_string(), health.to_string()] {
        assert!(!told.contains(&value) && !told.contains("fake-decoy-password"), "{told}");
    }

    api.ok(Method::DELETE, "/environments/production/secrets/LEGACY_DATABASE_URL", None).await;
    assert!(api.pg.0.lock().unwrap().is_empty(), "the role went with its key");
}

/// A roll-access rule naming one encryption key (`{id: "prj_…", index: "payments"}`) reaches that
/// key alone: the list shows it, its operations work, another key's are refused.
#[tokio::test]
async fn a_rule_naming_one_encryption_key_reaches_it_alone() {
    use roll_auth::scope::{Action as A, Effect, Resources, Rule, Scope, Selector};
    let api = Api::new().await;
    for name in ["payments", "billing"] {
        api.ok(Method::POST, "/transit", Some(json!({ "name": name }))).await;
    }
    let rule = Rule {
        product: "secrets".into(),
        resources: Resources::Some(vec![Selector::Id { id: api.project.clone(), index: Some("payments".into()) }]),
        environments: None,
        paths: None,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: BTreeMap::from([(A::Read, Effect::Allow), (A::Write, Effect::Allow)]),
    };
    let grant = roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_pay".into(), name: "pay".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(Scope(vec![rule])) };
    let call = |method: Method, path: &str, body: Option<Value>| {
        let mut req = Request::builder().method(method).uri(format!("/v1/secrets/projects/{}{path}", api.project)).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(grant.clone());
        let router = api.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (s, keys) = call(Method::GET, "/transit", None).await;
    let names: Vec<&str> = keys.as_array().map(|k| k.iter().filter_map(|k| k["name"].as_str()).collect()).unwrap_or_default();
    assert_eq!((s, names), (StatusCode::OK, vec!["payments"]), "{keys}");
    let plain = json!({ "plaintext": "aGk=" });
    assert_eq!(call(Method::POST, "/transit/payments/encrypt", Some(plain.clone())).await.0, StatusCode::OK);
    assert_eq!(call(Method::POST, "/transit/billing/encrypt", Some(plain)).await.0, StatusCode::FORBIDDEN);
}

/// A rule limited to some keys (`keys: ["STRIPE_KEY"]`) reaches those keys of its folders alone:
/// it reveals one, lists and reads the folder's values as that one, and is refused another key's
/// value and any write naming another key (the batch names it).
#[tokio::test]
async fn key_scoped_rule_reaches_only_its_keys() {
    use roll_auth::scope::{Action as A, Effect, Resources, Rule, Scope, Selector};
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live").await;
    api.set("production", "DB_PASSWORD", "pw").await;
    let rule = Rule {
        product: "secrets".into(),
        resources: Resources::Some(vec![Selector::Project { project: api.project.clone() }]),
        environments: Some(vec!["production".into()]),
        paths: None,
        unprotected: false,
        keys: Some(vec!["STRIPE_KEY".into()]),
        hours: None,
        quota: None,
        within: None,
        actions: BTreeMap::from([(A::Read, Effect::Allow), (A::Reveal, Effect::Allow), (A::Write, Effect::Allow)]),
    };
    let grant = roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_stripe".into(), name: "stripe".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(Scope(vec![rule])) };
    let call = |method: Method, path: &str, body: Option<Value>| {
        let mut req = Request::builder().method(method).uri(format!("/v1/secrets/projects/{}{path}", api.project)).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(grant.clone());
        let router = api.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (s, v) = call(Method::GET, "/environments/production/secrets/STRIPE_KEY/value", None).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("sk_live")), "{v}");
    assert_eq!(call(Method::GET, "/environments/production/secrets/DB_PASSWORD/value", None).await.0, StatusCode::FORBIDDEN);
    let (s, list) = call(Method::GET, "/environments/production/secrets", None).await;
    let names: Vec<&str> = list.as_array().map(|l| l.iter().filter_map(|x| x["key"].as_str()).collect()).unwrap_or_default();
    assert_eq!((s, names), (StatusCode::OK, vec!["STRIPE_KEY"]), "{list}");
    let (s, v) = call(Method::GET, "/environments/production/values", None).await;
    assert_eq!((s, v["values"].as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())), (StatusCode::OK, Some(vec!["STRIPE_KEY".to_string()])), "{v}");
    assert_eq!(call(Method::PUT, "/environments/production/secrets/DB_PASSWORD", Some(json!({ "value": "mine" }))).await.0, StatusCode::FORBIDDEN);
    let (s, e) = call(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "STRIPE_KEY", "value": "sk_2" }, { "op": "set", "key": "NEW_KEY", "value": "x" }] }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    assert!(e.to_string().contains("NEW_KEY") && !e.to_string().contains("STRIPE_KEY,"), "names the key outside the rule: {e}");
    let (s, w) = call(Method::PUT, "/environments/production/secrets/STRIPE_KEY", Some(json!({ "value": "sk_2" }))).await;
    assert_eq!(s, StatusCode::OK, "{w}");
    assert_eq!(api.values("production", "/").await["values"]["DB_PASSWORD"], "pw", "the other key is as it was");
}

#[tokio::test]
async fn a_roll_access_grant_reaches_only_what_its_rules_name() {
    use roll_auth::scope::{Action as A, Effect, Resources, Rule, Scope, Selector};
    let api = Api::new().await;
    api.set("production", "DB_PASSWORD", "prod-pw").await;
    api.set("development", "REF", "${production.DB_PASSWORD}").await;
    let rule = Rule {
        product: "secrets".into(),
        resources: Resources::Some(vec![Selector::Project { project: api.project.clone() }]),
        environments: Some(vec!["development".into()]),
        paths: None,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: BTreeMap::from([(A::Read, Effect::Allow), (A::Reveal, Effect::Allow)]),
    };
    let grant = roll_auth::Grant { user: None, ask_otherwise: false, consented: false, id: "tok_ci".into(), name: "ci".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(Scope(vec![rule])) };
    // As rolld's gate passes a grant's request on: the operator marker and the grant.
    let call = |path: String| {
        let mut req = Request::builder().uri(format!("/v1/secrets/projects/{}{path}", api.project)).body(Body::empty()).unwrap();
        req.extensions_mut().insert(roll_auth::Operator);
        req.extensions_mut().insert(grant.clone());
        let router = api.router.clone();
        async move {
            let resp = router.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (s, v) = call("/environments/development/values".into()).await;
    assert_eq!((s, v["values"]["REF"].as_str()), (StatusCode::OK, Some("${production.DB_PASSWORD}")), "the reference into production stays unresolved");
    assert_eq!(call("/environments/production/values".into()).await.0, StatusCode::FORBIDDEN);
    let audit = api.ok(Method::GET, "/audit?actor=token:tok_ci", None).await;
    assert_eq!(audit[0]["action"], "secrets.export");
    // A rule naming the project by id (as the dashboard's builder writes it) reaches it the same.
    let by_id = Rule { resources: Resources::Some(vec![Selector::Id { id: api.project.clone(), index: None }]), environments: Some(vec!["development".into()]), paths: None, product: "secrets".into(), unprotected: false, keys: None, hours: None, quota: None, within: None, actions: BTreeMap::from([(A::Read, Effect::Allow), (A::Reveal, Effect::Allow)]) };
    let grant = roll_auth::Grant { scope: Arc::new(Scope(vec![by_id])), ..grant.clone() };
    let mut req = Request::builder().uri(format!("/v1/secrets/projects/{}/environments/development/values", api.project)).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::Operator);
    req.extensions_mut().insert(grant.clone());
    assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    // A request an approval let through (the gate puts `Approved` beside the grant): its audit row
    // names the approval and who decided it, and the export has them as columns.
    let mut req = Request::builder().uri(format!("/v1/secrets/projects/{}/environments/development/values", api.project)).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::Operator);
    req.extensions_mut().insert(grant);
    req.extensions_mut().insert(roll_auth::Approved { id: "apr_fake1".into(), by: vec!["operator".into()], until: Some(4_102_444_800_000) });
    assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), StatusCode::OK);
    let audit = api.ok(Method::GET, "/audit?actor=token:tok_ci", None).await;
    assert_eq!(audit[0]["approval"], json!({ "id": "apr_fake1", "by": ["operator"], "until": 4_102_444_800_000i64 }));
    assert!(audit[1].get("approval").is_none(), "a request no approval let through names none");
}

#[tokio::test]
async fn a_signed_in_person_manages_only_their_own_projects_secrets() {
    let api = Api::new().await;
    api.set("development", "STRIPE_KEY", "the operator's").await;
    let (s, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "ada-shop" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{mine}");
    let mine = mine["id"].as_str().unwrap().to_string();
    let at = |p: &str, rest: &str| format!("/v1/secrets/projects/{p}{rest}");
    let (s, _) = api.as_ada(Method::PUT, &at(&mine, "/environments/development/secrets/STRIPE_KEY"), Some(json!({ "value": "ada's" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = api.as_ada(Method::GET, &at(&mine, "/environments/development/values"), None).await;
    assert_eq!(v["values"]["STRIPE_KEY"], "ada's");
    // Anyone else's project doesn't exist for her, and searching finds only hers.
    assert_eq!(api.as_ada(Method::GET, &at(&api.project, "/environments"), None).await.0, StatusCode::NOT_FOUND);
    let (_, found) = api.as_ada(Method::GET, "/v1/secrets/search?key=STRIPE_KEY", None).await;
    assert_eq!(found["places"].as_array().map(|a| a.iter().all(|f| f["project"] == mine.as_str()) && a.len() == 1), Some(true), "{found}");
    // Her canvas proves nothing about who owns what's on it: no sink or link to a product there.
    api.as_ada(Method::PUT, &format!("/v1/workspace/projects/{mine}/resources/bucket/someone-elses"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (s, e) = api.as_ada(Method::POST, &at(&mine, "/audit/sinks"), Some(json!({ "url": "bucket:someone-elses" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    // A roll-access token she made acts as her (the evaluator puts her session beside its grant):
    // a rule naming someone else's project still doesn't reach it.
    let everything = roll_auth::scope::Rule {
        product: "secrets".into(),
        resources: roll_auth::scope::Resources::All,
        environments: None,
        paths: None,
        unprotected: false,
        keys: None,
        hours: None,
        quota: None,
        within: None,
        actions: BTreeMap::from([(roll_auth::scope::Action::Read, roll_auth::scope::Effect::Allow)]),
    };
    let grant = roll_auth::Grant { ask_otherwise: false, consented: false, user: Some("usr_ada".into()), id: "tok_ada".into(), name: "ada".into(), kind: roll_auth::GrantKind::Token, scope: Arc::new(roll_auth::scope::Scope(vec![everything])) };
    for (project, want) in [(&mine, StatusCode::OK), (&api.project, StatusCode::NOT_FOUND)] {
        let mut req = Request::builder().uri(at(project, "/environments")).body(Body::empty()).unwrap();
        req.extensions_mut().insert(grant.clone());
        req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_ada".into() });
        assert_eq!(api.router.clone().oneshot(req).await.unwrap().status(), want, "{project}");
    }
    // An admin's own token reaches what its rules say, as the admin's session does.
    let (root, _) = api.gate.grant("root's", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read]), Some("usr_root"));
    assert_eq!(api.req(Method::GET, &at(&api.project, "/environments"), None, Some(&root)).await.0, StatusCode::OK);
    // An admin's project is a whole canvas, though made through a session.
    let (_, theirs) = api.signed_in("root", true, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "root-shop" }))).await;
    let theirs = theirs["id"].as_str().unwrap().to_string();
    api.signed_in("root", true, Method::PUT, &format!("/v1/workspace/projects/{theirs}/resources/bucket/archive"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (s, e) = api.signed_in("root", true, Method::POST, &at(&theirs, "/audit/sinks"), Some(json!({ "url": "bucket:archive" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    // A sync she made pushes as her, only while her account can sign in.
    api.as_ada(Method::PUT, &at(&mine, "/environments/staging/secrets/PLATFORM_TOKEN"), Some(json!({ "value": "tok_1" }))).await;
    let (s, e) = api.as_ada(Method::POST, &at(&mine, "/syncs"), Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    api.as_ada(Method::PUT, &at(&mine, "/environments/staging/secrets/A"), Some(json!({ "value": "1" }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1);
    *api.people.disabled.lock().unwrap() = true;
    api.as_ada(Method::PUT, &at(&mine, "/environments/staging/secrets/A"), Some(json!({ "value": "2" }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1, "nothing pushed once she can't sign in");
    // A sync made with her own token stops the same way (roll-access has no grant for it any more).
    *api.people.disabled.lock().unwrap() = false;
    let token = api.gate.issue("ada's", roll_secrets::access::rule(&mine, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal, roll_secrets::Action::Admin]), Some("usr_ada"));
    let (s, e) = api.req(Method::POST, &at(&mine, "/syncs"), Some(json!({ "environment": "development", "kind": "fake", "target": { "name": "y", "token_key": "PLATFORM_TOKEN" } })), Some(&token)).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    api.as_ada(Method::PUT, &at(&mine, "/environments/development/secrets/PLATFORM_TOKEN"), Some(json!({ "value": "tok_2" }))).await;
    api.secrets.sweep().unwrap();
    let pushed = api.sync.pushes.lock().unwrap().len();
    *api.people.disabled.lock().unwrap() = true;
    api.as_ada(Method::PUT, &at(&mine, "/environments/development/secrets/B"), Some(json!({ "value": "2" }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushed, "a token-made sync stops too once she can't sign in");
}

/// docs/secrets.md, "Rotating a project's data key": a new data key seals from then on, the sweeper
/// re-encrypts what the older one sealed (values, their history, a CA's private key) and then
/// destroys it, audited; a purged value's old ciphertext opens with nothing the store holds after.
#[tokio::test]
async fn a_rotated_data_key_re_encrypts_everything_then_the_older_one_is_destroyed() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "fake-old").await;
    api.set("production", "STRIPE_KEY", "fake-new").await;
    api.secrets.set_public_api("https://roll.example".into());
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    // Renewed with a new key: the older key is sealed beside it while its root lasts.
    let renewed = api.ok(Method::POST, &format!("/cas/{}/renew", ca["id"].as_str().unwrap()), Some(json!({ "rekey": true }))).await;
    let p = api.project.clone();
    let (id, old): (String, Vec<u8>) = api.db.read(move |c| c.query_row("SELECT secret_id, value FROM versions WHERE project_id = ? AND key = 'STRIPE_KEY' AND version = 1", [p.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))).unwrap();
    assert_eq!(api.ok(Method::GET, "/kms", None).await["data_key"], json!({ "current": 0, "older": [], "rotated_at": null, "left": 0, "unreadable": 0 }));

    let r = api.ok(Method::POST, "/kms/rotate-data-key", None).await;
    assert_eq!((&r["data_key"]["current"], &r["data_key"]["older"]), (&json!(1), &json!([0])), "{r}");
    // Both versions, the current value and the CA's two keys.
    assert_eq!(r["data_key"]["left"], 5, "{r}");
    let (s, e) = api.call(Method::POST, "/kms/rotate-data-key", None).await;
    assert_eq!((s, &e["code"]), (StatusCode::CONFLICT, &json!("rekeying")), "{e}");
    assert_eq!(api.secrets.health().unwrap()["rekeying"], 1);
    // Everything reads before the sweep, and what's written now is sealed by the new key.
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "fake-new");
    api.set("production", "OTHER", "fake-other").await;
    assert_eq!(api.ok(Method::GET, "/kms", None).await["data_key"]["left"], 5);

    api.secrets.set_rekey_grace_ms(0);
    api.secrets.sweep().unwrap();
    let k = api.ok(Method::GET, "/kms", None).await;
    assert_eq!((&k["data_key"]["current"], &k["data_key"]["older"], &k["data_key"]["left"]), (&json!(1), &json!([]), &json!(0)), "{k}");
    assert_eq!(api.secrets.health().unwrap()["rekeying"], 0);
    let v = api.values("production", "/").await;
    assert_eq!((&v["values"]["STRIPE_KEY"], &v["values"]["OTHER"]), (&json!("fake-new"), &json!("fake-other")));
    assert_eq!(api.ok(Method::GET, "/environments/production/secrets/STRIPE_KEY/versions/1/value", None).await["value"], "fake-old");
    let link = json!({ "kind": "pki", "ref": ca["id"], "field": "certificate", "mode": "dynamic", "options": { "names": ["api.svc.internal"], "ttl_minutes": 60 } });
    api.ok(Method::PUT, "/environments/production/secrets/TLS_CERT", Some(json!({ "link": link }))).await;
    let cert = api.values("production", "/").await["values"]["TLS_CERT"].clone();
    assert!(cert.as_str().is_some_and(|c| c.starts_with("-----BEGIN CERTIFICATE-----")), "the CA's keys re-encrypted: {cert}");
    // The older key still signs its leaves' CRL and answers OCSP about them.
    let ca_id = ca["id"].as_str().unwrap();
    for g in [None, Some(2)] {
        assert!(api.secrets.crl(ca_id, g).is_ok(), "key {g:?}'s CRL");
    }
    {
        use der::{Decode, Encode};
        let (_, pem) = x509_parser::pem::parse_x509_pem(renewed["previous"][0]["certificate"].as_str().unwrap().as_bytes()).unwrap();
        let first = x509_cert::Certificate::from_der(&pem.contents).unwrap();
        let sha1 = |b: &[u8]| der::asn1::OctetString::new(roll_crypto::ring::digest::digest(&roll_crypto::ring::digest::SHA1_FOR_LEGACY_USE_ONLY, b).as_ref().to_vec()).unwrap();
        let ask = x509_ocsp::Request {
            req_cert: x509_ocsp::CertId {
                hash_algorithm: x509_cert::spki::AlgorithmIdentifierOwned { oid: der::oid::ObjectIdentifier::new_unwrap("1.3.14.3.2.26"), parameters: None },
                issuer_name_hash: sha1(&first.tbs_certificate.subject.to_der().unwrap()),
                issuer_key_hash: sha1(first.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes()),
                serial_number: x509_cert::serial_number::SerialNumber::new(&[1, 2, 3]).unwrap(),
            },
            single_request_extensions: None,
        };
        let request = x509_ocsp::OcspRequest { tbs_request: x509_ocsp::TbsRequest { version: Default::default(), requestor_name: None, request_list: vec![ask], request_extensions: None }, optional_signature: None };
        let (answer, _) = api.secrets.ocsp(ca_id, &request.to_der().unwrap()).unwrap();
        let answer = x509_ocsp::OcspResponse::from_der(&answer).unwrap();
        let basic = x509_ocsp::BasicOcspResponse::from_der(answer.response_bytes.expect("answered").response.as_bytes()).unwrap();
        let public = first.tbs_certificate.subject_public_key_info.subject_public_key.raw_bytes();
        roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::ECDSA_P256_SHA256_ASN1, public).verify(&basic.tbs_response_data.to_der().unwrap(), basic.signature.raw_bytes()).expect("signed by the older key");
    }
    let audit = api.ok(Method::GET, "/audit?action=project.data_key", None).await;
    let said: Vec<&str> = audit.as_array().unwrap().iter().map(|a| a["summary"].as_str().unwrap()).collect();
    assert!(said.len() == 2 && said.iter().any(|s| s.starts_with("destroyed data key 0")), "{said:?}");
    assert_eq!(api.ok(Method::GET, "/audit/verify", None).await["ok"], true);

    // After a leak, the old value is purged: what it was sealed as opens with no key the project holds.
    api.ok(Method::POST, "/environments/production/secrets/STRIPE_KEY/purge", None).await;
    let p = api.project.clone();
    let sealed: String = api.db.read(move |c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    assert!(sealed.starts_with("v2:"), "{sealed}");
    let (ring, _) = Keyring::new(&"k".repeat(32), None).unwrap().open_dek(&api.project, &sealed).unwrap();
    assert_eq!((ring.current_id(), ring.old_ids()), (1, vec![]));
    assert!(ring.open(&roll_secrets::crypto::value_aad(&api.project, &id, 1), &old).is_err());
}

/// A project whose re-encryption gets nowhere (a row that opens with no key it holds) waits before
/// its next turn and says why, in its answer and in health, while another project's rotation
/// finishes (the 76th review, 2.2).
#[tokio::test]
async fn a_stuck_re_encryption_waits_its_turn_and_another_project_finishes() {
    let api = Api::new().await;
    let at = |p: &str, rest: &str| format!("/v1/secrets/projects/{p}{rest}");
    api.set("production", "STRIPE_KEY", "fake-a").await;
    api.ok(Method::POST, "/kms/rotate-data-key", None).await;
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE secrets SET value = ? WHERE project_id = ? AND key = 'STRIPE_KEY'", code_sql::params![vec![0u8; 40], p])).unwrap();
    let (_, other) = api.signed_in("root", true, Method::POST, "/v1/workspace/projects", Some(json!({ "name": "other-shop" }))).await;
    let other = other["id"].as_str().unwrap().to_string();
    api.signed_in("root", true, Method::PUT, &at(&other, "/environments/production/secrets/K"), Some(json!({ "value": "fake-b" }))).await;
    let (s, e) = api.signed_in("root", true, Method::POST, &at(&other, "/kms/rotate-data-key"), None).await;
    assert!(s.is_success(), "{e}");

    api.secrets.set_rekey_grace_ms(0);
    api.secrets.rekey_data_keys();
    let (_, theirs) = api.signed_in("root", true, Method::GET, &at(&other, "/kms"), None).await;
    assert_eq!(theirs["data_key"]["older"], json!([]), "{theirs}");
    let ours = api.ok(Method::GET, "/kms", None).await["data_key"].clone();
    assert!(ours["older"] == json!([0]) && ours["stuck"]["why"].as_str().is_some_and(|w| w.starts_with("1 sealed row opens with no key")), "{ours}");
    assert_eq!(api.secrets.health().unwrap()["rekey_stuck"][0]["project"], api.project.as_str());
    // Its next turn waits out the backoff.
    api.secrets.rekey_data_keys();
    let p = api.project.clone();
    let failures: i64 = api.db.read(move |c| c.query_row("SELECT rekey_failures FROM projects WHERE project_id = ?", [p.as_str()], |r| r.get(0))).unwrap();
    assert_eq!(failures, 1);
}

#[tokio::test]
async fn a_customer_managed_key_wraps_the_data_key_and_revoking_it_locks_roll_out() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live_123").await;
    let key = "arn:aws:kms:eu-west-1:123456789012:key/k1";
    // KMS not answering the probe proves nothing about the key's policy: 503, and nothing bound.
    *api.kms.probe_down.lock().unwrap() = true;
    let (s, e) = api.call(Method::PUT, "/kms", Some(json!({ "key": key }))).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{e}");
    *api.kms.probe_down.lock().unwrap() = false;
    // A key whose policy would wrap any project's data key (another customer's, say) is refused.
    let (s, e) = api.call(Method::PUT, "/kms", Some(json!({ "key": key }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains("doesn't pin the project"), "{e}");
    *api.kms.pinned.lock().unwrap() = Some(api.project.clone());
    let set = api.ok(Method::PUT, "/kms", Some(json!({ "key": key }))).await;
    assert_eq!(set["key"], key);
    assert_eq!(api.ok(Method::GET, "/kms", None).await["key"], key);
    let stored: String = api.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [api.project.as_str()], |r| r.get(0))).unwrap();
    assert!(stored.starts_with("kms:v1:"), "{stored}");
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "sk_live_123", "the values didn't change");
    // roll secrets' own link kinds open the key through the customer's too (a CA's, here).
    api.secrets.set_public_api("https://roll.example".into());
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let link = json!({ "kind": "pki", "ref": ca["id"], "field": "certificate", "mode": "dynamic", "options": { "names": ["api.svc.internal"], "ttl_minutes": 60 } });
    api.ok(Method::PUT, "/environments/production/secrets/TLS_CERT", Some(json!({ "link": link }))).await;
    let cert = api.values("production", "/").await["values"]["TLS_CERT"].clone();
    assert!(cert.as_str().is_some_and(|c| c.starts_with("-----BEGIN CERTIFICATE-----")), "{cert}");
    let node = |keyring: Keyring| {
        let opts = Options { keyring: Ok(keyring), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: Some(api.kms.clone()), sts: None, outside: None, directory: None, github: None, clouds: None, workloads: None, gateways: None };
        Arc::new(Secrets::new(api.db.clone(), api.ws.clone(), opts).unwrap())
    };
    // The deployment key rotates: health counts the wrapped project as not resealed until the
    // sweeper reseals it inside its wrap (the previous key can't be dropped before).
    let rotated = node(Keyring::new(&"n".repeat(32), Some(&"k".repeat(32))).unwrap());
    assert_eq!(rotated.health().unwrap()["resealed"], json!(0));
    rotated.sweep().unwrap();
    assert_eq!(rotated.health().unwrap()["resealed"], "all");
    let fresh = node(Keyring::new(&"n".repeat(32), None).unwrap());
    let values = |s: Arc<Secrets>| {
        let req = Request::get(format!("/v1/secrets/projects/{}/environments/production/values", api.project)).body(Body::empty()).unwrap();
        async move {
            let res = roll_secrets::router(s).oneshot(req).await.unwrap();
            (res.status(), String::from_utf8(res.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
        }
    };
    assert!(values(fresh.clone()).await.1.contains("sk_live_123"), "opens with the new deployment key alone");
    // The customer revokes it: a node without the key in memory is refused (423, not an outage).
    *api.kms.revoked.lock().unwrap() = true;
    let (status, body) = values(node(Keyring::new(&"n".repeat(32), None).unwrap())).await;
    assert_eq!(status, StatusCode::LOCKED);
    assert!(body.contains("kms_denied") && !body.contains("sk_live"), "{body}");
    // Nor can the wrapping be changed then, even by a node that has the key in memory.
    assert_eq!(roll_secrets::router(fresh).oneshot(Request::delete(format!("/v1/secrets/projects/{}/kms", api.project)).body(Body::empty()).unwrap()).await.unwrap().status(), StatusCode::LOCKED);
    // Back with roll alone: no KMS needed any more.
    *api.kms.revoked.lock().unwrap() = false;
    let opts = Options { keyring: Ok(Keyring::new(&"n".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: Some(api.kms.clone()), sts: None, outside: None, directory: None, github: None, clouds: None, workloads: None, gateways: None };
    let after = Arc::new(Secrets::new(api.db.clone(), api.ws.clone(), opts).unwrap());
    assert!(roll_secrets::router(after.clone()).oneshot(Request::delete(format!("/v1/secrets/projects/{}/kms", api.project)).body(Body::empty()).unwrap()).await.unwrap().status().is_success());
    *api.kms.revoked.lock().unwrap() = true;
    assert!(values(after).await.1.contains("sk_live_123"));
}

#[tokio::test]
async fn an_aws_role_gives_each_lease_a_short_lived_session() {
    let api = Api::new().await;
    let role = json!({ "name": "deploy", "role_arn": "arn:aws:iam::123456789012:role/roll" });
    // A probe STS fails to answer (throttled) proves nothing: nothing is registered.
    *api.sts.throttled.lock().unwrap() = true;
    let (s, e) = api.call(Method::POST, "/aws-roles", Some(role.clone())).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains("couldn't check"), "{e}");
    *api.sts.throttled.lock().unwrap() = false;
    // A role whose trust policy takes any ExternalId (another customer's that trusts roll, say)
    // is refused: it must pin this project's.
    let (s, e) = api.call(Method::POST, "/aws-roles", Some(role.clone())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    assert!(e["error"].as_str().unwrap().contains(&format!("sts:ExternalId = roll-secrets:{}", api.project)), "{e}");
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    let made = api.ok(Method::POST, "/aws-roles", Some(role)).await;
    let id = made["id"].as_str().unwrap().to_string();
    // Its three keys share one session per resolve; each resolve gets a session of its own.
    for (key, field) in [("AWS_ACCESS_KEY_ID", "access_key_id"), ("AWS_SECRET_ACCESS_KEY", "secret_access_key"), ("AWS_SESSION_TOKEN", "session_token")] {
        api.ok(Method::PUT, &format!("/environments/production/secrets/{key}"), Some(json!({ "link": { "kind": "aws", "ref": id, "field": field, "mode": "dynamic", "options": { "ttl_minutes": 15 } } }))).await;
    }
    let before = *api.sts.sessions.lock().unwrap();
    let a = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web" }))).await;
    let b = api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert_eq!(*api.sts.sessions.lock().unwrap() - before, 2, "one session per resolve, for all three keys");
    let n = a["values"]["AWS_ACCESS_KEY_ID"].as_str().unwrap().trim_start_matches("ASIA").to_string();
    assert_eq!((a["values"]["AWS_SECRET_ACCESS_KEY"].as_str(), a["values"]["AWS_SESSION_TOKEN"].as_str()), (Some(format!("secret-{n}").as_str()), Some(format!("token-{n}").as_str())));
    assert_ne!(a["values"]["AWS_SESSION_TOKEN"], b["values"]["AWS_SESSION_TOKEN"]);
    assert_eq!(a["dynamic"].as_array().map(Vec::len), Some(3));
    // An AWS session can't be extended: resolve again for a new one.
    let lease = a["leases"][0].as_str().unwrap();
    let (s, _) = api.call(Method::POST, &format!("/leases/{lease}/renew"), None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    // A role keys still link to stays.
    assert_eq!(api.call(Method::DELETE, &format!("/aws-roles/{id}"), None).await.0, StatusCode::CONFLICT);

    // A role that trusts roll's issuer instead: no AWS credential of roll's, the same decoy check
    // (its trust must pin this project's subject), and sessions through AssumeRoleWithWebIdentity.
    let oidc = json!({ "name": "deploy-oidc", "role_arn": "arn:aws:iam::123456789012:role/roll-oidc", "trust": "oidc" });
    let (s, e) = api.call(Method::POST, "/aws-roles", Some(oidc.clone())).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().unwrap().contains(&format!("sub = roll-secrets:{}", api.project)), "{e}");
    *api.sts.web_pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    let made = api.ok(Method::POST, "/aws-roles", Some(oidc)).await;
    assert_eq!(made["trust"], "oidc");
    api.ok(Method::PUT, "/environments/staging/secrets/AWS_SESSION_TOKEN", Some(json!({ "link": { "kind": "aws", "ref": made["id"], "field": "session_token", "mode": "dynamic" } }))).await;
    let before = *api.sts.sessions.lock().unwrap();
    let v = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert!(v["values"]["AWS_SESSION_TOKEN"].as_str().unwrap().starts_with("token-") && *api.sts.sessions.lock().unwrap() == before + 1, "{v}");
    // Edited in place: a new ARN is proved as a new role is, and nothing changes when it isn't.
    let role_path = format!("/aws-roles/{}", made["id"].as_str().unwrap());
    let (s, _) = api.call(Method::PATCH, &role_path, Some(json!({ "role_arn": "arn:aws:iam::123456789012:role/gone" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "an ARN roll can't assume");
    let renamed = api.ok(Method::PATCH, &role_path, Some(json!({ "name": "deploy-web" }))).await;
    assert_eq!((renamed["name"].as_str(), renamed["role_arn"].as_str()), (Some("deploy-web"), Some("arn:aws:iam::123456789012:role/roll-oidc")));
}

#[tokio::test]
async fn an_iam_users_access_keys_take_turns() {
    let api = Api::new().await;
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    let role = api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "keys", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    let (s, _) = api.call(Method::POST, "/aws-users", Some(json!({ "name": "ci", "role": role["id"], "user": "nobody" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "a user the role can't see is refused");
    let user = api.ok(Method::POST, "/aws-users", Some(json!({ "name": "ci", "role": role["id"], "user": "legacy-ci" }))).await;
    // Its rotation moves to another ExternalId role, proved by listing its keys there; a role that
    // trusts roll's issuer can't take IAM users, and one that has them can't switch to it.
    let other = api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "keys-2", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    let moved = api.ok(Method::PATCH, &format!("/aws-users/{}", user["id"].as_str().unwrap()), Some(json!({ "role": other["id"] }))).await;
    assert_eq!(moved["role"], other["id"]);
    let (s, _) = api.call(Method::PATCH, &format!("/aws-roles/{}", other["id"].as_str().unwrap()), Some(json!({ "trust": "oidc" }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "its IAM user needs ExternalId trust");
    api.ok(Method::PATCH, &format!("/aws-users/{}", user["id"].as_str().unwrap()), Some(json!({ "role": role["id"] }))).await;
    let link = |field: &str| json!({ "kind": "aws_iam_user", "ref": user["id"], "field": field, "mode": "managed" });
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") }, { "op": "set", "key": "AWS_SECRET_ACCESS_KEY", "link": link("secret_access_key") }] }))).await;
    let key = || async { api.values("production", "/").await["values"]["AWS_ACCESS_KEY_ID"].as_str().unwrap().to_string() };
    let keys = || api.sts.keys.lock().unwrap().0.clone();
    assert_eq!(key().await, "AKIA1");
    // A rotation makes the second key; the first works through its grace.
    api.ok(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate", None).await;
    assert_eq!((key().await, keys()), ("AKIA2".to_string(), vec!["AKIA1".to_string(), "AKIA2".to_string()]));
    // Both slots are taken: another rotation is refused, and nothing is deleted to make room.
    let (s, e) = api.call(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate", None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!((key().await, keys().len()), ("AKIA2".to_string(), 2));
    // The grace ends: the old key goes, and the slot is free again.
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE leases SET expires_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!(keys(), ["AKIA2"]);
    api.ok(Method::POST, "/environments/production/secrets/AWS_ACCESS_KEY_ID/rotate", None).await;
    assert_eq!(key().await, "AKIA3");
    // Another folder linking the same user shares this key rather than taking the free slot
    // (which would leave neither able to rotate), and another environment is refused.
    let slots = keys().len();
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "path": "/services/b", "ops": [{ "op": "set", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") }] }))).await;
    assert_eq!((api.values("production", "/services/b").await["values"]["AWS_ACCESS_KEY_ID"].as_str(), keys().len()), (Some("AKIA3"), slots));
    let (s, e) = api.call(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") }] }))).await;
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("one environment per resource"), "{s} {e}");
    // What's in use stays.
    assert_eq!(api.call(Method::DELETE, &format!("/aws-roles/{}", role["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT);
    assert_eq!(api.call(Method::DELETE, &format!("/aws-users/{}", user["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT);
}

/// docs/secrets.md, "AWS": a role given a new ARN is the role registered again, so it acts at the
/// rights of whoever re-pointed it (an IAM user's rotation asks the role's maker too, not only the
/// user's), and the audit row names both makers. While keys roll made through a role or IAM user
/// are linked or wait to be deleted, neither moves to another AWS account: their deletes would go
/// to an account that doesn't have them and count as done.
#[tokio::test]
async fn re_pointing_an_aws_role_makes_its_maker_and_keeps_its_account_while_keys_live() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "cat", "admin", None).await;
    api.join(&team, "bob", "admin", None).await;
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{team}"));
    let ok = |s: StatusCode, v: &Value| assert!(s.is_success(), "{s} {v}");
    let (s, role) = api.signed_in("cat", false, Method::POST, &at("/aws-roles"), Some(json!({ "name": "keys", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    ok(s, &role);
    let (s, there) = api.signed_in("cat", false, Method::POST, &at("/aws-roles"), Some(json!({ "name": "keys-b", "role_arn": "arn:aws:iam::210987654321:role/roll" }))).await;
    ok(s, &there);
    let (s, user) = api.signed_in("cat", false, Method::POST, &at("/aws-users"), Some(json!({ "name": "ci", "role": role["id"], "user": "legacy-ci" }))).await;
    ok(s, &user);
    let link = |field: &str| json!({ "kind": "aws_iam_user", "ref": user["id"], "field": field, "mode": "managed" });
    let (s, e) = api.as_ada(Method::POST, &at("/environments/development/changes"), Some(json!({ "ops": [{ "op": "set", "key": "AWS_ACCESS_KEY_ID", "link": link("access_key_id") }, { "op": "set", "key": "AWS_SECRET_ACCESS_KEY", "link": link("secret_access_key") }] }))).await;
    ok(s, &e);
    let role_at = at(&format!("/aws-roles/{}", role["id"].as_str().unwrap()));

    // A key is linked: neither the role nor the user moves to another account.
    let (s, e) = api.signed_in("bob", false, Method::PATCH, &role_at, Some(json!({ "role_arn": "arn:aws:iam::210987654321:role/roll" }))).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("IAM user ci's keys"), "{s} {e}");
    let (s, e) = api.signed_in("bob", false, Method::PATCH, &at(&format!("/aws-users/{}", user["id"].as_str().unwrap())), Some(json!({ "role": there["id"] }))).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("210987654321"), "{s} {e}");

    // Within the account it moves, and Bob, who re-pointed it, is its maker now.
    let (s, moved) = api.signed_in("bob", false, Method::PATCH, &role_at, Some(json!({ "role_arn": "arn:aws:iam::123456789012:role/roll-2" }))).await;
    assert!(s.is_success() && moved["created_by"] == "usr_bob", "{s} {moved}");
    let (_, audit) = api.as_ada(Method::GET, &at("/audit?action=aws_role.update"), None).await;
    assert!(audit.to_string().contains("its maker moved from usr_cat to usr_bob"), "{audit}");
    let (s, e) = api.as_ada(Method::POST, &at("/environments/development/secrets/AWS_ACCESS_KEY_ID/rotate"), None).await;
    ok(s, &e);

    // Bob leaves: the user's keys stop rotating (its own maker, Cat, still may), as Bob's role.
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    let (s, e) = api.as_ada(Method::POST, &at("/environments/development/secrets/AWS_ACCESS_KEY_ID/rotate"), None).await;
    assert!(!s.is_success() && e.to_string().contains("usr_bob") && e.to_string().contains("may no longer manage"), "{s} {e}");
}

/// A Cognito app client's secrets take turns as an IAM user's keys do, through the project's AWS
/// role (no credential stored), each session narrowed to the three client secret actions on the
/// one pool: a scheduled rotation adds the second secret and deletes the old one after the grace
/// period. With both slots full a leak's rotation deletes the leaked secret first (the client's
/// original stays); the original is deleted only with the maker's `retire_original`, once roll's
/// has been in use for its grace period.
#[tokio::test]
async fn a_cognito_app_clients_secrets_rotate_through_the_projects_aws_role() {
    let api = Api::new().await;
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    let role = api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "cognito", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    let target = json!({ "region": "eu-west-1", "user_pool_id": "eu-west-1_RollFake1", "client_id": "rollfakeclient1", "aws_role": role["id"] });
    let add = |credential: Option<&str>| {
        let mut b = json!({ "name": "web", "vendor": "cognito", "target": target });
        if let Some(c) = credential {
            b["credential"] = json!(c);
        }
        api.call(Method::POST, "/saas", Some(b))
    };
    assert_eq!(add(Some("fake-stored-key")).await.0, StatusCode::BAD_REQUEST, "no credential: the role signs in");
    let (status, r) = add(None).await;
    assert_eq!(status, StatusCode::CREATED, "{r}");
    let id = r["id"].as_str().unwrap().to_string();
    // Every session is the rotator's own, and can only touch the pool's client secrets.
    let policy = json!({ "Version": "2012-10-17", "Statement": [{ "Effect": "Allow", "Action": ["cognito-idp:ListUserPoolClientSecrets", "cognito-idp:AddUserPoolClientSecret", "cognito-idp:DeleteUserPoolClientSecret"], "Resource": "arn:aws:cognito-idp:eu-west-1:123456789012:userpool/eu-west-1_RollFake1" }] });
    let last = || {
        let (name, p) = api.sts.last.lock().unwrap().clone().unwrap();
        (name, serde_json::from_str::<Value>(&p.unwrap()).unwrap())
    };
    assert_eq!(last(), (format!("roll-cognito-{id}"), policy.clone()));

    let link = |field: &str| json!({ "kind": "saas", "ref": id, "field": field, "mode": "managed", "options": { "rotate_days": 30 } });
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "COGNITO_CLIENT_SECRET", "link": link("secret") }, { "op": "set", "key": "COGNITO_CLIENT_ID", "link": link("id") }] }))).await;
    let values = || async {
        let v = api.values("production", "/").await;
        (v["values"]["COGNITO_CLIENT_SECRET"].as_str().unwrap().to_string(), v["values"]["COGNITO_CLIENT_ID"].as_str().unwrap().to_string())
    };
    let secrets = || api.sent.10.cognito.lock().unwrap().secrets.clone();
    assert_eq!(values().await, ("fake-cognito-secret-1".to_string(), "rollfakeclient1".to_string()));
    assert_eq!(secrets(), ["rollfakeclient1--0", "rollfakeclient1--1"]);
    // Both slots are taken: a rotation is refused, and nothing is deleted to make room unless the
    // maker opts in; even then, not before roll's secret has been in use for its grace period.
    let rotate = || api.call(Method::POST, "/environments/production/secrets/COGNITO_CLIENT_SECRET/rotate", None);
    let (status, refused) = rotate().await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(refused.to_string().contains("--retire-original"), "{refused}");
    // A leak's rotation makes room by deleting the leaked secret (roll's, ending at once anyway),
    // even without the opt-in: the client's original is untouched.
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    assert_eq!(leak_in_code(&api, "fake-cognito-secret-1").await, [("COGNITO_CLIENT_SECRET".to_string(), false)]);
    assert_eq!(values().await.0, "fake-cognito-secret-2");
    assert_eq!(secrets(), ["rollfakeclient1--0", "rollfakeclient1--2"]);
    let r = api.ok(Method::PATCH, &format!("/saas/{id}"), Some(json!({ "retire_original": true }))).await;
    assert_eq!(r["retire_original"], true);
    assert_eq!(rotate().await.0, StatusCode::CONFLICT);
    assert_eq!(secrets(), ["rollfakeclient1--0", "rollfakeclient1--2"]);
    // Once it's due, the rotation deletes the client's original and adds a new secret.
    let p = api.project.clone();
    api.db
        .write(move |c| {
            let state: String = c.query_row("SELECT link_state FROM secrets WHERE project_id = ? AND key = 'COGNITO_CLIENT_SECRET'", [p.as_str()], |r| r.get(0))?;
            let mut state: Value = serde_json::from_str(&state).unwrap();
            state["issued_at"] = json!(0);
            c.execute("UPDATE secrets SET link_state = ? WHERE project_id = ? AND key = 'COGNITO_CLIENT_SECRET'", [state.to_string().as_str(), p.as_str()])
        })
        .unwrap();
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!(values().await.0, "fake-cognito-secret-3");
    assert_eq!(secrets(), ["rollfakeclient1--2", "rollfakeclient1--3"], "the original is gone; roll's previous works through its grace");
    assert!(api.ok(Method::GET, "/audit", None).await.to_string().contains("deleted client secret rollfakeclient1--0"));
    end_grace(&api).await;
    assert_eq!(secrets(), ["rollfakeclient1--3"]);
    assert_eq!(last(), (format!("roll-cognito-{id}"), policy));
    assert!(!api.ok(Method::GET, "/audit", None).await.to_string().contains("fake-cognito-secret"), "never a value");
    assert_eq!(api.call(Method::DELETE, &format!("/aws-roles/{}", role["id"].as_str().unwrap()), None).await.0, StatusCode::CONFLICT, "the role is in use");
}

#[tokio::test]
async fn a_workload_logs_in_with_its_oidc_token_for_a_short_lived_scoped_token() {
    let api = Api::new().await;
    api.set("staging", "API_KEY", "staging-key").await;
    api.set("production", "API_KEY", "prod-key").await;
    let issuer = Issuer::new();
    *api.sent.1.lock().unwrap() = Some(issuer.jwks());
    let identity = |subject: &str| json!({ "name": "deploy", "issuer": ISSUER, "audience": "roll", "subject": subject, "claims": { "ref": "refs/heads/*" }, "environments": ["staging"], "actions": ["read", "reveal"], "ttl_minutes": 10 });
    // GitHub signs for every repo: an identity of its names one.
    let (s, _) = api.call(Method::POST, "/identities", Some(identity("repo:*"))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    // Google's ID tokens carry the scheme-less `accounts.google.com`: Google's still, refused alike.
    let google = |subject: &str| json!({ "name": "google", "issuer": "accounts.google.com", "audience": "roll", "subject": subject, "environments": ["staging"], "actions": ["read", "reveal"], "jwks": issuer.jwks().to_string() });
    let (s, e) = api.call(Method::POST, "/identities", Some(google("1*"))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("signs for everyone"), "{e}");
    // One saved that way before the rule knew the spelling never logs in, and health lists it.
    let g = api.ok(Method::POST, "/identities", Some(google("112233445566778899000"))).await;
    let gid = g["id"].as_str().unwrap().to_string();
    api.db.write(|c| c.execute("UPDATE identities SET subject = '*' WHERE id = ?", [gid.as_str()])).unwrap();
    let token = issuer.sign(json!({ "iss": "accounts.google.com", "aud": "roll", "sub": "998877665544332211000", "exp": now + 300, "iat": now }));
    let (s, e) = api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": gid, "token": token }))).await;
    assert!(s == StatusCode::FORBIDDEN && e.to_string().contains("too broad for a shared issuer") && !e.to_string().contains("998877665544332211000"), "{e}");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "identity_refused" && f["key"] == gid.as_str()), "{health}");
    api.ok(Method::DELETE, &format!("/identities/{gid}"), None).await;

    let i = api.ok(Method::POST, "/identities", Some(identity("repo:acme/web:*"))).await;
    let id = i["id"].as_str().unwrap().to_string();
    // It trusts acme/web by name only (no repository_owner_id): a warning naming the claim, not a refusal.
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "identity_by_name" && f["key"] == id.as_str() && f["level"] == "warning" && f["detail"].as_str().unwrap().contains("repository_owner_id")), "{health}");
    // And it takes any branch of it (its ref rule is a wildcard too): a warning naming what to pin.
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "identity_any_ref" && f["key"] == id.as_str() && f["level"] == "warning" && f["detail"].as_str().unwrap().contains("job_workflow_ref")), "{health}");

    let claims = |sub: &str, git_ref: &str, exp: i64| json!({ "iss": ISSUER, "aud": "roll", "sub": sub, "ref": git_ref, "exp": exp, "iat": now, "event_name": "push", "run_id": 4242 });
    let login = |token: String| api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": id, "token": token })));
    let (s, l) = login(issuer.sign(claims("repo:acme/web:ref:refs/heads/main", "refs/heads/main", now + 300))).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let token = l["token"].as_str().unwrap().to_string();
    // At most ten minutes from when it was issued (bounded by the answer's time, not `now`: a
    // loaded machine can take more than a second to log in).
    let answered = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64;
    assert!(token.starts_with("rlt_") && l["expires_at"].as_i64().unwrap() <= answered + 600_000, "{l}");
    let (s, v) = api.req(Method::GET, "/environments/staging/values", None, Some(&token)).await;
    assert_eq!((s, v["values"]["API_KEY"].as_str()), (StatusCode::OK, Some("staging-key")));
    let (s, _) = api.req(Method::GET, "/environments/production/values", None, Some(&token)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only the identity's environments");

    // Another repo, another claim, an old token and a forged one log in as nobody.
    for (bad, want) in [
        (issuer.sign(claims("repo:acme/website:ref:refs/heads/main", "refs/heads/main", now + 300)), StatusCode::FORBIDDEN),
        (issuer.sign(claims("repo:acme/web:pull_request", "refs/pull/1/merge", now + 300)), StatusCode::FORBIDDEN),
        (issuer.sign(claims("repo:acme/web:ref:refs/heads/main", "refs/heads/main", now - 600)), StatusCode::UNAUTHORIZED),
        (Issuer::new().sign(claims("repo:acme/web:ref:refs/heads/main", "refs/heads/main", now + 300)), StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(login(bad).await.0, want);
    }
    // A pull_request_target run (the base repo's workflow, started by a fork's pull request) has
    // the base branch's sub: taken only by an identity whose claims name event_name.
    let mut prt = claims("repo:acme/web:ref:refs/heads/main", "refs/heads/main", now + 300);
    prt["event_name"] = json!("pull_request_target");
    let (s, e) = login(issuer.sign(prt.clone())).await;
    assert!(s == StatusCode::FORBIDDEN && e.to_string().contains("pull_request_target") && e.to_string().contains("event_name"), "{e}");
    let audit = api.ok(Method::GET, &format!("/audit?actor=identity:{id}"), None).await;
    assert_eq!(audit.as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap()).collect::<Vec<_>>(), ["secrets.export", "identity.login"]);
    assert!(audit[1]["summary"].as_str().unwrap().ends_with("; run: event_name=push, run_id=4242"), "which run, never the token: {audit}");
    let listed = api.ok(Method::GET, "/identities", None).await;
    assert_eq!(listed[0]["last_subject"], "repo:acme/web:ref:refs/heads/main");

    // A cluster's own issuer isn't reachable: an identity pins its keys, and roll fetches nothing.
    *api.sent.1.lock().unwrap() = None;
    let cluster = Issuer::new();
    let k8s = "https://kubernetes.default.svc.cluster.local";
    let pods = |jwks: Value| json!({ "name": "pods", "issuer": k8s, "audience": "roll", "subject": "system:serviceaccount:shop:web", "environments": ["staging"], "actions": ["read", "reveal"], "jwks": jwks.to_string() });
    assert_eq!(api.call(Method::POST, "/identities", Some(pods(json!({ "keys": [] })))).await.0, StatusCode::BAD_REQUEST, "no usable key");
    let p = api.ok(Method::POST, "/identities", Some(pods(cluster.jwks()))).await;
    assert_eq!(p["pinned_keys"], 1);
    let pod = |signer: &Issuer| json!({ "identity": p["id"], "token": signer.sign(json!({ "iss": k8s, "aud": "roll", "sub": "system:serviceaccount:shop:web", "exp": now + 300, "iat": now })) });
    let (s, l) = api.call(Method::POST, "/v1/secrets/login", Some(pod(&cluster))).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(pod(&issuer))).await.0, StatusCode::UNAUTHORIZED, "only its own keys");
    // The cluster rotates its signing key: the identity's keys are replaced, its id kept.
    let rotated = Issuer::new();
    let (_, before) = api.call(Method::POST, "/v1/secrets/login", Some(pod(&cluster))).await;
    let k = api.ok(Method::PUT, &format!("/identities/{}/jwks", p["id"].as_str().unwrap()), Some(json!({ "jwks": rotated.jwks().to_string() }))).await;
    assert_eq!((k["id"].clone(), k["pinned_keys"].clone()), (p["id"].clone(), json!(1)));
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(pod(&rotated))).await.0, StatusCode::OK);
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(pod(&cluster))).await.0, StatusCode::UNAUTHORIZED, "the old key no longer");
    // What it gave out under the old key ends with it (a rotation is often for a leaked key).
    let (s, _) = api.req(Method::GET, "/environments/staging/values", None, before["token"].as_str()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Azure Pipelines: one issuer per organization, so an identity names one pipeline (or service
    // connection), and the token's audience is Azure's own.
    let ado = "https://vstoken.dev.azure.com/00000000-0000-0000-0000-00000000a0b1";
    let azure = Issuer::new();
    let pipeline = |subject: &str| json!({ "name": "pipeline", "issuer": ado, "audience": "api://AzureADTokenExchange", "subject": subject, "environments": ["staging"], "actions": ["read", "reveal"], "jwks": azure.jwks().to_string() });
    assert_eq!(api.call(Method::POST, "/identities", Some(pipeline("p://acme/shop/*"))).await.0, StatusCode::BAD_REQUEST, "every pipeline of the organization");
    let a = api.ok(Method::POST, "/identities", Some(pipeline("p://acme/shop/deploy"))).await;
    let run = |sub: &str| json!({ "identity": a["id"], "token": azure.sign(json!({ "iss": ado, "aud": "api://AzureADTokenExchange", "sub": sub, "exp": now + 300, "iat": now })) });
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(run("p://acme/shop/deploy"))).await.0, StatusCode::OK);
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(run("p://acme/shop/deploy-preview"))).await.0, StatusCode::FORBIDDEN);

    // Deleting the identity ends what it gave out.
    api.ok(Method::DELETE, &format!("/identities/{id}"), None).await;
    let (s, _) = api.req(Method::GET, "/environments/staging/values", None, Some(&token)).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // A nested claim: Keycloak puts a user's realm roles in an array under `realm_access`.
    api.set("staging", "API_KEY", "staging-key").await;
    // Keycloak puts a user's realm roles in an array under `realm_access`.
    let keycloak = Issuer::new();
    let realm = "https://sso.example.com/realms/acme";
    let identity = |claims: Value| json!({ "name": "keycloak-ci", "issuer": realm, "audience": "roll", "subject": "service-account-ci", "claims": claims, "environments": ["staging"], "actions": ["read", "reveal"], "jwks": keycloak.jwks().to_string() });
    assert_eq!(api.call(Method::POST, "/identities", Some(identity(json!({ "/realm_access//roles": "deployer" })))).await.0, StatusCode::BAD_REQUEST);
    let i = api.ok(Method::POST, "/identities", Some(identity(json!({ "/realm_access/roles": "deployer" })))).await;
    assert_eq!(i["claims"], json!({ "/realm_access/roles": "deployer" }));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let login = |roles: Value| {
        let token = keycloak.sign(json!({ "iss": realm, "aud": "roll", "sub": "service-account-ci", "realm_access": { "roles": roles }, "exp": now + 300, "iat": now }));
        api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": i["id"], "token": token })))
    };
    let (s, l) = login(json!(["offline_access", "deployer"])).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let (s, l) = login(json!(["offline_access"])).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{l}");
}

/// A signed GetCallerIdentity as roll's clients send one (STS checks the signature; roll checks the
/// rest), dated `age` seconds ago, naming `server` in X-Roll-Server-ID. Each has its own signature.
fn signed_caller_identity(url: &str, body: &str, server: Option<&str>, age: i64) -> Value {
    static SIGNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let signature = format!("{:064x}", SIGNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let t = time::OffsetDateTime::now_utc() - time::Duration::seconds(age);
    let date = format!("{:04}{:02}{:02}T{:02}{:02}{:02}Z", t.year(), u8::from(t.month()), t.day(), t.hour(), t.minute(), t.second());
    let mut headers = json!({
        "Content-Type": "application/x-www-form-urlencoded; charset=utf-8",
        "X-Amz-Date": date,
        "X-Amz-Security-Token": "FwoGZXIvYXdzEXAMPLETOKEN",
        "Authorization": format!("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/{}/us-east-1/sts/aws4_request, SignedHeaders=content-type;host;x-amz-date;x-amz-security-token;x-roll-server-id, Signature={signature}", &date[..8]),
    });
    if let Some(s) = server {
        headers["X-Roll-Server-ID"] = json!(s);
    }
    json!({ "method": "POST", "url": url, "headers": headers, "body": body })
}

#[tokio::test]
async fn a_machine_on_aws_logs_in_with_its_iam_role_through_sts() {
    let api = Api::new().await;
    api.set("staging", "API_KEY", "staging-key").await;
    api.set("production", "API_KEY", "prod-key").await;
    let identity = |arn: &str| json!({ "name": "web", "kind": "aws", "arn": arn, "environments": ["staging"], "actions": ["read", "reveal"] });
    // One role or user in one account: a wildcard anywhere but a session name is refused.
    for open in ["arn:aws:iam::*:role/app", "arn:aws:iam::123456789012:role/*", "arn:aws:iam::123456789012:root"] {
        assert_eq!(api.call(Method::POST, "/identities", Some(identity(open))).await.0, StatusCode::BAD_REQUEST, "{open}");
    }
    // Unset, the server ID is derived from the deployment key: never a host and port two
    // deployments could share.
    let derived = api.ok(Method::POST, "/identities", Some(json!({ "name": "other", "kind": "aws", "arn": "arn:aws:iam::123456789012:role/other", "actions": ["read"] }))).await;
    assert!(derived["server_id"].as_str().is_some_and(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())), "{derived}");
    api.secrets.set_aws_server_id("https://roll.test/".into());
    let i = api.ok(Method::POST, "/identities", Some(identity("arn:aws:iam::123456789012:role/app"))).await;
    assert_eq!((i["kind"].as_str(), i["server_id"].as_str()), (Some("aws"), Some("https://roll.test")));
    let id = i["id"].as_str().unwrap().to_string();
    let sts = "https://sts.us-east-1.amazonaws.com/";
    const BODY: &str = "Action=GetCallerIdentity&Version=2011-06-15";
    let login = |aws: Value| api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": id, "aws": aws })));
    let answers = |arn: Option<&str>| api.sent.8.lock().unwrap().caller = arn.map(String::from);
    let calls = || api.sent.8.lock().unwrap().calls.len();

    // An instance profile's session is its role's.
    answers(Some("arn:aws:sts::123456789012:assumed-role/app/i-0abcd1234efgh5678"));
    let signed = signed_caller_identity(sts, BODY, Some("https://roll.test"), 0);
    let (s, l) = login(signed.clone()).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    // A signed request logs in once: replayed while its date is still in the window, it's refused.
    let (s, e) = login(signed.clone()).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "{e}");
    // Nor with a component repeated in front (STS gets the whole header) or a signature that isn't
    // hex: there's one Signature, the one STS checks, so a replay never gets a new key.
    let auth = signed["headers"]["Authorization"].as_str().unwrap().to_string();
    let rest = auth.strip_prefix("AWS4-HMAC-SHA256 ").unwrap();
    for changed in [format!("AWS4-HMAC-SHA256 Signature={}, {rest}", "0".repeat(64)), format!("AWS4-HMAC-SHA256 signature=junk, {rest}"), auth.replace("Signature=", "Signature=X")] {
        let mut replay = signed.clone();
        replay["headers"]["Authorization"] = json!(changed);
        let before = calls();
        let (s, e) = login(replay).await;
        assert!(matches!(s, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED), "{changed}: {s} {e}");
        assert_eq!(calls(), before, "{changed} never reaches STS");
    }
    let token = l["token"].as_str().unwrap();
    let (s, v) = api.req(Method::GET, "/environments/staging/values", None, Some(token)).await;
    assert_eq!((s, v["values"]["API_KEY"].as_str()), (StatusCode::OK, Some("staging-key")));
    assert_eq!(api.req(Method::GET, "/environments/production/values", None, Some(token)).await.0, StatusCode::FORBIDDEN);
    // STS got the signed request as signed, at the URL roll rebuilt (its Host from that URL).
    let (host, headers, body) = api.sent.8.lock().unwrap().calls[0].clone();
    assert_eq!((host.as_str(), body.as_str()), ("sts.us-east-1.amazonaws.com", BODY));
    let names: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, ["authorization", "content-type", "x-amz-date", "x-amz-security-token", "x-roll-server-id"]);
    let listed = api.ok(Method::GET, "/identities", None).await;
    let web = listed.as_array().unwrap().iter().find(|x| x["id"] == id.as_str()).unwrap();
    assert_eq!(web["last_subject"], "arn:aws:sts::123456789012:assumed-role/app/i-0abcd1234efgh5678");
    let audit = api.ok(Method::GET, &format!("/audit?actor=identity:{id}"), None).await;
    assert_eq!(audit[1]["action"], "identity.login");

    // Another account's role of the same name, another role, a user: STS says who, roll refuses.
    for other in ["arn:aws:sts::210987654321:assumed-role/app/i-0abcd1234efgh5678", "arn:aws:sts::123456789012:assumed-role/admin/i-0abcd1234efgh5678", "arn:aws:iam::123456789012:user/app"] {
        answers(Some(other));
        assert_eq!(login(signed_caller_identity(sts, BODY, Some("https://roll.test"), 0)).await.0, StatusCode::FORBIDDEN, "{other}");
    }
    // A signature STS doesn't accept.
    answers(None);
    assert_eq!(login(signed_caller_identity(sts, BODY, Some("https://roll.test"), 0)).await.0, StatusCode::UNAUTHORIZED);

    // Refused before STS is contacted: a request for another server or none, an old one, another
    // URL (only STS's, never one the client picks), another action.
    answers(Some("arn:aws:sts::123456789012:assumed-role/app/i-0abcd1234efgh5678"));
    let before = calls();
    for (aws, want) in [
        (signed_caller_identity(sts, BODY, None, 0), StatusCode::UNAUTHORIZED),
        (signed_caller_identity(sts, BODY, Some("https://vault.example.com"), 0), StatusCode::UNAUTHORIZED),
        (signed_caller_identity(sts, BODY, Some("https://roll.test"), 900), StatusCode::UNAUTHORIZED),
        (signed_caller_identity("https://sts.amazonaws.com.attacker.example/", BODY, Some("https://roll.test"), 0), StatusCode::BAD_REQUEST),
        (signed_caller_identity("http://169.254.169.254/latest/meta-data/", BODY, Some("https://roll.test"), 0), StatusCode::BAD_REQUEST),
        (signed_caller_identity("https://sts.us-east-1.amazonaws.com/?Action=AssumeRole", BODY, Some("https://roll.test"), 0), StatusCode::BAD_REQUEST),
        (signed_caller_identity(sts, "Action=AssumeRole&Version=2011-06-15", Some("https://roll.test"), 0), StatusCode::BAD_REQUEST),
    ] {
        let (s, e) = login(aws).await;
        assert_eq!(s, want, "{e}");
    }
    assert_eq!(calls(), before, "nothing reached STS");
    // An OIDC token for an AWS identity.
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": id, "token": "a.b.c" }))).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_folder_shared_by_another_project_reads_as_its_own_until_the_share_ends() {
    let api = Api::new().await;
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "platform" }))).await;
    let platform = other["id"].as_str().unwrap().to_string();
    let theirs = |p: &str| format!("/v1/secrets/projects/{platform}{p}");
    api.ok(Method::PUT, &theirs("/environments/production/secrets/SENTRY_DSN?path=/shared"), Some(json!({ "value": "https://key@sentry.example/1" }))).await;
    api.ok(Method::PUT, &theirs("/environments/production/secrets/NEXT?path=/shared"), Some(json!({ "value": "${SENTRY_DSN}" }))).await;
    let import = json!([{ "project": platform, "environment": "production", "path": "/shared" }]);
    // Not shared yet: no import.
    let (s, _) = api.call(Method::PUT, "/environments/staging/imports?path=/", Some(import.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    api.ok(Method::PUT, &theirs("/environments/production/exports?path=/shared"), Some(json!([{ "project": api.project }]))).await;
    assert_eq!(api.ok(Method::GET, "/shared", None).await, import, "offered here, ready to import");
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(import)).await;
    // Its stored values, opened with its own key; a reference would resolve against the wrong
    // project, so it doesn't cross.
    let t = api.token(json!({ "name": "ci", "environments": ["staging"], "actions": ["read", "reveal"] }));
    let (s, v) = api.req(Method::GET, "/environments/staging/values", None, Some(t.as_str())).await;
    assert_eq!((s, v["values"].clone()), (StatusCode::OK, json!({ "SENTRY_DSN": "https://key@sentry.example/1" })));
    // A TOTP seed it shares is checked only by who may write it there: a writer here never
    // guesses at it, or locks it for the services that check codes in its own project (the 76th
    // review, 2.5).
    api.ok(Method::PUT, &theirs("/environments/production/secrets/OPS_TOTP?path=/shared"), Some(json!({ "value": "otpauth://totp/roll:ops?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ" }))).await;
    let writer = api.token(json!({ "environments": ["staging"], "actions": ["read", "write"] }));
    let (s, e) = api.req(Method::POST, "/environments/staging/secrets/OPS_TOTP/totp/verify", Some(json!({ "code": "000000" })), Some(writer.as_str())).await;
    assert!(s == StatusCode::FORBIDDEN && e["error"].as_str().is_some_and(|w| w.contains(&format!("set in project {platform}'s production:/shared"))), "{s} {e}");
    // The same environment, folder and key in this project stays this project's own.
    api.ok(Method::PUT, "/environments/production/secrets/SENTRY_DSN?path=/shared", Some(json!({ "value": "ours" }))).await;
    api.set("staging", "REF", "${production.shared.SENTRY_DSN}").await;
    let v = api.values("staging", "/").await;
    assert_eq!((v["values"]["REF"].as_str(), v["values"]["SENTRY_DSN"].as_str()), (Some("ours"), Some("https://key@sentry.example/1")));
    // A shared value pasted into this project's code is a leak too, named by its project.
    let leaks = api.secrets.leaks(&api.project, &["https://key@sentry.example/1".to_string()]).unwrap();
    assert_eq!(leaks.iter().map(|l| l.environment.as_str()).collect::<Vec<_>>(), ["platform/production"]);
    // A protected environment never reaches an untrusted consumer, shared or not.
    api.ok(Method::PUT, &theirs("/environments/production/policy"), Some(json!({ "protected": true }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "preview:pr-1", "untrusted": true }))).await;
    assert!(r["values"].get("SENTRY_DSN").is_none(), "{r}");
    // The share ends: so does the import, at once.
    api.ok(Method::PUT, &theirs("/environments/production/exports?path=/shared"), Some(json!([]))).await;
    assert_eq!(api.values("staging", "/").await["values"]["SENTRY_DSN"], json!(null));
    let audit = api.ok(Method::GET, &theirs("/audit"), None).await;
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "exports.set"));
}

/// docs/secrets.md's HTTP table is the contract (and roll-access's catalogue is checked against
/// it): every route the router serves is in it.
#[tokio::test]
async fn every_route_is_in_the_http_contract() {
    let api = Api::new().await;
    let text = format!("{:?}", roll_secrets::router(api.secrets.clone()));
    let mut routes = vec![];
    let mut rest = text.split("fallback_router:").next().unwrap_or_default();
    while let Some(i) = rest.find("RouteId(") {
        rest = &rest[i + "RouteId(".len()..];
        let Some(after) = rest.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix("): \"") else { continue };
        let Some(end) = after.find('"') else { break };
        if after.starts_with("/v1/secrets") {
            routes.push(after[..end].to_string());
        }
    }
    // `{anything}` → `{}`; the project prefix and a query dropped, as the table writes them.
    let norm = |p: &str| -> String {
        let p = p.split('?').next().unwrap_or(p).trim_end_matches('/');
        let p = p.strip_prefix("/v1/secrets/projects/{project}").map(|r| if r.is_empty() { "/".to_string() } else { r.to_string() }).unwrap_or_else(|| p.to_string());
        let mut out = String::new();
        let mut depth = 0;
        for c in p.chars() {
            match c {
                '{' => {
                    depth += 1;
                    out.push_str("{}");
                }
                '}' => depth -= 1,
                c if depth == 0 => out.push(c),
                _ => {}
            }
        }
        out
    };
    let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/secrets.md")).unwrap();
    let documented: std::collections::HashSet<String> = doc
        .lines()
        .filter(|l| l.starts_with("| `"))
        .filter_map(|l| l[3..].split('`').next())
        // A method alone (`GET`) is the project itself.
        .filter_map(|cell| match cell.split_once(' ') {
            Some((_, path)) => Some(norm(path)),
            None => ["GET", "PATCH", "PUT", "POST", "DELETE"].contains(&cell).then(|| "/".to_string()),
        })
        .collect();
    let missing: Vec<String> = routes.iter().map(|r| norm(r)).filter(|r| !documented.contains(r)).collect();
    assert!(routes.len() > 40, "the routes were read ({})", routes.len());
    assert!(missing.is_empty(), "routes missing from docs/secrets.md's HTTP table: {missing:?}");
}

#[tokio::test]
async fn scheduled_backups_land_sealed_in_the_projects_bucket_and_keep_the_newest() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE", Some(json!({ "value": "sk_live_nightly" }))).await;
    let secret = [9u8; 32];
    let schedule = json!({ "bucket": "assets", "recipient": roll_secrets::crypto::public_key(&secret), "every_hours": 24, "keep": 2 });
    let (s, _) = api.call(Method::PUT, "/backup/schedule", Some(schedule.clone())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only a bucket of the project's own");
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/backup/schedule", Some(schedule)).await;
    // Two older ones there already: the run leaves the newest two, and nothing roll didn't write.
    let prefix = format!("roll-secrets/backups/{}/", api.project);
    for old in ["20200101T000000.000Z.json", "20200102T000000.000Z.json", "notes.txt"] {
        api.sent.4.lock().unwrap().insert(("assets".into(), format!("{prefix}{old}")), json!({}));
    }
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let mut kept: Vec<String> = api.sent.4.lock().unwrap().keys().map(|(_, k)| k.clone()).collect();
    kept.sort();
    assert_eq!(kept.pop().as_deref(), Some(format!("{prefix}notes.txt").as_str()));
    assert!(kept.len() == 2 && kept[0].ends_with("20200102T000000.000Z.json"), "{kept:?}");
    let schedule = api.ok(Method::GET, "/backup/schedule", None).await;
    assert!(schedule["last_error"].is_null() && schedule["last_key"] == kept[1], "{schedule}");
    // Sealed: only the recipient's secret key opens it, and it holds the project.
    let backup = api.sent.4.lock().unwrap()[&("assets".to_string(), kept[1].clone())].clone();
    assert!(!backup.to_string().contains("sk_live_nightly"));
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(backup["sealed"].clone()).unwrap();
    let plain = roll_secrets::crypto::open_sealed(&secret, backup["context"].as_str().unwrap(), &sealed).unwrap();
    assert!(String::from_utf8_lossy(&plain).contains("sk_live_nightly"));
    // An incident's cut-off pauses it: every value leaves in each backup.
    let cut = api.ok(Method::POST, "/environments/production/reach/cut-off?path=/", Some(json!({ "why": "INC-1" }))).await;
    assert_eq!(cut["backups"][0]["name"], "backups to bucket assets", "{cut}");
    assert!(api.ok(Method::GET, "/backup/schedule", None).await["paused_at"].is_i64());
    // Not due again for a day.
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    assert_eq!(api.sent.4.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_project_backs_up_sealed_to_a_key_and_restores_into_another() {
    let api = Api::new().await;
    api.set("staging", "API", "https://staging").await;
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE?path=/pay", Some(json!({ "value": "sk_live_backup", "comment": "payments" }))).await;
    api.ok(Method::PUT, "/environments/development/imports?path=/", Some(json!([{ "environment": "staging", "path": "/" }]))).await;
    api.ok(Method::PUT, "/required", Some(json!([{ "key": "API", "type": "url" }]))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1, "approval_ttl_days": 3, "bypass": ["role:owner"] }))).await;
    api.ok(Method::PUT, "/environments/production/folder-policies?path=/pay", Some(json!({ "approvals": 1, "approval_ttl_days": 14 }))).await;
    // A CA and a certificate from it: the backup carries the CA's key.
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let link = json!({ "kind": "pki", "ref": ca["id"], "field": "certificate", "mode": "managed", "options": { "names": "api.svc.internal", "rotate_days": 7 } });
    api.ok(Method::PUT, "/environments/staging/secrets/TLS_CERT", Some(json!({ "link": link }))).await;
    // An encryption key and a signed sync: their bytes and signing secret leave in a person's backup only.
    api.ok(Method::POST, "/transit", Some(json!({ "name": "cards" }))).await;
    let sync = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    let whsec = sync["signing_secret"].as_str().unwrap().to_string();
    // A machine identity with one machine waiting: its credentials aren't the backup's.
    let racks = api.ok(Method::POST, "/identities", Some(json!({ "name": "racks", "kind": "machine", "environments": ["staging"], "actions": ["read"] }))).await;
    api.ok(Method::POST, &format!("/identities/{}/bootstrap", racks["id"].as_str().unwrap()), Some(json!({}))).await;

    let secret = [7u8; 32];
    // Only a caller who may manage and reveal the whole project takes it out or compares it: an
    // admin token that can't reveal gets neither.
    let recipient = json!({ "recipient": roll_secrets::crypto::public_key(&secret) });
    let admin_only = api.gate.issue("admin only", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Admin]), None);
    let (s, e) = api.req(Method::POST, "/backup", Some(recipient.clone()), Some(&admin_only)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    let b = api.ok(Method::POST, "/backup", Some(recipient.clone())).await;
    assert!(!b.to_string().contains("sk_live_backup"), "sealed, never in the clear");
    let open = |b: &Value| -> Value {
        let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(b["sealed"].clone()).unwrap();
        serde_json::from_slice(&roll_secrets::crypto::open_sealed(&secret, b["context"].as_str().unwrap(), &sealed).unwrap()).unwrap()
    };
    let archive = open(&b);
    assert!(archive.to_string().contains(&whsec) && !archive["encryption_keys"][0]["versions"].as_array().unwrap().is_empty());
    // A token that may back it up takes the registrations by name only: no route answers their keys
    // to a token either.
    let whole = api.gate.issue("whole", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal, roll_secrets::Action::Admin]), None);
    let (s, tb) = api.req(Method::POST, "/backup", Some(recipient), Some(&whole)).await;
    assert!(s == StatusCode::OK && tb["warnings"][0].as_str().unwrap().contains("CA internal"), "{tb}");
    let theirs = open(&tb);
    assert!(theirs.get("registrations").is_none() && !theirs.to_string().contains("PRIVATE KEY") && theirs.to_string().contains("sk_live_backup"), "{theirs}");
    // Nor a sync's signing secret or an encryption key's bytes: both by name, and said so.
    let (said, left_out) = (tb["warnings"].to_string(), theirs["left_out"].to_string());
    assert!(!theirs.to_string().contains(&whsec) && theirs["encryption_keys"][0]["versions"] == json!([]) && theirs["syncs"][0]["without_credential"] == true, "{theirs}");
    assert!(said.contains("fake sync on staging:/") && said.contains("encryption key cards") && left_out.contains("encryption key cards") && left_out.contains("can't be decrypted"), "{tb}");
    // The drill: compared with the project by name, never a value, and nothing written.
    api.set("staging", "API", "https://staging.example").await;
    let v = api.ok(Method::POST, "/backup/verify", Some(archive.clone())).await;
    assert_eq!((v["keys"]["missing"].clone(), v["keys"]["changed"].clone(), v["registrations"]["missing"].clone()), (json!([]), json!(["staging:/API"]), json!([])), "{v}");
    assert!(!v.to_string().contains("sk_live_backup") && !v.to_string().contains("PRIVATE KEY"));
    assert!(v["machines"][0].as_str().unwrap().contains("racks: its machines don't come back") && v["machines"][0].as_str().unwrap().contains("1 was live"), "{v}");
    let (s, e) = api.req(Method::POST, "/backup/verify", Some(archive.clone()), Some(&admin_only)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    // A token's verify counts, and names nothing.
    let (s, tv) = api.req(Method::POST, "/backup/verify", Some(archive.clone()), Some(&whole)).await;
    assert_eq!((s, tv["names"].clone(), tv["keys"]["changed"].clone(), tv["keys"]["counts"]["changed"].clone()), (StatusCode::OK, json!(false), json!([]), json!(1)), "{tv}");

    // An identity in an archive passes what making it checks: one any repository on GitHub could
    // log in as is left out, never written to be enabled later.
    let mut archive = archive;
    let shared = json!({ "name": "any-repo", "issuer": "https://token.actions.githubusercontent.com", "audience": "roll", "subject": "repo:*", "claims": "{}", "actions": "[\"read\"]", "ttl_minutes": 15 });
    archive["identities"].as_array_mut().unwrap().push(json!({ "kind": "identity", "id": "idn_shared", "columns": shared }));
    // A sync in an archive claiming it made the platform owner's NPM_TOKEN (and pushed it): a
    // restored sync makes no such claim, so the token stays theirs once it's resumed.
    archive["syncs"][0]["columns"]["made"] = json!("[\"NPM_TOKEN\"]");
    archive["syncs"][0]["columns"]["state"] = json!("{\"NPM_TOKEN\":\"fake-stamp\"}");
    // And a certificate sync naming a certificate to replace (another team's, say): it isn't kept.
    let mut cert_sync = archive["syncs"][0].clone();
    cert_sync["id"] = json!("syn_fakecert");
    for (column, v) in [("kind", json!("fake-cert")), ("keys", json!("[\"TLS_CERT\"]")), ("prefix", json!("")), ("remote_id", json!("arn:fake:other-team"))] {
        cert_sync["columns"][column] = v;
    }
    archive["syncs"].as_array_mut().unwrap().push(cert_sync);

    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "restored" }))).await;
    let to = |p: &str| format!("/v1/secrets/projects/{}{p}", other["id"].as_str().unwrap());
    let r = api.ok(Method::POST, &to("/restore"), Some(archive.clone())).await;
    assert_eq!((r["secrets"].as_u64(), r["registrations"].as_u64(), r["identities"].as_u64(), r["syncs"].as_u64()), (Some(3), Some(1), Some(1), Some(2)), "{r}");
    let warnings: Vec<&str> = r["warnings"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert!(warnings.len() == 2 && warnings.iter().any(|w| w.contains("any-repo") && w.contains("signs for everyone")), "{r}");
    let restored_sync = |kind: &'static str| {
        let to = &to;
        let api = &api;
        async move { api.ok(Method::GET, &to("/syncs"), None).await["syncs"].as_array().unwrap().iter().find(|s| s["kind"] == kind).unwrap().clone() }
    };
    assert_eq!(restored_sync("fake-cert").await["remote_id"], Value::Null, "no certificate to replace");
    assert!(warnings.iter().any(|w| w.contains("racks: its machines don't come back") && w.contains("new bootstrap token (1 was live at the backup)")), "{r}");
    let sid = restored_sync("fake").await["id"].as_str().unwrap().to_string();
    for (key, value) in [("PLATFORM_TOKEN", "fake-platform-token"), ("NPM_TOKEN", "fake-npm-token")] {
        api.ok(Method::PUT, &to(&format!("/environments/staging/secrets/{key}")), Some(json!({ "value": value }))).await;
    }
    api.ok(Method::PATCH, &to(&format!("/syncs/{sid}")), Some(json!({ "paused": false }))).await;
    let before = api.sync.pushes.lock().unwrap().len();
    api.secrets.sweep().unwrap();
    let pushed: Vec<Pushed> = api.sync.pushes.lock().unwrap()[before..].to_vec();
    assert!(!pushed.is_empty() && pushed.iter().all(|p| !p.0.contains_key("NPM_TOKEN")), "resumed, and never the owner's: {pushed:?}");
    let s = restored_sync("fake").await;
    assert!(s["error"].as_str().unwrap().contains("NPM_TOKEN: a secret of that name exists and roll didn't make it"), "{s}");
    // The CA came back with its key, under the restorer: a certificate issued after the restore
    // chains to the same CA certificate.
    let restored = api.ok(Method::GET, &to("/cas"), None).await[0].clone();
    assert!(restored["certificate"] == ca["certificate"] && restored["id"] != ca["id"], "{restored}");
    let leaf = api.ok(Method::GET, &to("/environments/staging/values"), None).await["values"]["TLS_CERT"].as_str().unwrap().to_string();
    let (_, leaf) = x509_parser::pem::parse_x509_pem(leaf.as_bytes()).unwrap();
    let (_, root) = x509_parser::pem::parse_x509_pem(ca["certificate"].as_str().unwrap().as_bytes()).unwrap();
    let (leaf, root) = (leaf.parse_x509().unwrap(), root.parse_x509().unwrap());
    assert!(leaf.issuer() == root.subject() && leaf.verify_signature(Some(root.public_key())).is_ok());
    assert_eq!(api.ok(Method::GET, &to("/environments/production/values?path=/pay"), None).await["values"]["STRIPE"], "sk_live_backup");
    assert_eq!(api.ok(Method::GET, &to("/environments/development/values"), None).await["values"]["API"], "https://staging", "imports restored");
    // Protection last, as it was: how long an approval counts, who bypasses, a folder's own.
    let protection = |at: &dyn Fn(&str) -> String| {
        let (api, env, folders) = (&api, at("/environments/production"), at("/environments/production/folder-policies"));
        async move {
            let (e, f) = (api.ok(Method::GET, &env, None).await, api.ok(Method::GET, &folders, None).await);
            json!([e["protected"], e["approval_ttl_days"], e["bypass"], f[0]["approval_ttl_days"]])
        }
    };
    assert_eq!(protection(&to).await, json!([true, 3, ["role:owner"], 14]));
    assert_eq!(api.ok(Method::GET, &to("/required"), None).await[0]["type"], "url");
    let (s, _) = api.call(Method::POST, &to("/restore"), Some(archive)).await;
    assert_eq!(s, StatusCode::CONFLICT, "only into a project with no secrets");
    // A token's archive brings the sync back paused until it's made again with its credential.
    let (_, third) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "from-a-token" }))).await;
    let at = |p: &str| format!("/v1/secrets/projects/{}{p}", third["id"].as_str().unwrap());
    // As a backup from before approval_ttl_days and bypass: they come back at their defaults.
    let mut theirs = theirs;
    for e in theirs["environments"].as_array_mut().unwrap() {
        e.as_object_mut().unwrap().retain(|k, _| k != "approval_ttl_days" && k != "bypass");
        for p in e.get_mut("folder_policies").and_then(Value::as_array_mut).into_iter().flatten() {
            p.as_array_mut().unwrap().truncate(3);
        }
    }
    api.ok(Method::POST, &at("/restore"), Some(theirs)).await;
    assert_eq!(protection(&at).await, json!([true, 7, null, 7]));
    let restored = api.ok(Method::GET, &at("/syncs"), None).await["syncs"][0].clone();
    assert!(restored["paused_why"].as_str().unwrap().contains("without its credential"), "{restored}");
    let (s, _) = api.call(Method::PATCH, &at(&format!("/syncs/{}", restored["id"].as_str().unwrap())), Some(json!({ "paused": false }))).await;
    assert_eq!(s, StatusCode::CONFLICT);

    // A backup over 2 MiB (axum's default body limit) verifies and restores: the routes take what
    // the writer makes.
    let (_, big) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "big" }))).await;
    let big = |p: &str| format!("/v1/secrets/projects/{}{p}", big["id"].as_str().unwrap());
    let ops: Vec<Value> = (0..40).map(|i| json!({ "op": "set", "key": format!("FAKE_{i}"), "value": format!("fake-{i}-{}", "v".repeat(60_000)) })).collect();
    for chunk in ops.chunks(10) {
        api.ok(Method::POST, &big("/environments/staging/changes"), Some(json!({ "ops": chunk }))).await;
    }
    let archive = open(&api.ok(Method::POST, &big("/backup"), Some(json!({ "recipient": roll_secrets::crypto::public_key(&secret) }))).await);
    assert!(archive.to_string().len() > 2 << 20);
    assert_eq!(api.ok(Method::POST, &big("/backup/verify"), Some(archive.clone())).await["keys"]["archive"], 40);
    let (_, into) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "big-restored" }))).await;
    let r = api.ok(Method::POST, &format!("/v1/secrets/projects/{}/restore", into["id"].as_str().unwrap()), Some(archive)).await;
    assert_eq!((r["secrets"].as_u64(), r["resumed"].as_bool()), (Some(40), Some(false)), "{r}");
}

/// The 41st review's item 5: an identity's cap counts the machines whose credentials haven't ended,
/// so a revoked one holds its place until its last credential would have ended (its reuse is still
/// caught until then), then frees it; an admin forgets the ended ones.
#[tokio::test]
async fn a_revoked_machine_holds_its_place_until_its_credential_would_have_ended() {
    let api = Api::new().await;
    api.secrets.set_machines_max(1);
    api.gate.chain_ms.store(1_500, std::sync::atomic::Ordering::SeqCst);
    let id = api.ok(Method::POST, "/identities", Some(json!({ "name": "racks", "kind": "machine", "environments": ["production"], "actions": ["read"] }))).await["id"].as_str().unwrap().to_string();
    let at = format!("/identities/{id}/bootstrap");
    let boot = || api.call(Method::POST, &at, Some(json!({})));
    let (s, first) = boot().await;
    assert_eq!(s, StatusCode::CREATED, "{first}");
    let (s, e) = boot().await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("haven't ended"), "{s} {e}");
    api.call(Method::DELETE, &format!("/identities/{id}/machines/{}", first["chain"].as_str().unwrap()), None).await;
    assert_eq!(boot().await.0, StatusCode::BAD_REQUEST, "revoked, it holds its place until it would have ended");
    assert_eq!(api.ok(Method::POST, &format!("/identities/{id}/machines/prune"), None).await["pruned"], 0, "and isn't forgotten before then");
    // Its credential's end passes: roll-access's word, and the row's.
    let chain = first["chain"].as_str().unwrap().to_string();
    api.gate.chains.lock().unwrap().get_mut(&chain).unwrap().0 = 1;
    api.db.write(move |c| c.execute("UPDATE machine_chains SET live_until = 1 WHERE chain = ?", [chain.as_str()])).unwrap();
    let (s, second) = boot().await;
    assert_eq!(s, StatusCode::CREATED, "{second}");
    assert_eq!(api.ok(Method::POST, &format!("/identities/{id}/machines/prune"), None).await["pruned"], 1);
    let machines = api.ok(Method::GET, &format!("/identities/{id}/machines"), None).await;
    assert_eq!(machines.as_array().unwrap().iter().map(|m| m["chain"].clone()).collect::<Vec<_>>(), [second["chain"].clone()], "{machines}");
}

#[tokio::test]
async fn a_key_is_found_in_every_project_the_caller_may_read() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live_1").await;
    api.set("staging", "STRIPE_WEBHOOK", "whsec_1").await;
    api.set("staging", "STRIPEXKEY", "not a prefix match").await;
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "billing" }))).await;
    let theirs = format!("/v1/secrets/projects/{}/environments/development/secrets/STRIPE_KEY", other["id"].as_str().unwrap());
    api.ok(Method::PUT, &theirs, Some(json!({ "value": "sk_test_2" }))).await;

    let found = api.ok(Method::GET, "/v1/secrets/search?key=STRIPE_KEY", None).await;
    assert_eq!(found["truncated"], false, "{found}");
    let places: Vec<(&str, &str)> = found["places"].as_array().unwrap().iter().map(|p| (p["project_name"].as_str().unwrap(), p["environment"].as_str().unwrap())).collect();
    assert_eq!(places.len(), 2, "{found}");
    assert!(places.contains(&("shop", "production")) && places.contains(&("billing", "development")));
    assert!(!found.to_string().contains("sk_"), "never a value");
    // `_` is a character, not a wildcard, and a prefix is case-sensitive as keys are, on SQLite and Postgres alike.
    let keys_of = |v: &Value| v["places"].as_array().unwrap().iter().map(|p| p["key"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    let keys = keys_of(&api.ok(Method::GET, "/v1/secrets/search?key=STRIPE_*", None).await);
    assert!(keys.contains(&"STRIPE_WEBHOOK".into()) && !keys.contains(&"STRIPEXKEY".into()), "{keys:?}");
    assert_eq!(keys_of(&api.ok(Method::GET, "/v1/secrets/search?key=stripe_*", None).await), Vec::<String>::new());
    // A token for one project finds only there, and one limited to some keys finds those.
    let t = api.token(json!({ "name": "ro", "actions": ["read"] }));
    let (_, mine) = api.req(Method::GET, "/v1/secrets/search?key=STRIPE_KEY", None, Some(t.as_str())).await;
    assert_eq!(mine["places"].as_array().unwrap().len(), 1);
    let keyed = roll_auth::scope::Rule { keys: Some(vec!["STRIPE_WEBHOOK".into()]), ..roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read]) };
    let (keyed, _) = api.gate.grant("keyed", keyed, None);
    let (_, its) = api.req(Method::GET, "/v1/secrets/search?key=STRIPE_*", None, Some(&keyed)).await;
    assert_eq!(keys_of(&its), ["STRIPE_WEBHOOK"], "{its}");

    // A prefix finds a person's own key among many other tenants' rows that sort before it (fake
    // ones, past the most one search reads): only the projects she's in are read. Searching every
    // project, the operator is told the answer is cut short.
    let (_, hers) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "ada-shop" }))).await;
    let hers = hers["id"].as_str().unwrap().to_string();
    assert_eq!(api.as_ada(Method::PUT, &format!("/v1/secrets/projects/{hers}/environments/development/secrets/STRIPE_KEY"), Some(json!({ "value": "fake-ada" }))).await.0, StatusCode::OK);
    let env = api.db.read(|c| c.query_row("SELECT id FROM environments WHERE project_id = ? AND slug = 'development'", [api.project.as_str()], |r| r.get::<_, String>(0))).unwrap();
    api.db
        .write(move |c| {
            c.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100001)
                 INSERT INTO secrets (id, project_id, env_id, path, key, owner, version, value, fp, comment, tags, link, link_state, updated_at, updated_by)
                 SELECT 'sec_fake' || i, 'prj_0000fake', ?, '/', 'STRIPE_A' || i, '', 1, NULL, 'fake', '', '[]', NULL, NULL, 0, 'operator' FROM n",
                [env.as_str()],
            )
        })
        .unwrap();
    let (s, found) = api.as_ada(Method::GET, "/v1/secrets/search?key=STRIPE_*", None).await;
    assert_eq!((s, found["places"].as_array().map(|p| p.iter().map(|p| p["project"].as_str().unwrap()).collect::<Vec<_>>()), &found["truncated"]), (StatusCode::OK, Some(vec![hers.as_str()]), &json!(false)), "{found}");
    let all = api.ok(Method::GET, "/v1/secrets/search?key=STRIPE_*", None).await;
    assert_eq!((all["places"].as_array().unwrap().len(), &all["truncated"]), (500, &json!(true)));
}

/// Reach (docs/secrets.md, "Reach") names who and what can read a folder: tokens with what they may
/// do, imports (a chain, and another project as a project only), recent readers; and people
/// (docs/members.md): the members whose role reveals it and the operator's admins as a count, a
/// member's OAuth client, someone who read it and then left (`knew`), and the services and
/// sandboxes rolld says read it. Names, never a value; a project admin's.
#[tokio::test]
async fn reach_names_who_and_what_can_read_a_folder() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live_1").await;
    let deploy = api.token(json!({ "name": "deploy", "environments": ["production"], "actions": ["read", "reveal"] }));
    api.token(json!({ "name": "staging-ci", "environments": ["staging"], "actions": ["read", "reveal"] }));
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(json!([{ "environment": "production", "path": "/" }]))).await;
    api.req(Method::GET, "/environments/production/values", None, Some(&deploy)).await;
    // A read of staging reads production's key through the import: counted, and said so; so is
    // one of development, which imports staging (a chain).
    api.ok(Method::PUT, "/environments/development/imports?path=/", Some(json!([{ "environment": "staging", "path": "/" }]))).await;
    api.values("staging", "/").await;
    api.values("development", "/").await;
    let r = api.ok(Method::GET, "/environments/production/reach?path=/&key=STRIPE_KEY", None).await;
    let names = |k: &str| r[k].as_array().unwrap().iter().map(|h| h["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    // The production token reaches it (with what it may do), staging's doesn't.
    assert_eq!(names("tokens"), ["deploy"]);
    assert_eq!(r["tokens"][0]["actions"], json!(["read", "reveal"]));
    // Production starts protected: no untrusted reader reaches it.
    assert_eq!((r["untrusted"].as_bool(), r["imported_by"].clone()), (Some(false), json!(["staging:/", "development:/"])));
    let readers: Vec<&str> = r["readers"].as_array().unwrap().iter().map(|x| x["actor"].as_str().unwrap()).collect();
    assert!(readers.iter().any(|a| a.starts_with("token:")) && readers.contains(&"operator (through staging:/)") && readers.contains(&"operator (through development:/)"), "{readers:?}");
    // Another project it's shared with is named only as a project, never its environments.
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "platform" }))).await;
    let platform = other["id"].as_str().unwrap().to_string();
    api.ok(Method::PUT, "/environments/production/exports?path=/", Some(json!([{ "project": platform }]))).await;
    api.ok(Method::PUT, &format!("/v1/secrets/projects/{platform}/environments/staging/imports?path=/"), Some(json!([{ "project": api.project, "environment": "production", "path": "/" }]))).await;
    let r = api.ok(Method::GET, "/environments/production/reach?path=/", None).await;
    let mut by: Vec<&str> = r["imported_by"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    by.sort();
    assert_eq!(by, ["development:/", &format!("project {platform}"), "staging:/"], "{r}");
    // It lists the project's credentials: a project admin's.
    let (s, _) = api.req(Method::GET, "/environments/production/reach", None, Some(&deploy)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // People, clients and holders, in a project of ada's.
    api.secrets.set_reach_holders(Arc::new(FakeHolders));
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.as_ada(Method::PUT, &at("/environments/development/secrets/KEY"), Some(json!({ "value": "fake-dev" }))).await;
    api.as_ada(Method::PUT, &at("/environments/staging/imports?path=/"), Some(json!([{ "environment": "development", "path": "/" }]))).await;
    api.join(&team, "bob", "developer", None).await;
    api.join(&team, "cat", "admin", None).await;
    api.join(&team, "vic", "developer", None).await;
    let (s, v) = api.signed_in("vic", false, Method::GET, &at("/environments/development/secrets/KEY/value"), None).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("fake-dev")));
    // An admin's backup reads every folder, and carries the project CA's key out with them.
    api.as_ada(Method::POST, &at("/cas"), Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let (s, b) = api.signed_in("cat", false, Method::POST, &at("/backup"), Some(json!({ "recipient": roll_secrets::crypto::public_key(&[5u8; 32]) }))).await;
    assert!(s == StatusCode::OK && b["warnings"] == json!([]), "{b}");
    for gone in ["usr_vic", "usr_cat"] {
        assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/{gone}"), None).await.0, StatusCode::NO_CONTENT);
    }
    let client = api.gate.oauth("claude", roll_secrets::access::rule(&team, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), "usr_bob");

    let (s, r) = api.as_ada(Method::GET, &at("/environments/development/reach?path=/&key=KEY"), None).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    let mut people: Vec<(&str, &str)> = r["people"].as_array().unwrap().iter().map(|p| (p["handle"].as_str().unwrap(), p["role"].as_str().unwrap())).collect();
    people.sort();
    assert_eq!(people, [("ada", "owner"), ("bob", "developer")], "{r}");
    assert_eq!(r["admins"], 1);
    assert_eq!((r["clients"][0]["id"].as_str(), r["clients"][0]["created_by"].as_str(), r["tokens"].as_array().unwrap().len()), (Some(client.as_str()), Some("usr_bob"), 0), "{r}");
    let knew: Vec<(&str, &str, &str)> = r["knew"].as_array().unwrap().iter().map(|k| (k["user"].as_str().unwrap(), k["why"].as_str().unwrap(), k["via"].as_str().unwrap())).collect();
    assert_eq!(knew, [("usr_cat", "left", "backup"), ("usr_vic", "left", "read")], "{r}");
    assert!(r["knew"][0]["registrations"][0].as_str().unwrap().starts_with("CA internal: re-issue"), "{r}");
    // Health says so too, until the backup is older than the project's history.
    let (_, health) = api.as_ada(Method::GET, &at("/health"), None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "backup_left" && f["key"] == "usr_cat"), "{health}");
    let services: Vec<(&str, &str)> = r["services"].as_array().unwrap().iter().map(|s| (s["name"].as_str().unwrap(), s["through"].as_str().unwrap())).collect();
    assert_eq!((services, r["sandboxes"][0]["keys"].clone()), (vec![("web", "staging:/")], json!(["KEY"])), "{r}");
    assert!(!r.to_string().contains("fake-dev"), "names, never a value");

    // An admin account backs the project up from their session, a member of nothing here. The
    // session acts as the operator, but the backup is theirs: once they're no admin it's said as
    // anyone's, in health, in reach and in the log.
    let (s, b) = api.signed_in("root", true, Method::POST, &at("/backup"), Some(json!({ "recipient": roll_secrets::crypto::public_key(&[5u8; 32]) }))).await;
    assert!(s == StatusCode::OK && b["warnings"] == json!([]), "{b}");
    // Its row names them, with the operator's rights, and the chain verifies with it (v2).
    let (_, log) = api.as_ada(Method::GET, &at("/audit?action=project.backup&limit=1"), None).await;
    assert_eq!((log[0]["actor"].as_str(), &log[0]["as_operator"]), (Some("usr_root"), &json!(true)), "{log}");
    let v = api.ok(Method::GET, &format!("/v1/secrets/projects/{team}/audit/verify"), None).await;
    assert_eq!(v["ok"], true, "{v}");
    let (_, health) = api.as_ada(Method::GET, &at("/health"), None).await;
    assert!(!health.as_array().unwrap().iter().any(|f| f["key"] == "usr_root"), "still an admin: {health}");
    *api.people.root_demoted.lock().unwrap() = true;
    api.secrets.person_offboarded("usr_root").unwrap();
    let (_, health) = api.as_ada(Method::GET, &at("/health"), None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "backup_left" && f["key"] == "usr_root"), "{health}");
    let (_, r) = api.as_ada(Method::GET, &at("/environments/development/reach?path=/"), None).await;
    assert!(r["knew"].as_array().unwrap().iter().any(|k| k["user"] == "usr_root" && k["why"] == "left" && k["via"] == "backup"), "{r}");
    let (_, log) = api.as_ada(Method::GET, &at("/audit?action=backup.left"), None).await;
    let told: Vec<&Value> = log.as_array().unwrap().iter().filter(|e| e["keys"] == json!(["usr_root"])).collect();
    assert!(told.len() == 1 && told[0]["summary"].as_str().unwrap().contains("CA internal: re-issue"), "{log}");
}

#[tokio::test]
async fn a_gateway_has_one_token_that_opens_only_its_link_and_reaches_its_projects_databases() {
    let api = Api::new().await;
    let reader = api.token(json!({ "actions": ["read"] }));
    let (s, _) = api.req(Method::POST, "/gateways", Some(json!({ "name": "vpc" })), Some(&reader)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "making a gateway is admin");
    // A token doesn't make a gateway's token (a project-wide rule doesn't cover it), but may make
    // one that logs in through an identity.
    let admin = api.token(json!({ "actions": ["read", "admin"] }));
    let (s, _) = api.req(Method::POST, "/gateways", Some(json!({ "name": "vpc" })), Some(&admin)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, ci) = api.req(Method::POST, "/gateways", Some(json!({ "name": "ci", "token": false })), Some(&admin)).await;
    assert!(s == StatusCode::CREATED && ci.get("token").is_none(), "{ci}");

    // The operator on a server without sign-in (no one marked on the request) gets its token.
    let made = api.ok(Method::POST, "/gateways", Some(json!({ "name": "vpc" }))).await;
    let gw = made["gateway"]["id"].as_str().unwrap().to_string();
    let secret = made["token"].as_str().unwrap().to_string();
    let grant = api.gate.tokens.lock().unwrap().get(&secret).cloned().unwrap();
    assert_eq!((grant.scope.0.as_slice(), made["gateway"]["token_id"].as_str()), (&[roll_secrets::gateways::rule(&gw)][..], Some(&*grant.id)), "one rule, naming the gateway");
    assert!(api.secrets.gateway_link(&gw, false, None, Some(&grant)).is_ok());
    // It opens its link and reads nothing; other tokens don't open the link.
    let (s, _) = api.req(Method::GET, "/environments/production/values?path=/", None, Some(&secret)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let reader_grant = api.gate.tokens.lock().unwrap().get(&reader).cloned().unwrap();
    assert!(api.secrets.gateway_link(&gw, false, None, Some(&reader_grant)).is_err());
    assert!(api.secrets.gateway_link(ci["gateway"]["id"].as_str().unwrap(), false, None, Some(&grant)).is_err(), "nor another gateway's");

    // Status as the link reports it; a replaced link's end leaves it online.
    let listed = api.ok(Method::GET, "/gateways", None).await;
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert_eq!(listed[1]["status"]["online"], false);
    let allow = vec!["10.0.0.0/8:5432".to_string()];
    let hello = |conn| roll_secrets::gateways::Hello { conn, node: "node-a", version: "0.1.0", allow: &allow, grant: Some(&grant.id) };
    api.secrets.gateway_connected(&gw, &hello("c1")).unwrap();
    api.secrets.gateway_connected(&gw, &hello("c2")).unwrap();
    api.secrets.gateway_disconnected(&gw, "c1", "replaced").unwrap();
    assert!(!api.secrets.gateway_seen(&gw, "c1").unwrap() && api.secrets.gateway_seen(&gw, "c2").unwrap());
    let status = api.ok(Method::GET, "/gateways", None).await[1]["status"].clone();
    assert_eq!((status["online"].as_bool(), status["node"].as_str(), status["allow"].clone()), (Some(true), Some("node-a"), json!(allow)));

    // A database through it: the provider is told which gateway (rolld lets it be private there).
    let db = json!({ "name": "billing", "url": "postgres://admin:hunter2@db.example:5432/app", "roles": ["app_blue", "app_green"], "gateway": gw });
    let d = api.ok(Method::POST, "/outside-databases", Some(db)).await;
    assert_eq!((d["gateway"].as_str(), api.outside.5.lock().unwrap().last().cloned().flatten()), (Some(gw.as_str()), Some(gw.clone())));
    let (s, _) = api.call(Method::POST, "/outside-databases", Some(json!({ "name": "y", "url": "postgres://a:b@db.example/x", "roles": ["app_c", "app_d"], "gateway": "gw_nottheirs" }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only the project's own gateways");
    // An identity that logs the gateway in: no scope of its own.
    let mut identity = json!({ "name": "gw-k8s", "issuer": "https://k8s.example", "audience": "roll", "subject": "system:serviceaccount:roll:gateway", "gateway": gw, "jwks": Issuer::new().jwks().to_string(), "actions": ["read"] });
    let (s, _) = api.call(Method::POST, "/identities", Some(identity.clone())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    identity.as_object_mut().unwrap().remove("actions");
    let i = api.ok(Method::POST, "/identities", Some(identity)).await;
    assert_eq!(i["gateway"].as_str(), Some(gw.as_str()));

    // Deleting: refused while used, then its token is revoked and its link can't open.
    let (s, _) = api.call(Method::DELETE, &format!("/gateways/{gw}"), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    api.ok(Method::DELETE, &format!("/outside-databases/{}", d["id"].as_str().unwrap()), None).await;
    api.ok(Method::DELETE, &format!("/identities/{}", i["id"].as_str().unwrap()), None).await;
    let (s, _) = api.call(Method::DELETE, &format!("/gateways/{gw}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(!api.gate.tokens.lock().unwrap().contains_key(&secret), "its token is revoked");
    assert!(api.secrets.gateway_link(&gw, true, None, None).is_err());
    let audit = api.ok(Method::GET, "/audit?action=gateway.connect", None).await.to_string();
    assert!(audit.contains("node-a") && !audit.contains(&secret), "{audit}");
}

#[tokio::test]
async fn another_product_resolves_a_reference_only_for_a_resource_its_project_stands_for() {
    use roll_secrets::{Refusal, ResourceRef};
    use roll_workspace::Kind;
    let api = Api::new().await;
    api.set("production", "AWS_SECRET_ACCESS_KEY", "fake-secret-one").await;
    let photos = ResourceRef::new(Kind::Bucket, "photos");
    let reference = "roll://production/AWS_SECRET_ACCESS_KEY";
    let s = api.secrets.clone();
    let resolve = move |r: &ResourceRef, reference: &str| s.resolve_for(r, reference);

    // On no canvas: no project to read from.
    assert!(matches!(resolve(&photos, reference), Err(Refusal::NoProject(_))));
    // On a person's canvas that doesn't stand for it (anyone may put any bucket on theirs).
    let (_, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "mine" }))).await;
    let mine = mine["id"].as_str().unwrap().to_string();
    let (s, _) = api.as_ada(Method::PUT, &format!("/v1/workspace/projects/{mine}/resources/bucket/photos"), Some(json!({ "x": 0, "y": 0 }))).await;
    assert!(s.is_success());
    let refused = resolve(&photos, reference).unwrap_err();
    assert!(matches!(refused, Refusal::NotTrusted(_)), "{refused}");

    // On the operator's project, which stands for its canvas: resolved as its runtime, protected
    // environments included (as a service's deploy), and audited as the bucket.
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/photos", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let got = resolve(&photos, reference).unwrap();
    assert_eq!((got.value.expose(), got.version), ("fake-secret-one", 1));
    assert!(!format!("{got:?}").contains("fake-secret-one"), "the value redacts itself");
    let audit = api.ok(Method::GET, "/audit?action=secrets.resolve", None).await;
    assert_eq!((audit[0]["actor"].as_str(), audit[0]["keys"].clone()), (Some("storage:bucket:photos"), json!(["AWS_SECRET_ACCESS_KEY"])), "{audit}");
    assert!(!audit.to_string().contains("fake-secret-one"));
    // A reference may name only that project.
    assert!(resolve(&photos, &format!("roll://{}@production/AWS_SECRET_ACCESS_KEY", api.project)).is_ok());
    assert!(matches!(resolve(&photos, &format!("roll://{mine}@production/AWS_SECRET_ACCESS_KEY")), Err(Refusal::NotTrusted(_))));
    let missing = resolve(&photos, "roll://production/NOPE").unwrap_err();
    assert!(matches!(missing, Refusal::NoSuchKey(_)), "{missing}");
    // An ephemeral environment that isn't trusted never reaches its protected base.
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-1", "base": "production" }))).await;
    let refused = resolve(&photos, "roll://pr-1/AWS_SECRET_ACCESS_KEY").unwrap_err();
    assert!(matches!(refused, Refusal::Protected(_)) && !refused.to_string().contains("fake-secret-one"), "{refused}");

    // The digest moves with the value, without reading it.
    let before = api.secrets.digest_for(&photos, reference).unwrap();
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;
    api.set("production", "AWS_SECRET_ACCESS_KEY", "fake-secret-two").await;
    assert_ne!(api.secrets.digest_for(&photos, reference).unwrap(), before);
    assert_eq!(resolve(&photos, reference).unwrap().value.expose(), "fake-secret-two");
}

#[tokio::test]
async fn an_untrusted_resource_ref_never_reads_a_protected_environment_or_a_sensitive_key() {
    use roll_secrets::{Refusal, ResourceRef};
    use roll_workspace::Kind;
    let api = Api::new().await;
    api.set("production", "AWS_SECRET_ACCESS_KEY", "fake-protected").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY", Some(json!({ "value": "fake-sensitive", "tags": ["sensitive"] }))).await;
    api.set("staging", "PLAIN_KEY", "fake-plain").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/photos", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let (trusted, branch) = (ResourceRef::new(Kind::Bucket, "photos"), ResourceRef::new(Kind::Bucket, "photos").untrusted());
    let (protected, sensitive, plain) = ("roll://production/AWS_SECRET_ACCESS_KEY", "roll://staging/STRIPE_KEY", "roll://staging/PLAIN_KEY");

    // The resource itself reads as its project's runtime.
    assert_eq!(api.secrets.resolve_for(&trusted, protected).unwrap().value.expose(), "fake-protected");
    assert_eq!(api.secrets.resolve_for(&trusted, sensitive).unwrap().value.expose(), "fake-sensitive");
    // The same ref as an untrusted copy: refused both, the digest refused the same way.
    for (reference, what) in [(protected, "protected"), (sensitive, "sensitive")] {
        let refused = api.secrets.resolve_for(&branch, reference).unwrap_err();
        let ok = match what {
            "protected" => matches!(refused, Refusal::Protected(_)),
            _ => matches!(refused, Refusal::Unusable(_)),
        };
        assert!(ok && !refused.to_string().contains("fake-"), "{what}: {refused}");
        let digest = api.secrets.digest_for(&branch, reference).unwrap_err();
        assert_eq!(std::mem::discriminant(&digest), std::mem::discriminant(&refused), "{what}: {digest}");
        assert!(api.secrets.digest_for(&trusted, reference).is_ok());
    }
    // What an untrusted reader may read still resolves, audited as the untrusted copy.
    assert_eq!(api.secrets.resolve_for(&branch, plain).unwrap().value.expose(), "fake-plain");
    assert!(api.secrets.digest_for(&branch, plain).is_ok());
    let audit = api.ok(Method::GET, "/audit?action=secrets.resolve", None).await;
    assert_eq!((audit[0]["actor"].as_str(), audit[0]["keys"].clone()), (Some("storage:bucket:photos (untrusted)"), json!(["PLAIN_KEY"])), "{audit}");
}

/// An incident's cut-off of a folder (`…/reach/cut-off`): what reach lists, cut in one call.
async fn cut_off(api: &Api, at: &str, body: Value) -> Value {
    api.ok(Method::POST, &format!("/environments/production/reach/cut-off?{at}"), Some(body)).await
}

fn ids(v: &Value) -> Vec<&str> {
    v.as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect()
}

/// Reach's cut-off (docs/secrets.md, "Reach"): an admin's, with a reason, it ends what reaches a
/// folder and nothing else: the tokens (one audit row), an identity's logins (it doesn't log in
/// again until enabled), dynamic leases (revoked at the product), the key's shares and the folder's
/// exports, its syncs (paused until an admin resumes them) and its placeholders, without a freeze.
#[tokio::test]
async fn a_cut_off_ends_what_reaches_a_folder_and_nothing_else() {
    use roll_secrets::proxy::{Place, Position, Refusal};
    let api = Api::new().await;
    // Tokens.
    api.set("production", "STRIPE_KEY", "sk_test_fake_prod").await;
    api.set("staging", "STRIPE_KEY", "sk_test_fake_staging").await;
    let deploy = api.token(json!({ "name": "deploy", "environments": ["production"], "actions": ["read", "reveal", "write"] }));
    let ci = api.token(json!({ "name": "staging-ci", "environments": ["staging"], "actions": ["read", "reveal"] }));
    // Reach's own rule: a project admin's (a token that only reads and writes there can't).
    let (s, _) = api.req(Method::POST, "/environments/production/reach/cut-off?path=/", Some(json!({ "why": "fake incident" })), Some(&deploy)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(api.call(Method::POST, "/environments/production/reach/cut-off?path=/", Some(json!({ "why": " " }))).await.0, StatusCode::BAD_REQUEST, "it says why");
    let r = cut_off(&api, "path=/", json!({ "why": "incident 7: a fake leak" })).await;
    assert_eq!((ids(&r["tokens"]), r["batches"].as_u64(), r["failed"].clone()), (vec!["deploy"], Some(1), json!([])), "{r}");
    assert_eq!(api.req(Method::GET, "/environments/production/values", None, Some(&deploy)).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(api.req(Method::GET, "/environments/staging/values", None, Some(&ci)).await.0, StatusCode::OK, "a token that didn't reach it still works");
    // One audit row names what was cut and why; a second call finds nothing left.
    let audit = api.ok(Method::GET, "/audit?action=reach.cut_off", None).await;
    assert_eq!(audit.as_array().unwrap().len(), 1);
    assert!(audit[0]["summary"].as_str().unwrap().contains("1 token") && audit[0]["summary"].as_str().unwrap().contains("incident 7"), "{audit}");
    let again = cut_off(&api, "path=/", json!({ "why": "incident 7: a fake leak" })).await;
    assert_eq!((again["tokens"].clone(), again["batches"].clone()), (json!([]), json!(0)));

    // An identity: its logins end and it doesn't log in again, until an admin enables it.
    let issuer = Issuer::new();
    *api.sent.1.lock().unwrap() = Some(issuer.jwks());
    let i = api.ok(Method::POST, "/identities", Some(json!({ "name": "deploy", "issuer": ISSUER, "audience": "roll", "subject": "repo:acme/web:*", "environments": ["production"], "actions": ["read", "reveal"] }))).await;
    let id = i["id"].as_str().unwrap().to_string();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let login = || api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": id, "token": issuer.sign(json!({ "iss": ISSUER, "aud": "roll", "sub": "repo:acme/web:ref:refs/heads/main", "exp": now + 300, "iat": now })) })));
    let (s, l) = login().await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let r = cut_off(&api, "path=/", json!({ "why": "fake incident" })).await;
    assert_eq!((ids(&r["identities"]), r["logins"].as_u64()), (vec!["deploy (https://token.actions.githubusercontent.com repo:acme/web:*)"], Some(1)), "{r}");
    assert_eq!(api.req(Method::GET, "/environments/production/values", None, l["token"].as_str()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(login().await.0, StatusCode::FORBIDDEN, "it doesn't log in again");
    api.ok(Method::PATCH, &format!("/identities/{id}"), Some(json!({ "disabled": false }))).await;
    assert_eq!(login().await.0, StatusCode::OK);

    // A dynamic lease, revoked at the product.
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/TEMP_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic" } }))).await;
    api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web" }))).await;
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), 1);
    let r = cut_off(&api, "path=/&key=TEMP_KEY", json!({ "why": "fake incident" })).await;
    assert_eq!(ids(&r["leases"]), ["TEMP_KEY for app:web"], "{r}");
    assert!(api.fake.live_keys.lock().unwrap().is_empty(), "the product revoked it");
    assert!(api.ok(Method::GET, "/leases", None).await[0]["revoked_at"].is_i64());

    // The key's shares expire (one that doesn't say where it came from stays), the folder unshared.
    let share = |from: Value| json!({ "ciphertext": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "note": "fake", "from": from });
    let made = api.ok(Method::POST, "/shares", Some(share(json!({ "environment": "production", "key": "STRIPE_KEY" })))).await;
    let other = api.ok(Method::POST, "/shares", Some(share(Value::Null))).await;
    let (_, p) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "platform" }))).await;
    api.ok(Method::PUT, "/environments/production/exports?path=/", Some(json!([{ "project": p["id"] }]))).await;
    let reach = api.ok(Method::GET, "/environments/production/reach?path=/&key=STRIPE_KEY", None).await;
    assert_eq!((reach["shares"].as_array().unwrap().len(), reach["unattributed_shares"].as_u64()), (1, Some(1)), "{reach}");
    let r = cut_off(&api, "path=/&key=STRIPE_KEY", json!({ "why": "fake incident" })).await;
    assert_eq!((r["shares"][0]["id"].clone(), r["projects"].clone()), (made["id"].clone(), json!([p["id"]])), "{r}");
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/shares/{}", made["id"].as_str().unwrap()), None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/shares/{}", other["id"].as_str().unwrap()), None).await.0, StatusCode::OK);
    assert_eq!(api.ok(Method::GET, "/environments/production/exports?path=/", None).await, json!([]));

    // A sync pauses until an admin resumes it.
    api.set("production", "DB_URL", "postgres://fake-db").await;
    let s = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "x" } }))).await;
    let id = s["id"].as_str().unwrap().to_string();
    let r = cut_off(&api, "path=/", json!({ "why": "fake incident", "tokens": false })).await;
    assert_eq!(r["syncs"][0]["id"], s["id"], "{r}");
    api.set("production", "DB_URL", "postgres://fake-db-2").await;
    api.secrets.sweep().unwrap();
    assert!(api.sync.pushes.lock().unwrap().is_empty(), "a paused sync pushes nothing");
    let (st, e) = api.call(Method::POST, &format!("/syncs/{id}/run"), None).await;
    assert_eq!((st, e["code"].as_str()), (StatusCode::CONFLICT, Some("paused")));
    api.ok(Method::PATCH, &format!("/syncs/{id}"), Some(json!({ "paused": false }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1, "resumed, what changed goes out");

    // Reach lists the folder's live placeholders (one resolved through an environment based on
    // production is still production's key's), and a cut-off ends them without a freeze. An
    // untrusted preview reads its base only where that isn't protected.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;
    api.set("production", "STRIPE_KEY", "sk_test_fake_cut").await;
    api.ok(Method::PUT, "/environments/production/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"] }))).await;
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pr-9", "base": "production" }))).await;
    let r = api.ok(Method::POST, "/environments/pr-9/resolve", Some(json!({ "consumer": "preview:pr-9", "untrusted": true, "placeholders": true }))).await;
    let ph = r["values"]["STRIPE_KEY"].as_str().unwrap().to_string();
    let reach = api.ok(Method::GET, "/environments/production/reach?key=STRIPE_KEY", None).await;
    let listed = &reach["placeholders"][0];
    assert_eq!((listed["key"].as_str(), listed["consumer"].as_str(), listed["through"].as_str()), (Some("STRIPE_KEY"), Some("preview:pr-9"), Some("pr-9:/")), "{reach}");
    let cut = cut_off(&api, "path=/&key=STRIPE_KEY", json!({ "why": "fake incident" })).await;
    assert_eq!((cut["placeholders"].as_array().unwrap().len(), cut["frozen"].as_bool()), (1, Some(false)), "{cut}");
    let at = Position { place: Place::Header, name: "authorization", value: &ph };
    assert_eq!(api.secrets.substitute(&ph, "preview:pr-9", "api.stripe.com", at).unwrap_err(), Refusal::Revoked);
    assert!(api.ok(Method::GET, "/environments/production/reach", None).await["placeholders"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn a_projects_admin_cuts_off_only_its_own_tokens_and_leaves_the_operators_to_the_operator() {
    let api = Api::new().await;
    let (_, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "ada-shop" }))).await;
    let mine = mine["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{mine}{rest}");
    api.as_ada(Method::PUT, &at("/environments/production/secrets/STRIPE_KEY"), Some(json!({ "value": "sk_test_fake" }))).await;
    // The operator's CI token reaches every project's secrets; hers names only her project.
    let everywhere = roll_auth::scope::Rule { product: "secrets".into(), resources: roll_auth::scope::Resources::All, environments: None, paths: None, unprotected: false, keys: None, hours: None, quota: None, within: None, actions: BTreeMap::from([(roll_auth::scope::Action::Read, roll_auth::scope::Effect::Allow)]) };
    let (_, ops) = api.gate.grant("operator-ci", everywhere, None);
    let confined = |name: &str| api.gate.grant(name, roll_secrets::access::rule(&mine, None, None, &[roll_secrets::Action::Read]), None).1;
    let ci = confined("ada-ci");
    let live = |id: &str| api.gate.tokens.lock().unwrap().values().any(|g| &*g.id == id);
    let beyond = "reaches beyond this project: the operator revokes it";
    let (_, reach) = api.as_ada(Method::GET, &at("/environments/production/reach?path=/"), None).await;
    let marked: Vec<(&str, &Value)> = reach["tokens"].as_array().unwrap().iter().map(|h| (h["name"].as_str().unwrap(), &h["skipped"])).collect();
    assert_eq!(marked.len(), 2, "{reach}");
    assert!(marked.contains(&("operator-ci", &json!(beyond))) && marked.contains(&("ada-ci", &Value::Null)), "{reach}");
    // Her cut-off revokes her project's token and lists the operator's, which keeps working.
    let (s, r) = api.as_ada(Method::POST, &at("/environments/production/reach/cut-off?path=/"), Some(json!({ "why": "fake incident" }))).await;
    assert_eq!(s, StatusCode::OK, "{r}");
    assert_eq!((ids(&r["tokens"]), r["skipped"].clone()), (vec!["ada-ci"], json!([{ "id": ops, "name": "operator-ci", "why": beyond }])), "{r}");
    assert!(live(&ops) && !live(&ci));
    // The operator's same cut-off revokes both kinds.
    let ci = confined("ada-ci-2");
    let r = api.ok(Method::POST, &at("/environments/production/reach/cut-off?path=/"), Some(json!({ "why": "fake incident" }))).await;
    let mut cut = ids(&r["tokens"]);
    cut.sort();
    assert_eq!((cut, r["skipped"].clone()), (vec!["ada-ci-2", "operator-ci"], json!([])), "{r}");
    assert!(!live(&ops) && !live(&ci));
}

#[tokio::test]
async fn a_frozen_folder_answers_423_to_readers_and_lets_its_admins_through() {
    let api = Api::new().await;
    // Ada's own project: she administers it as a signed-in person, the operator as everyone's.
    let (_, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "ada-shop" }))).await;
    let mine = mine["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{mine}{rest}");
    api.as_ada(Method::PUT, &at("/environments/production/secrets/STRIPE_KEY"), Some(json!({ "value": "sk_test_fake_prod" }))).await;
    let reader = api.gate.issue("web", roll_secrets::access::rule(&mine, Some(vec!["production".into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), None);
    let (s, r) = api.as_ada(Method::POST, &at("/environments/production/reach/cut-off?path=/"), Some(json!({ "why": "fake incident", "tokens": false, "freeze": true }))).await;
    assert_eq!((s, r["frozen"].clone()), (StatusCode::OK, json!(true)), "{r}");
    let values = at("/environments/production/values");
    let (s, e) = api.req(Method::GET, &values, None, Some(&reader)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::LOCKED, Some("frozen")), "{e}");
    // A sync isn't an admin, whoever made it: one made after the freeze pushes nothing.
    let (s, sync) = api.as_ada(Method::POST, &at("/syncs"), Some(json!({ "environment": "production", "kind": "fake", "target": { "name": "x" } }))).await;
    assert!(s.is_success(), "{s} {sync}");
    api.secrets.sweep().unwrap();
    assert!(api.sync.pushes.lock().unwrap().is_empty(), "a sync doesn't read past a freeze");
    // Its admins still read and write, so they can rotate: the person, and the operator.
    assert_eq!(api.as_ada(Method::GET, &values, None).await.1["values"]["STRIPE_KEY"], "sk_test_fake_prod");
    assert_eq!(api.ok(Method::GET, &values, None).await["values"]["STRIPE_KEY"], "sk_test_fake_prod");
    api.as_ada(Method::PUT, &at("/environments/production/secrets/STRIPE_KEY"), Some(json!({ "value": "sk_test_fake_rotated" }))).await;
    assert_eq!(api.as_ada(Method::DELETE, &at("/environments/production/reach/cut-off?path=/"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.req(Method::GET, &values, None, Some(&reader)).await.0, StatusCode::OK);
}

/// A reference named for one request and kept by nothing (roll apps' Cloudflare token): read
/// once as the caller, audited as their use of it naming the resource, under `bind_ref`'s checks
/// (reveal there, no untrusted caller), with no maker recorded, audited with the fixed host it
/// goes to; a sensitive key only for that host, by its folder admin's opt-in for that one use.
#[tokio::test]
async fn a_reference_read_once_reads_as_the_caller_and_is_audited_as_theirs() {
    use roll_secrets::{Refusal, ResourceRef};
    let api = Api::new().await;
    let s = api.secrets.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/service/web", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let web = ResourceRef::new(roll_workspace::Kind::Service, "web");
    api.set("production", "CF_TOKEN", "fake-cf").await;
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "CF_SENSITIVE", "value": "fake-cf-kept", "tags": ["sensitive"] }] }))).await;
    let token = |envs: &str| {
        let (secret, id) = api.gate.grant("dns", roll_secrets::access::rule(&api.project, Some(vec![envs.into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), None);
        let grant = api.gate.tokens.lock().unwrap()[&secret].clone();
        (s.caller_of(false, None, Some(&grant)).unwrap(), id)
    };
    let (prod, id) = token("production");
    let once = s.use_once(&web, "roll://production/CF_TOKEN", &prod, "apps.dns", "writing a domain's records", None).unwrap();
    assert_eq!(once.value.expose(), "fake-cf");
    let audit = api.ok(Method::GET, "/audit?action=secrets.use", None).await;
    assert_eq!(audit[0]["actor"].as_str(), Some(format!("token:{id}").as_str()), "{audit}");
    assert!(audit[0]["summary"].as_str().unwrap().contains("apps:service:web"), "{audit}");
    let cf = Some("https://api.cloudflare.com/client/v4");
    let summary = || async { api.ok(Method::GET, "/audit?action=secrets.use", None).await[0]["summary"].as_str().unwrap().to_string() };
    s.use_once(&web, "roll://production/CF_TOKEN", &prod, "apps.dns", "writing a domain's records", cf).unwrap();
    assert!(summary().await.ends_with(", sent only to https://api.cloudflare.com/client/v4"));

    // A sensitive key: only once its folder's admin opts it in for the one use (a writer can't),
    // audited as both.
    let refused = s.use_once(&web, "roll://production/CF_SENSITIVE", &prod, "apps.dns", "writing a domain's records", cf).unwrap_err();
    assert!(matches!(refused, Refusal::Unusable(_)), "{refused}");
    let opt_in = json!({ "ops": [{ "op": "set", "key": "CF_SENSITIVE", "tags": ["sensitive", "use-apps-dns"] }] });
    let writer = api.token(json!({ "name": "writer", "actions": ["read", "reveal", "write"] }));
    let (status, body) = api.req(Method::POST, "/environments/production/changes", Some(opt_in.clone()), Some(&writer)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    api.ok(Method::POST, "/environments/production/changes", Some(opt_in)).await;
    let wrote = api.ok(Method::GET, "/audit?action=secrets.write", None).await;
    assert!(wrote[0]["summary"].as_str().unwrap().ends_with("; CF_SENSITIVE opted in for use-apps-dns"), "{wrote}");
    let once = s.use_once(&web, "roll://production/CF_SENSITIVE", &prod, "apps.dns", "writing a domain's records", cf).unwrap();
    assert_eq!(once.value.expose(), "fake-cf-kept");
    assert!(summary().await.ends_with(", a sensitive key, opted in for apps.dns, sent only to https://api.cloudflare.com/client/v4"));

    // Still never: another use, no fixed host, another environment's token, an untrusted caller.
    let untrusted = s.untrusted(&api.project, &prod).unwrap();
    for (caller, reference, use_id, to) in [(&prod, "roll://production/CF_SENSITIVE", "apps.mail", cf), (&prod, "roll://production/CF_SENSITIVE", "apps.dns", None), (&token("staging").0, "roll://production/CF_TOKEN", "apps.dns", cf), (&untrusted, "roll://production/CF_TOKEN", "apps.dns", None), (&untrusted, "roll://production/CF_SENSITIVE", "apps.dns", cf)] {
        let refused = s.use_once(&web, reference, caller, use_id, "writing a domain's records", to).unwrap_err();
        assert!(matches!(refused, Refusal::NotAllowed(_) | Refusal::Unusable(_)) && !refused.to_string().contains("fake-"), "{refused}");
    }

    // A promote moves values, not who may use them: a writer's onto the opted-in key goes through
    // and the opt-in stays.
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "CF_SENSITIVE", "value": "fake-cf-staged", "tags": ["sensitive"] }] }))).await;
    let (status, body) = api.req(Method::POST, "/environments/production/promote?from=staging", Some(json!({})), Some(&writer)).await;
    assert!(status.is_success(), "{body}");
    let once = s.use_once(&web, "roll://production/CF_SENSITIVE", &prod, "apps.dns", "writing a domain's records", cf).unwrap();
    assert_eq!(once.value.expose(), "fake-cf-staged");

    // An opt-in by change request applies once a folder's admin approves it, whoever applies it,
    // and the audit row names the approver. An approver removed from the project since, or an admin
    // demoted since, counts for nothing: not toward the gate, and not as the opt-in's authority.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let (_, r) = api.req(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "CF_TOKEN", "tags": ["use-apps-dns"] }] })), Some(&writer)).await;
    let id = r["id"].as_str().unwrap();
    let approve = async |who: &str| {
        api.member(who, "admin", None).await;
        let (status, r) = api.as_member(who, Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
        assert_eq!((status, r["state"].as_str()), (StatusCode::OK, Some("approved")), "{r}");
    };
    approve("former").await;
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{}/members/usr_former", api.project), None).await.0, StatusCode::NO_CONTENT);
    let apply = async || api.req(Method::POST, &format!("/environments/production/requests/{id}/apply"), None, Some(&writer)).await;
    let (status, r) = apply().await;
    assert_eq!((status, r["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{r}");
    let (status, r) = api.signed_in("root", true, Method::POST, &format!("/v1/secrets/projects/{}/environments/production/requests/{id}/review", api.project), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((status, r["reviews"][1]["by"].as_str()), (StatusCode::OK, Some("usr_root")), "{r}");
    *api.people.root_demoted.lock().unwrap() = true;
    let (status, r) = apply().await;
    assert_eq!((status, r["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{r}");
    approve("lead").await;
    let (status, r) = api.req(Method::POST, &format!("/environments/production/requests/{id}/apply"), None, Some(&writer)).await;
    assert_eq!((status, r["state"].as_str()), (StatusCode::OK, Some("applied")), "{r}");
    let applied = api.ok(Method::GET, "/audit?action=secrets.request", None).await;
    assert!(applied[0]["summary"].as_str().unwrap().contains("; CF_TOKEN opted in for use-apps-dns (approved by usr_lead"), "{applied}");
}

#[tokio::test]
async fn a_reference_a_person_chose_reads_only_what_they_may_reveal_now() {
    use roll_secrets::{Caller, Refusal, ResourceRef};
    use roll_workspace::Kind;
    let api = Api::new().await;
    let s = api.secrets.clone();
    let session = |user: &str, admin: bool| roll_auth::SignedIn { user: format!("usr_{user}"), handle: user.into(), admin, code_owner: None, fresh_until: 0, session: format!("ses_{user}") };
    let as_root = s.caller_of(true, Some(&session("root", true)), None).unwrap();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/logs", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let logs = ResourceRef::new(Kind::Search, "logs");
    api.set("production", "AWS_KEY", "fake-aws").await;
    api.ok(Method::POST, "/environments/production/changes", Some(json!({ "ops": [{ "op": "set", "key": "STRIPE_KEY", "value": "fake-stripe", "tags": ["sensitive"] }, { "op": "set", "key": "WRAPPED", "value": "Bearer ${STRIPE_KEY}" }] }))).await;

    // A sensitive key is refused when it's chosen, even by an admin, and through a reference in a
    // value when it's read (a bind decrypts nothing); an operator-written target still reads it.
    let refused = s.bind_ref(&logs, "roll://production/STRIPE_KEY", &as_root).unwrap_err();
    assert!(matches!(refused, Refusal::Unusable(_)) && !refused.to_string().contains("fake-"), "{refused}");
    let wrapped = s.bind_ref(&logs, "roll://production/WRAPPED", &as_root).unwrap();
    let refused = s.resolve_as(&logs, "roll://production/WRAPPED", &wrapped).unwrap_err();
    assert!(matches!(refused, Refusal::Unusable(_)) && !refused.to_string().contains("fake-"), "{refused}");
    assert_eq!(s.resolve_for(&logs, "roll://production/STRIPE_KEY").unwrap().value.expose(), "fake-stripe");
    // A workload identity's login can't choose one: it ends with its token.
    let mut login = Caller::operator();
    login.principal = "identity:idn_1".into();
    assert!(matches!(s.bind_ref(&logs, "roll://production/AWS_KEY", &login), Err(Refusal::Failed(roll_secrets::Error::BadRequest(_)))));

    // roll apps' git login, named by a deployer of production (apps checked deploy): a sensitive
    // production key reads as the service's runtime there, audited as that, for them.
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/service/web", api.project), Some(json!({ "x": 1, "y": 0 }))).await;
    let web = ResourceRef::new(Kind::Service, "web");
    let git = "roll://production/STRIPE_KEY";
    let deployer = s.bind_ref_runtime(&web, git, &as_root, "production").unwrap();
    assert_eq!(serde_json::to_value(&deployer).unwrap(), json!("usr_root@runtime:production"));
    assert_eq!(s.resolve_as(&web, git, &deployer).unwrap().value.expose(), "fake-stripe");
    assert!(s.digest_as(&web, git, &deployer).is_ok());
    let audit = api.ok(Method::GET, "/audit?action=secrets.resolve", None).await;
    assert_eq!(audit[0]["actor"].as_str(), Some("apps:service:web (runtime read for usr_root)"), "{audit}");
    assert!(matches!(s.bind_ref_runtime(&web, git, &login, "production"), Err(Refusal::Failed(roll_secrets::Error::BadRequest(_)))));
    // Any other environment keeps the maker's rules, and a runtime binding reads only its own.
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "STRIPE_KEY", "value": "fake-stripe-staging", "tags": ["sensitive"] }] }))).await;
    let refused = s.bind_ref_runtime(&web, "roll://staging/STRIPE_KEY", &as_root, "production").unwrap_err();
    assert!(matches!(refused, Refusal::Unusable(_)) && !refused.to_string().contains("fake-"), "{refused}");
    let refused = s.resolve_as(&web, "roll://staging/STRIPE_KEY", &deployer).unwrap_err();
    assert!(matches!(refused, Refusal::NotAllowed(_)) && !refused.to_string().contains("fake-"), "{refused}");

    // An admin's session is kept as the person, and the read is audited as the resource, for them.
    let reference = "roll://production/AWS_KEY";
    let root = s.bind_ref(&logs, reference, &as_root).unwrap();
    assert_eq!(serde_json::to_value(&root).unwrap(), json!("usr_root"));
    assert_eq!(s.resolve_as(&logs, reference, &root).unwrap().value.expose(), "fake-aws");
    let audit = api.ok(Method::GET, "/audit?action=secrets.resolve", None).await;
    assert_eq!(audit[0]["actor"].as_str(), Some("search:search:logs"), "{audit}");
    assert!(audit[0].to_string().contains("usr_root"), "{audit}");
    // Tagged sensitive later: the next read is refused, the digest the same way.
    api.set("production", "LATER_KEY", "fake-later").await;
    let later = s.bind_ref(&logs, "roll://production/LATER_KEY", &as_root).unwrap();
    assert!(s.resolve_as(&logs, "roll://production/LATER_KEY", &later).is_ok());
    api.ok(Method::PUT, "/environments/production/secrets/LATER_KEY", Some(json!({ "tags": ["sensitive"] }))).await;
    assert!(matches!(s.resolve_as(&logs, "roll://production/LATER_KEY", &later), Err(Refusal::Unusable(_))));
    assert!(matches!(s.digest_as(&logs, "roll://production/LATER_KEY", &later), Err(Refusal::Unusable(_))));
    // Demoted, or unable to sign in: refused until they're an admin again.
    for flag in [&api.people.root_demoted, &api.people.root_disabled] {
        *flag.lock().unwrap() = true;
        let refused = s.resolve_as(&logs, reference, &root).unwrap_err();
        assert!(matches!(refused, Refusal::MakerUnreachable(_)), "{refused}");
        assert!(matches!(s.digest_as(&logs, reference, &root), Err(Refusal::MakerUnreachable(_))));
        *flag.lock().unwrap() = false;
    }
    assert!(s.resolve_as(&logs, reference, &root).is_ok());
    // An incident's freeze stops what anyone chose, an admin too (#304): their session reads past
    // it, a reference they chose doesn't, nor a runtime binding. Unfrozen, both read again.
    let runtime = s.bind_ref_runtime(&web, reference, &as_root, "production").unwrap();
    let r = cut_off(&api, "path=/", json!({ "why": "fake incident", "tokens": false, "freeze": true })).await;
    assert_eq!(r["frozen"], json!(true), "{r}");
    for (resource, maker) in [(&logs, &root), (&web, &runtime)] {
        let refused = s.resolve_as(resource, reference, maker).unwrap_err();
        assert!(matches!(refused, Refusal::Failed(roll_secrets::Error::Frozen(_))) && !refused.to_string().contains("fake-"), "{refused}");
        assert!(s.digest_as(resource, reference, maker).is_err());
    }
    assert_eq!(api.ok(Method::GET, "/environments/production/values", None).await["values"]["AWS_KEY"], "fake-aws");
    api.ok(Method::DELETE, "/environments/production/reach/cut-off?path=/", None).await;
    assert!(s.resolve_as(&logs, reference, &root).is_ok() && s.resolve_as(&web, reference, &runtime).is_ok());

    // An untrusted copy (a branch of the cluster) never gets a protected value.
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    assert!(s.resolve_as(&logs, reference, &root).is_ok());
    let branch = logs.clone().untrusted();
    assert!(matches!(s.resolve_as(&branch, reference, &root), Err(Refusal::Protected(_))));
    assert!(matches!(s.bind_ref(&branch, reference, &as_root), Err(Refusal::Protected(_))));
    // Nor a runtime binding: an untrusted copy of the service reads as an untrusted caller.
    let runtime = s.bind_ref_runtime(&web, reference, &as_root, "production").unwrap();
    assert_eq!(s.resolve_as(&web, reference, &runtime).unwrap().value.expose(), "fake-aws");
    let copy = web.clone().untrusted();
    assert!(matches!(s.resolve_as(&copy, reference, &runtime), Err(Refusal::Protected(_))));
    assert!(matches!(s.bind_ref_runtime(&copy, reference, &as_root, "production"), Err(Refusal::Protected(_))));
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;

    // A staging-only token can't reach production through staging's import, though the
    // resource's runtime would read it there.
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(json!([{ "environment": "production", "path": "/" }]))).await;
    let staging = "roll://staging/AWS_KEY";
    assert_eq!(s.resolve_for(&logs, staging).unwrap().value.expose(), "fake-aws");
    let (secret, _) = api.gate.grant("staging only", roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), None);
    let grant = api.gate.tokens.lock().unwrap()[&secret].clone();
    let token = s.caller_of(false, None, Some(&grant)).unwrap();
    assert!(matches!(s.bind_ref(&logs, "roll://production/AWS_KEY", &token), Err(Refusal::NotAllowed(_))));
    let refused = s.bind_ref(&logs, staging, &token).unwrap_err();
    assert!(matches!(refused, Refusal::NoSuchKey(_)) && !refused.to_string().contains("fake-"), "{refused}");
    // Set in staging itself, it's the token's to choose; revoked, the reference stops.
    api.set("staging", "AWS_KEY", "fake-staging").await;
    let by_token = s.bind_ref(&logs, staging, &token).unwrap();
    assert_eq!(s.resolve_as(&logs, staging, &by_token).unwrap().value.expose(), "fake-staging");
    api.gate.tokens.lock().unwrap().remove(&secret);
    assert!(matches!(s.resolve_as(&logs, staging, &by_token), Err(Refusal::MakerUnreachable(_))));

    // A person's own project: her reference reads while she's in it, and stops once she isn't.
    let (_, mine) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "mine" }))).await;
    let mine = mine["id"].as_str().unwrap().to_string();
    api.as_ada(Method::PUT, &format!("/v1/workspace/projects/{mine}/resources/repo/ada%2Fsite"), Some(json!({ "x": 0, "y": 0 }))).await;
    let (st, e) = api.as_ada(Method::PUT, &format!("/v1/secrets/projects/{mine}/environments/production/secrets/DEPLOY_KEY"), Some(json!({ "value": "fake-ada" }))).await;
    assert!(st.is_success(), "{e}");
    let site = ResourceRef::new(Kind::Repo, "ada/site");
    let as_ada = s.caller_of(false, Some(&session("ada", false)), None).unwrap();
    let ada = s.bind_ref(&site, "roll://production/DEPLOY_KEY", &as_ada).unwrap();
    assert_eq!(s.resolve_as(&site, "roll://production/DEPLOY_KEY", &ada).unwrap().value.expose(), "fake-ada");
    // Her roll code owner's reviewer key: through the project holding one of her repos, read in
    // reach as `code:review:ada`. Nobody else's owner reads it.
    let review = ResourceRef::code_owner("ada");
    let reviewer = s.bind_ref(&review, "roll://production/DEPLOY_KEY", &as_ada).unwrap();
    assert_eq!(s.resolve_as(&review, "roll://production/DEPLOY_KEY", &reviewer).unwrap().value.expose(), "fake-ada");
    // One of her agent machines (an endpoint's key): the same project, as `agent:laptop`.
    let laptop = ResourceRef::agent_machine("ada", "laptop");
    let on_laptop = s.bind_ref(&laptop, "roll://production/DEPLOY_KEY", &as_ada).unwrap();
    assert_eq!(s.resolve_as(&laptop, "roll://production/DEPLOY_KEY", &on_laptop).unwrap().value.expose(), "fake-ada");
    let (_, reach) = api.as_ada(Method::GET, &format!("/v1/secrets/projects/{mine}/environments/production/reach?path=/&key=DEPLOY_KEY"), None).await;
    let readers: Vec<&str> = reach["readers"].as_array().unwrap().iter().filter_map(|r| r["actor"].as_str()).collect();
    assert!(readers.contains(&"code:review:ada") && readers.contains(&"agent:laptop"), "{readers:?}");
    assert!(matches!(s.bind_ref(&ResourceRef::code_owner("bob"), "roll://production/DEPLOY_KEY", &as_ada), Err(Refusal::NoProject(_))));
    let (st, e) = api.as_ada(Method::POST, &format!("/v1/secrets/projects/{mine}/environments/production/changes"), Some(json!({ "ops": [{ "op": "set", "key": "GIT_TOKEN", "value": "fake-git", "tags": ["sensitive"] }] }))).await;
    assert!(st.is_success(), "{e}");
    let ada_runtime = s.bind_ref_runtime(&site, "roll://production/GIT_TOKEN", &as_ada, "production").unwrap();
    assert_eq!(s.resolve_as(&site, "roll://production/GIT_TOKEN", &ada_runtime).unwrap().value.expose(), "fake-git");
    // Handed to the operator, without her (docs/members.md: what a person reaches is their
    // memberships now).
    api.ws_db.write(|c| c.execute("UPDATE projects SET owner = '' WHERE id = ?", [&mine])).unwrap();
    api.ws_db.write(|c| c.execute("DELETE FROM members WHERE project_id = ? AND user_id = 'usr_ada'", [&mine])).unwrap();
    let refused = s.resolve_as(&site, "roll://production/DEPLOY_KEY", &ada).unwrap_err();
    assert!(matches!(refused, Refusal::MakerUnreachable(_)), "{refused}");
    let refused = s.resolve_as(&review, "roll://production/DEPLOY_KEY", &reviewer).unwrap_err();
    assert!(matches!(refused, Refusal::MakerUnreachable(_)), "{refused}");
    assert!(matches!(s.digest_as(&laptop, "roll://production/DEPLOY_KEY", &on_laptop), Err(Refusal::MakerUnreachable(_))));
    let refused = s.resolve_as(&site, "roll://production/GIT_TOKEN", &ada_runtime).unwrap_err();
    assert!(matches!(refused, Refusal::MakerUnreachable(_)) && !refused.to_string().contains("fake-"), "{refused}");
}

#[tokio::test]
async fn a_sync_made_from_an_admins_session_acts_as_them_and_stops_when_theyre_demoted() {
    let api = Api::new().await;
    api.set("staging", "PLATFORM_TOKEN", "tok_1").await;
    let (s, made) = api.signed_in("root", true, Method::POST, &format!("/v1/secrets/projects/{}/syncs", api.project), Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!((s, made["created_by"].as_str()), (StatusCode::CREATED, Some("usr_root")), "{made}");
    api.set("staging", "A", "1").await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1);
    // So is a folder they share with another project, a secret request they make, and a share.
    let as_root = async |method: Method, rest: &str, body: Value| api.signed_in("root", true, method, &format!("/v1/secrets/projects/{}{rest}", api.project), Some(body)).await;
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "platform" }))).await;
    let platform = other["id"].as_str().unwrap().to_string();
    let (s, x) = as_root(Method::PUT, "/environments/staging/exports?path=/", json!([{ "project": platform }])).await;
    assert_eq!((s, x[0]["created_by"].as_str()), (StatusCode::OK, Some("usr_root")), "{x}");
    let theirs = format!("/v1/secrets/projects/{platform}/environments/staging");
    api.ok(Method::PUT, &format!("{theirs}/imports?path=/"), Some(json!([{ "project": api.project, "environment": "staging", "path": "/" }]))).await;
    let shared = || async { api.ok(Method::GET, &format!("{theirs}/values"), None).await["values"]["A"].clone() };
    assert_eq!(shared().await, "1");
    let (s, ask) = as_root(Method::POST, "/environments/staging/value-requests?path=/asked", json!({ "keys": ["ASKED"] })).await;
    assert_eq!((s, ask["created_by"].as_str()), (StatusCode::CREATED, Some("usr_root")), "{ask}");
    let (s, share) = as_root(Method::POST, "/shares", json!({ "ciphertext": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "note": "fake" })).await;
    assert_eq!((s, share["created_by"].as_str()), (StatusCode::CREATED, Some("usr_root")), "{share}");
    *api.people.root_demoted.lock().unwrap() = true;
    api.set("staging", "A", "2").await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), 1, "nothing pushed once they're no admin");
    assert_eq!(shared().await, json!(null), "the other project stops reading their folder");
    // Their link's page is the 410, before anyone seals a value, naming no one; the request closes.
    let token = ask["token"].as_str().unwrap();
    let (s, e) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await;
    assert!(s == StatusCode::GONE && !e.to_string().contains("usr_"), "{s} {e}");
    let asked = api.ok(Method::GET, "/value-requests", None).await;
    let asked = asked.as_array().unwrap().iter().find(|r| r["id"] == ask["id"]).unwrap().clone();
    assert!(asked["open"] == false && asked["cancelled_at"].is_i64(), "{asked}");
    assert_eq!(api.call(Method::POST, &format!("/v1/secrets/shares/{}/open", share["id"].as_str().unwrap()), None).await.0, StatusCode::NOT_FOUND, "their share ends unopened");
    // One made as the operator account (the deployment's token, or an admin's session before
    // makers were people) stays as it was, and health says so.
    let old = api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "y", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(old["created_by"], "operator");
    let old_share = api.ok(Method::POST, "/shares", Some(json!({ "ciphertext": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", "note": "fake" }))).await;
    let found = api.ok(Method::GET, "/health", None).await;
    let flagged: std::collections::BTreeSet<&str> = found.as_array().unwrap().iter().filter(|f| f["issue"] == "operator_made").map(|f| f["key"].as_str().unwrap()).collect();
    assert_eq!(flagged, std::collections::BTreeSet::from([old["id"].as_str().unwrap(), old_share["id"].as_str().unwrap()]), "{found}");

}

/// docs/secrets.md, "Adopting what the operator account made": a registration a link acts through
/// and a host binding made as the operator account are `operator_made`, with what to adopt each as;
/// a standing admin who is a person adopts one (it acts as them from then on), audited. The
/// operator account adopts nothing, and what a person made is never adopted.
#[tokio::test]
async fn an_admin_adopts_what_the_operator_account_registered() {
    let api = Api::new().await;
    let ca = api.ok(Method::POST, "/cas", Some(json!({ "name": "mesh", "domains": ["svc.internal"] }))).await;
    let ca_id = ca["id"].as_str().unwrap().to_string();
    api.set("staging", "STRIPE_KEY", "sk_test_fake_adopt").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"] }))).await;
    let adoptable = || async {
        let h = api.ok(Method::GET, "/health", None).await;
        h.as_array().unwrap().iter().filter(|f| f["issue"] == "operator_made").map(|f| (f["adopt"].as_str().unwrap_or_default().to_string(), f["key"].as_str().unwrap().to_string())).collect::<Vec<_>>()
    };
    let found = adoptable().await;
    assert!(found.contains(&("ca".to_string(), ca_id.clone())), "{found:?}");
    let binding = found.iter().find(|(k, _)| k == "host_binding").map(|(_, id)| id.clone()).expect("the host binding");
    let adopt = |kind: &str, id: &str| Some(json!({ "kind": kind, "id": id }));
    assert_eq!(api.call(Method::POST, "/adopt", adopt("ca", &ca_id)).await.0, StatusCode::BAD_REQUEST, "it binds nothing to a person");
    api.member("lead", "admin", None).await;
    let (s, a) = api.as_member("lead", Method::POST, "/adopt", adopt("ca", &ca_id)).await;
    assert_eq!((s, a["by"].as_str()), (StatusCode::OK, Some("usr_lead")), "{a}");
    assert_eq!(api.as_member("lead", Method::POST, "/adopt", adopt("host_binding", &binding)).await.0, StatusCode::OK);
    let left = adoptable().await;
    assert!(!left.iter().any(|(_, id)| *id == ca_id || *id == binding), "{left:?}");
    assert_eq!(api.as_member("lead", Method::POST, "/adopt", adopt("ca", &ca_id)).await.0, StatusCode::NOT_FOUND, "a person's now");
    let audit = api.ok(Method::GET, "/audit?action=registration.adopt", None).await.to_string();
    assert!(audit.contains(&format!("adopted CA {ca_id} made by the operator account: it acts as usr_lead")), "{audit}");
}

/// An answer as the request's page makes it: each value sealed to the request's public key.
fn answer(id: &str, public_key: &str, values: &[(&str, &str)]) -> Value {
    let boxes: serde_json::Map<String, Value> = values
        .iter()
        .map(|(k, v)| (k.to_string(), serde_json::to_value(roll_secrets::crypto::seal_to(public_key, &roll_secrets::value_requests::answer_context(id, k), v.as_bytes()).unwrap()).unwrap()))
        .collect();
    json!({ "values": boxes })
}

/// A secret request (docs/secrets.md, "Asking for a value"): a writer's, answered once by someone
/// outside through a sealed box, landing as a change by the request (or a change request where the
/// folder needs approval, by whoever asked); its link a 410 once answered, expired, cancelled or
/// found leaked. An answer is stored as sent (`${…}` is text) and never replayed.
#[tokio::test]
async fn a_secret_request_lands_an_outside_value_once_as_a_change() {
    let api = Api::new().await;
    // Asking takes `write` on the folder: the answer is written as whoever asked.
    let reader = api.token(json!({ "name": "reader", "actions": ["read"] }));
    let (s, _) = api.req(Method::POST, "/environments/staging/value-requests?path=/vendor", Some(json!({ "keys": ["VENDOR_KEY"] })), Some(&reader)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let r = api.ok(Method::POST, "/environments/staging/value-requests?path=/vendor", Some(json!({ "keys": ["VENDOR_KEY", "VENDOR_SECRET"], "note": "the example vendor's sandbox keys" }))).await;
    let (id, token) = (r["id"].as_str().unwrap().to_string(), r["token"].as_str().unwrap().to_string());
    assert_eq!((r["open"].as_bool(), r["answers_left"].as_i64(), r["expires_at"].as_i64().unwrap() - r["created_at"].as_i64().unwrap()), (Some(true), Some(1), 7 * 86_400_000));
    assert!(token.starts_with("rlq_") && roll_auth::credentials::checksum_ok(&token), "{token}");

    // A reader lists the requests but never their tokens, and the id answers nothing: the same 404
    // as a wrong token or one whose checksum fails, naming none of them.
    let (s, list) = api.req(Method::GET, "/value-requests", None, Some(&reader)).await;
    assert_eq!((s, list[0]["id"].as_str()), (StatusCode::OK, Some(id.as_str())));
    assert!(list[0].get("token").is_none() && list[0].get("link").is_none() && !list.to_string().contains(&token), "{list}");
    let mut bent = token.clone();
    bent.replace_range(bent.len() - 1.., if token.ends_with('a') { "b" } else { "a" });
    let mut misses = Vec::new();
    for t in [id.clone(), bent, roll_auth::credentials::new_secret("rlq_"), "rlq_fake".into()] {
        let (s, e) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{t}/answer"), Some(json!({ "values": {} }))).await;
        let (g, _) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{t}"), None).await;
        assert!(!e.to_string().contains(&t), "{e}");
        misses.push((s, g, e));
    }
    assert!(misses.iter().all(|m| *m == misses[0]) && misses[0].0 == StatusCode::NOT_FOUND && misses[0].1 == StatusCode::NOT_FOUND, "{misses:?}");

    // The page shows the note and the key names, and the key to seal to; looking uses nothing up.
    let (s, peek) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await;
    assert_eq!((s, peek["id"].as_str(), peek["note"].as_str(), peek["keys"].clone()), (StatusCode::OK, Some(id.as_str()), Some("the example vendor's sandbox keys"), json!(["VENDOR_KEY", "VENDOR_SECRET"])));
    assert!(peek.get("environment").is_none() && peek.get("created_by").is_none(), "the page names nothing about the project: {peek}");
    let public = peek["public_key"].as_str().unwrap().to_string();
    // A box sealed for another key, or a missing key, is refused and uses nothing up.
    let mut swapped = answer(&id, &public, &[("VENDOR_KEY", "fake-key-1"), ("VENDOR_SECRET", "fake-secret-1")]);
    swapped["values"]["VENDOR_KEY"] = swapped["values"]["VENDOR_SECRET"].clone();
    let (s, e) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(swapped)).await;
    assert!(s == StatusCode::BAD_REQUEST && !e.to_string().contains("fake-secret-1"), "{s} {e}");
    let (s, _) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(answer(&id, &public, &[("VENDOR_KEY", "fake-key-1")]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, body) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(answer(&id, &public, &[("VENDOR_KEY", "fake-key-1"), ("VENDOR_SECRET", "fake-secret-1")]))).await;
    assert_eq!((s, body), (StatusCode::NO_CONTENT, Value::String(String::new())), "the answer shows nothing back");
    let values = api.values("staging", "/vendor").await;
    assert_eq!((values["values"]["VENDOR_KEY"].as_str(), values["values"]["VENDOR_SECRET"].as_str()), (Some("fake-key-1"), Some("fake-secret-1")));
    let changes = api.ok(Method::GET, "/environments/staging/changes", None).await;
    assert_eq!(changes[0]["by"], format!("request:{id}"));
    assert!(changes[0]["message"].as_str().unwrap().contains("asked by operator"), "{}", changes[0]);

    // Answered once: the link is a 410 now, for the page and for another answer.
    let (s, e) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(answer(&id, &public, &[("VENDOR_KEY", "fake-key-2"), ("VENDOR_SECRET", "fake-secret-2")]))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::GONE, Some("gone")));
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await.0, StatusCode::GONE);
    assert_eq!(api.values("staging", "/vendor").await["values"]["VENDOR_KEY"], "fake-key-1");
    let list = api.ok(Method::GET, "/value-requests", None).await;
    assert_eq!((list[0]["open"].as_bool(), list[0]["outcome"]["change"].as_i64()), (Some(false), changes[0]["seq"].as_i64()));
    let audit = api.ok(Method::GET, "/audit?action=value_request", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|a| a["action"].as_str().unwrap()).collect();
    assert_eq!(actions, ["value_request.answer", "value_request.create"]);
    assert!(!audit.to_string().contains("fake-key-1") && !list.to_string().contains("fake-key-1"));

    // An expired request, and a cancelled one, are 410s too.
    let late = api.ok(Method::POST, "/environments/staging/value-requests", Some(json!({ "keys": ["LATE"], "ttl_minutes": 60 }))).await;
    let (late_id, late_token) = (late["id"].as_str().unwrap(), late["token"].as_str().unwrap());
    api.db.write(|c| c.execute("UPDATE value_requests SET expires_at = 1 WHERE id = ?", [late_id])).unwrap();
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/value-requests/{late_token}"), None).await.0, StatusCode::GONE);
    let gone = api.ok(Method::POST, "/environments/staging/value-requests", Some(json!({ "keys": ["NEVER"] }))).await;
    let (gone_id, gone_token) = (gone["id"].as_str().unwrap(), gone["token"].as_str().unwrap());
    let (_, peek) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{gone_token}"), None).await;
    let (s, _) = api.req(Method::DELETE, &format!("/value-requests/{gone_id}"), None, Some(&reader)).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "only whoever asked, or an admin");
    let (s, _) = api.call(Method::DELETE, &format!("/value-requests/{gone_id}"), None).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{gone_token}/answer"), Some(answer(gone_id, peek["public_key"].as_str().unwrap(), &[("NEVER", "fake")]))).await;
    assert_eq!(s, StatusCode::GONE);
    // A token found leaked (a landing, GitHub's secret scanning) cancels its request.
    let leaked = api.ok(Method::POST, "/environments/staging/value-requests", Some(json!({ "keys": ["LEAKED"] }))).await;
    let leaked_token = leaked["token"].as_str().unwrap();
    assert_eq!(api.secrets.cancel_leaked_value_request(leaked_token, "found in a test"), Some(format!("secret request {}", leaked["id"].as_str().unwrap())));
    assert_eq!(api.call(Method::GET, &format!("/v1/secrets/value-requests/{leaked_token}"), None).await.0, StatusCode::GONE);
    assert_eq!(api.secrets.cancel_leaked_value_request(leaked_token, "again"), None, "once");
    // roll-access not answering for a moment isn't its asker gone: the page is an error a retry
    // gets past, and the request stays open. Only an asker who's really gone closes it.
    let asker = api.token(json!({ "name": "asker", "actions": ["read", "write"] }));
    let (s, flaky) = api.req(Method::POST, "/environments/staging/value-requests", Some(json!({ "keys": ["FLAKY"] })), Some(&asker)).await;
    assert_eq!(s, StatusCode::CREATED, "{flaky}");
    let page = format!("/v1/secrets/value-requests/{}", flaky["token"].as_str().unwrap());
    api.gate.down.store(true, std::sync::atomic::Ordering::SeqCst);
    let (s, e) = api.call(Method::GET, &page, None).await;
    assert_eq!(s, StatusCode::INTERNAL_SERVER_ERROR, "{e}");
    api.gate.down.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(api.call(Method::GET, &page, None).await.0, StatusCode::OK, "still open once roll-access answers");
    api.gate.tokens.lock().unwrap().retain(|secret, _| *secret != asker);
    assert_eq!(api.call(Method::GET, &page, None).await.0, StatusCode::GONE, "its asker's token revoked");
    // A workload identity's login can't ask: nothing answers as it once its token ends.
    let mut login = roll_secrets::Caller::operator();
    login.principal = "identity:idn_1".into();
    let refused = api.secrets.create_value_request(&api.project, "staging", "/", serde_json::from_value(json!({ "keys": ["FROM_CI"] })).unwrap(), &login);
    assert!(matches!(refused, Err(roll_secrets::Error::Forbidden(_))), "{refused:?}");

    // An answer is stored as sent, never as a reference, and never replayed.
    api.set("production", "DB_PASSWORD", "fake-production-password").await;
    let r = api.ok(Method::POST, "/environments/staging/value-requests?path=/vendor", Some(json!({ "keys": ["VENDOR_KEY"], "answers": 3 }))).await;
    let (id, token) = (r["id"].as_str().unwrap().to_string(), r["token"].as_str().unwrap().to_string());
    let (_, peek) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await;
    let public = peek["public_key"].as_str().unwrap().to_string();
    let url = format!("/v1/secrets/value-requests/{token}/answer");

    // An outsider's `${…}` is text, not a reference: a broad reader never gets production's value.
    let sent = answer(&id, &public, &[("VENDOR_KEY", "${production.DB_PASSWORD}")]);
    assert_eq!(api.call(Method::POST, &url, Some(sent.clone())).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.values("staging", "/vendor").await["values"]["VENDOR_KEY"], "${production.DB_PASSWORD}");
    let meta = api.ok(Method::GET, "/environments/staging/secrets/VENDOR_KEY?path=/vendor", None).await;
    assert!(meta["refs"].as_array().is_none_or(|r| r.is_empty()), "{meta}");

    // The same boxes again are refused and use nothing up, with their version changed too.
    let (s, e) = api.call(Method::POST, &url, Some(sent.clone())).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("conflict")), "{e}");
    let mut renumbered = sent;
    renumbered["values"]["VENDOR_KEY"]["v"] = json!(2);
    assert_eq!(api.call(Method::POST, &url, Some(renumbered)).await.0, StatusCode::BAD_REQUEST);
    let listed = api.ok(Method::GET, "/value-requests", None).await;
    assert_eq!(listed.as_array().unwrap().iter().find(|r| r["id"] == id.as_str()).unwrap()["answers_left"], 2);

    // The request's own count stops a sixth attempt in the minute, whatever else is asked for.
    for _ in 0..2 {
        assert_eq!(api.call(Method::POST, &url, Some(json!({ "values": {} }))).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(api.call(Method::POST, &url, Some(answer(&id, &public, &[("VENDOR_KEY", "fake-key")]))).await.0, StatusCode::TOO_MANY_REQUESTS);

    // Into a folder that needs approval, an answer opens a change request by whoever asked.
    api.ok(Method::PUT, "/environments/production/folder-policies?path=/payments", Some(json!({ "approvals": 1 }))).await;
    let r = api.ok(Method::POST, "/environments/production/value-requests?path=/payments", Some(json!({ "keys": ["PSP_KEY"] }))).await;
    let (id, token) = (r["id"].as_str().unwrap(), r["token"].as_str().unwrap());
    let (_, peek) = api.call(Method::GET, &format!("/v1/secrets/value-requests/{token}"), None).await;
    let (s, _) = api.call(Method::POST, &format!("/v1/secrets/value-requests/{token}/answer"), Some(answer(id, peek["public_key"].as_str().unwrap(), &[("PSP_KEY", "fake-psp-key")]))).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    assert!(api.values("production", "/payments").await["values"].get("PSP_KEY").is_none(), "nothing lands before it's approved");
    let list = api.ok(Method::GET, "/value-requests", None).await;
    let request = list.as_array().unwrap().iter().find(|r| r["id"] == id).unwrap()["outcome"]["request"].as_str().unwrap();
    let cr = api.ok(Method::GET, &format!("/environments/production/requests/{request}"), None).await;
    // By whoever asked, so they can't approve their own answer in.
    assert_eq!((cr["state"].as_str(), cr["by"].as_str(), cr["items"][0]["key"].as_str()), (Some("open"), Some("operator"), Some("PSP_KEY")));
    let (s, _) = api.call(Method::POST, &format!("/environments/production/requests/{request}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    api.member("lead", "admin", None).await;
    api.as_member("lead", Method::POST, &format!("/environments/production/requests/{request}/review"), Some(json!({ "verdict": "approve" }))).await;
    api.ok(Method::POST, &format!("/environments/production/requests/{request}/apply"), None).await;
    assert_eq!(api.values("production", "/payments").await["values"]["PSP_KEY"], "fake-psp-key");
}

/// A token of roll's issuer: its header and claims, and whether a key of `jwks` signed it.
fn roll_token(jwks: &Value, token: &str) -> (Value, Value, bool) {
    use base64::Engine;
    let b64 = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).unwrap();
    let parts: Vec<&str> = token.split('.').collect();
    let (header, claims): (Value, Value) = (serde_json::from_slice(&b64(parts[0])).unwrap(), serde_json::from_slice(&b64(parts[1])).unwrap());
    let signed = jwks["keys"].as_array().unwrap().iter().filter(|k| k["kid"] == header["kid"]).any(|k| {
        let public = roll_crypto::ring::signature::RsaPublicKeyComponents { n: b64(k["n"].as_str().unwrap()), e: b64(k["e"].as_str().unwrap()) };
        public.verify(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, format!("{}.{}", parts[0], parts[1]).as_bytes(), &b64(parts[2])).is_ok()
    });
    (header, claims, signed)
}

fn app(project: &str, service: &str, env: &str) -> roll_secrets::Subject {
    roll_secrets::Subject::App { project: project.into(), service: service.into(), env: env.into() }
}

#[tokio::test]
async fn roll_signs_an_apps_instance_a_token_for_an_hour_at_most() {
    let api = Api::new().await;
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let (tokens, refused) = tokio::task::spawn_blocking(move || {
        let hour = std::time::Duration::from_secs(3600);
        let tokens: Vec<String> = (0..3).map(|_| s.issue(app(&p, "svc_web", "production"), "sts.amazonaws.com", 2 * hour).unwrap()).collect();
        // No part may hold a `:` (a sub names one environment), nor an audience be empty or huge.
        let refused = [s.issue(app(&p, "svc_web", "prod:x"), "a", hour), s.issue(app(&p, "svc:web", "production"), "a", hour), s.issue(app(&p, "svc_web", "production"), "", hour), s.issue(app(&p, "svc_web", "production"), &"a".repeat(257), hour)]
            .into_iter()
            .map(|r| matches!(r, Err(roll_secrets::Error::BadRequest(_))))
            .collect::<Vec<_>>();
        (tokens, refused)
    })
    .await
    .unwrap();
    assert_eq!(refused, [true; 4]);
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    let (header, claims, signed) = roll_token(&jwks, &tokens[0]);
    assert!(signed && header["alg"] == "RS256", "{header}");
    let sub = format!("roll-apps:{}:svc_web:production", api.project);
    assert_eq!((claims["iss"].as_str(), claims["sub"].as_str(), claims["aud"].as_str()), (Some(ISSUER_URL), Some(sub.as_str()), Some("sts.amazonaws.com")));
    assert_eq!((claims["project"].as_str(), claims["service"].as_str(), claims["environment"].as_str()), (Some(api.project.as_str()), Some("svc_web"), Some("production")));
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 3600, "two hours asked, one given");
    assert!(claims["nbf"] == claims["iat"] && claims["jti"].is_string() && claims["jti"] != roll_token(&jwks, &tokens[1]).1["jti"]);
    // Three tokens, one audit row for the hour.
    let audit = api.ok(Method::GET, "/audit", None).await;
    let issued: Vec<&Value> = audit.as_array().unwrap().iter().filter(|a| a["action"] == "oidc.issue").collect();
    assert_eq!(issued.len(), 1, "{audit}");
    assert_eq!((issued[0]["actor"].as_str(), issued[0]["environment"].as_str()), (Some("app:svc_web"), Some("production")));
    assert!(!audit.to_string().contains(tokens[0].as_str()), "never the token");
}

/// A preview's own service (roll previews' `roll.toml` services) gets roll's word under a subject of
/// its own, never an app's, in the preview's environment; a fork's preview (untrusted) gets nothing,
/// decided here from the environment's own flag; each is audited as the preview's service, never
/// the token.
#[tokio::test]
async fn a_previews_service_gets_a_token_of_its_own_and_a_forks_none() {
    let api = Api::new().await;
    for (slug, trusted) in [("pv-vetted1", true), ("pv-fork1", false)] {
        api.ok(Method::POST, "/environments", Some(json!({ "slug": slug, "base": "production", "trusted": trusted }))).await;
    }
    // A standard environment a person named like a preview's.
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pv-std1" }))).await;
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let (vetted, fork, standard) = tokio::task::spawn_blocking(move || {
        let sub = |preview: &str| roll_secrets::Subject::Preview { project: p.clone(), preview: preview.into(), service: "web".into() };
        let hour = std::time::Duration::from_secs(3600);
        (s.issue(sub("pv_vetted1"), "sts.amazonaws.com", 2 * hour), s.issue(sub("pv_fork1"), "sts.amazonaws.com", hour), s.issue(sub("pv_std1"), "sts.amazonaws.com", hour))
    })
    .await
    .unwrap();
    assert!(matches!(fork, Err(roll_secrets::Error::Forbidden(_))), "{fork:?}");
    assert!(matches!(standard, Err(roll_secrets::Error::NotFound(_))), "a standard environment is no preview's: {standard:?}");
    let token = vetted.unwrap();
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    let (_, claims, signed) = roll_token(&jwks, &token);
    assert!(signed);
    let sub = format!("roll-previews:{}:pv_vetted1:web", api.project);
    assert_eq!(claims["sub"], json!(sub));
    assert_eq!((claims["environment"].clone(), claims["preview"].clone(), claims["preview_id"].clone()), (json!("pv-vetted1"), json!(true), json!("pv_vetted1")));
    assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 3600, "an hour at most");
    assert!(matches!(roll_secrets::Subject::parse(&sub), Some(roll_secrets::Subject::Preview { .. })));
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "oidc.issue" && a["actor"] == "preview:pv_vetted1:web"), "{audit}");
    assert!(!audit.to_string().contains(token.as_str()), "never the token");
}

/// The issuer's key rotates on schedule: the next key is published a day before it signs, and the
/// old one retires after its tokens. A leaked key is pulled at once: a new key signs now and the
/// old one leaves the JWKS, so its tokens stop verifying; health names it, and the log has it.
#[tokio::test]
async fn the_issuers_key_rotates_published_a_day_before_it_signs_and_retires_after_its_tokens() {
    use roll_secrets::issuer::{PUBLISH_AHEAD_MS, RETIRE_AFTER_MS};
    let api = Api::new().await;
    api.set("production", "A", "v").await;
    let issue = || {
        let (s, p) = (api.secrets.clone(), api.project.clone());
        async move { tokio::task::spawn_blocking(move || s.issue(app(&p, "svc_web", "production"), "roll", std::time::Duration::from_secs(3600)).unwrap()).await.unwrap() }
    };
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    let old_token = issue().await;
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    let old = roll_token(&jwks, &old_token).0["kid"].as_str().unwrap().to_string();
    // A digest signed with the key that will be replaced.
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_audit_chain(i64::MAX / 2).unwrap()).await.unwrap();
    let now = code_sql::now_ms();
    let at = |kid: &str, signs_from: i64| {
        let kid = kid.to_string();
        api.db.write(move |c| c.execute("UPDATE oidc_keys SET signs_from = ? WHERE kid = ?", code_sql::params![signs_from, kid])).unwrap();
    };

    // Not due yet: nothing changes.
    sweep().await;
    assert_eq!(kids(&api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await), [old.as_str()]);
    // 88 days on, the next key is published, and waits two days to sign.
    at(&old, now - 88 * 86_400_000 - 1000);
    sweep().await;
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    let next = kids(&jwks).into_iter().find(|k| *k != old).expect("the next key is published");
    assert_eq!(kids(&jwks).len(), 2);
    let waits: i64 = api.db.read(|c| c.query_row("SELECT signs_from FROM oidc_keys WHERE kid = ?", [next.as_str()], |r| r.get(0))).unwrap();
    assert!(waits >= now + PUBLISH_AHEAD_MS, "it signs a day or more after it's published");
    assert_eq!(roll_token(&jwks, &issue().await).0["kid"], json!(old), "the old key signs until then");
    // The operator's rotate-now answers the key already waiting, not another.
    let r = api.ok(Method::POST, "/v1/secrets/issuer/rotate", None).await;
    assert_eq!(r["kid"], json!(next));
    // Its time comes: it signs, and the old key still verifies its tokens.
    at(&next, now - 1000);
    let jwks = api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await;
    assert_eq!(roll_token(&jwks, &issue().await).0["kid"], json!(next));
    assert!(roll_token(&jwks, &old_token).2, "an old token verifies until it expires");
    sweep().await;
    assert_eq!(kids(&api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await).len(), 2);
    // Once the old key's last token has expired, it leaves the JWKS; the log still verifies.
    at(&next, now - RETIRE_AFTER_MS - 1000);
    sweep().await;
    assert_eq!(kids(&api.ok(Method::GET, "/v1/secrets/oidc/jwks", None).await), [next.as_str()]);
    let v = api.ok(Method::GET, "/audit/verify", None).await;
    assert_eq!(v["ok"], true, "{v}");

    // An emergency rotation.
    let jwks = || api.ok(Method::GET, "/v1/secrets/oidc/jwks", None);
    let old_token = issue().await;
    let old = roll_token(&jwks().await, &old_token).0["kid"].as_str().unwrap().to_string();
    // Half an emergency is refused, and so is a key that isn't in the JWKS.
    let rotate = "/v1/secrets/issuer/rotate";
    for (body, status) in [(json!({ "now": true }), StatusCode::BAD_REQUEST), (json!({ "retire": old }), StatusCode::BAD_REQUEST), (json!({ "now": true, "retire": "k_nope" }), StatusCode::NOT_FOUND)] {
        assert_eq!(api.call(Method::POST, rotate, Some(body)).await.0, status);
    }
    let r = api.ok(Method::POST, rotate, Some(json!({ "now": true, "retire": old }))).await;
    let new = r["kid"].as_str().unwrap().to_string();
    assert_ne!(new, old);
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
    let jwks = jwks().await;
    assert_eq!(kids(&jwks), [new.as_str()], "the pulled key is out of the JWKS at once");
    assert!(!roll_token(&jwks, &old_token).2, "a token the pulled key signed no longer verifies");
    let (header, _, signed) = roll_token(&jwks, &issue().await);
    assert!(signed && header["kid"] == json!(new), "{header}");
    let health = api.ok(Method::GET, "/v1/secrets/health", None).await;
    assert_eq!(health["issuer_pulled"][0]["kid"], json!(old), "{health}");
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|a| a["action"] == "issuer.rotate" && a["actor"] == "operator"), "{audit}");
}

#[tokio::test]
async fn an_apps_instance_logs_in_with_rolls_own_token_for_its_own_project_only() {
    let api = Api::new().await;
    api.set("production", "API_KEY", "prod-key").await;
    let other = api.ok(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "elsewhere" }))).await["id"].as_str().unwrap().to_string();
    let identity = |subject: String| json!({ "name": "web", "issuer": ISSUER_URL, "audience": "roll", "subject": subject, "environments": ["production"], "actions": ["read", "reveal"] });
    // roll signs for every project: an identity of its own issuer names one of this project's.
    for subject in [format!("roll-apps:{other}:svc_web:production"), format!("roll-apps:{}:svc_*:production", api.project), format!("roll-secrets:{}", api.project)] {
        assert_eq!(api.call(Method::POST, "/identities", Some(identity(subject))).await.0, StatusCode::BAD_REQUEST);
    }
    let i = api.ok(Method::POST, "/identities", Some(identity(format!("roll-apps:{}:svc_web:production", api.project)))).await;
    let token = |project: String| {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.issue(app(&project, "svc_web", "production"), "roll", std::time::Duration::from_secs(600)).unwrap()).await.unwrap() }
    };
    // Checked against roll's own keys in process: the fake fetcher has no keys at roll's URL.
    let login = |t: String| api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": i["id"], "token": t })));
    let (s, l) = login(token(api.project.clone()).await).await;
    assert_eq!(s, StatusCode::OK, "{l}");
    let (s, v) = api.req(Method::GET, "/environments/production/values", None, l["token"].as_str()).await;
    assert_eq!((s, v["values"]["API_KEY"].as_str()), (StatusCode::OK, Some("prod-key")));
    assert_eq!(login(token(other).await).await.0, StatusCode::FORBIDDEN, "another project's instance");
}

/// A key bound to hosts (docs/secrets.md, "Using a key without seeing it"): binding is an admin's,
/// never a wildcard under a name anyone can register (the Public Suffix List); an untrusted
/// sandbox's resolve gets a placeholder for it, sensitive or not, and never the value; keys
/// without hosts read as they always did. A sensitive key's placeholder reaches untrusted code only
/// by the binding's opt-in (an admin's, audited; taking it off stops the swaps handed out). A binding
/// without a placement is still a trusted reader's, but an untrusted consumer's doesn't swap,
/// untrusted bindings need one, and Health lists it.
#[tokio::test]
async fn an_untrusted_resolve_of_a_host_bound_key_gets_a_placeholder_never_the_value() {
    use roll_secrets::proxy::{Place, Position, Refusal};
    use roll_secrets::{ResourceRef, proxy};
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY", Some(json!({ "value": "sk_test_fake_bound_1", "tags": ["sensitive"] }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/OTHER_SENSITIVE", Some(json!({ "value": "fake-unbound-sensitive", "tags": ["sensitive"] }))).await;
    api.set("staging", "PLAIN_KEY", "fake-plain").await;
    // Binding is an admin's: a writer's token can't.
    let writer = api.token(json!({ "name": "w", "environments": ["staging"], "actions": ["read", "reveal", "write"] }));
    // A sensitive key's placeholder reaches untrusted code only by the binding's opt-in.
    let bind = json!({ "hosts": ["api.stripe.com"], "header": "Authorization: Bearer {}", "untrusted": true });
    assert_eq!(api.req(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(bind.clone()), Some(&writer)).await.0, StatusCode::FORBIDDEN);
    for shared in ["*", "*.supabase.co", "*.vercel.app", "*.workers.dev", "*.co.uk"] {
        let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": [shared] }))).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{shared}: {e}");
        assert!(shared == "*" || e["error"].as_str().unwrap().contains("Public Suffix List"), "{e}");
    }
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(bind)).await;
    assert_eq!(api.ok(Method::GET, "/environments/staging/secrets/STRIPE_KEY", None).await["hosts"]["hosts"], json!(["api.stripe.com"]));

    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_1", "untrusted": true, "placeholders": true }))).await;
    let ph = r["values"]["STRIPE_KEY"].as_str().unwrap().to_string();
    assert!(ph.starts_with("rlph_") && roll_auth::credentials::checksum_ok(&ph), "{r}");
    assert_eq!((r["placeholders"][0]["key"].as_str(), r["placeholders"][0]["hosts"].clone()), (Some("STRIPE_KEY"), json!(["api.stripe.com"])), "{r}");
    // Keys without hosts are unchanged: the plain one's value, the sensitive one withheld.
    assert_eq!((r["values"]["PLAIN_KEY"].as_str(), r["withheld"].clone()), (Some("fake-plain"), json!(["OTHER_SENSITIVE"])), "{r}");
    // Without asking, the bound sensitive key is withheld as before.
    let plain = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_1", "untrusted": true }))).await;
    assert!(plain["values"].get("STRIPE_KEY").is_none() && plain.get("placeholders").is_none(), "{plain}");
    let audit = api.ok(Method::GET, "/audit", None).await;
    assert!(!r.to_string().contains("sk_test_fake_bound") && !audit.to_string().contains("sk_test_fake_bound") && !audit.to_string().contains(&ph), "{audit}");
    assert!(audit.as_array().unwrap().iter().any(|a| a["summary"].as_str().is_some_and(|s| s.contains("1 as placeholders"))), "{audit}");
    assert_eq!(api.ok(Method::GET, "/placeholders", None).await[0]["consumer"], "sandbox:sbx_1");

    // A product's resource asking for placeholders gets one too, as an untrusted copy.
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/photos", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let branch = ResourceRef::new(roll_workspace::Kind::Bucket, "photos").untrusted().with_placeholders();
    let got = api.secrets.resolve_for(&branch, "roll://staging/STRIPE_KEY").unwrap();
    assert!(got.value.expose().starts_with("rlph_") && got.placeholder.is_some());
    let header = format!("Bearer {}", got.value.expose());
    let at = proxy::Position { place: proxy::Place::Header, name: "authorization", value: &header };
    assert_eq!(api.secrets.substitute(got.value.expose(), &branch.consumer(), "api.stripe.com", at).unwrap().value.expose(), "sk_test_fake_bound_1");

    // Without the opt-in, a sensitive key is withheld from untrusted code; with it, it swaps until
    // the opt-in is taken off again.
    api.ok(Method::PUT, "/environments/staging/secrets/OPTIN_KEY", Some(json!({ "value": "sk_test_fake_optin", "tags": ["sensitive"] }))).await;
    let bind = |untrusted: bool| json!({ "hosts": ["api.example.com"], "header": "X-Api-Key: {}", "untrusted": untrusted });
    api.ok(Method::PUT, "/environments/staging/secrets/OPTIN_KEY/hosts", Some(bind(false))).await;
    let resolve = || api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "preview:fork-1", "untrusted": true, "placeholders": true })));
    let r = resolve().await;
    assert!(r["values"].get("OPTIN_KEY").is_none() && r["withheld"].as_array().unwrap().contains(&json!("OPTIN_KEY")), "{r}");
    api.ok(Method::PUT, "/environments/staging/secrets/OPTIN_KEY/hosts", Some(bind(true))).await;
    let audit = api.ok(Method::GET, "/audit?action=secrets.hosts", None).await;
    assert!(audit[0]["summary"].as_str().unwrap().contains("untrusted consumers too"), "{audit}");
    let ph = resolve().await["values"]["OPTIN_KEY"].as_str().unwrap().to_string();
    let at = Position { place: Place::Header, name: "x-api-key", value: &ph };
    assert_eq!(api.secrets.substitute(&ph, "preview:fork-1", "api.example.com", at).unwrap().value.expose(), "sk_test_fake_optin");
    api.ok(Method::PUT, "/environments/staging/secrets/OPTIN_KEY/hosts", Some(bind(false))).await;
    assert!(matches!(api.secrets.substitute(&ph, "preview:fork-1", "api.example.com", at), Err(Refusal::NotAllowed(_))));

    // A binding without a placement.
    api.set("staging", "UNPLACED_KEY", "sk_test_fake_unplaced").await;
    let hosts = "/environments/staging/secrets/UNPLACED_KEY/hosts";
    let (s, e) = api.call(Method::PUT, hosts, Some(json!({ "hosts": ["api.unplaced.example"], "untrusted": true }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::BAD_REQUEST, Some("placement_required")), "{e}");
    api.ok(Method::PUT, hosts, Some(json!({ "hosts": ["api.unplaced.example"] }))).await;
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "unplaced" && f["key"] == "UNPLACED_KEY"), "{health}");
    let placeholder = |untrusted: bool| {
        let api = &api;
        async move { api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_u", "untrusted": untrusted, "placeholders": true }))).await["values"]["UNPLACED_KEY"].as_str().unwrap().to_string() }
    };
    let ph = placeholder(true).await;
    let at = Position { place: Place::Header, name: "x-anything", value: &ph };
    assert_eq!(api.secrets.substitute(&ph, "sandbox:sbx_u", "api.unplaced.example", at).unwrap_err(), Refusal::PlacementRequired);
    let ph = placeholder(false).await;
    let at = Position { place: Place::Header, name: "x-anything", value: &ph };
    assert_eq!(api.secrets.substitute(&ph, "sandbox:sbx_u", "api.unplaced.example", at).unwrap().value.expose(), "sk_test_fake_unplaced");
}

/// Only roll's proxy swaps a placeholder, only for a bound host and place, and only for the
/// consumer it was issued to: another host is refused with an alert (likely an exfiltration
/// attempt), one a minute per placeholder however many hosts; a placement the binding doesn't name
/// blocks the request; one sent through another consumer's proxy (another project's closed
/// environment, a fork's preview, with the same host bound) is refused with an alert, and its own
/// still swaps.
#[tokio::test]
async fn a_placeholder_is_swapped_for_a_bound_host_and_refused_with_an_alert_for_another() {
    use roll_secrets::proxy::{self, Blocked, Outgoing, Place, Position, Refusal};
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/policy", Some(json!({ "protected": false, "notify_url": "https://hooks.example/T0/B0/x" }))).await;
    api.set("staging", "STRIPE_KEY", "sk_test_fake_swap_1").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["*.stripe.com"], "header": "Authorization: Bearer {}" }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_2", "untrusted": true, "placeholders": true }))).await;
    let ph = r["values"]["STRIPE_KEY"].as_str().unwrap().to_string();
    let notices = |kind: &str| -> i64 { api.db.read(|c| c.query_row(&format!("SELECT COUNT(*) FROM notices WHERE body LIKE '%{kind}%'"), (), |r| r.get(0))).unwrap() };

    // Through the filter a proxy embeds: swapped in the header, for the bound host.
    let mut headers = vec![("Authorization".to_string(), format!("Bearer {ph}"))];
    let mut req = Outgoing { host: "api.stripe.com:443", path: "/v1/charges", headers: &mut headers, query: None };
    assert_eq!(proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()).unwrap().swapped(), 1);
    assert_eq!(headers[0].1, "Bearer sk_test_fake_swap_1");
    // A rotation needs no new placeholder.
    api.set("staging", "STRIPE_KEY", "sk_test_fake_swap_2").await;
    let bearer = format!("Bearer {ph}");
    let header = Position { place: Place::Header, name: "authorization", value: &bearer };
    assert_eq!(api.secrets.substitute(&ph, "sandbox:sbx_2", "files.stripe.com", header).unwrap().value.expose(), "sk_test_fake_swap_2");
    // Never in the query (the binding says a header); in a header the binding doesn't name, the
    // request is blocked, so the code holding it can't pick a header the host echoes.
    let query = Position { place: Place::Query, name: "key", value: &ph };
    assert!(matches!(api.secrets.substitute(&ph, "sandbox:sbx_2", "api.stripe.com", query), Err(Refusal::WrongPlace(_))));
    let mut headers = vec![("Authorization".to_string(), format!("Bearer {ph}")), ("X-Request-Id".to_string(), ph.clone())];
    let before = headers.clone();
    let mut req = Outgoing { host: "api.stripe.com", path: "/v1/charges", headers: &mut headers, query: None };
    match proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()) {
        Err(Blocked::Refused { at, why: Refusal::WrongPlace(_) }) => assert_eq!(at, "header X-Request-Id"),
        other => panic!("{other:?}"),
    }
    assert_eq!(headers, before, "nothing swapped, nothing sent");
    // Never to another host: a loop over many is one alert a minute, in the audit log and to the
    // notify URL.
    for i in 0..20 {
        let host = format!("x{i}.evil.example");
        let mut headers = vec![("Authorization".to_string(), format!("Bearer {ph}"))];
        let mut req = Outgoing { host: &host, path: "/", headers: &mut headers, query: None };
        let refused = proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()).unwrap_err();
        assert_eq!(refused, Blocked::Refused { at: "header Authorization".into(), why: Refusal::WrongHost(host.clone()) });
        assert_eq!(headers[0].1, format!("Bearer {ph}"), "the placeholder stays, and the request isn't sent");
    }
    let alerts = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    assert_eq!(alerts.as_array().unwrap().len(), 1, "{alerts}");
    let text = alerts[0]["summary"].as_str().unwrap();
    assert!(text.contains("x0.evil.example") && text.contains("likely an exfiltration attempt") && !text.contains("sk_test_fake") && !text.contains(&ph), "{text}");
    assert_eq!(notices("placeholder_host"), 1);
    // The swaps were audited once (the first), quietly, without the value.
    let used = api.ok(Method::GET, "/audit?action=secrets.substitute", None).await;
    assert_eq!(used.as_array().unwrap().len(), 2, "one row per (placeholder, host) a minute: {used}");
    assert!(used[0]["summary"].as_str().unwrap().contains("once for sandbox:sbx_2") && !used.to_string().contains("sk_test_fake"), "{used}");

    // Through another consumer's proxy: refused with one alert, and its own consumer's still swaps.
    let send = |consumer: &str| {
        let mut headers = vec![("Authorization".to_string(), format!("Bearer {ph}"))];
        let mut req = Outgoing { host: "api.stripe.com", path: "/v1/charges", headers: &mut headers, query: None };
        let got = proxy::filter(&mut req, consumer, &*api.secrets, &proxy::Limits::default()).map(|s| s.swapped());
        (got, headers[0].1.clone())
    };
    for _ in 0..3 {
        let (got, header) = send("apps:prj_other/production");
        assert_eq!(got, Err(Blocked::Refused { at: "header Authorization".into(), why: Refusal::WrongConsumer }));
        assert_eq!(header, format!("Bearer {ph}"), "nothing swapped, nothing sent");
    }
    let alerts = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    assert_eq!(alerts.as_array().unwrap().len(), 2, "{alerts}");
    let text = alerts[0]["summary"].as_str().unwrap();
    assert!(text.contains("issued to sandbox:sbx_2") && text.contains("apps:prj_other/production") && text.contains("likely a leaked placeholder"), "{text}");
    assert!(!alerts.to_string().contains("sk_test_fake") && !alerts.to_string().contains(&ph), "{alerts}");
    assert_eq!(notices("placeholder_consumer"), 1);
    assert_eq!(send("sandbox:sbx_2"), (Ok(1), "Bearer sk_test_fake_swap_2".to_string()));

    // Inside a Basic credential a client encoded (its template names the user), and through a
    // query value's escapes: swapped, encoded again, and the rest of the request as it was.
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD;
    api.set("staging", "TWILIO_TOKEN", "fake_twilio_token_1").await;
    api.ok(Method::PUT, "/environments/staging/secrets/TWILIO_TOKEN/hosts", Some(json!({ "hosts": ["api.twilio.com"], "header": "Authorization: Basic ACfake:{}" }))).await;
    api.set("staging", "MAPS_KEY", "fake maps/key").await;
    api.ok(Method::PUT, "/environments/staging/secrets/MAPS_KEY/hosts", Some(json!({ "hosts": ["maps.example.com"], "query": "key" }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_2", "untrusted": true, "placeholders": true }))).await;
    let (twilio, maps) = (r["values"]["TWILIO_TOKEN"].as_str().unwrap().to_string(), r["values"]["MAPS_KEY"].as_str().unwrap().to_string());
    let basic = |user: &str| vec![("Authorization".to_string(), format!("Basic {}", b64.encode(format!("{user}:{twilio}"))))];
    let mut headers = basic("ACfake");
    let mut req = Outgoing { host: "api.twilio.com", path: "/2010-04-01/Accounts", headers: &mut headers, query: None };
    let mut scrub = proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()).unwrap();
    let sent = format!("Basic {}", b64.encode("ACfake:fake_twilio_token_1"));
    assert_eq!(headers[0].1, sent);
    assert!(scrub.chunk(format!(r#"{{"auth":"{sent}"}}"#).as_bytes()).is_err(), "the credential echoed back is caught");
    let mut headers = basic("ACother");
    let mut req = Outgoing { host: "api.twilio.com", path: "/", headers: &mut headers, query: None };
    assert!(matches!(proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()), Err(Blocked::Refused { why: Refusal::WrongPlace(_), .. })), "another user than the binding's");
    let mut query = format!("q=a+b&key=%72{}", &maps[1..]);
    let mut req = Outgoing { host: "maps.example.com", path: "/geocode", headers: &mut vec![], query: Some(&mut query) };
    assert_eq!(proxy::filter(&mut req, "sandbox:sbx_2", &*api.secrets, &proxy::Limits::default()).unwrap().swapped(), 1);
    assert_eq!(query, "q=a+b&key=fake%20maps%2Fkey");
}

/// A response that echoes a swapped value back (in a header, split across two reads of the body,
/// base64-encoded, in JSON with `/` escaped) is caught by the request's scrub, and reporting it ends the placeholder with an
/// alert: the consumer never sees the value.
#[tokio::test]
async fn an_echoed_value_is_caught_and_ends_the_placeholder() {
    use base64::Engine;
    use roll_secrets::proxy::{self, Outgoing, Place, Position, Refusal};
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/policy", Some(json!({ "protected": false, "notify_url": "https://hooks.example/T0/B0/x" }))).await;
    let value = "sk_test_fake/echo_value_1";
    api.set("staging", "STRIPE_KEY", value).await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"], "header": "Authorization: Bearer {}" }))).await;
    let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_e", "untrusted": true, "placeholders": true }))).await;
    let ph = r["values"]["STRIPE_KEY"].as_str().unwrap().to_string();
    let scrub = || {
        let mut headers = vec![("Authorization".to_string(), format!("Bearer {ph}")), ("Accept-Encoding".to_string(), "gzip".to_string())];
        let mut req = Outgoing { host: "api.stripe.com", path: "/v1/charges", headers: &mut headers, query: None };
        let scrub = proxy::filter(&mut req, "sandbox:sbx_e", &*api.secrets, &proxy::Limits::default()).unwrap();
        assert_eq!(headers[1..], [("accept-encoding".to_string(), "identity".to_string())]);
        scrub
    };
    // A response that doesn't echo it goes through.
    let mut clean = scrub();
    let mut h = axum::http::HeaderMap::new();
    h.insert("content-type", "application/json".parse().unwrap());
    assert!(clean.headers(&h).is_ok() && clean.chunk(b"{\"id\":\"ch_1\"}").is_ok());
    // In a header.
    h.insert("x-echo", format!("Bearer {value}").parse().unwrap());
    let echoed = scrub().headers(&h).unwrap_err();
    assert_eq!((echoed.key.as_str(), echoed.host.as_str()), ("STRIPE_KEY", "api.stripe.com"));
    assert_eq!(Some(echoed.placeholder.as_str()), r["placeholders"][0]["id"].as_str());
    // Split across two reads of the body.
    let mut split = scrub();
    assert!(split.chunk(br#"{"auth":"Bearer sk_test_fake/ec"#).is_ok());
    assert_eq!(split.chunk(br#"ho_value_1"}"#).unwrap_err(), echoed);
    // Base64-encoded.
    let b64 = base64::engine::general_purpose::STANDARD.encode(value);
    assert_eq!(scrub().chunk(format!("debug={b64}").as_bytes()).unwrap_err(), echoed);
    // In JSON that escapes `/` (PHP's default).
    assert_eq!(scrub().chunk(br#"{"auth":"Bearer sk_test_fake\/echo_value_1"}"#).unwrap_err(), echoed);
    assert!(!format!("{echoed} {echoed:?} {split:?}").contains("sk_test_fake"));

    let ca = api.secrets.intercept_ca("sandbox:sbx_e", None).unwrap();
    api.secrets.echoed(&echoed.placeholder, &echoed.host).unwrap();
    assert!(!api.secrets.intercept_ca_live(&ca.id).unwrap(), "its CA ends with the host it no longer has");
    let at = Position { place: Place::Header, name: "authorization", value: &format!("Bearer {ph}") };
    assert_eq!(api.secrets.substitute(&ph, "sandbox:sbx_e", "api.stripe.com", at).unwrap_err(), Refusal::Revoked);
    let alerts = api.ok(Method::GET, "/audit?action=secrets.alert", None).await;
    let text = alerts[0]["summary"].as_str().unwrap();
    assert!(text.contains("api.stripe.com echoed STRIPE_KEY") && !alerts.to_string().contains("sk_test_fake") && !alerts.to_string().contains(&ph), "{alerts}");
    let notices: i64 = api.db.read(|c| c.query_row("SELECT COUNT(*) FROM notices WHERE body LIKE '%placeholder_echo%'", (), |r| r.get(0))).unwrap();
    assert_eq!(notices, 1);
}

/// A placeholder works only while it's live and whoever asked for it still may: expired, revoked,
/// ended with its consumer, its token gone or its binding off, it's refused. An in-process consumer
/// (a sandbox) names who made it, and its placeholders swap only while they may still reveal there:
/// checked again on every swap.
#[tokio::test]
async fn an_expired_or_revoked_placeholder_is_refused() {
    use roll_secrets::placeholders::Ask;
    use roll_secrets::proxy::{Place, Position, Refusal};
    let api = Api::new().await;
    api.set("staging", "STRIPE_KEY", "sk_test_fake_end_1").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"], "query": "key" }))).await;
    let issue = |token: Option<String>, consumer: &'static str| {
        let api = &api;
        async move {
            let (s, r) = api.req(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": consumer, "untrusted": true, "placeholders": true })), token.as_deref()).await;
            assert!(s.is_success(), "{s} {r}");
            (r["values"]["STRIPE_KEY"].as_str().unwrap().to_string(), r["placeholders"][0]["id"].as_str().unwrap().to_string())
        }
    };
    let swap = |ph: &str, consumer: &str| api.secrets.substitute(ph, consumer, "api.stripe.com", Position { place: Place::Query, name: "key", value: ph });

    let (ph, _) = issue(None, "sandbox:sbx_3").await;
    assert_eq!(swap(&ph, "sandbox:sbx_3").unwrap().value.expose(), "sk_test_fake_end_1");
    api.db.write(|c| c.execute("UPDATE placeholders SET expires_at = 1", ())).unwrap();
    assert_eq!(swap(&ph, "sandbox:sbx_3").unwrap_err(), Refusal::Expired);

    // Ending the consumer (its sandbox stopped) ends its placeholders; revoking one ends it.
    let (a, _) = issue(None, "sandbox:sbx_4").await;
    let (b, b_id) = issue(None, "sandbox:sbx_5").await;
    assert_eq!(api.secrets.end_consumer("sandbox:sbx_4").unwrap(), 1);
    assert_eq!(swap(&a, "sandbox:sbx_4").unwrap_err(), Refusal::Revoked);
    assert_eq!(api.call(Method::DELETE, &format!("/placeholders/{b_id}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(swap(&b, "sandbox:sbx_5").unwrap_err(), Refusal::Revoked);
    assert_eq!(swap(&roll_auth::credentials::new_secret("rlph_"), "sandbox:sbx_3").unwrap_err(), Refusal::Unknown);

    // The token that asked for it is gone: refused at the next swap, nothing cached.
    let rule = roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]);
    let (secret, id) = api.gate.grant("sbx", rule, None);
    let (c, _) = issue(Some(secret), "sandbox:sbx_6").await;
    assert!(swap(&c, "sandbox:sbx_6").is_ok());
    roll_secrets::Workloads::revoke(&*api.gate, &id).unwrap();
    assert!(matches!(swap(&c, "sandbox:sbx_6"), Err(Refusal::NotAllowed(_))), "{:?}", swap(&c, "sandbox:sbx_6"));
    // The binding taken off: no placeholder of the key works.
    let (d, _) = issue(None, "sandbox:sbx_7").await;
    api.ok(Method::DELETE, "/environments/staging/secrets/STRIPE_KEY/hosts", None).await;
    assert!(matches!(swap(&d, "sandbox:sbx_7"), Err(Refusal::Unusable(_))));

    // The maker losing reveal stops the swaps.
    api.set("staging", "STRIPE_KEY", "sk_test_fake_maker").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"], "header": "Authorization: {}" }))).await;
    let reveal = roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]);
    let (_, id) = api.gate.grant("ada's", reveal, None);
    let read_only = roll_secrets::access::rule(&api.project, Some(vec!["staging".into()]), None, &[roll_secrets::Action::Read]);
    let (_, reader) = api.gate.grant("reader", read_only, None);
    let sandbox = api.secrets.untrusted(&api.project, &roll_secrets::Caller::consumer("sandbox:sbx_m")).unwrap();
    let issue = |maker: Option<&str>| api.secrets.values_with_placeholders(&api.project, "staging", "/", "sandbox:sbx_m", false, Ask { minutes: None, maker }, &sandbox);
    // Nobody named, or someone who may not reveal there: refused, the latter with its own code (a
    // preview resolves without placeholders on it, and surfaces any other 403).
    assert!(matches!(issue(None), Err(roll_secrets::Error::BadRequest(_))));
    assert!(matches!(issue(Some(&format!("token:{reader}"))), Err(roll_secrets::Error::MakerUnreachable(_))));
    let (status, refused) = api.call(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_m", "placeholders": true, "maker": format!("token:{reader}") }))).await;
    assert_eq!((status, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("maker_unreachable")), "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("can no longer reveal staging") && !refused.to_string().contains("sk_test_fake_maker"), "{refused}");
    let maker = format!("token:{id}");
    let v = issue(Some(&maker)).unwrap();
    let ph = v.values["STRIPE_KEY"].expose().to_string();
    let at = Position { place: Place::Header, name: "authorization", value: &ph };
    assert_eq!(api.secrets.substitute(&ph, "sandbox:sbx_m", "api.stripe.com", at).unwrap().value.expose(), "sk_test_fake_maker");
    assert!(api.ok(Method::GET, "/placeholders", None).await.as_array().unwrap().iter().any(|p| p["maker"] == maker.as_str()));
    roll_secrets::Workloads::revoke(&*api.gate, &id).unwrap();
    assert!(matches!(api.secrets.substitute(&ph, "sandbox:sbx_m", "api.stripe.com", at), Err(Refusal::MakerUnreachable(_))));
    assert!(matches!(issue(Some(&maker)), Err(roll_secrets::Error::MakerUnreachable(_))));
}

/// A placeholder stands only for a literal value: a key holding a reference can't be bound, gets
/// none if it comes to hold one, and a swap refuses it, so a writer can't point a bound key at
/// another key's value. The other way round, a key referencing a bound key is left out of any
/// read that never gives a bound key's value (placeholders, or bound keys withheld).
#[tokio::test]
async fn a_key_holding_a_reference_gets_no_placeholder() {
    use roll_secrets::ResourceRef;
    use roll_secrets::proxy::{Place, Position, Refusal};
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/secrets/OTHER_SENSITIVE", Some(json!({ "value": "fake-other-sensitive", "tags": ["sensitive"] }))).await;
    api.set("staging", "STRIPE_KEY", "${OTHER_SENSITIVE}").await;
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{e}");
    api.set("staging", "STRIPE_KEY", "sk_test_fake_literal").await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(json!({ "hosts": ["api.stripe.com"], "header": "Authorization: {}" }))).await;
    let resolve = || api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_r", "untrusted": true, "placeholders": true })));
    let ph = resolve().await["values"]["STRIPE_KEY"].as_str().unwrap().to_string();
    // A writer points it at the other key: no new placeholder, and the old one doesn't swap.
    api.set("staging", "STRIPE_KEY", "${OTHER_SENSITIVE}").await;
    let r = resolve().await;
    assert!(r["values"].get("STRIPE_KEY").is_none() && r.get("placeholders").is_none(), "{r}");
    assert!(r["problems"].to_string().contains("reference"), "{r}");
    let at = Position { place: Place::Header, name: "authorization", value: &ph };
    assert!(matches!(api.secrets.substitute(&ph, "sandbox:sbx_r", "api.stripe.com", at), Err(Refusal::Unusable(_))));
    assert!(!r.to_string().contains("fake-other-sensitive"));

    // A key that references the bound one never carries its value: not in a resolve for
    // placeholders, nor a resource's, nor a read that withholds bound keys (nor its audit row).
    api.set("staging", "STRIPE_KEY", "sk_test_fake_literal").await;
    api.set("staging", "AUTH", "Bearer ${STRIPE_KEY}").await;
    api.set("staging", "PLAIN", "fake-plain").await;
    let r = resolve().await;
    assert!(r["values"]["STRIPE_KEY"].as_str().unwrap().starts_with("rlph_") && r["values"].get("AUTH").is_none() && r["values"]["PLAIN"] == "fake-plain", "{r}");
    assert!(r["problems"].as_array().unwrap().iter().any(|p| p["key"] == "AUTH" && p["problem"].as_str().unwrap().contains("references STRIPE_KEY, which is bound to hosts")), "{r}");
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/photos", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let photos = ResourceRef::new(roll_workspace::Kind::Bucket, "photos").untrusted().with_placeholders();
    assert!(matches!(api.secrets.resolve_for(&photos, "roll://staging/AUTH"), Err(e) if e.to_string().contains("bound to hosts")));
    let caller = roll_secrets::Caller::consumer("app:svc_ref");
    let v = api.secrets.values_without_bound(&api.project, "staging", "/", "app:svc_ref", false, &caller).unwrap();
    assert!(!v.values.contains_key("STRIPE_KEY") && !v.values.contains_key("AUTH") && v.values.contains_key("PLAIN"), "{:?}", v.values.keys());
    let audit = api.ok(Method::GET, "/audit?action=secrets.resolve", None).await;
    let row = audit.as_array().unwrap().iter().find(|a| a["summary"].as_str().is_some_and(|s| s.contains("for app:svc_ref"))).unwrap();
    assert!(!row.to_string().contains("STRIPE_KEY") && !row.to_string().contains("\"AUTH\""), "{row}");
    assert!(!r.to_string().contains("sk_test_fake_literal") && !audit.to_string().contains("sk_test_fake_literal"));
}

impl Api {
    /// `handle` joins `project` as `role` (`environments` for a developer): ada invites them and they
    /// accept, as the dashboard does.
    async fn join(&self, project: &str, handle: &str, role: &str, environments: Option<Vec<&str>>) {
        let (s, inv) = self.as_ada(Method::POST, &format!("/v1/workspace/projects/{project}/invites"), Some(json!({ "email": format!("{handle}@example.com"), "role": role, "environments": environments }))).await;
        assert_eq!(s, StatusCode::CREATED, "{inv}");
        let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
        let (s, m) = self.signed_in(handle, false, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await;
        assert_eq!(s, StatusCode::OK, "{m}");
    }
}

/// docs/members.md, "secrets by role", on a project as it's made (nothing protected by hand): a
/// viewer sees names, never a value; a developer reveals and writes where the role applies, never
/// production unless it's named (it starts protected with no approvals, so its owner still writes
/// directly); once it asks for an approval, a developer's write there is a change request; an admin
/// reviews it, and an approval stops counting once its approver is removed. A project they aren't
/// in doesn't exist for them. A check (an untrusted resolve) never reads a fresh project's production.
#[tokio::test]
async fn members_reach_secrets_by_their_role() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    for (env, value) in [("development", "dev"), ("production", "prod")] {
        let (s, e) = api.as_ada(Method::PUT, &at(&format!("/environments/{env}/secrets/KEY")), Some(json!({ "value": value }))).await;
        assert!(s.is_success(), "{e}");
    }
    let (s, e) = api.as_ada(Method::GET, &at("/environments/production"), None).await;
    assert_eq!((s, e["protected"].as_bool(), e["approvals"].as_i64()), (StatusCode::OK, Some(true), Some(0)), "{e}");
    // A check (an untrusted resolve) reads staging but is refused production (#688), even through
    // the operator.
    api.as_ada(Method::PUT, &at("/environments/staging/secrets/KEY"), Some(json!({ "value": "fake-staging-value" }))).await;
    let check = |env: &str| {
        let (api, path) = (&api, at(&format!("/environments/{env}/resolve")));
        async move { api.call(Method::POST, &path, Some(json!({ "consumer": "check:team/web#1", "untrusted": true }))).await }
    };
    let (s, r) = check("staging").await;
    assert_eq!((s, r["values"]["KEY"].as_str()), (StatusCode::OK, Some("fake-staging-value")), "{r}");
    let (s, r) = check("production").await;
    assert!(s == StatusCode::FORBIDDEN && !r.to_string().contains("\"prod\""), "{s} {r}");
    api.join(&team, "bob", "developer", None).await;
    api.join(&team, "vic", "viewer", None).await;
    api.join(&team, "cat", "admin", None).await;
    let get = |who: &'static str, rest: String| {
        let api = &api;
        async move { api.signed_in(who, false, Method::GET, &rest, None).await }
    };

    // A viewer: names and history, never a value (D2).
    let (s, names) = get("vic", at("/environments/development/secrets")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(names.to_string().contains("KEY") && !names.to_string().contains("\"dev\""), "{names}");
    assert_eq!(get("vic", at("/environments/development/secrets/KEY/value")).await.0, StatusCode::FORBIDDEN);
    // A developer: every environment that isn't protected (D3), never production, and never deletes.
    let (s, v) = get("bob", at("/environments/development/secrets/KEY/value")).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("dev")), "{v}");
    assert_eq!(get("bob", at("/environments/production/secrets/KEY/value")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.signed_in("bob", false, Method::PUT, &at("/environments/production/secrets/KEY"), Some(json!({ "value": "mine" }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.signed_in("bob", false, Method::DELETE, &at("/environments/development/secrets/KEY"), None).await.0, StatusCode::FORBIDDEN);
    // Production once it's named; then only where it's named.
    let (s, e) = api.as_ada(Method::PATCH, &format!("/v1/workspace/projects/{team}/members/usr_bob"), Some(json!({ "environments": ["production"] }))).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (s, v) = get("bob", at("/environments/production/secrets/KEY/value")).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("prod")), "{v}");
    assert_eq!(get("bob", at("/environments/development/secrets/KEY/value")).await.0, StatusCode::FORBIDDEN);
    // Once production asks for an approval, his write there is a change request, which an admin
    // approves.
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 1 }))).await;
    assert!(s.is_success(), "{e}");
    let (s, e) = api.signed_in("bob", false, Method::PUT, &at("/environments/production/secrets/KEY"), Some(json!({ "value": "new" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{e}");
    let (s, r) = api.signed_in("bob", false, Method::POST, &at("/environments/production/requests"), Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "new" }] }))).await;
    assert!(s.is_success(), "{r}");
    let id = r["id"].as_str().unwrap().to_string();
    // Its approvers are mailed, once each: the project's owner and admin, never its author. It
    // waits on cat, not on bob.
    let mails = Arc::new(FakeNotifier::default());
    api.secrets.set_notifier(mails.clone());
    for _ in 0..2 {
        api.secrets.sweep_notifications().unwrap();
    }
    let mut to: Vec<String> = mails.mails.lock().unwrap().iter().map(|m| m.0.clone()).collect();
    to.sort();
    assert_eq!(to, ["usr_ada", "usr_cat"], "{:?}", mails.mails.lock().unwrap());
    // An environment's delete mails them the same way, saying what it does: cat, not ada who asks.
    let (s, d) = api.as_ada(Method::DELETE, &at("/environments/production?confirm=production"), None).await;
    assert_eq!((s, d["request"]["action"].as_str()), (StatusCode::ACCEPTED, Some("delete_environment")), "{d}");
    mails.mails.lock().unwrap().clear();
    api.secrets.sweep_notifications().unwrap();
    let sent = mails.mails.lock().unwrap().clone();
    assert!(sent.len() == 1 && sent[0].0 == "usr_cat" && sent[0].1 == "Deleting production in team waits on your approval", "{sent:?}");
    let close = at(&format!("/environments/production/requests/{}/close", d["request"]["id"].as_str().unwrap()));
    assert!(api.as_ada(Method::POST, &close, None).await.0.is_success());
    let request = at(&format!("/environments/production/requests/{id}"));
    assert_eq!(api.signed_in("cat", false, Method::GET, &request, None).await.1["waiting_on_you"], true);
    assert_eq!(api.signed_in("bob", false, Method::GET, &request, None).await.1["waiting_on_you"], false);
    assert_eq!(api.signed_in("vic", false, Method::POST, &at(&format!("/environments/production/requests/{id}/review")), Some(json!({ "verdict": "approve" }))).await.0, StatusCode::FORBIDDEN);
    // A reject is a review like any other: she may change her mind.
    let review = |verdict: &'static str| {
        let (api, path) = (&api, at(&format!("/environments/production/requests/{id}/review")));
        async move { api.signed_in("cat", false, Method::POST, &path, Some(json!({ "verdict": verdict }))).await }
    };
    assert_eq!(review("reject").await.1["state"], "rejected");
    let (s, r) = review("approve").await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("approved")), "{r}");
    // An approval older than the environment's approval_ttl_days (7) doesn't count when it's applied.
    let mut old = r["reviews"].clone();
    old[0]["at"] = json!(old[0]["at"].as_i64().unwrap() - 8 * 86_400_000);
    api.db.write(|c| c.execute("UPDATE requests SET reviews = ? WHERE id = ?", code_sql::params![old.to_string(), id.as_str()])).unwrap();
    let (s, e) = api.as_ada(Method::POST, &at(&format!("/environments/production/requests/{id}/apply")), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{e}");
    assert_eq!(review("approve").await.1["state"], "approved");
    // Cat leaves the project before it's applied: her approval no longer counts.
    assert_eq!(api.signed_in("cat", false, Method::DELETE, &format!("/v1/workspace/projects/{team}/members/me"), None).await.0, StatusCode::NO_CONTENT);
    let (s, e) = api.as_ada(Method::POST, &at(&format!("/environments/production/requests/{id}/apply")), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{e}");
    // With a bypass list, only those on it apply without approval: not the owner, who isn't.
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 1, "bypass": ["usr_cat"] }))).await;
    assert!(s.is_success() && e["bypass"] == json!(["usr_cat"]), "{e}");
    let (s, e) = api.as_ada(Method::POST, &at(&format!("/environments/production/requests/{id}/apply")), Some(json!({ "bypass": true, "reason": "a fake outage" }))).await;
    assert!(s == StatusCode::FORBIDDEN && e["error"].as_str().unwrap().contains("bypass list"), "{s} {e}");
    // Approved again, but its author has left since (72nd review, 2.1): it isn't applied on his
    // word, and says so.
    assert_eq!(api.as_ada(Method::POST, &at(&format!("/environments/production/requests/{id}/review")), Some(json!({ "verdict": "approve" }))).await.1["state"], "approved");
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    let (s, e) = api.as_ada(Method::POST, &at(&format!("/environments/production/requests/{id}/apply")), None).await;
    assert!(s == StatusCode::CONFLICT && e["code"] == "stale" && e["error"].as_str().unwrap().contains("usr_bob"), "{s} {e}");
    assert_eq!(api.as_ada(Method::GET, &request, None).await.1["state"], "stale");
    assert_eq!(api.as_ada(Method::GET, &at("/environments/production/secrets/KEY/value"), None).await.1["value"], "prod");
    // A project bob isn't in is a 404 for him, as the workspace answers.
    assert_eq!(get("bob", format!("/v1/secrets/projects/{}/environments/development/secrets", api.project)).await.0, StatusCode::NOT_FOUND);
}

/// Guardrails (docs/secrets.md): with a policy of one production approval, a project's admin
/// can't take production back to none, Health and the operator's report show a project still
/// below it, and a new project's production is born at it.
#[tokio::test]
async fn a_policy_floor_holds_against_a_project_admin_and_new_projects_are_born_at_it() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "before" }))).await;
    let before = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{before}{rest}");
    api.join(&before, "cat", "admin", None).await;
    // Its secrets are made on first use: before the policy here.
    let (s, e) = api.as_ada(Method::GET, &at("/environments/production"), None).await;
    assert_eq!((s, e["approvals"].as_i64()), (StatusCode::OK, Some(0)), "{e}");
    let policy = json!({ "production_approvals": 1 });
    assert_eq!(api.signed_in("cat", false, Method::PUT, "/v1/secrets/policy", Some(policy.clone())).await.0, StatusCode::FORBIDDEN);
    let set = api.ok(Method::PUT, "/v1/secrets/policy", Some(policy)).await;
    assert_eq!((set["production_approvals"].as_i64(), set["max_token_days"].is_null()), (Some(1), true), "{set}");

    // Made before the policy, it isn't rewritten: Health says how far it is.
    let (s, h) = api.signed_in("cat", false, Method::GET, &at("/health"), None).await;
    assert_eq!(s, StatusCode::OK, "{h}");
    assert!(h.as_array().unwrap().iter().any(|f| f["issue"] == "off_policy" && f["environment"] == "production"), "{h}");
    // And the operator's report lists it, across projects, until it meets the floor.
    let below = |r: &Value| r["projects"].as_array().unwrap().iter().filter(|p| p["project"] == json!(before)).map(|p| p["findings"].clone()).collect::<Vec<_>>();
    let r = api.ok(Method::GET, "/v1/secrets/policy/report", None).await;
    assert!(below(&r).first().is_some_and(|f| f[0]["environment"] == "production" && f[0]["detail"].as_str().unwrap().contains("at least 1 approval")), "{r}");
    assert_eq!(api.signed_in("cat", false, Method::GET, "/v1/secrets/policy/report", None).await.0, StatusCode::FORBIDDEN, "a project's admin isn't the operator");
    let (s, e) = api.signed_in("cat", false, Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 1 }))).await;
    assert!(s.is_success(), "{e}");
    assert!(below(&api.ok(Method::GET, "/v1/secrets/policy/report", None).await).is_empty());
    let (s, e) = api.signed_in("cat", false, Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 0 }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    assert!(e["error"].as_str().unwrap().contains("roll secrets' policy") && e["error"].as_str().unwrap().contains("at least 1 approval"), "{e}");

    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "after" }))).await;
    let after = p["id"].as_str().unwrap();
    let (s, e) = api.as_ada(Method::GET, &format!("/v1/secrets/projects/{after}/environments/production"), None).await;
    assert_eq!((s, e["protected"].as_bool(), e["approvals"].as_i64()), (StatusCode::OK, Some(true), Some(1)), "{e}");
}

/// Step-up (docs/secrets.md, "Step-up"): a protected environment whose protection says `step_up`
/// asks a signed-in person's session for a recent sign-in (sudo mode's two hours) before it hands
/// out a value, with a 403 `step_up_required` that holds none, registers something that reveals
/// later as them (a sync, a bound `roll://` reference: they run as their maker, with no session to
/// ask), or changes a value (an overwrite can point an app somewhere else). The same session, once
/// it confirmed it's them, reveals, registers and writes; a project's token, which has no session,
/// is unaffected.
#[tokio::test]
async fn step_up_asks_a_stale_session_to_confirm_before_revealing_and_leaves_tokens_alone() {
    use roll_secrets::{Refusal, ResourceRef};
    let api = Api::new().await;
    api.member("ada", "admin", None).await;
    api.set("production", "DB_URL", "fake-db-url").await;
    api.set("production", "PLATFORM_TOKEN", "fake-platform-token").await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/search/logs", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let logs = ResourceRef::new(roll_workspace::Kind::Search, "logs");
    let session = |fresh_until: i64| roll_auth::SignedIn { user: "usr_ada".into(), handle: "ada".into(), admin: false, code_owner: None, fresh_until, session: "ses_ada".into() };
    let syncs = format!("/v1/secrets/projects/{}/syncs", api.project);
    let sync = json!({ "environment": "production", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } });
    let token = api.token(json!({ "environments": ["production"], "actions": ["read", "reveal", "write"] }));
    let value = "/environments/production/secrets/DB_URL/value";
    let full = format!("/v1/secrets/projects/{}{value}", api.project);
    let ada = |fresh_until: i64| api.signed_in_until("ada", false, fresh_until, Method::GET, &full, None);
    let fresh = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 3_600_000;
    // Before it's on, nothing changes: a sign-in long ago still reveals.
    assert_eq!(ada(0).await.0, StatusCode::OK);

    let e = api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "step_up": true }))).await;
    assert_eq!(e["step_up"], true, "{e}");
    let (s, refused) = ada(0).await;
    assert_eq!((s, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{refused}");
    assert!(refused["error"].as_str().unwrap().contains("confirm it's you") && !refused.to_string().contains("fake-db-url"), "{refused}");
    // Nor through the folder's values, or a stale session turning it off first.
    let (s, v) = api.as_member("ada", Method::GET, "/environments/production/values", None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{v}");
    let (s, v) = api.as_member("ada", Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "step_up": false }))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{v}");
    // Nor a sync that would push production's values out at the next sweep, nor a reference bound
    // to read one as her at every use.
    let (s, v) = api.signed_in_until("ada", false, 0, Method::POST, &syncs, Some(sync.clone())).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{v}");
    let stale = api.secrets.caller_of(false, Some(&session(0)), None).unwrap();
    assert!(matches!(api.secrets.bind_ref(&logs, "roll://production/DB_URL", &stale), Err(Refusal::Failed(roll_secrets::Error::StepUpRequired(_)))));
    // Nor a write: one that points DB_URL somewhere else is as bad as reading it.
    let key = format!("/v1/secrets/projects/{}/environments/production/secrets/DB_URL", api.project);
    let (s, v) = api.signed_in_until("ada", false, 0, Method::PUT, &key, Some(json!({ "value": "fake-elsewhere" }))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{v}");
    assert!(v["error"].as_str().unwrap().contains("changing or deleting values"), "{v}");

    let (s, v) = ada(fresh).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("fake-db-url")), "{v}");
    let (s, v) = api.signed_in_until("ada", false, fresh, Method::POST, &syncs, Some(sync)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let confirmed = api.secrets.caller_of(false, Some(&session(fresh)), None).unwrap();
    api.secrets.bind_ref(&logs, "roll://production/DB_URL", &confirmed).unwrap();
    let (s, v) = api.req(Method::GET, value, None, Some(&token)).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("fake-db-url")), "{v}");
    let (s, v) = api.signed_in_until("ada", false, fresh, Method::PUT, &key, Some(json!({ "value": "fake-db-url-2" }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, v) = api.req(Method::PUT, "/environments/production/secrets/DB_URL", Some(json!({ "value": "fake-db-url-3" })), Some(&token)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// roll secrets' policy's `step_up_protected` asks it of every protected environment, whatever its
/// own protection says, and a protection can't turn it off under it; one that isn't protected
/// stays as it was.
#[tokio::test]
async fn the_step_up_floor_covers_every_protected_environment() {
    let api = Api::new().await;
    api.set("production", "PROD_KEY", "fake-prod").await;
    api.set("staging", "STAGING_KEY", "fake-staging").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0 }))).await;
    let set = api.ok(Method::PUT, "/v1/secrets/policy", Some(json!({ "step_up_protected": true }))).await;
    assert_eq!(set["step_up_protected"], true, "{set}");
    let values = |env: &str| format!("/v1/secrets/projects/{}/environments/{env}/values", api.project);
    let (production, staging) = (values("production"), values("staging"));

    let (s, v) = api.signed_in("root", true, Method::GET, &production, None).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("step_up_required")), "{v}");
    assert_eq!(api.ok(Method::GET, "/environments/production", None).await["step_up"], true);
    let (s, v) = api.signed_in("root", true, Method::GET, &staging, None).await;
    assert_eq!((s, v["values"]["STAGING_KEY"].as_str()), (StatusCode::OK, Some("fake-staging")), "{v}");
    let (s, v) = api.call(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "step_up": false }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    assert!(v["error"].as_str().unwrap().contains("step_up_protected"), "{v}");
    // The operator's token has no session: it reads as before.
    assert_eq!(api.values("production", "/").await["values"]["PROD_KEY"], "fake-prod");
}

/// Approved reveals (docs/secrets.md, "Approved reveals"), as Vault's control groups: where a
/// protected environment's protection says `reveal_approval`, a person's reveal there is a 403
/// `reveal_approval_required` (holding no value) until they open a reveal request and another
/// person who may approve the environment's changes approves it; never their own approval. The
/// approval is good for one reveal: the next one asks again. roll's runtimes and the operator's
/// token never wait. Every step is in the audit log.
#[tokio::test]
async fn a_reveal_where_the_environment_asks_waits_on_another_persons_approval_and_is_used_once() {
    let api = Api::new().await;
    api.member("ada", "admin", None).await;
    api.member("bob", "admin", None).await;
    api.set("production", "DB_URL", "fake-db-url").await;
    api.set("production", "OTHER", "fake-other").await;
    let value = "/environments/production/secrets/DB_URL/value";
    let refused = |(s, v): (StatusCode, Value)| {
        assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("reveal_approval_required")), "{v}");
        assert!(!v.to_string().contains("fake-db-url") && v["error"].as_str().unwrap().contains("reveal-requests"), "{v}");
    };
    let e = api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "reveal_approval": true }))).await;
    assert_eq!(e["reveal_approval"], true, "{e}");
    refused(api.as_member("ada", Method::GET, value, None).await);
    refused(api.as_member("ada", Method::GET, "/environments/production/values", None).await);

    let (s, r) = api.as_member("ada", Method::POST, "/environments/production/reveal-requests", Some(json!({ "keys": ["DB_URL"], "reason": "checking the migration's database" }))).await;
    assert_eq!((s, r["state"].as_str(), r["yours"].as_bool()), (StatusCode::CREATED, Some("open"), Some(true)), "{r}");
    let decide = |id: &str, verdict: &str| format!("/environments/production/reveal-requests/{id}/{verdict}");
    let id = r["id"].as_str().unwrap().to_string();
    let (s, v) = api.as_member("ada", Method::POST, &decide(&id, "approve"), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
    refused(api.as_member("ada", Method::GET, value, None).await);
    let (s, waiting) = api.as_member("bob", Method::GET, "/environments/production/reveal-requests?state=open", None).await;
    assert_eq!((s, waiting[0]["id"].as_str(), waiting[0]["may_decide"].as_bool()), (StatusCode::OK, Some(id.as_str()), Some(true)), "{waiting}");
    let (s, v) = api.as_member("bob", Method::POST, &decide(&id, "approve"), Some(json!({ "note": "go ahead" }))).await;
    assert_eq!((s, v["state"].as_str()), (StatusCode::OK, Some("approved")), "{v}");

    // Once: the approved key, and only it.
    refused(api.as_member("ada", Method::GET, "/environments/production/secrets/OTHER/value", None).await);
    let (s, v) = api.as_member("ada", Method::GET, value, None).await;
    assert_eq!((s, v["value"].as_str()), (StatusCode::OK, Some("fake-db-url")), "{v}");
    refused(api.as_member("ada", Method::GET, value, None).await);
    let (_, r) = api.as_member("ada", Method::GET, &format!("/environments/production/reveal-requests/{id}"), None).await;
    assert_eq!(r["state"], "used", "{r}");

    // Machines never wait: roll's runtimes, and the deployment's own token.
    let (s, p) = (api.secrets.clone(), api.project.clone());
    let got = tokio::task::spawn_blocking(move || s.values(&p, "production", "/", true, Some("app:web"), &roll_secrets::Caller::consumer("app:web")).unwrap()).await.unwrap();
    assert_eq!(got.values["DB_URL"].expose(), "fake-db-url");
    assert_eq!(api.values("production", "/").await["values"]["DB_URL"], "fake-db-url");

    let (_, audit) = api.call(Method::GET, "/audit?env=production", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().filter_map(|r| r["action"].as_str()).filter(|a| a.starts_with("reveal_request.")).collect();
    for a in ["reveal_request.open", "reveal_request.approve", "reveal_request.use"] {
        assert!(actions.contains(&a), "{a}: {actions:?}");
    }
    assert!(!audit.to_string().contains("fake-db-url"), "{audit}");
}

/// Lasting access (docs/secrets.md, "Approved reveals"): where production asks for approved
/// reveals, a person's sync that pushes it and a workload identity's rule that reveals there are
/// 403 `lasting_approval_required`, carrying the registration. A look approval never pays for
/// them (and isn't used by trying); an approval for exactly that registration does, once, and
/// never for another.
#[tokio::test]
async fn lasting_access_waits_on_an_approval_for_exactly_that_registration() {
    let api = Api::new().await;
    api.member("ada", "admin", None).await;
    api.member("bob", "admin", None).await;
    api.set("production", "DB_URL", "fake-db-url").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "reveal_approval": true }))).await;
    let sync = json!({ "environment": "production", "kind": "fake-store", "target": { "name": "ci" } });
    let identity = json!({ "name": "racks", "kind": "machine", "environments": ["production"], "paths": ["/api"], "actions": ["read", "reveal"] });
    let refused = |(s, v): (StatusCode, Value)| {
        assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("lasting_approval_required")), "{v}");
        v["lasting"].clone()
    };
    let requests = "/environments/production/reveal-requests";
    let api = &api;
    let approved = |body: Value| async move {
        let (s, r) = api.as_member("ada", Method::POST, requests, Some(body)).await;
        assert_eq!(s, StatusCode::CREATED, "{r}");
        let id = r["id"].as_str().unwrap().to_string();
        let (s, v) = api.as_member("bob", Method::POST, &format!("{requests}/{id}/approve"), None).await;
        assert_eq!((s, v["state"].as_str()), (StatusCode::OK, Some("approved")), "{v}");
        id
    };

    let for_sync = refused(api.as_member("ada", Method::POST, "/syncs", Some(sync.clone())).await);
    assert_eq!((for_sync["registration"].as_str(), for_sync["paths"].clone()), (Some("sync"), json!(["/"])), "{for_sync}");
    let for_identity = refused(api.as_member("ada", Method::POST, "/identities", Some(identity.clone())).await);
    assert_eq!(for_identity["paths"], json!(["/api"]), "the rule's own folders: {for_identity}");

    // A look at every key pays for neither, and stays unused.
    let look = approved(json!({ "reason": "checking the database" })).await;
    refused(api.as_member("ada", Method::POST, "/syncs", Some(sync.clone())).await);
    refused(api.as_member("ada", Method::POST, "/identities", Some(identity.clone())).await);
    assert_eq!(api.as_member("ada", Method::GET, &format!("{requests}/{look}"), None).await.1["state"], "approved");

    // Lasting access for exactly that sync: the identity still waits; the sync is made, once.
    let lasting = approved(json!({ "kind": "lasting", "lasting": for_sync, "reason": "pushing production to CI" })).await;
    let (_, shown) = api.as_member("bob", Method::GET, &format!("{requests}/{lasting}"), None).await;
    assert_eq!((shown["kind"].as_str(), shown["what"].as_str().is_some_and(|w| w.contains("sync pushes production:/"))), (Some("lasting"), true), "{shown}");
    refused(api.as_member("ada", Method::POST, "/identities", Some(identity.clone())).await);
    refused(api.as_member("ada", Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake-store", "target": { "name": "ci-2" } }))).await);
    let (s, made) = api.as_member("ada", Method::POST, "/syncs", Some(sync.clone())).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    refused(api.as_member("ada", Method::POST, "/syncs", Some(sync)).await);

    approved(json!({ "kind": "lasting", "lasting": for_identity, "reason": "the racks read the API's keys" })).await;
    let (s, made) = api.as_member("ada", Method::POST, "/identities", Some(identity)).await;
    assert!(s.is_success(), "{made}");
    assert_eq!(api.as_member("ada", Method::GET, &format!("{requests}/{look}"), None).await.1["state"], "approved", "a look is never used by lasting access");
}

/// Lasting access names who may log in (docs/secrets.md, "Approved reveals"): a workload
/// identity's approval is for it with the keys it pins, so replacing them asks again, and a
/// bootstrap token for a machine identity asks for its own. A person's backup schedule is listed
/// with what reads production as people, paused when approved reveals are turned on there, and
/// setting it up again waits on lasting access too.
#[tokio::test]
async fn lasting_access_covers_who_logs_in_and_a_persons_backups_pause_when_it_turns_on() {
    let api = Api::new().await;
    api.member("ada", "admin", None).await;
    api.member("bob", "admin", None).await;
    api.set("production", "DB_URL", "fake-db-url").await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let schedule = json!({ "bucket": "assets", "recipient": roll_secrets::crypto::public_key(&[7u8; 32]) });
    let (s, v) = api.as_member("ada", Method::PUT, "/backup/schedule", Some(schedule.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "reveal_approval": true }))).await;
    let paused = api.ok(Method::GET, "/backup/schedule", None).await;
    assert!(paused["paused_at"].is_i64() && paused["paused_why"].as_str().unwrap().contains("approved reveals"), "{paused}");
    let (_, list) = api.as_member("bob", Method::GET, "/environments/production/lasting-access", None).await;
    assert!(list.as_array().unwrap().iter().any(|r| r["lasting"]["registration"] == "backup" && r["active"] == false && r["approval"].is_null()), "{list}");
    let refused = |(s, v): (StatusCode, Value)| {
        assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("lasting_approval_required")), "{v}");
        v["lasting"].clone()
    };
    assert_eq!(refused(api.as_member("ada", Method::PUT, "/backup/schedule", Some(schedule)).await)["registration"], "backup");

    let requests = "/environments/production/reveal-requests";
    let api = &api;
    let approved = |lasting: Value| async move {
        let (s, r) = api.as_member("ada", Method::POST, requests, Some(json!({ "kind": "lasting", "lasting": lasting, "reason": "the shop's pods" }))).await;
        assert_eq!(s, StatusCode::CREATED, "{r}");
        let (s, v) = api.as_member("bob", Method::POST, &format!("{requests}/{}/approve", r["id"].as_str().unwrap()), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        r
    };
    let (k8s, other) = (Issuer::new().jwks().to_string(), Issuer::new().jwks().to_string());
    let pods = |jwks: &str| json!({ "name": "pods", "issuer": "https://k8s.example", "audience": "roll", "subject": "system:serviceaccount:shop:web", "environments": ["production"], "actions": ["read", "reveal"], "jwks": jwks });
    let for_pods = refused(api.as_member("ada", Method::POST, "/identities", Some(pods(&k8s))).await);
    assert!(for_pods["trust"]["issuer"] == "https://k8s.example" && for_pods["trust"]["keys"].is_string(), "who logs in is part of it: {for_pods}");
    let r = approved(for_pods).await;
    assert!(r["what"].as_str().unwrap().contains("tokens from https://k8s.example"), "the approver sees who logs in: {r}");
    refused(api.as_member("ada", Method::POST, "/identities", Some(pods(&other))).await);
    let (s, made) = api.as_member("ada", Method::POST, "/identities", Some(pods(&k8s))).await;
    assert!(s.is_success(), "{made}");
    let rekey = refused(api.as_member("ada", Method::PUT, &format!("/identities/{}/jwks", made["id"].as_str().unwrap()), Some(json!({ "jwks": other }))).await);
    assert_eq!(rekey["registration"], "identity", "{rekey}");

    // A machine identity someone else made: one more machine of it is lasting access of its own.
    let racks = api.ok(Method::POST, "/identities", Some(json!({ "name": "racks", "kind": "machine", "environments": ["production"], "actions": ["read", "reveal"] }))).await;
    let bootstrap = format!("/identities/{}/bootstrap", racks["id"].as_str().unwrap());
    let for_machine = refused(api.as_member("ada", Method::POST, &bootstrap, Some(json!({ "minutes": 5 }))).await);
    assert_eq!((for_machine["registration"].as_str(), for_machine["trust"]["kind"].as_str()), (Some("bootstrap"), Some("machine")), "{for_machine}");
    approved(for_machine).await;
    let (s, v) = api.as_member("ada", Method::POST, &bootstrap, Some(json!({ "minutes": 5 }))).await;
    assert!(s.is_success() && v["secret"].is_string(), "{v}");
}

/// What reads production as people (docs/secrets.md, "Reviewing lasting access"): a sync made
/// before approved reveals were turned on is listed with no approval, one made under a lasting
/// approval with that request. Only the environment's standing admins see the list (404 for a
/// developer), and no value is in it.
#[tokio::test]
async fn approvers_see_what_reads_an_environment_as_people_and_what_approved_each() {
    let api = Api::new().await;
    api.member("ada", "admin", None).await;
    api.member("bob", "admin", None).await;
    api.member("vic", "developer", None).await;
    api.set("production", "DB_URL", "fake-db-url").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0 }))).await;
    let sync = |name: &str| json!({ "environment": "production", "kind": "fake-store", "target": { "name": name } });
    let (s, before) = api.as_member("ada", Method::POST, "/syncs", Some(sync("fake-early"))).await;
    assert_eq!(s, StatusCode::CREATED, "{before}");

    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 0, "reveal_approval": true }))).await;
    let (s, v) = api.as_member("ada", Method::POST, "/syncs", Some(sync("fake-later"))).await;
    assert_eq!((s, v["code"].as_str()), (StatusCode::FORBIDDEN, Some("lasting_approval_required")), "{v}");
    let requests = "/environments/production/reveal-requests";
    let (_, r) = api.as_member("ada", Method::POST, requests, Some(json!({ "kind": "lasting", "lasting": v["lasting"], "reason": "a fake CI store" }))).await;
    let request = r["id"].as_str().unwrap().to_string();
    api.as_member("bob", Method::POST, &format!("{requests}/{request}/approve"), None).await;
    let (s, after) = api.as_member("ada", Method::POST, "/syncs", Some(sync("fake-later"))).await;
    assert_eq!(s, StatusCode::CREATED, "{after}");

    let (s, list) = api.as_member("bob", Method::GET, "/environments/production/lasting-access", None).await;
    assert_eq!(s, StatusCode::OK, "{list}");
    let rows: Vec<(&str, &str, Option<&str>, &str)> = list.as_array().unwrap().iter().map(|r| (r["lasting"]["registration"].as_str().unwrap(), r["id"].as_str().unwrap(), r["approval"].as_str(), r["person"].as_str().unwrap())).collect();
    assert_eq!(rows, [("sync", before["id"].as_str().unwrap(), None, "usr_ada"), ("sync", after["id"].as_str().unwrap(), Some(request.as_str()), "usr_ada")], "made before it first: {list}");
    assert!(list[1]["what"].as_str().unwrap().contains("sync pushes production:/") && !list.to_string().contains("fake-db-url"), "{list}");

    let (s, v) = api.as_member("vic", Method::GET, "/environments/production/lasting-access", None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "{v}");
}

/// A restore comes back within roll secrets' policy: a sync of a kind it rules out isn't restored,
/// and `leaks.rotate` and `breakglass` come back at their floors.
#[tokio::test]
async fn a_restore_brings_back_nothing_below_the_policy() {
    let api = Api::new().await;
    api.set("staging", "PLATFORM_TOKEN", "fake-platform-token").await;
    api.set("production", "PROD_TOKEN", "fake-prod-token").await;
    api.ok(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    api.ok(Method::PATCH, "", Some(json!({ "breakglass": ["*"] }))).await;
    let secret = [9u8; 32];
    let b = api.ok(Method::POST, "/backup", Some(json!({ "recipient": roll_secrets::crypto::public_key(&secret) }))).await;
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(b["sealed"].clone()).unwrap();
    let archive: Value = serde_json::from_slice(&roll_secrets::crypto::open_sealed(&secret, b["context"].as_str().unwrap(), &sealed).unwrap()).unwrap();

    api.ok(Method::PUT, "/v1/secrets/policy", Some(json!({ "sync_kinds": [], "leaks_rotate": "managed", "no_breakglass": true, "production_approvals": 1 }))).await;
    let (s, e) = api.call(Method::PATCH, "", Some(json!({ "breakglass": ["bob"] }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    let (s, e) = api.call(Method::POST, "/syncs", Some(json!({ "environment": "staging", "kind": "fake", "target": { "name": "y", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "{e}");
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "restored" }))).await;
    let to = |p: &str| format!("/v1/secrets/projects/{}{p}", other["id"].as_str().unwrap());
    let r = api.ok(Method::POST, &to("/restore"), Some(archive)).await;
    assert_eq!(r["syncs"].as_u64(), Some(0), "{r}");
    assert!(r["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("fake sync") && w.as_str().unwrap().contains("roll secrets' policy")), "{r}");
    let restored = api.ok(Method::GET, &to(""), None).await;
    assert_eq!((&restored["leaks"]["rotate"], &restored["breakglass"]), (&json!("managed"), &json!([])), "{restored}");
    // Its production was born needing an approval: the restore's own load still went in, and the
    // protection stays.
    assert_eq!(api.ok(Method::GET, &to("/environments/production/values"), None).await["values"]["PROD_TOKEN"], "fake-prod-token");
    assert_eq!(api.ok(Method::GET, &to("/environments/production"), None).await["approvals"], 1);
}

/// A project whose production isn't protected (made before new ones started with it protected) is
/// never changed silently: Health says so and names what reaches it (owners and admins, a developer
/// who names it, a check that read it), a developer's default still leaves it out, and protecting it
/// as a new project's is (no approvals) clears the finding with writes still direct.
#[tokio::test]
async fn an_unprotected_production_is_a_health_finding_until_protected() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "old" }))).await;
    let old = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{old}{rest}");
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": false }))).await;
    assert!(s.is_success(), "{e}");
    api.as_ada(Method::PUT, &at("/environments/production/secrets/KEY"), Some(json!({ "value": "prod" }))).await;
    api.join(&old, "bob", "developer", None).await;
    api.join(&old, "cat", "developer", Some(vec!["production"])).await;
    assert_eq!(api.signed_in("bob", false, Method::GET, &at("/environments/production/secrets/KEY/value"), None).await.0, StatusCode::FORBIDDEN, "D3 without protection too");
    let caller = roll_secrets::Caller::consumer("check:acme/web#deploy");
    api.secrets.values(&old, "production", "/", true, Some("check:acme/web#deploy"), &caller).unwrap();
    let flagged = |found: &Value| found.as_array().unwrap().iter().find(|f| f["issue"] == "production_unprotected").map(|f| f["detail"].as_str().unwrap().to_string());
    let (_, found) = api.as_ada(Method::GET, &at("/health"), None).await;
    let detail = flagged(&found).expect("flagged");
    assert!(detail.contains("owners") && detail.contains("ada") && detail.contains("developers who name it") && detail.contains("cat") && !detail.contains("bob") && detail.contains("checks acme/web#deploy"), "{detail}");
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 0 }))).await;
    assert!(s.is_success(), "{e}");
    let (_, found) = api.as_ada(Method::GET, &at("/health"), None).await;
    assert_eq!(flagged(&found), None);
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/secrets/KEY"), Some(json!({ "value": "new" }))).await;
    assert!(s.is_success(), "no approvals asked: a direct write {e}");
}

/// A database from before #688: an admin had protected staging with `approvals: 0`, which took
/// change requests then (0 counted as 1). Opening the store keeps that, once: 0 becomes 1, in the
/// audit log, and a write there is still a change request. Production as old projects had it
/// (unprotected) isn't touched.
#[tokio::test]
async fn an_upgrade_keeps_requests_where_approvals_were_zero() {
    let api = Api::new().await;
    // Its environments are made on first use.
    api.ok(Method::GET, "/environments", None).await;
    api.db
        .write(|c| {
            c.execute("DELETE FROM code_migrations WHERE name = 'secrets-protected-approvals-zero-kept'", ())?;
            c.execute("UPDATE environments SET protected = 1, approvals = 0 WHERE project_id = ? AND slug = 'staging'", [api.project.as_str()])?;
            c.execute("UPDATE environments SET protected = 0, approvals = 0 WHERE project_id = ? AND slug = 'production'", [api.project.as_str()])?;
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();
    let opts = Options { keyring: Ok(Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, clouds: None, workloads: None, gateways: None };
    let upgraded = Arc::new(Secrets::new(api.db.clone(), api.ws.clone(), opts).unwrap());
    let send = |method: Method, rest: &str, body: Option<Value>| {
        let req = Request::builder().method(method).uri(format!("/v1/secrets/projects/{}{rest}", api.project)).header("content-type", "application/json").body(Body::from(body.map(|b| b.to_string()).unwrap_or_default())).unwrap();
        let router = roll_secrets::router(upgraded.clone());
        async move {
            let res = router.oneshot(req).await.unwrap();
            let status = res.status();
            let bytes = res.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (_, staging) = send(Method::GET, "/environments/staging", None).await;
    assert_eq!((staging["protected"].as_bool(), staging["approvals"].as_i64()), (Some(true), Some(1)), "{staging}");
    let (s, e) = send(Method::PUT, "/environments/staging/secrets/KEY", Some(json!({ "value": "x" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")), "{e}");
    let (_, production) = send(Method::GET, "/environments/production", None).await;
    assert_eq!((production["protected"].as_bool(), production["approvals"].as_i64()), (Some(false), Some(0)), "{production}");
    let audit = upgraded.audit(&api.project, roll_secrets::AuditFilter::default(), &roll_secrets::Caller::operator()).unwrap();
    assert!(audit.iter().any(|a| a.environment.as_deref() == Some("staging") && a.summary == "approvals 0 → 1: kept requests as before (#688)"), "{audit:?}");
}

/// docs/members.md, "Remove, and leave": once a member is removed, their own token stops reaching
/// the project, a sync they made stops pushing, and their identity's logins are refused.
#[tokio::test]
async fn a_removed_members_token_sync_and_identity_stop() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "bob", "admin", None).await;
    for key in ["PLATFORM_TOKEN", "A"] {
        api.as_ada(Method::PUT, &at(&format!("/environments/development/secrets/{key}")), Some(json!({ "value": "1" }))).await;
    }
    let token = api.gate.issue("bob's", roll_secrets::access::rule(&team, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), Some("usr_bob"));
    assert_eq!(api.req(Method::GET, &at("/environments/development/values"), None, Some(&token)).await.0, StatusCode::OK);
    let (s, e) = api.signed_in("bob", false, Method::POST, &at("/syncs"), Some(json!({ "environment": "development", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    api.secrets.sweep().unwrap();
    let pushed = api.sync.pushes.lock().unwrap().len();
    assert!(pushed >= 1);
    let issuer = Issuer::new();
    *api.sent.1.lock().unwrap() = Some(issuer.jwks());
    let identity = json!({ "name": "deploy", "issuer": ISSUER, "audience": "roll", "subject": "repo:acme/web:ref:refs/heads/main", "environments": ["development"], "actions": ["read", "reveal"], "ttl_minutes": 10 });
    let (s, i) = api.signed_in("bob", false, Method::POST, &at("/identities"), Some(identity)).await;
    assert_eq!(s, StatusCode::CREATED, "{i}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let jwt = issuer.sign(json!({ "iss": ISSUER, "aud": "roll", "sub": "repo:acme/web:ref:refs/heads/main", "exp": now + 300, "iat": now }));
    let login = json!({ "identity": i["id"], "token": jwt });
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(login.clone())).await.0, StatusCode::OK);

    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.req(Method::GET, &at("/environments/development/values"), None, Some(&token)).await.0, StatusCode::NOT_FOUND, "his token reaches only what his session does");
    api.as_ada(Method::PUT, &at("/environments/development/secrets/A"), Some(json!({ "value": "2" }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushed, "his sync stopped");
    let (s, e) = api.call(Method::POST, "/v1/secrets/login", Some(login)).await;
    assert!(!s.is_success(), "his identity's logins are refused: {s} {e}");
}

/// A member demoted but still in the project: the dynamic credentials issued to them where their
/// new role no longer reveals end at once (audited); the one it still allows keeps working.
#[tokio::test]
async fn a_demotion_revokes_the_dynamic_credentials_the_new_role_no_longer_reveals() {
    let api = Api::new().await;
    let p = api.project.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    for env in ["production", "development"] {
        api.ok(Method::PUT, &format!("/environments/{env}/secrets/TEMP_KEY"), Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic" } }))).await;
    }
    let (s, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "bob@example.com", "role": "admin" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{inv}");
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("bob", false, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    let mut issued = vec![];
    for env in ["production", "development"] {
        let (s, v) = api.signed_in("bob", false, Method::POST, &format!("/v1/secrets/projects/{p}/environments/{env}/resolve"), Some(json!({ "consumer": "app:web" }))).await;
        assert!(s.is_success() && v["leases"].as_array().is_some_and(|l| l.len() == 1), "{s} {v}");
        issued.push(v["leases"][0].as_str().unwrap().to_string());
    }
    let live = api.fake.live_keys.lock().unwrap().len();

    assert_eq!(api.call(Method::PATCH, &format!("/v1/workspace/projects/{p}/members/usr_bob"), Some(json!({ "role": "developer" }))).await.0, StatusCode::OK);
    let leases = api.ok(Method::GET, "/leases", None).await;
    let ended = |id: &str| leases.as_array().unwrap().iter().find(|l| l["id"] == id).is_some_and(|l| !l["revoked_at"].is_null());
    assert!(ended(&issued[0]) && !ended(&issued[1]), "production's ended, development's didn't: {leases}");
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), live - 1);
    let audit = api.ok(Method::GET, "/audit?action=lease.revoke", None).await;
    assert!(audit.to_string().contains("usr_bob may no longer reveal production"), "{audit}");
    // Protecting development narrows him again, with no member event (72nd review, 1.2): a
    // developer's role reaches only what isn't protected, so his lease there ends now too.
    api.ok(Method::PUT, "/environments/development/policy", Some(json!({ "protected": true }))).await;
    let leases = api.ok(Method::GET, "/leases", None).await;
    assert!(leases.as_array().unwrap().iter().find(|l| l["id"] == issued[1].as_str()).is_some_and(|l| !l["revoked_at"].is_null()), "{leases}");
    assert_eq!(api.fake.live_keys.lock().unwrap().len(), live - 2);
    let audit = api.ok(Method::GET, "/audit?action=lease.revoke", None).await.to_string();
    assert!(audit.contains("usr_bob may no longer reveal development:/, it was protected"), "{audit}");
}

/// docs/members-v1-1.md, "When a group loses a role": bob is an admin only through a group. What he
/// made through it (a token, a sync, an identity) works while he's in the group, and stops as soon
/// as he's taken out of it (`maker_reaches` reads his grant now).
#[tokio::test]
async fn a_removed_group_members_token_sync_and_identity_stop() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    for key in ["PLATFORM_TOKEN", "A"] {
        api.as_ada(Method::PUT, &at(&format!("/environments/development/secrets/{key}")), Some(json!({ "value": "1" }))).await;
    }
    // The operator makes the group and puts bob in it; ada, an owner but not in it, can't give it
    // a role (D11), and the operator can.
    let (s, g) = api.call(Method::POST, "/v1/workspace/groups", Some(json!({ "name": "platform" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{g}");
    let group = g["id"].as_str().unwrap().to_string();
    assert_eq!(api.call(Method::PUT, &format!("/v1/workspace/groups/{group}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    let role = format!("/v1/workspace/projects/{team}/groups/{group}");
    let (s, e) = api.as_ada(Method::PUT, &role, Some(json!({ "role": "admin" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{e}");
    let (s, e) = api.call(Method::PUT, &role, Some(json!({ "role": "admin" }))).await;
    assert_eq!(s, StatusCode::OK, "{e}");

    let token = api.gate.issue("bob's", roll_secrets::access::rule(&team, None, None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]), Some("usr_bob"));
    assert_eq!(api.req(Method::GET, &at("/environments/development/values"), None, Some(&token)).await.0, StatusCode::OK);
    let (s, e) = api.signed_in("bob", false, Method::POST, &at("/syncs"), Some(json!({ "environment": "development", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    api.secrets.sweep().unwrap();
    let pushed = api.sync.pushes.lock().unwrap().len();
    assert!(pushed >= 1);
    let issuer = Issuer::new();
    *api.sent.1.lock().unwrap() = Some(issuer.jwks());
    let identity = json!({ "name": "deploy", "issuer": ISSUER, "audience": "roll", "subject": "repo:acme/web:ref:refs/heads/main", "environments": ["development"], "actions": ["read", "reveal"], "ttl_minutes": 10 });
    let (s, i) = api.signed_in("bob", false, Method::POST, &at("/identities"), Some(identity)).await;
    assert_eq!(s, StatusCode::CREATED, "{i}");
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let jwt = issuer.sign(json!({ "iss": ISSUER, "aud": "roll", "sub": "repo:acme/web:ref:refs/heads/main", "exp": now + 300, "iat": now }));
    let login = json!({ "identity": i["id"], "token": jwt });
    assert_eq!(api.call(Method::POST, "/v1/secrets/login", Some(login.clone())).await.0, StatusCode::OK);

    // Out of the group: everything he made through it stops at once.
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/groups/{group}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.req(Method::GET, &at("/environments/development/values"), None, Some(&token)).await.0, StatusCode::NOT_FOUND, "his token reaches only what his session does");
    api.as_ada(Method::PUT, &at("/environments/development/secrets/A"), Some(json!({ "value": "2" }))).await;
    api.secrets.sweep().unwrap();
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushed, "his sync stopped");
    let (s, e) = api.call(Method::POST, "/v1/secrets/login", Some(login)).await;
    assert!(!s.is_success(), "his identity's logins are refused: {s} {e}");
}

/// docs/members.md: what a member made runs at their rights as they are now. Demoted from admin to
/// developer, their backup schedule, gateway and sync stop (they're an admin's to make; the sync
/// shows on Health) while their identity narrows to a developer's reach; demoted to viewer, the
/// identity's logins stop too.
#[tokio::test]
async fn a_demoted_members_backup_gateway_identity_and_sync_stop_or_narrow() {
    let api = Api::new().await;
    let p = api.project.clone();
    let (s, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "cat@example.com", "role": "admin" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{inv}");
    let token = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("cat", false, Method::POST, &format!("/v1/workspace/invites/{token}/accept"), None).await.0, StatusCode::OK);
    let as_cat = |method: Method, rest: &str, body: Option<Value>| {
        let path = format!("/v1/secrets/projects/{p}{rest}");
        let api = &api;
        async move { api.signed_in("cat", false, method, &path, body).await }
    };
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.set("staging", "API_KEY", "staging-key").await;
    api.set("development", "PLATFORM_TOKEN", "tok_1").await;

    // As an admin she sets up a backup schedule, an identity, a sync and a gateway.
    let schedule = json!({ "bucket": "assets", "recipient": roll_secrets::crypto::public_key(&[7u8; 32]), "every_hours": 24, "keep": 5 });
    let (s, e) = as_cat(Method::PUT, "/backup/schedule", Some(schedule)).await;
    assert!(s.is_success(), "{e}");
    let issuer = Issuer::new();
    *api.sent.1.lock().unwrap() = Some(issuer.jwks());
    let identity = json!({ "name": "deploy", "issuer": ISSUER, "audience": "roll", "subject": "repo:acme/web:ref:refs/heads/main", "environments": ["staging"], "actions": ["read", "reveal"], "ttl_minutes": 10 });
    let (s, i) = as_cat(Method::POST, "/identities", Some(identity)).await;
    assert_eq!(s, StatusCode::CREATED, "{i}");
    let (s, e) = as_cat(Method::POST, "/syncs", Some(json!({ "environment": "development", "kind": "fake", "target": { "name": "x", "token_key": "PLATFORM_TOKEN" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{e}");
    let (s, made) = as_cat(Method::POST, "/gateways", Some(json!({ "name": "vpc" }))).await;
    assert_eq!(s, StatusCode::CREATED, "{made}");
    let gw = made["gateway"]["id"].as_str().unwrap().to_string();
    let gw_grant = api.gate.tokens.lock().unwrap().get(made["token"].as_str().unwrap()).cloned().unwrap();

    let backups = || api.sent.4.lock().unwrap().keys().filter(|(b, k)| b == "assets" && k.starts_with(&format!("roll-secrets/backups/{p}/"))).count();
    let sweep = || {
        let (s, db, p) = (api.secrets.clone(), api.db.clone(), p.clone());
        async move {
            // Every schedule due now, whatever ran before.
            db.write(move |c| c.execute("UPDATE backup_schedules SET next_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
            tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
        }
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let jwt = issuer.sign(json!({ "iss": ISSUER, "aud": "roll", "sub": "repo:acme/web:ref:refs/heads/main", "exp": now + 300, "iat": now }));
    let login = || api.call(Method::POST, "/v1/secrets/login", Some(json!({ "identity": i["id"], "token": jwt })));
    let change = |v: &'static str| api.ok(Method::PUT, "/environments/development/secrets/A", Some(json!({ "value": v })));

    change("1").await;
    sweep().await;
    let (pushed, made_backups) = (api.sync.pushes.lock().unwrap().len(), backups());
    assert!(pushed >= 1 && made_backups == 1, "{pushed} {made_backups}");
    assert_eq!(login().await.0, StatusCode::OK);
    assert!(api.secrets.gateway_link(&gw, false, None, Some(&gw_grant)).is_ok());

    // A developer: what's an admin's stops; the identity and the sync narrow to her reach now.
    let demote = |role: &'static str| {
        let (api, path) = (&api, format!("/v1/workspace/projects/{p}/members/usr_cat"));
        async move { api.call(Method::PATCH, &path, Some(json!({ "role": role }))).await }
    };
    assert_eq!(demote("developer").await.0, StatusCode::OK);
    change("2").await;
    sweep().await;
    assert_eq!(backups(), made_backups, "her backup schedule stopped");
    let schedule = api.ok(Method::GET, "/backup/schedule", None).await;
    assert!(schedule["last_error"].as_str().is_some_and(|e| e.contains("usr_cat")), "{schedule}");
    assert!(api.secrets.gateway_link(&gw, false, None, Some(&gw_grant)).is_err(), "her gateway stopped");
    let (s, l) = login().await;
    assert_eq!(s, StatusCode::OK, "staging reveal is a developer's: {l}");
    let narrowed = l["token"].as_str().unwrap().to_string();
    assert_eq!(api.req(Method::GET, "/environments/staging/values", None, Some(&narrowed)).await.0, StatusCode::OK);
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushed, "her sync stopped: making one is an admin's");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "sync_stopped" && f["detail"].as_str().unwrap().contains("may no longer admin")), "{health}");

    // A viewer: no values anywhere, so the identity doesn't log in, the token it gave reaches
    // nothing it can't, and the sync stops.
    assert_eq!(demote("viewer").await.0, StatusCode::OK);
    assert_eq!(api.req(Method::GET, "/environments/staging/values", None, Some(&narrowed)).await.0, StatusCode::FORBIDDEN, "a login's token acts within its maker now");
    let (s, e) = login().await;
    assert!(!s.is_success(), "{s} {e}");
    let pushed = api.sync.pushes.lock().unwrap().len();
    change("3").await;
    sweep().await;
    assert_eq!(api.sync.pushes.lock().unwrap().len(), pushed, "her sync stopped");
}

/// Placeholders and host bindings follow their maker (docs/members.md, "Remove, and leave"): a
/// binding swaps only while whoever set it may still manage its folder, and a placeholder made for
/// a member's consumer only while they may still reveal there. Each stops when its maker is
/// demoted below what it does, and a binding that stopped still never hands out the value.
#[tokio::test]
async fn a_demoted_members_host_binding_and_placeholders_stop() {
    use roll_secrets::proxy::{Place, Position, Refusal};
    let api = Api::new().await;
    let p = api.project.clone();
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "cat@example.com", "role": "admin" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("cat", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    api.set("staging", "STRIPE_KEY", "sk_test_fake_member_1").await;
    let bind = json!({ "hosts": ["api.stripe.com"], "query": "key" });
    let (s, e) = api.signed_in("cat", false, Method::PUT, &format!("/v1/secrets/projects/{p}/environments/staging/secrets/STRIPE_KEY/hosts"), Some(bind.clone())).await;
    assert!(s.is_success(), "{e}");
    let issue = |consumer: &'static str, maker: Option<&'static str>| {
        let api = &api;
        async move {
            let r = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": consumer, "untrusted": true, "placeholders": true, "maker": maker }))).await;
            r["values"]["STRIPE_KEY"].as_str().unwrap().to_string()
        }
    };
    let swap = |ph: &str, consumer: &str| api.secrets.substitute(ph, consumer, "api.stripe.com", Position { place: Place::Query, name: "key", value: ph });
    let demote = |role: &'static str| {
        let (api, path) = (&api, format!("/v1/workspace/projects/{p}/members/usr_cat"));
        async move { assert_eq!(api.call(Method::PATCH, &path, Some(json!({ "role": role }))).await.0, StatusCode::OK) }
    };
    let roll = issue("sandbox:sbx_m1", None).await;
    let hers = issue("sandbox:sbx_m2", Some("usr_cat")).await;
    assert_eq!(swap(&roll, "sandbox:sbx_m1").unwrap().value.expose(), "sk_test_fake_member_1");
    assert_eq!(swap(&hers, "sandbox:sbx_m2").unwrap().value.expose(), "sk_test_fake_member_1");

    // A developer may no longer manage staging: her binding swaps nothing, and a read still gets
    // a placeholder, never the value.
    demote("developer").await;
    assert!(matches!(swap(&roll, "sandbox:sbx_m1"), Err(Refusal::MakerUnreachable(_))), "{:?}", swap(&roll, "sandbox:sbx_m1"));
    let again = api.ok(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_m3", "untrusted": true, "placeholders": true }))).await;
    assert!(again["values"]["STRIPE_KEY"].as_str().unwrap().starts_with("rlph_"), "{again}");

    // Bound again by an admin: roll's placeholder works, and hers too (a developer reveals staging).
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY/hosts", Some(bind)).await;
    assert!(swap(&roll, "sandbox:sbx_m1").is_ok() && swap(&hers, "sandbox:sbx_m2").is_ok());
    // A viewer reveals nothing: the placeholder made for her consumer stops; roll's doesn't.
    demote("viewer").await;
    assert!(matches!(swap(&hers, "sandbox:sbx_m2"), Err(Refusal::MakerUnreachable(_))), "{:?}", swap(&hers, "sandbox:sbx_m2"));
    assert!(swap(&roll, "sandbox:sbx_m1").is_ok());
    // New placeholders for her consumer are refused with the code a preview falls back on.
    let (s, refused) = api.call(Method::POST, "/environments/staging/resolve", Some(json!({ "consumer": "sandbox:sbx_m4", "untrusted": true, "placeholders": true, "maker": "usr_cat" }))).await;
    assert_eq!((s, refused["code"].as_str()), (StatusCode::FORBIDDEN, Some("maker_unreachable")), "{refused}");
}


/// The re-review (docs/members.md, "Remove, and leave"): what a member did through their own
/// token is theirs. What they registered (a sink, a notify URL) outlives the token, at their rights
/// now; what the token handed out (a folder shared with another project, a one-time share, a
/// lease) ends with them. Removed, all of it stops.
#[tokio::test]
async fn what_a_member_did_through_their_token_follows_them() {
    use base64::Engine as _;
    let api = Api::new().await;
    let p = api.project.clone();
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "cat@example.com", "role": "admin" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("cat", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.set("production", "DB", "prod-db").await;
    api.ok(Method::PUT, "/environments/staging/secrets/TEMP_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic", "options": { "ttl_minutes": 60 } } }))).await;
    let (_, other) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "platform" }))).await;
    let platform = other["id"].as_str().unwrap().to_string();
    // She's in platform too: a folder is shared only with a project its sharer can see.
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{platform}/invites"), Some(json!({ "email": "cat@example.com", "role": "viewer" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("cat", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);

    let actions = [roll_secrets::Action::Read, roll_secrets::Action::Reveal, roll_secrets::Action::Write, roll_secrets::Action::Admin];
    let token = api.gate.issue("cat's cli", roll_secrets::access::rule(&p, None, None, &actions), Some("usr_cat"));
    let with = |m: Method, path: &str, body: Value| {
        let (api, token, path) = (&api, token.clone(), path.to_string());
        async move {
            let (s, v) = api.req(m.clone(), &path, Some(body), Some(&token)).await;
            assert!(s.is_success(), "{m} {path}: {s} {v}");
            v
        }
    };
    // Through the token: share staging with platform (production, protected, only from her own
    // session), a one-time share, a lease, a sink, a notify URL.
    api.set("staging", "DB", "prod-db").await;
    with(Method::PUT, "/environments/staging/exports?path=/", json!([{ "project": platform }])).await;
    api.ok(Method::PUT, &format!("/v1/secrets/projects/{platform}/environments/staging/imports?path=/"), Some(json!([{ "project": p, "environment": "staging", "path": "/" }]))).await;
    let imported = || {
        let (api, path) = (&api, format!("/v1/secrets/projects/{platform}/environments/staging/values"));
        async move { api.ok(Method::GET, &path, None).await }
    };
    assert_eq!(imported().await["values"]["DB"], "prod-db");
    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 40]);
    let share = with(Method::POST, "/shares", json!({ "ciphertext": blob, "note": "db", "views": 3, "ttl_minutes": 60 })).await;
    let lease = with(Method::POST, "/environments/staging/resolve", json!({ "consumer": "ci:deploy" })).await["leases"][0].as_str().unwrap().to_string();
    with(Method::POST, "/audit/sinks", json!({ "url": "https://siem.example/roll" })).await;
    api.notify_set_by_token("production", json!({ "protected": true, "approvals": 1, "notify_url": "https://hooks.example/T0/B0/x" }), "usr_cat").await;
    let sweep = || {
        let (s, db) = (api.secrets.clone(), api.db.clone());
        async move {
            // Every audit row settled, so the sink has something to send.
            db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
            tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap();
        }
    };
    let sent = || api.sent.0.lock().unwrap().len();

    // The token ends: what she registered is hers and goes on; what the token shared ends with it.
    api.gate.tokens.lock().unwrap().retain(|secret, _| *secret != token);
    sweep().await;
    let delivered = sent();
    assert!(delivered >= 1, "her sink outlives the token that made it");
    assert!(imported().await["values"].get("DB").is_none(), "a share the token made ends with the token");
    let open = |id: String| {
        let api = &api;
        async move { api.call(Method::GET, &format!("/v1/secrets/shares/{id}"), None).await.0 }
    };
    assert_eq!(open(share["id"].as_str().unwrap().to_string()).await, StatusCode::OK, "a one-time share stands until its maker goes");

    // She's removed: her share and lease end, her sink and notify URL stop.
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{p}/members/usr_cat"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(open(share["id"].as_str().unwrap().to_string()).await, StatusCode::NOT_FOUND);
    let leases = api.ok(Method::GET, "/leases", None).await;
    assert!(leases.as_array().unwrap().iter().find(|l| l["id"] == lease.as_str()).is_none_or(|l| l["revoked_at"].is_number()), "{leases}");
    api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "DB", "value": "x" }] }))).await;
    sweep().await;
    assert_eq!(sent(), delivered, "no sink batch and no approval notice once she's gone");
}

/// `DELETE /v1/workspace/projects/{id}` as the operator (or with `token`), `q` its query.
async fn delete_project(api: &Api, q: &str, token: Option<&str>) -> (StatusCode, Value) {
    api.req(Method::DELETE, &format!("/v1/workspace/projects/{}{q}", api.project), None, token).await
}

#[tokio::test]
async fn deleting_a_project_that_holds_secrets_needs_a_secrets_admins_confirmation() {
    let api = Api::new().await;
    // A project with nothing in it goes as before.
    let (_, empty) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "empty" }))).await;
    let empty = empty["id"].as_str().unwrap().to_string();
    api.ok(Method::GET, &format!("/v1/secrets/projects/{empty}/environments"), None).await;
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{empty}"), None).await.0, StatusCode::NO_CONTENT);

    // A registered resource alone holds it back (a rotator here), from a token that may only write.
    let rotator = api.ok(Method::POST, "/rotators", Some(json!({ "name": "stripe", "url": "https://rotator.example/stripe?token=t" }))).await;
    let (s, e) = delete_project(&api, "", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("project_holds_secrets")), "{e}");
    assert!(e["error"].as_str().unwrap().contains("1 rotator"), "{e}");
    api.ok(Method::DELETE, &format!("/rotators/{}", rotator["id"].as_str().unwrap()), None).await;
    // An encryption key alone holds it back.
    api.ok(Method::POST, "/transit", Some(json!({ "name": "cards" }))).await;
    let (s, e) = delete_project(&api, "", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("project_holds_secrets")), "{e}");
    assert!(e["error"].as_str().unwrap().contains("?confirm=shop"), "{e}");
    api.set("production", "STRIPE_KEY", "sk_live_never_in_an_error").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true }))).await;
    // Workspace `delete` isn't enough: a token that may write the project's secrets, not administer
    // them, is refused however it confirms.
    let writer = api.token(json!({ "actions": ["read", "write", "delete"] }));
    let (s, e) = delete_project(&api, "?confirm=shop", Some(&writer)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("forbidden")), "{e}");
    let (s, e) = delete_project(&api, "?confirm=production", None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert!(e["error"].as_str().unwrap().contains("1 secret, the protected environment production and 1 encryption key"), "{e}");
    assert!(!e.to_string().contains("sk_live"));
    assert_eq!(api.call(Method::GET, "/environments/production/secrets/STRIPE_KEY", None).await.0, StatusCode::OK, "refused: nothing went");
    // An admin's token, with the project's name.
    let admin = api.token(json!({ "actions": ["admin"] }));
    assert_eq!(delete_project(&api, "?confirm=shop", Some(&admin)).await.0, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn a_deleted_project_reads_as_unknown_and_comes_back_within_its_window() {
    let api = Api::new().await;
    api.set("production", "STRIPE_KEY", "sk_live_kept").await;
    let reader = api.token(json!({ "actions": ["read", "reveal"] }));
    // A workload identity's login: its token is roll-access's, and ends with the delete.
    let (login, grant) = api.gate.grant("login", roll_secrets::access::rule(&api.project, None, None, &[roll_secrets::Action::Read]), None);
    let (p, g) = (api.project.clone(), grant.clone());
    api.db.write(move |c| c.execute("INSERT INTO identity_logins (grant_id, identity, project_id, expires_at) VALUES (?, 'idn_ci', ?, ?)", code_sql::params![g, p, i64::MAX])).unwrap();
    assert_eq!(api.req(Method::GET, "/environments", None, Some(&login)).await.0, StatusCode::OK);
    assert_eq!(delete_project(&api, "?confirm=shop", None).await.0, StatusCode::NO_CONTENT);
    // Nobody reads it: an unknown project, to the operator and to a token that could reveal it.
    assert_eq!(api.call(Method::GET, "/environments/production/values?path=/", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.req(Method::GET, "/environments/production/values?path=/", None, Some(&reader)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.ok(Method::GET, "/v1/secrets/search?key=STRIPE_KEY", None).await["places"], json!([]));
    let deleted = api.ok(Method::GET, "/v1/secrets/deleted", None).await;
    assert_eq!((deleted[0]["project"].as_str(), deleted[0]["name"].as_str(), deleted[0]["deleted_by"].as_str()), (Some(api.project.as_str()), Some("shop"), Some("operator")), "{deleted}");
    assert_eq!(deleted[0]["purge_at"].as_i64().unwrap() - deleted[0]["deleted_at"].as_i64().unwrap(), 7 * 86_400_000);
    // Someone else's: not theirs to see or recover.
    assert_eq!(api.as_ada(Method::GET, "/v1/secrets/deleted", None).await.1, json!([]));
    let recover = format!("/v1/secrets/projects/{}/recover", api.project);
    assert_eq!(api.as_ada(Method::POST, &recover, None).await.0, StatusCode::NOT_FOUND);
    // Her own: she brings it back herself (even when an admin deleted it).
    let (_, hers) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "notes" }))).await;
    let hers = hers["id"].as_str().unwrap().to_string();
    let (s, _) = api.as_ada(Method::PUT, &format!("/v1/secrets/projects/{hers}/environments/development/secrets/TOKEN"), Some(json!({ "value": "x" }))).await;
    assert_eq!(s, StatusCode::OK);
    // A token of hers acts as her (her membership), so it follows the window too.
    let (ada_ci, _) = api.gate.grant("ada-ci", roll_secrets::access::rule(&hers, None, None, &[roll_secrets::Action::Read]), Some("usr_ada"));
    let envs = format!("/v1/secrets/projects/{hers}/environments");
    assert_eq!(api.req(Method::GET, &envs, None, Some(&ada_ci)).await.0, StatusCode::OK);
    // A sandbox she copied development into reads it again as her at each start: in the project's
    // window it's kept (the sandbox waits), not refused (it would let go of the values for good).
    let copy = || api.secrets.values_as_maker("usr_ada", &hers, "development", "/", "sandbox:sbx_notes").map(|v| v.values.contains_key("TOKEN"));
    let standing = || api.secrets.environment_standing(&hers, "development").unwrap();
    assert!(copy().unwrap());
    assert_eq!(api.call(Method::DELETE, &format!("/v1/workspace/projects/{hers}?confirm=notes"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(api.req(Method::GET, &envs, None, Some(&ada_ci)).await.0, StatusCode::NOT_FOUND);
    assert!(copy().is_err());
    assert!(matches!(standing(), roll_secrets::deleted_envs::Standing::Kept { .. }), "{:?}", standing());
    assert_eq!(api.as_ada(Method::GET, "/v1/secrets/deleted", None).await.1[0]["project"], hers.as_str());
    assert_eq!(api.as_ada(Method::POST, &format!("/v1/secrets/projects/{hers}/recover"), None).await.0, StatusCode::OK);
    assert_eq!(api.req(Method::GET, &envs, None, Some(&ada_ci)).await.0, StatusCode::OK, "her membership came back with it");
    assert_eq!(standing(), roll_secrets::deleted_envs::Standing::Live);
    assert!(copy().unwrap(), "the sandbox's next start has its values again");

    let back = api.ok(Method::POST, &recover, None).await;
    assert_eq!(back["name"], "shop");
    assert_eq!(api.values("production", "/").await["values"]["STRIPE_KEY"], "sk_live_kept");
    assert_eq!(api.call(Method::GET, &format!("/v1/workspace/projects/{}", api.project), None).await.0, StatusCode::OK, "its workspace project came back with it");
    let audit = api.ok(Method::GET, "/audit", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert!(actions.contains(&"project.delete") && actions.contains(&"project.recover"), "{actions:?}");
    assert!(!audit.to_string().contains("sk_live_kept"));
    assert_eq!(api.call(Method::POST, &recover, None).await.0, StatusCode::NOT_FOUND, "not deleted any more");
    assert_eq!(api.req(Method::GET, "/environments", None, Some(&login)).await.0, StatusCode::UNAUTHORIZED, "the login's token was revoked at the delete");
}

#[tokio::test]
async fn past_its_window_a_deleted_project_ends_its_log_at_a_signed_digest_then_leaves_no_rows() {
    let api = Api::new().await;
    api.ok(Method::POST, "/audit/sinks", Some(json!({ "url": "https://siem.example/roll" }))).await;
    api.set("production", "STRIPE_KEY", "sk_live_purged").await;
    api.ok(Method::POST, "/transit", Some(json!({ "name": "cards" }))).await;
    assert_eq!(delete_project(&api, "?confirm=shop", None).await.0, StatusCode::NO_CONTENT);
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    let count = |table: &str| {
        let (sql, p) = (format!("SELECT COUNT(*) FROM {table} WHERE project_id = ?"), api.project.clone());
        api.db.read(move |c| c.query_row(&sql, [p.as_str()], |r| r.get::<_, i64>(0))).unwrap()
    };
    sweep().await;
    assert_eq!((count("secrets"), count("transit_keys")), (1, 1), "nothing goes within the window");

    // The window over: closed with a last row and a signed digest, kept until the sink has them.
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE projects SET purge_at = 0 WHERE project_id = ?", [p.as_str()])).unwrap();
    sweep().await;
    let recover = format!("/v1/secrets/projects/{}/recover", api.project);
    assert_eq!(api.call(Method::POST, &recover, None).await.0, StatusCode::GONE, "closed: no way back");
    assert_eq!(api.secrets.environment_standing(&api.project, "production").unwrap(), roll_secrets::deleted_envs::Standing::Gone, "a sandbox copying it lets go");
    assert_eq!(count("secrets"), 1, "the sink hasn't had the closing digest yet");
    api.db.write(|c| c.execute("UPDATE audit SET at = at - 60000", ())).unwrap();
    sweep().await;
    let events: Vec<Value> = api.sent.0.lock().unwrap().iter().flat_map(|b| b["events"].as_array().cloned().unwrap_or_default()).collect();
    let actions: Vec<&str> = events.iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert!(actions.contains(&"project.delete"), "{actions:?}");
    assert_eq!(&actions[actions.len() - 2..], ["project.purge", "audit.digest"], "the log ends at a digest");
    assert!(events.last().unwrap()["digest"].as_str().is_some_and(|d| d.split('.').count() == 3));
    assert!(!serde_json::to_string(&events).unwrap().contains("sk_live_purged"));

    sweep().await;
    for t in ["secrets", "versions", "audit", "audit_heads", "audit_sinks", "transit_keys", "environments", "placeholders", "acme_bindings", "gateways", "projects"] {
        assert_eq!(count(t), 0, "{t}");
    }
    assert!(api.ws.deleted(&api.project).unwrap().is_none(), "the workspace let it go too");
    assert_eq!(api.call(Method::POST, &recover, None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_deleted_environment_reads_as_gone_comes_back_within_its_window_and_is_purged_after_it() {
    let api = Api::new().await;
    api.set("staging", "DB", "postgres://staging.internal").await;
    api.set("development", "UPSTREAM", "${staging.DB}").await;
    // Before anything goes, the refusal and the dialog's preview name what breaks.
    let pre = api.ok(Method::GET, "/environments/staging/deletion", None).await;
    assert_eq!((pre["confirm"].as_bool(), pre["window_days"].as_i64()), (Some(true), Some(7)), "{pre}");
    assert_eq!(pre["breaks"], json!([{ "environment": "development", "path": "/", "key": "UPSTREAM", "via": "reference" }]));
    let (s, e) = api.call(Method::DELETE, "/environments/staging", None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("confirm_required")), "{e}");
    assert!(e["error"].as_str().unwrap().contains("development:/UPSTREAM") && !e.to_string().contains("postgres://"), "{e}");
    let gone = api.ok(Method::DELETE, "/environments/staging?confirm=staging", None).await;
    assert_eq!(gone["purge_at"].as_i64().unwrap() - gone["deleted_at"].as_i64().unwrap(), 7 * 86_400_000);

    // Nobody reads it, a reference to it says why, and its slug stays its own.
    assert_eq!(api.call(Method::GET, "/environments/staging/values?path=/", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(slugs(&api.ok(Method::GET, "/environments", None).await), ["development", "production"]);
    assert_eq!(api.ok(Method::GET, "/v1/secrets/search?key=DB", None).await["places"], json!([]));
    let v = api.values("development", "/").await;
    assert!(v["problems"].to_string().contains("references staging, which was deleted; recover it or change the reference"), "{v}");
    let (s, e) = api.call(Method::POST, "/environments", Some(json!({ "slug": "staging" }))).await;
    assert!(s == StatusCode::CONFLICT && e["error"].as_str().unwrap().contains("recover"), "{e}");
    let deleted = api.ok(Method::GET, "/v1/secrets/deleted", None).await;
    assert_eq!((deleted[0]["environment"].as_str(), deleted[0]["project"].as_str()), (Some("staging"), Some(api.project.as_str())), "{deleted}");
    assert_eq!(api.as_ada(Method::GET, "/v1/secrets/deleted", None).await.1, json!([]), "not hers to see");

    api.ok(Method::POST, "/environments/staging/recover", None).await;
    assert_eq!(api.values("development", "/").await["values"]["UPSTREAM"], "postgres://staging.internal");
    assert_eq!(api.call(Method::POST, "/environments/staging/recover", None).await.0, StatusCode::NOT_FOUND, "not deleted any more");
    let audit = api.ok(Method::GET, "/audit?action=environment", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().map(|e| e["action"].as_str().unwrap()).collect();
    assert!(actions.contains(&"environment.delete") && actions.contains(&"environment.recover"), "{actions:?}");
    // Past its window it's purged and leaves no rows; its slug is free again.
    api.set("staging", "DB", "postgres://staging-2.internal").await;
    api.ok(Method::PUT, "/environments/staging/imports?path=/", Some(json!([{ "environment": "development", "path": "/" }]))).await;
    let p = api.project.clone();
    let id: String = api.db.read(move |c| c.query_row("SELECT id FROM environments WHERE project_id = ? AND slug = 'staging'", [p.as_str()], |r| r.get(0))).unwrap();
    api.ok(Method::DELETE, "/environments/staging?confirm=staging", None).await;
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep().unwrap()).await.unwrap() }
    };
    let count = |table: &str| {
        let (sql, e) = (format!("SELECT COUNT(*) FROM {table} WHERE {}", if table == "environments" { "id = ?" } else { "env_id = ?" }), id.clone());
        api.db.read(move |c| c.query_row(&sql, [e.as_str()], |r| r.get::<_, i64>(0))).unwrap()
    };
    sweep().await;
    assert_eq!((count("secrets"), count("environments")), (1, 1), "nothing goes within the window");
    let e = id.clone();
    api.db.write(move |c| c.execute("UPDATE environments SET purge_at = 0 WHERE id = ?", [e.as_str()])).unwrap();
    sweep().await;
    for t in ["secrets", "versions", "changes", "folders", "imports", "requests", "leases", "environments"] {
        assert_eq!(count(t), 0, "{t}");
    }
    let audit = api.ok(Method::GET, "/audit?action=environment.purge", None).await;
    assert_eq!(audit[0]["environment"], "staging", "{audit}");
    assert_eq!(api.call(Method::POST, "/environments/staging/recover", None).await.0, StatusCode::NOT_FOUND);
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "staging" }))).await;
    // A protected environment with no approvals (a new project's production) goes directly once confirmed.
    assert_eq!(api.call(Method::DELETE, "/environments/production", None).await.0, StatusCode::CONFLICT);
    assert_eq!(api.call(Method::DELETE, "/environments/production?confirm=production", None).await.0, StatusCode::OK);
}

/// Deleting a protected environment that asks for approvals is a change request. Decide, then
/// revoke: a delete that its write refuses (here an ephemeral one based on it meanwhile) revokes
/// none of what it issued and is no event; the delete that goes revokes it all, with its
/// `env.deleted`.
#[tokio::test]
async fn an_environment_delete_its_write_refuses_revokes_nothing() {
    let api = Api::new().await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let link = |field: &str, mode: &str| json!({ "link": { "kind": "bucket", "ref": "assets", "field": field, "mode": mode } });
    api.ok(Method::PUT, "/environments/production/secrets/AWS_ACCESS_KEY_ID", Some(link("access_key_id", "managed"))).await;
    api.ok(Method::PUT, "/environments/production/secrets/TEMP_KEY", Some(link("access_key_id", "dynamic"))).await;
    api.ok(Method::POST, "/environments/production/resolve", Some(json!({ "consumer": "app:web" }))).await;
    let live = api.fake.live_keys.lock().unwrap().clone();
    assert_eq!(live.len(), 2, "a managed key and a lease: {live:?}");
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    let (s, r) = api.call(Method::DELETE, "/environments/production?confirm=production", None).await;
    assert_eq!((s, r["request"]["action"].as_str(), r["request"]["state"].as_str()), (StatusCode::ACCEPTED, Some("delete_environment"), Some("open")), "{r}");
    let id = r["request"]["id"].as_str().unwrap().to_string();
    let (s, e) = api.call(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("approval_required")));
    api.member("lead", "admin", None).await;
    let (s, r) = api.as_member("lead", Method::POST, &format!("/environments/production/requests/{id}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((s, r["state"].as_str()), (StatusCode::OK, Some("approved")), "{r}");
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "pv-1", "base": "production", "ttl_minutes": 60 }))).await;
    let (s, e) = api.call(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await;
    assert_eq!(s, StatusCode::CONFLICT, "{e}");
    assert_eq!(*api.fake.live_keys.lock().unwrap(), live, "refused: nothing revoked");
    assert!(api.ok(Method::GET, "/leases", None).await.as_array().unwrap().iter().all(|l| l["revoked_at"].is_null()));
    assert_eq!(api.ok(Method::GET, "/events?kinds=env.deleted", None).await["events"], json!([]), "nor an event");
    api.ok(Method::DELETE, "/environments/pv-1", None).await;
    assert_eq!(api.ok(Method::POST, &format!("/environments/production/requests/{id}/apply"), None).await["state"], "applied");
    assert!(api.fake.live_keys.lock().unwrap().is_empty(), "deleted: what it issued is revoked");
    assert_eq!(api.call(Method::GET, "/environments/production", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(api.ok(Method::GET, "/v1/secrets/deleted", None).await[0]["environment"], "production");
    assert_eq!(api.ok(Method::GET, "/events?kinds=env.deleted", None).await["events"].as_array().unwrap().len(), 1);
}


/// rolld's services and sandboxes as reach asks for them: `web` deploys staging, `api` reads
/// production through a `roll://` variable, and a sandbox holds development's KEY and OTHER.
struct FakeHolders;

impl roll_secrets::reach::Holders for FakeHolders {
    fn services(&self, _: &str) -> Result<Vec<roll_secrets::reach::ServiceUse>, String> {
        let svc = |id: &str, environment: &str, references: &[&str]| roll_secrets::reach::ServiceUse { service: id.into(), name: id.into(), environment: environment.into(), last_deployed_at: Some(1), references: references.iter().map(|r| r.to_string()).collect() };
        Ok(vec![svc("web", "staging", &[]), svc("api", "production", &["roll://production/KEY"])])
    }
    fn sandboxes(&self, _: &str) -> Result<Vec<roll_secrets::reach::SandboxCopy>, String> {
        Ok(vec![roll_secrets::reach::SandboxCopy { id: "sbx_1".into(), name: "try".into(), owner: "ada".into(), by: "usr_ada".into(), from: "development".into(), keys: vec!["KEY".into(), "OTHER".into()] }])
    }
}

#[tokio::test]
async fn the_events_feed_answers_in_commit_order_filtered_by_kind_environment_and_access_and_never_holds_a_value() {
    let api = Api::new().await;
    let (staging, production) = ("sk_live_feedstaging0123456789", "sk_live_feedproduction987654");
    api.set("staging", "STRIPE_KEY", staging).await;
    api.set("production", "STRIPE_KEY", production).await;
    let start = api.ok(Method::GET, "/events?latest=1", None).await;
    assert_eq!(start["events"], json!([]));
    let start = start["next"].as_i64().unwrap();
    assert!(start > 0, "the head moved with the writes: {start}");
    assert_eq!(api.call(Method::GET, "/events?latest=1&after=0", None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api.call(Method::GET, "/events?kinds=secret", None).await.0, StatusCode::BAD_REQUEST);

    // A scan matching both (a row per environment), production losing its protection, an
    // environment deleted and recovered.
    api.ok(Method::POST, "/leaks", Some(json!({ "candidates": [staging, production, "not-a-stored-value-123"] }))).await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;
    api.ok(Method::POST, "/environments", Some(json!({ "slug": "qa" }))).await;
    api.ok(Method::DELETE, "/environments/qa", None).await;
    api.ok(Method::POST, "/environments/qa/recover", None).await;

    let all = api.ok(Method::GET, &format!("/events?after={start}"), None).await;
    let events = all["events"].as_array().unwrap();
    let got: Vec<(&str, Option<&str>)> = events.iter().map(|e| (e["kind"].as_str().unwrap(), e["environment"].as_str())).collect();
    assert_eq!(got, [("scan.finding", Some("production")), ("scan.finding", Some("staging")), ("production.unprotected", Some("production")), ("env.deleted", Some("qa")), ("env.recovered", Some("qa"))]);
    let seqs: Vec<i64> = events.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]) && seqs[0] > start, "{seqs:?}");
    assert_eq!(all["next"], api.ok(Method::GET, "/events?latest=1", None).await["next"], "a short page ends at the head");
    assert_eq!(events[0]["key"], "STRIPE_KEY");
    assert_eq!(events[0]["data"]["matched"], 2);
    // Never a value, or anything made from one: names, kinds, ids, counts and reasons.
    let text = all.to_string();
    assert!(!text.contains(staging) && !text.contains(production) && !text.contains("feedstaging") && !text.contains("feedproduction"), "{text}");
    for e in events {
        for field in e["data"].as_object().unwrap().keys() {
            assert!(["actor", "path", "keys", "candidates", "matched", "guard", "purge_at"].contains(&field.as_str()), "{field} in {e}");
        }
    }

    // Filtered by the route: kinds (a family too), the environment, and a page at a time.
    let kinds = |q: &str| {
        let api = &api;
        let q = q.to_string();
        async move { api.ok(Method::GET, &format!("/events?after={start}&{q}"), None).await["events"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap().to_string()).collect::<Vec<_>>() }
    };
    assert_eq!(kinds("kinds=scan.*").await, ["scan.finding", "scan.finding"]);
    assert_eq!(kinds("kinds=env.deleted,production.unprotected").await, ["production.unprotected", "env.deleted"]);
    assert_eq!(kinds("environment=staging").await, ["scan.finding"]);
    let page = api.ok(Method::GET, &format!("/events?after={start}&limit=1&kinds=production.unprotected,env.deleted"), None).await;
    assert_eq!((page["events"].as_array().unwrap().len(), &page["next"]), (1, &json!(seqs[2])));
    let rest = api.ok(Method::GET, &format!("/events?after={}&kinds=production.unprotected,env.deleted", seqs[2]), None).await;
    assert_eq!(rest["events"][0]["seq"], json!(seqs[3]));

    // A token that reads only staging: production's and qa's events are left out, and naming
    // production is a 403.
    let token = api.token(json!({ "environments": ["staging"], "actions": ["read"] }));
    let (s, mine) = api.req(Method::GET, &format!("/events?after={start}"), None, Some(&token)).await;
    assert_eq!(s, StatusCode::OK, "{mine}");
    let mine: Vec<&str> = mine["events"].as_array().unwrap().iter().map(|e| e["environment"].as_str().unwrap()).collect();
    assert_eq!(mine, ["staging"]);
    assert_eq!(api.req(Method::GET, "/events?environment=production", None, Some(&token)).await.0, StatusCode::FORBIDDEN);

    // `latest` is the head, past every event.
    let head = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    assert!(head >= seqs[4]);
    assert_eq!(api.ok(Method::GET, &format!("/events?after={head}"), None).await["events"], json!([]));
}

/// A watcher's delta read (docs/secrets.md, "Delta reads"): after one key changes and another
/// goes, it gets that key, what references it and a live link's key (read again, as a full read
/// would), the gone key's name, and their new stamps, with the folder's whole `links`; it's
/// audited as an export naming only those keys. Sent back as it now is, it's nothing. A delta can't
/// vouch for what a permission decided: once the token may no longer reveal the environment a
/// reference reads, the same claim gets the full set, which says so.
#[tokio::test]
async fn a_watchers_delta_returns_what_changed_and_is_audited() {
    let api = Api::new().await;
    for (k, v) in [("A", "1"), ("B", "2"), ("C", "3"), ("R", "${A}-x")] {
        api.set("production", k, v).await;
    }
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/L", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "url", "mode": "live" } }))).await;
    let tok = api.token(json!({ "environments": ["production"], "actions": ["read", "reveal"] }));
    let delta = |held: Value| api.req(Method::POST, "/environments/production/values/delta", Some(held), Some(&tok));
    let (s, full) = delta(json!({})).await;
    assert_eq!((s, full["delta"].as_bool()), (StatusCode::OK, Some(false)), "{full}");
    assert_eq!(full["values"].as_object().unwrap().keys().collect::<Vec<_>>(), ["A", "B", "C", "L", "R"]);
    assert_eq!(full["stamps"].as_object().map(|s| s.len()), Some(5), "{full}");

    api.set("production", "A", "10").await;
    api.ok(Method::DELETE, "/environments/production/secrets/C", None).await;
    let held = |a: &Value| json!({ "digest": a["digest"], "basis": a["basis"], "stamps": a["stamps"] });
    let (s, d) = delta(held(&full)).await;
    assert_eq!((s, d["delta"].as_bool()), (StatusCode::OK, Some(true)), "{d}");
    assert_eq!((d["values"]["A"].clone(), d["values"]["L"].clone(), d["values"]["R"].clone(), d["removed"].clone()), (json!("10"), full["values"]["L"].clone(), json!("10-x"), json!(["C"])));
    assert_eq!(d["stamps"].as_object().unwrap().keys().collect::<Vec<_>>(), ["A", "L", "R"]);
    assert_eq!((d["links"].clone(), d["linked"].clone()), (full["links"].clone(), json!(["L"])), "{d}");
    assert_ne!(d["stamps"]["A"], full["stamps"]["A"]);
    let (_, now) = api.req(Method::GET, "/environments/production/digest", None, Some(&tok)).await;
    assert_eq!(d["digest"], now["digest"]);
    let audit = api.ok(Method::GET, "/audit?action=secrets.export", None).await;
    assert_eq!(audit[0]["keys"], json!(["A", "L", "R"]), "{}", audit[0]);

    let mut kept = full["stamps"].as_object().unwrap().clone();
    kept.remove("C");
    kept.extend(d["stamps"].as_object().unwrap().clone());
    let (_, again) = delta(json!({ "digest": d["digest"], "basis": d["basis"], "stamps": kept })).await;
    assert_eq!((again["delta"].as_bool(), again["values"].clone(), again["removed"].clone()), (Some(true), json!({}), json!([])), "{again}");
    assert_eq!(full["links"], json!([{ "name": "L", "kind": "bucket", "ref": "assets" }]));

    // A permission change since the answer held.
    api.set("staging", "S", "upstream").await;
        api.set("production", "R2", "${staging.S}").await;
    let tok = api.token(json!({ "environments": ["production", "staging"], "actions": ["read", "reveal"] }));
    let delta = |held: Value| api.req(Method::POST, "/environments/production/values/delta", Some(held), Some(&tok));
    let (_, full) = delta(json!({})).await;
    assert_eq!(full["values"]["R2"], "upstream", "{full}");

    let narrower = roll_secrets::access::rule(&api.project, Some(vec!["production".into()]), None, &[roll_secrets::Action::Read, roll_secrets::Action::Reveal]);
    api.gate.tokens.lock().unwrap().get_mut(&tok).unwrap().scope = Arc::new(roll_auth::scope::Scope(vec![narrower]));
    let (s, d) = delta(json!({ "digest": full["digest"], "basis": full["basis"], "stamps": full["stamps"] })).await;
    assert_eq!((s, d["delta"].as_bool()), (StatusCode::OK, Some(false)), "{d}");
    assert_eq!(d["values"]["A"], "10");
    assert!(d["problems"].as_array().unwrap().iter().any(|p| p["key"] == "R2"), "{d}");
}

/// Every write is an event (#793) at its audit row's seq, naming keys and versions, never a value:
/// a bulk write is one; a change across folders (a batch whose operations name their folders) is one
/// change at `/`, which a reader of one folder sees with that folder's keys only; a follower of rare
/// kinds, of one environment, or with a grant that leaves most rows out, has its cursor at the head
/// once it has read up to it, so it never walks the same rows again.
#[tokio::test]
async fn a_change_is_one_event_at_its_audit_rows_seq_naming_keys_and_versions_never_a_value() {
    let api = Api::new().await;
    let (a, b, p) = ("sk_live_changedA0123456789", "sk_live_changedB0123456789", "sk_live_changedP0123456789");
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    // A bulk write is one row naming its keys, so one event; then production, a delete, and a
    // policy change (not a value: `access.changed`).
    let bulk = api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": [{ "op": "set", "key": "A", "value": a }, { "op": "set", "key": "B", "value": b }] }))).await;
    api.set("production", "STRIPE_KEY", p).await;
    api.ok(Method::DELETE, "/environments/staging/secrets/A", None).await;
    api.ok(Method::PUT, "/environments/staging/policy", Some(json!({ "protected": true, "approvals": 0 }))).await;

    let all = api.ok(Method::GET, &format!("/events?after={start}"), None).await;
    let events = all["events"].as_array().unwrap();
    let got: Vec<(&str, Option<&str>)> = events.iter().map(|e| (e["kind"].as_str().unwrap(), e["environment"].as_str())).collect();
    assert_eq!(got, [("secret.changed", Some("staging")), ("secret.changed", Some("production")), ("secret.deleted", Some("staging")), ("access.changed", Some("staging"))], "{all}");
    let change = bulk["change"]["seq"].as_i64().unwrap();
    assert_eq!(events[0]["data"]["keys"], json!(["A", "B"]));
    assert_eq!((&events[0]["data"]["versions"], &events[0]["data"]["via"], &events[0]["data"]["change"]), (&json!({ "A": 1, "B": 1 }), &json!("write"), &json!(change)));
    assert_eq!((&events[2]["key"], &events[2]["data"]["version"]), (&json!("A"), &json!(2)));
    // At its audit row's place in the chain.
    let audit = api.ok(Method::GET, "/audit?action=secrets.write", None).await;
    let row = audit.as_array().unwrap().iter().find(|r| r["summary"].as_str().unwrap().starts_with(&format!("#{change} "))).unwrap();
    assert_eq!(row["seq"], events[0]["seq"]);
    let text = all.to_string();
    assert!(![a, b, p, "changedA", "changedB", "changedP"].iter().any(|v| text.contains(v)), "{text}");

    // Filtered by family, and left out where the reader can't read.
    let kinds = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.*"), None).await;
    assert_eq!(kinds["events"].as_array().unwrap().iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["secret.changed", "secret.changed", "secret.deleted"]);
    let token = api.token(json!({ "environments": ["staging"], "actions": ["read"] }));
    let (_, mine) = api.req(Method::GET, &format!("/events?after={start}&kinds=secret.changed"), None, Some(&token)).await;
    assert_eq!(mine["events"].as_array().unwrap().iter().map(|e| e["environment"].as_str().unwrap()).collect::<Vec<_>>(), ["staging"], "{mine}");

    // A change across folders.
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let ops = json!([{ "op": "set", "key": "DB_URL", "value": "postgres://app", "path": "/app" }, { "op": "set", "key": "X", "value": "x", "path": "/db" }]);
    api.ok(Method::POST, "/environments/staging/changes", Some(json!({ "ops": ops }))).await;
    let all = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.changed"), None).await;
    assert_eq!(all["events"][0]["data"]["folders"], json!({ "/app": ["DB_URL"], "/db": ["X"] }), "{all}");

    let app = api.token(json!({ "environments": ["staging"], "paths": ["/app"], "actions": ["read"] }));
    let (s, mine) = api.req(Method::GET, &format!("/events?after={start}&kinds=secret.changed"), None, Some(&app)).await;
    assert_eq!(s, StatusCode::OK, "{mine}");
    let e = &mine["events"][0];
    assert_eq!((mine["events"].as_array().unwrap().len(), &e["key"], &e["data"]["folders"], &e["data"]["versions"]), (1, &json!("DB_URL"), &json!({ "/app": ["DB_URL"] }), &json!({ "DB_URL": 1 })), "{mine}");
    let text = mine.to_string();
    assert!(!text.contains("\"X\"") && !text.contains("/db"), "{text}");
    let web = api.token(json!({ "environments": ["staging"], "paths": ["/web"], "actions": ["read"] }));
    assert_eq!(api.req(Method::GET, &format!("/events?after={start}"), None, Some(&web)).await.1["events"], json!([]));

    // A filtered follower moves to the head past the rows its filter left out.
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    for i in 0..30 {
        api.set("development", "N", &i.to_string()).await;
    }
    let head = api.ok(Method::GET, "/events?latest=1", None).await["next"].clone();
    assert!(head.as_i64().unwrap() >= start + 30, "{head}");
    for q in ["kinds=secret.leaked", "environment=staging", "kinds=secret.changed&environment=production"] {
        let page = api.ok(Method::GET, &format!("/events?after={start}&{q}"), None).await;
        assert_eq!((&page["events"], &page["next"]), (&json!([]), &head), "{q}");
    }
    let staging = api.token(json!({ "environments": ["staging"], "actions": ["read"] }));
    let (_, page) = api.req(Method::GET, &format!("/events?after={start}"), None, Some(&staging)).await;
    assert_eq!((&page["events"], &page["next"]), (&json!([]), &head), "the grant's");
    // A full page stops at its last event, short of the head.
    let page = api.ok(Method::GET, &format!("/events?after={start}&limit=10"), None).await;
    assert_eq!(page["next"], page["events"][9]["seq"]);
}

#[tokio::test]
async fn a_rotation_now_is_rotation_succeeded_with_the_keys_new_version() {
    let api = Api::new().await;
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{}/resources/bucket/assets", api.project), Some(json!({ "x": 0, "y": 0 }))).await;
    let link = json!({ "kind": "bucket", "ref": "assets", "field": "secret_access_key", "mode": "managed" });
    api.ok(Method::PUT, "/environments/staging/secrets/AWS_SECRET_ACCESS_KEY", Some(json!({ "link": link }))).await;
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    api.ok(Method::POST, "/environments/staging/secrets/AWS_SECRET_ACCESS_KEY/rotate", None).await;
    let events = api.ok(Method::GET, &format!("/events?after={start}"), None).await["events"].clone();
    let got: Vec<(&str, &Value)> = events.as_array().unwrap().iter().map(|e| (e["kind"].as_str().unwrap(), &e["data"]["via"])).collect();
    assert_eq!(got, [("secret.changed", &json!("rotation")), ("rotation.succeeded", &Value::Null)], "{events}");
    let done = &events[1];
    assert_eq!((&done["key"], &done["data"]["version"], &done["data"]["scheduled"]), (&json!("AWS_SECRET_ACCESS_KEY"), &json!(2), &json!(false)), "{done}");
    assert!(!events.to_string().contains("sk-2"));
}

/// A public ACME CA and DNS provider (Cloudflare or Route 53), as rolld's client answers:
/// certificates signed by a root of its own, an account made once (with the EAB it was given),
/// names under `roll-fake.test` only, and `unproven.…` names never proven. Route 53 takes a fake
/// STS session (`ASIA…` with its token) or the access key `AKIAROLLFAKE00000001:fake-secret`, both
/// of one account (its `roll-fake.test` zone is `ZROLLFAKE1`), or `AKIAROLLFAKE00000002:fake-secret-2`
/// of another, with a zone of the same name of its own (`ZROLLFAKE2`).
struct FakeCa {
    root: rcgen::CertificateParams,
    root_key: rcgen::KeyPair,
    root_pem: String,
    orders: Mutex<Vec<(Vec<String>, bool)>>,
    /// The DNS credential of each check and order: `cloudflare`, `role <key id>` or `key <key id>`.
    dns: Mutex<Vec<String>>,
    /// (serial, reason) of each certificate revoked.
    revoked: Mutex<Vec<(String, roll_secrets::public_certs::RevokeReason)>>,
    /// Route 53's TXT sets by zone and name, each read and written whole as the real one is, with
    /// a pause between, and looked at by the CA after another.
    txt: Mutex<BTreeMap<(String, String), Vec<String>>>,
    /// The next Route 53 order in this zone waits ([`Pause`]).
    pause: Mutex<Option<Pause>>,
    /// RFC 2136: the zone's nameservers' addresses, by name ([`FakeDns`]'s NS set).
    nameservers: Mutex<BTreeMap<String, std::net::SocketAddr>>,
}

impl FakeCa {
    fn new() -> FakeCa {
        let root_key = rcgen::KeyPair::generate().unwrap();
        let mut root = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        root.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        root.distinguished_name.push(rcgen::DnType::CommonName, "roll fake public root");
        let root_pem = root.self_signed(&root_key).unwrap().pem();
        FakeCa { root, root_key, root_pem, orders: Mutex::default(), dns: Mutex::default(), revoked: Mutex::default(), txt: Mutex::default(), pause: Mutex::default(), nameservers: Mutex::default() }
    }

    /// The credential, as the fake provider takes it: what it was, or its refusal.
    fn signed_in(&self, dns: &roll_secrets::public_certs::DnsCredential) -> Result<(), String> {
        use roll_secrets::public_certs::DnsCredential;
        let who = match dns {
            DnsCredential::Cloudflare(t) if t.expose() == "fake-cf-dns-token" => "cloudflare".to_string(),
            DnsCredential::Cloudflare(_) => return Err("Cloudflare: find zone: HTTP 401".into()),
            DnsCredential::Route53 { access_key_id, secret_access_key, session_token: Some(t) } if access_key_id.starts_with("ASIA") && secret_access_key.expose().starts_with("secret-") && t.expose().starts_with("token-") => format!("role {access_key_id}"),
            DnsCredential::Route53 { access_key_id, secret_access_key, session_token: None } if access_key_id == "AKIAROLLFAKE00000001" && secret_access_key.expose() == "fake-secret" => format!("key {access_key_id}"),
            DnsCredential::Route53 { access_key_id, secret_access_key, session_token: None } if access_key_id == "AKIAROLLFAKE00000002" && secret_access_key.expose() == "fake-secret-2" => format!("key {access_key_id}"),
            DnsCredential::Route53 { .. } => return Err("Route 53: find hosted zone roll-fake.test: InvalidClientTokenId: The security token included in the request is invalid.".into()),
            // The server itself takes or refuses the key ([`FakeDns`]).
            DnsCredential::Rfc2136 { target, .. } => format!("rfc2136 {}", target.key_name),
        };
        self.dns.lock().unwrap().push(who);
        Ok(())
    }

    /// The hosted zone a Route 53 credential's account has for `roll-fake.test`.
    fn zone(dns: &roll_secrets::public_certs::DnsCredential) -> String {
        match dns {
            roll_secrets::public_certs::DnsCredential::Route53 { access_key_id, .. } if access_key_id == "AKIAROLLFAKE00000002" => "ZROLLFAKE2".into(),
            _ => "ZROLLFAKE1".into(),
        }
    }
}

impl roll_secrets::public_certs::PublicCa for FakeCa {
    fn allows(&self, directory: &str) -> bool {
        roll_secrets::public_certs::PUBLIC_CAS.contains(&directory)
    }

    fn check(&self, dns: &roll_secrets::public_certs::DnsCredential, names: &[String]) -> Result<(), String> {
        if let Some(client) = rfc2136(dns, &self.nameservers) {
            let records: Vec<String> = names.iter().map(|n| format!("_acme-challenge.{}", n.trim_start_matches("*."))).collect();
            tokio::runtime::Handle::current().block_on(client.check(&records)).map_err(|e| format!("{e:#}"))?;
        }
        self.signed_in(dns)?;
        match names.iter().find(|n| !n.ends_with("roll-fake.test")) {
            Some(n) => Err(format!("Cloudflare: no zone for {n} (does the token see it?)")),
            None => Ok(()),
        }
    }

    /// With the order's own credential, which the order then takes (`dns` lists the order once).
    fn zones(&self, dns: &roll_secrets::public_certs::DnsCredential, records: &[String]) -> Result<Vec<String>, String> {
        Ok(records.iter().map(|_| Self::zone(dns)).collect())
    }

    fn order(&self, o: roll_secrets::public_certs::Order<'_>) -> Result<roll_secrets::public_certs::Ordered, String> {
        // Any order, held where a test armed `order` (claimed, nothing asked of the CA yet).
        Pause::reach(&self.pause, "order");
        let zone = Self::zone(o.dns);
        if matches!(o.dns, roll_secrets::public_certs::DnsCredential::Route53 { .. }) {
            Pause::reach(&self.pause, &zone);
        }
        let value = {
            let mut orders = self.orders.lock().unwrap();
            orders.push((o.names.to_vec(), o.account.is_some()));
            format!("order-{}", orders.len())
        };
        self.signed_in(o.dns).expect("the registration's DNS credential");
        // RFC 2136 as roll_edge::acme::order writes it: every value added and served, the CA
        // looks, every value removed again.
        if let Some(dns) = rfc2136(o.dns, &self.nameservers) {
            let records: std::collections::BTreeSet<String> = o.names.iter().map(|n| format!("_acme-challenge.{}", n.trim_start_matches("*."))).collect();
            let seen = tokio::runtime::Handle::current().block_on(async {
                for r in &records {
                    dns.add_txt(r, &value).await?;
                }
                dns.settle().await?;
                let mut seen = true;
                for r in &records {
                    seen &= dns.txt(r).await?.contains(&value);
                }
                for r in &records {
                    dns.remove_txt(r, &value).await?;
                }
                anyhow::Ok(seen)
            });
            if !seen.map_err(|e| format!("{e:#}"))? {
                return Err("the CA refused: unauthorized No TXT record found".into());
            }
        }
        if matches!(o.dns, roll_secrets::public_certs::DnsCredential::Route53 { .. }) {
            let records: std::collections::BTreeSet<(String, String)> = o.names.iter().map(|n| (zone.clone(), format!("_acme-challenge.{}", n.trim_start_matches("*.")))).collect();
            for r in &records {
                let mut set = self.txt.lock().unwrap().get(r).cloned().unwrap_or_default();
                std::thread::sleep(std::time::Duration::from_millis(40));
                set.push(value.clone());
                self.txt.lock().unwrap().insert(r.clone(), set);
            }
            // The propagation wait, then the CA looks.
            std::thread::sleep(std::time::Duration::from_millis(40));
            let missing = records.iter().find(|r| !self.txt.lock().unwrap()[*r].contains(&value)).map(|r| r.1.clone());
            for r in &records {
                let mut set = self.txt.lock().unwrap().get(r).cloned().unwrap_or_default();
                set.retain(|v| *v != value);
                self.txt.lock().unwrap().insert(r.clone(), set);
            }
            if let Some(r) = missing {
                return Err(format!("the CA refused: unauthorized No TXT record found at {r}"));
            }
        }
        if let Some(n) = o.names.iter().find(|n| n.starts_with("unproven.")) {
            return Err(format!("the CA refused: unauthorized No TXT record found at _acme-challenge.{n}"));
        }
        let account = match o.account {
            Some(a) => {
                assert_eq!(a.expose(), r#"{"fake":"account"}"#, "the account made on the first order");
                None
            }
            None => {
                let (kid, key) = o.eab.expect("EAB for a new account");
                assert_eq!((kid, key.expose()), ("kid-roll-fake", "cm9sbC1mYWtlLWhtYWM"));
                Some(Secret::new(r#"{"fake":"account"}"#.to_string()))
            }
        };
        let key = rcgen::KeyPair::generate().unwrap();
        let mut p = rcgen::CertificateParams::new(o.names.to_vec()).unwrap();
        let now = time::OffsetDateTime::now_utc();
        (p.not_before, p.not_after) = (now - time::Duration::hours(1), now + time::Duration::days(90));
        let leaf = p.signed_by(&key, &rcgen::Issuer::from_params(&self.root, &self.root_key)).unwrap();
        Ok(roll_secrets::public_certs::Ordered { chain: Secret::new(format!("{}{}", leaf.pem(), self.root_pem)), private_key: Secret::new(key.serialize_pem()), account })
    }

    fn revoke(&self, r: roll_secrets::public_certs::Revoke<'_>) -> Result<roll_secrets::public_certs::RevokeReason, String> {
        assert_eq!(r.account.expose(), r#"{"fake":"account"}"#, "the account that ordered it");
        let (_, x) = x509_parser::parse_x509_certificate(r.certificate).map_err(|e| e.to_string())?;
        self.revoked.lock().unwrap().push((x.raw_serial_as_string().replace(':', ""), r.reason));
        Ok(r.reason)
    }
}

/// The real RFC 2136 client for an RFC 2136 credential, pointed at the server it names, within a
/// budget small for tests, and waiting for the `nameservers` (none: the server only).
fn rfc2136(dns: &roll_secrets::public_certs::DnsCredential, nameservers: &Mutex<BTreeMap<String, std::net::SocketAddr>>) -> Option<roll_dns_update::Rfc2136> {
    let roll_secrets::public_certs::DnsCredential::Rfc2136 { target, secret } = dns else { return None };
    let key = roll_secrets::public_certs::tsig_secret(secret.expose()).expect("a checked secret");
    let client = roll_dns_update::Rfc2136::new(target.server.parse().unwrap(), &target.zone, &target.key_name, &target.algorithm, &key).unwrap();
    let client = client.with_poll(std::time::Duration::from_millis(10)).with_budget(std::time::Duration::from_secs(2));
    let ns = nameservers.lock().unwrap().clone();
    if ns.is_empty() {
        return Some(client);
    }
    let resolve: roll_dns_update::Resolve = Arc::new(move |host: String| {
        let addr = ns.get(host.trim_end_matches('.')).copied();
        Box::pin(async move { addr.map(|a| vec![a]).ok_or_else(|| anyhow::anyhow!("no address")) })
    });
    Some(client.with_nameservers(resolve))
}

/// The TSIG key [`FakeDns`] takes (`roll-acme`, hmac-sha256).
const FAKE_TSIG_KEY: &[u8] = b"roll-fake-tsig-key-for-tests-only";

/// A primary DNS server for `roll-fake.test` taking RFC 2136 updates signed with
/// [`FAKE_TSIG_KEY`]: every message's MAC is verified and every answer signed; a message signed
/// with another key is answered NOTAUTH with an unsigned BADSIG (RFC 8945 §5.3.2). It keeps the
/// zone's TXT values and each update it took (`add NAME VALUE`, `remove NAME VALUE`). Its NS set
/// is `ns1.roll-fake.test` and `ns2.roll-fake.test` ([`FakeDns::secondary`]). It answers every
/// message a connection sends, in order, and counts the connections. `stall`: it reads each message
/// and never answers.
#[derive(Clone, Default)]
struct FakeDns {
    txt: Arc<Mutex<BTreeMap<String, Vec<String>>>>,
    updates: Arc<Mutex<Vec<String>>>,
    stall: Arc<std::sync::atomic::AtomicBool>,
    /// A secondary: how many more TXT queries it answers with nothing (its transfer behind).
    lag: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// TXT queries a secondary was asked.
    asked: Arc<std::sync::atomic::AtomicUsize>,
    /// The connections it took.
    connections: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeDns {
    async fn serve() -> (FakeDns, String) {
        Self::listen(FakeDns::default()).await
    }

    /// A secondary of this server: it serves the zone's TXT values unsigned, as a public
    /// nameserver does, but only from its `late + 1`-th query on.
    async fn secondary(&self, late: usize) -> (FakeDns, String) {
        Self::listen(FakeDns { txt: self.txt.clone(), lag: Some(Arc::new(late.into())), ..FakeDns::default() }).await
    }

    async fn listen(dns: FakeDns) -> (FakeDns, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let served = dns.clone();
        tokio::spawn(async move {
            while let Ok((mut tcp, _)) = listener.accept().await {
                let dns = served.clone();
                dns.connections.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move { while dns.answer(&mut tcp).await.is_ok() {} });
            }
        });
        (dns, addr)
    }

    async fn answer(&self, tcp: &mut tokio::net::TcpStream) -> std::io::Result<()> {
        use hickory_proto::op::{Message, OpCode, ResponseCode};
        use hickory_proto::rr::rdata::{NS, SOA, TXT, tsig::TsigAlgorithm};
        use hickory_proto::rr::{DNSClass, Name, RData, Record, RecordType, TSigResponseContext, TSigner};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut len = [0u8; 2];
        tcp.read_exact(&mut len).await?;
        let mut req = vec![0u8; u16::from_be_bytes(len) as usize];
        tcp.read_exact(&mut req).await?;
        let msg = Message::from_vec(&req).unwrap();
        if self.stall.load(std::sync::atomic::Ordering::SeqCst) {
            return std::future::pending().await;
        }
        if let Some(lag) = &self.lag {
            use std::sync::atomic::Ordering::SeqCst;
            self.asked.fetch_add(1, SeqCst);
            let mut resp = Message::response(msg.metadata.id, msg.metadata.op_code);
            resp.add_queries(msg.queries.clone());
            resp.metadata.authoritative = true;
            let behind = lag.try_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok();
            if let Some(q) = msg.queries.first().filter(|_| !behind) {
                let n = q.name().to_string().trim_end_matches('.').to_ascii_lowercase();
                for v in self.txt.lock().unwrap().get(&n).into_iter().flatten() {
                    resp.add_answer(Record::from_rdata(q.name().clone(), 60, RData::TXT(TXT::new(vec![v.clone()]))));
                }
            }
            let out = resp.to_vec().unwrap();
            return tcp.write_all(&[&(out.len() as u16).to_be_bytes()[..], &out].concat()).await;
        }
        let signer = TSigner::new(FAKE_TSIG_KEY.to_vec(), TsigAlgorithm::HmacSha256, Name::from_ascii("roll-acme.").unwrap(), 300).unwrap();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let id = msg.metadata.id;
        let mut resp = Message::response(id, msg.metadata.op_code);
        resp.add_queries(msg.queries.clone());
        let name = |r: &Record| r.name.to_string().trim_end_matches('.').to_ascii_lowercase();
        let text = |t: &TXT| String::from_utf8(t.txt_data.iter().flat_map(|s| s.iter().copied()).collect()).unwrap();
        let ctx = match signer.verify_message_byte(&req, None, true) {
            Err(_) => {
                resp.metadata.response_code = ResponseCode::NotAuth;
                TSigResponseContext::bad_signature(id, now, signer)
            }
            Ok((mac, _, _)) => {
                resp.metadata.authoritative = true;
                if msg.metadata.op_code == OpCode::Update {
                    let mut txt = self.txt.lock().unwrap();
                    for r in &msg.authorities {
                        let RData::TXT(t) = &r.data else { continue };
                        let (n, v) = (name(r), text(t));
                        let values = txt.entry(n.clone()).or_default();
                        if r.dns_class == DNSClass::NONE {
                            values.retain(|x| *x != v);
                            self.updates.lock().unwrap().push(format!("remove {n} {v}"));
                        } else if !values.contains(&v) {
                            values.push(v.clone());
                            self.updates.lock().unwrap().push(format!("add {n} {v}"));
                        }
                    }
                    txt.retain(|_, v| !v.is_empty());
                } else if let Some(q) = msg.queries.first() {
                    let zone = Name::from_ascii("roll-fake.test.").unwrap();
                    match q.query_type() {
                        RecordType::SOA => {
                            let soa = SOA::new(Name::from_ascii("ns1.roll-fake.test.").unwrap(), Name::from_ascii("admin.roll-fake.test.").unwrap(), 1, 3600, 600, 86400, 60);
                            resp.add_answer(Record::from_rdata(zone, 60, RData::SOA(soa)));
                        }
                        RecordType::NS => {
                            for ns in ["ns1.roll-fake.test.", "ns2.roll-fake.test."] {
                                resp.add_answer(Record::from_rdata(zone.clone(), 60, RData::NS(NS(Name::from_ascii(ns).unwrap()))));
                            }
                        }
                        _ => {
                            let n = q.name().to_string().trim_end_matches('.').to_ascii_lowercase();
                            for v in self.txt.lock().unwrap().get(&n).into_iter().flatten() {
                                resp.add_answer(Record::from_rdata(q.name().clone(), 60, RData::TXT(TXT::new(vec![v.clone()]))));
                            }
                        }
                    }
                }
                TSigResponseContext::new(id, now, signer, mac, None)
            }
        };
        let tsig = ctx.sign(&resp.to_vec().unwrap()).unwrap();
        resp.set_signature(tsig);
        let out = resp.to_vec().unwrap();
        tcp.write_all(&[&(out.len() as u16).to_be_bytes()[..], &out].concat()).await
    }
}

#[tokio::test]
async fn public_certificates_are_ordered_in_the_background_renewed_and_a_failed_renewal_is_rotation_failed() {
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    let le = roll_secrets::public_certs::PUBLIC_CAS[0];
    let new = |domains: Value, token: &str| json!({ "name": "web", "directory_url": le, "domains": domains, "dns_provider": "cloudflare", "dns_credential": token, "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
    // Refused before anything is kept: a CA roll doesn't know, a name the token can't edit.
    let mut other = new(json!(["www.roll-fake.test"]), "fake-cf-dns-token");
    other["directory_url"] = json!("https://acme.attacker.example/directory");
    assert_eq!(api.call(Method::POST, "/public-certs", Some(other)).await.0, StatusCode::BAD_REQUEST);
    let (s, e) = api.call(Method::POST, "/public-certs", Some(new(json!(["www.example.org"]), "fake-cf-dns-token"))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("no zone for www.example.org"), "{e}");
    let mut worker = api.secrets.worker(roll_secrets::Sweep::Certificates);
    let cert = api.ok(Method::POST, "/public-certs", Some(new(json!(["www.roll-fake.test", "*.roll-fake.test"]), "fake-cf-dns-token"))).await;
    tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("Certificates worker woke");
    assert!(api.secrets.sweep_delay(roll_secrets::Sweep::Certificates).unwrap() < std::time::Duration::from_secs(1));
    let id = cert["id"].as_str().unwrap().to_string();
    assert_eq!((cert["status"].as_str(), ca.orders.lock().unwrap().len()), (Some("pending"), 0), "nothing ordered in the request: {cert}");
    assert!(!cert.to_string().contains("fake-cf-dns-token") && !cert.to_string().contains("cm9sbC1mYWtl"), "{cert}");
    let link = |field: &str| json!({ "link": { "kind": "public_cert", "ref": id, "field": field, "mode": "managed" } });
    let (s, e) = api.call(Method::PUT, "/environments/production/secrets/TLS_CERT", Some(link("certificate"))).await;
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("not_issued"), "not issued yet: {s} {e}");

    // The background job orders it (a new account, with the EAB), and the key links to it.
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap() }
    };
    sweep().await;
    let listed = api.ok(Method::GET, "/public-certs", None).await;
    assert_eq!(listed[0]["status"], "issued", "{listed}");
    let days = (listed[0]["renews_at"].as_i64().unwrap() - listed[0]["issued_at"].as_i64().unwrap()) / 86_400_000;
    assert_eq!(days, 60, "two thirds of 90 days");
    for (key, field) in [("TLS_CERT", "certificate"), ("TLS_KEY", "private_key"), ("TLS_CA_CHAIN", "ca_chain"), ("TLS_FULLCHAIN", "fullchain")] {
        api.ok(Method::PUT, &format!("/environments/production/secrets/{key}"), Some(link(field))).await;
    }
    let (s, _) = api.call(Method::PUT, "/environments/staging/secrets/TLS_CERT", Some(json!({ "link": { "kind": "public_cert", "ref": id, "field": "certificate", "mode": "managed", "options": { "rotate_days": 30 } } }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "the registration renews, not the link");
    let v = api.values("production", "/").await["values"].clone();
    assert_eq!(v["TLS_CA_CHAIN"], ca.root_pem.as_str(), "chains to the CA's root");
    assert_eq!(v["TLS_FULLCHAIN"].as_str().unwrap(), format!("{}{}", v["TLS_CERT"].as_str().unwrap(), ca.root_pem));
    assert!(v["TLS_KEY"].as_str().unwrap().contains("PRIVATE KEY"));
    let first = v["TLS_CERT"].as_str().unwrap().to_string();
    let listed = api.ok(Method::GET, "/public-certs", None).await;
    assert!(!listed.to_string().contains("PRIVATE KEY"), "the key only through the reveal routes: {listed}");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(!health.to_string().contains("TLS_CERT"), "nothing to say yet: {health}");

    // A certificate sync (#898) pushes it where TLS terminates, and again on each renewal.
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "certs", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    api.ok(Method::POST, "/syncs", Some(json!({ "environment": "production", "kind": "fake-cert", "target": { "role": "certs" }, "keys": ["TLS_CERT"] }))).await;
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (1, 0));

    // Renewal at rotate_days: the job orders again (the same account) and every linked key rotates.
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let p = api.project.clone();
    // (61 days on: its issue and its schedule, as the clock would move them.)
    api.db.write(move |c| c.execute("UPDATE public_certs SET issued_at = issued_at - ?, renew_at = renew_at - ? WHERE project_id = ?", code_sql::params![61 * 86_400_000i64, 61 * 86_400_000i64, p])).unwrap();
    sweep().await;
    let v = api.values("production", "/").await["values"].clone();
    assert_ne!(v["TLS_CERT"].as_str().unwrap(), first, "renewed");
    assert_eq!(*ca.orders.lock().unwrap().last().unwrap(), (vec!["www.roll-fake.test".to_string(), "*.roll-fake.test".to_string()], true));
    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=rotation.succeeded"), None).await;
    assert_eq!(events["events"].as_array().unwrap().len(), 1, "one credential, four keys: {events}");
    assert_eq!(events["events"][0]["data"]["sharing"].as_object().unwrap().values().map(|k| k.as_array().unwrap().len()).sum::<usize>(), 4, "{events}");
    assert_eq!(api.secrets.sweep_due_syncs().unwrap(), (1, 0));
    let pushed = api.certs.pushes.lock().unwrap().clone();
    assert_eq!((pushed.len(), pushed[1].0.as_str(), pushed[1].3.as_deref()), (2, v["TLS_CERT"].as_str().unwrap(), Some("arn:fake:1")), "the renewed certificate, to the same target");

    // A key linked as a renewal came in may have taken the certificate before it: the next pass
    // rolls it (as a key a node stopped short of).
    api.ok(Method::PUT, "/environments/staging/secrets/TLS_CERT", Some(link("certificate"))).await;
    let staging = || {
        let p = api.project.clone();
        api.db.read(move |c| c.query_row("SELECT s.link_state, p.serial FROM secrets s JOIN environments e ON e.id = s.env_id JOIN public_certs p ON p.project_id = s.project_id WHERE s.project_id = ? AND e.slug = 'staging' AND s.key = 'TLS_CERT'", [&p], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))).unwrap()
    };
    let (state, serial) = staging();
    let mut state: Value = serde_json::from_str(&state).unwrap();
    assert_eq!(state["handle"]["serial"].as_str(), Some(serial.as_str()));
    state["handle"]["serial"] = json!("fake-serial-before");
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE secrets SET link_state = ? WHERE project_id = ? AND key = 'TLS_CERT' AND env_id IN (SELECT id FROM environments WHERE project_id = ? AND slug = 'staging')", code_sql::params![state.to_string(), p, p])).unwrap();
    sweep().await;
    let (state, serial) = staging();
    assert_eq!(serde_json::from_str::<Value>(&state).unwrap()["handle"]["serial"].as_str(), Some(serial.as_str()), "rolled to the current certificate");
    api.ok(Method::DELETE, "/environments/staging/secrets/TLS_CERT", None).await;

    // A key's rotation asks for a new certificate; the job brings it.
    let r = api.ok(Method::POST, "/environments/production/secrets/TLS_KEY/rotate", None).await;
    assert!(r["warnings"][0].as_str().unwrap().contains("ordering a new certificate"), "{r}");
    let before = api.values("production", "/").await["values"]["TLS_KEY"].clone();
    sweep().await;
    assert_ne!(api.values("production", "/").await["values"]["TLS_KEY"], before);

    // That was a renewal asked for: another within the hour is a 429 saying when, since each one
    // spends the CA's weekly limit for these names.
    let (s, e) = api.call(Method::POST, &format!("/public-certs/{id}/renew"), None).await;
    assert!(s == StatusCode::TOO_MANY_REQUESTS && e.to_string().contains("ask again after"), "{s} {e}");

    // The certificate a renewal replaced is kept until it ends, so it can still be revoked.
    let listed = api.ok(Method::GET, "/public-certs", None).await;
    let previous = listed[0]["previous_serial"].as_str().expect("the replaced certificate").to_string();
    assert_ne!(listed[0]["serial"].as_str(), Some(previous.as_str()));
    let revoked = api.ok(Method::POST, &format!("/public-certs/{id}/revoke"), Some(json!({ "serial": "previous", "reason": "superseded" }))).await;
    assert_eq!((&revoked["revocations"][0]["serial"], &revoked["revocations"][0]["state"]), (&json!(previous), &json!("revoked")), "{revoked}");
    assert_eq!(*ca.revoked.lock().unwrap(), [(previous.clone(), roll_secrets::public_certs::RevokeReason::Superseded)]);

    // A name the DNS records don't prove: the renewal fails, as rotation.failed on its keys and in
    // health, and the certificate in use stays.
    let in_use = api.values("production", "/").await["values"]["TLS_CERT"].clone();
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();
    let changed = api.ok(Method::PATCH, &format!("/public-certs/{id}"), Some(json!({ "domains": ["www.roll-fake.test", "unproven.roll-fake.test"] }))).await;
    assert_eq!(changed["renews_at"].as_i64(), Some(0), "due at once: {changed}");
    sweep().await;
    let events = api.ok(Method::GET, &format!("/events?after={start}&kinds=rotation.failed"), None).await;
    assert_eq!(events["events"].as_array().unwrap().len(), 4, "{events}");
    assert!(events.to_string().contains("No TXT record found at _acme-challenge.unproven.roll-fake.test"), "{events}");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "rotation_failing" && f["key"] == "TLS_CERT"), "{health}");
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["status"], "failing");
    assert_eq!(api.values("production", "/").await["values"]["TLS_CERT"], in_use);

    // A renewal asked for that failed is tried again after the hour (not at the schedule, weeks
    // away), and stays failing until one succeeds.
    let failed = api.ok(Method::GET, "/public-certs", None).await[0].clone();
    assert_eq!(failed["renews_at"].as_i64(), Some(failed["failed_at"].as_i64().unwrap() + 3_600_000), "{failed}");
    let orders = ca.orders.lock().unwrap().len();
    sweep().await;
    assert_eq!(ca.orders.lock().unwrap().len(), orders, "not within the hour");
    let p = api.project.clone();
    api.db.write(move |c| c.execute("UPDATE public_certs SET failed_at = failed_at - ? WHERE project_id = ?", code_sql::params![3_600_000i64, p])).unwrap();
    sweep().await;
    assert_eq!(ca.orders.lock().unwrap().len(), orders + 1, "tried again after the hour");
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["status"], "failing");

    // The names change while an order is in flight: the certificate it brings names the old ones,
    // so it isn't kept, and the change's renewal stays asked for: the next pass orders the new names.
    api.ok(Method::PATCH, &format!("/public-certs/{id}"), Some(json!({ "domains": ["www.roll-fake.test"] }))).await;
    let (held, go) = Pause::arm(&ca.pause, "order");
    let ordering = tokio::spawn(sweep());
    Pause::reached(held).await;
    let names = vec!["www.roll-fake.test".to_string(), "api.roll-fake.test".to_string()];
    api.ok(Method::PATCH, &format!("/public-certs/{id}"), Some(json!({ "domains": names }))).await;
    go.send(()).unwrap();
    ordering.await.unwrap();
    let listed = api.ok(Method::GET, "/public-certs", None).await[0].clone();
    assert_eq!((listed["domains"].clone(), listed["renews_at"].as_i64()), (json!(names), Some(0)), "still asked for: {listed}");
    assert_eq!(api.values("production", "/").await["values"]["TLS_CERT"], in_use, "the old names' certificate wasn't kept");
    sweep().await;
    assert_eq!(ca.orders.lock().unwrap().last().unwrap().0, names);
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["status"], "issued");
    assert_ne!(api.values("production", "/").await["values"]["TLS_CERT"], in_use, "the new names' certificate, on every linked key");

    // Linked keys hold it.
    assert_eq!(api.call(Method::DELETE, &format!("/public-certs/{id}"), None).await.0, StatusCode::CONFLICT);

    // Production's private key linked into staging, which isn't protected, would be readable
    // there: only when confirmed, and health says so.
    let (s, e) = api.call(Method::PUT, "/environments/staging/secrets/TLS_KEY", Some(link("private_key"))).await;
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("confirm_required"), "{s} {e}");
    let mut confirmed = link("private_key");
    confirmed["confirm"] = json!(id);
    // Linking it takes reveal and write on the whole project, as a CA's link does: an admin of
    // staging alone never reads production's key, whatever it confirms.
    let staging_admin = api.token(json!({ "name": "staging", "environments": ["staging"], "actions": ["read", "reveal", "write", "admin"] }));
    let (s, e) = api.req(Method::PUT, "/environments/staging/secrets/TLS_KEY", Some(confirmed.clone()), Some(&staging_admin)).await;
    assert!(s == StatusCode::FORBIDDEN && e.to_string().contains("on the whole project"), "{s} {e}");
    api.ok(Method::PUT, "/environments/staging/secrets/TLS_KEY", Some(confirmed)).await;
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "exposed" && f["environment"] == "production" && f["key"] == "TLS_KEY" && f["detail"].as_str().unwrap().contains("staging")), "{health}");
    // Nor revokes it at the CA by reporting staging's copy leaked: it renews, and the revocation
    // of the certificate production serves waits for an admin, who sends it.
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let revoked = ca.revoked.lock().unwrap().len();
    let key = api.values("staging", "/").await["values"]["TLS_KEY"].clone();
    api.req(Method::POST, "/leaks", Some(json!({ "candidates": [key], "leaked": true })), Some(&staging_admin)).await;
    assert_eq!(ca.revoked.lock().unwrap().len(), revoked, "held, not sent");
    let held = api.ok(Method::GET, "/public-certs", None).await[0]["revocations"][0].clone();
    assert_eq!(held["state"], "held", "{held}");
    let health = api.ok(Method::GET, "/health", None).await;
    assert!(health.as_array().unwrap().iter().any(|f| f["issue"] == "revoke_failing" && f["detail"].as_str().unwrap().contains("an admin revokes it")), "{health}");
    // Its registration isn't deleted while it waits: only `…/revoke` on it sends the held one, so
    // the leaked certificate would stay valid at the CA.
    let (s, e) = api.call(Method::DELETE, &format!("/public-certs/{id}"), None).await;
    let serial = held["serial"].as_str().unwrap();
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("held for an admin") && e.to_string().contains(serial), "{s} {e}");
    // Sent before the renewal it asks for (which the week's cap may refuse).
    api.call(Method::POST, &format!("/public-certs/{id}/revoke"), Some(json!({ "serial": "current", "reason": "keyCompromise" }))).await;
    assert_eq!(ca.revoked.lock().unwrap().len(), revoked + 1, "an admin's revoke sends the held one");
}

/// Route 53 proves a public certificate's names as one of the project's AWS roles (#945: a session
/// for each check and order, no key kept), or with an access key kept sealed as Cloudflare's token
/// is. The role can't be deleted while a certificate uses it, and its rename carries over.
#[tokio::test]
async fn route53_proves_public_certificates_as_the_projects_aws_role_or_an_access_key() {
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    *api.sts.pinned.lock().unwrap() = Some(format!("roll-secrets:{}", api.project));
    // Kept for certificates as the docs say: its trust takes `roll-public-cert-*` sessions only.
    *api.sts.session_like.lock().unwrap() = Some("roll-public-cert-");
    let role = api.ok(Method::POST, "/aws-roles", Some(json!({ "name": "dns", "role_arn": "arn:aws:iam::123456789012:role/roll" }))).await;
    let role_id = role["id"].as_str().unwrap().to_string();
    let new = |dns: Value| {
        let mut b = json!({ "name": "web", "directory_url": roll_secrets::public_certs::PUBLIC_CAS[0], "domains": ["www.roll-fake.test", "*.roll-fake.test"], "dns_provider": "route53", "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
        b.as_object_mut().unwrap().extend(dns.as_object().unwrap().clone());
        b
    };
    for bad in [json!({}), json!({ "aws_role": "dns", "dns_credential": "AKIAROLLFAKE00000001:fake-secret" }), json!({ "dns_credential": "fake-secret" }), json!({ "aws_role": "nope" })] {
        assert_eq!(api.call(Method::POST, "/public-certs", Some(new(bad.clone()))).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let cert = api.ok(Method::POST, "/public-certs", Some(new(json!({ "aws_role": "dns" })))).await;
    let id = cert["id"].as_str().unwrap().to_string();
    assert_eq!((&cert["dns_provider"], &cert["aws_role"]), (&json!("route53"), &json!("dns")), "{cert}");
    tokio::task::spawn_blocking({
        let s = api.secrets.clone();
        move || s.sweep_public_certs().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["status"], "issued");
    let dns = ca.dns.lock().unwrap().clone();
    assert!(dns.len() == 2 && dns.iter().all(|d| d.starts_with("role ASIA")) && dns[0] != dns[1], "a session for the check and another for the order: {dns:?}");
    // The order's session is named for the certificate and narrowed to Route 53's challenge records.
    let (session, policy) = api.sts.last.lock().unwrap().clone().unwrap();
    assert_eq!((session, policy.as_deref()), (format!("roll-public-cert-{id}"), Some(roll_secrets::public_certs::ROUTE53_SESSION_POLICY)));

    // The role is the certificate's: renamed with it, and kept while it's used.
    api.ok(Method::PATCH, &format!("/aws-roles/{role_id}"), Some(json!({ "name": "route53" }))).await;
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["aws_role"], "route53");
    let (s, e) = api.call(Method::DELETE, &format!("/aws-roles/{role_id}"), None).await;
    assert!(s == StatusCode::CONFLICT && e.to_string().contains("web"), "{s} {e}");

    // An access key instead: kept sealed, never answered, and it orders at once.
    let changed = api.ok(Method::PATCH, &format!("/public-certs/{id}"), Some(json!({ "dns_credential": "AKIAROLLFAKE00000001:fake-secret" }))).await;
    assert!(changed.get("aws_role").is_none() && !changed.to_string().contains("fake-secret"), "{changed}");
    tokio::task::spawn_blocking({
        let s = api.secrets.clone();
        move || s.sweep_public_certs().unwrap()
    })
    .await
    .unwrap();
    assert_eq!(ca.dns.lock().unwrap().last().map(String::as_str), Some("key AKIAROLLFAKE00000001"));
    assert_eq!(ca.orders.lock().unwrap().len(), 2);
    api.ok(Method::DELETE, &format!("/aws-roles/{role_id}"), None).await;
}

/// RFC 2136 (BIND, Knot, PowerDNS) proves a public certificate's names with a TSIG key on the
/// tenant's own server: the key is checked by a probe value written and removed at each name (a key
/// the server refuses is a 400 and nothing is kept), and an order's values are added, served by
/// every nameserver of the zone (a secondary behind waited for), looked at and removed again. A
/// step's messages share one connection to each server, so many names cost one handshake, and a name
/// and its wildcard (one record) are probed once. A server too slow fails its own order within the budget, as the registration's problem, and the
/// pass goes on to the next. The secret is never answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rfc2136_proves_public_certificates_with_a_tsig_key_on_the_tenants_server() {
    use base64::Engine as _;
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    let (dns, server) = FakeDns::serve().await;
    // A hidden primary: the zone's nameservers are two secondaries, one a transfer behind.
    let (caught_up, ns1) = dns.secondary(0).await;
    let (secondary, ns2) = dns.secondary(3).await;
    let connections = |d: &FakeDns| d.connections.load(std::sync::atomic::Ordering::SeqCst);
    *ca.nameservers.lock().unwrap() = BTreeMap::from([("ns1.roll-fake.test".to_string(), ns1.parse().unwrap()), ("ns2.roll-fake.test".to_string(), ns2.parse().unwrap())]);
    let b64 = |k: &[u8]| base64::engine::general_purpose::STANDARD.encode(k);
    let new = |domains: Value, secret: &str| json!({ "name": "self-hosted", "directory_url": roll_secrets::public_certs::PUBLIC_CAS[0], "domains": domains, "dns_provider": "rfc2136", "rfc2136": { "server": server, "zone": "Roll-Fake.test.", "key_name": "roll-acme" }, "dns_credential": secret, "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
    let (s, e) = api.call(Method::POST, "/public-certs", Some(new(json!(["www.roll-fake.test"]), &b64(b"roll-fake-tsig-key-the-wrong-one")))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("BADSIG"), "a key the server refuses: {s} {e}");
    let (s, e) = api.call(Method::POST, "/public-certs", Some(new(json!(["www.example.org"]), &b64(FAKE_TSIG_KEY)))).await;
    assert!(s == StatusCode::BAD_REQUEST && e.to_string().contains("isn't in RFC 2136 zone roll-fake.test"), "{s} {e}");
    assert!(dns.updates.lock().unwrap().is_empty(), "nothing written");
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await, json!([]), "nothing kept");

    let before = connections(&dns);
    let cert = api.ok(Method::POST, "/public-certs", Some(new(json!(["www.roll-fake.test", "*.roll-fake.test", "roll-fake.test"]), &b64(FAKE_TSIG_KEY)))).await;
    assert_eq!(cert["rfc2136"], json!({ "server": server, "zone": "roll-fake.test", "key_name": "roll-acme", "algorithm": "hmac-sha256" }), "{cert}");
    assert!(!cert.to_string().contains(&b64(FAKE_TSIG_KEY)), "{cert}");
    let probes = dns.updates.lock().unwrap().clone();
    assert_eq!(probes.len(), 4, "a probe added and removed at each record, the apex's once: {probes:?}");
    assert_eq!(connections(&dns) - before, 1, "the check's SOA and every probe on one connection");

    let before = connections(&dns);
    let s = api.secrets.clone();
    tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap();
    assert_eq!(api.ok(Method::GET, "/public-certs", None).await[0]["status"], "issued");
    // The adds and the waits at the primary on one, the removals (after the CA looked) on another;
    // each secondary asked on one, however many times.
    assert_eq!((connections(&dns) - before, connections(&caught_up), connections(&secondary)), (2, 1, 1));
    let order: Vec<String> = dns.updates.lock().unwrap()[4..].to_vec();
    assert_eq!(order, ["add _acme-challenge.roll-fake.test order-1", "add _acme-challenge.www.roll-fake.test order-1", "remove _acme-challenge.roll-fake.test order-1", "remove _acme-challenge.www.roll-fake.test order-1"]);
    assert!(dns.txt.lock().unwrap().is_empty(), "every value removed after the order");
    assert!(secondary.asked.load(std::sync::atomic::Ordering::SeqCst) > 3, "the order waited until the secondary behind served the values");

    // A server that stops answering fails its own order within the budget (not an exchange's
    // 10 s), as the registration's problem with the hour's wait; the pass orders the next one.
    let mut slow = new(json!(["api.roll-fake.test"]), &b64(FAKE_TSIG_KEY));
    slow["name"] = json!("slow");
    api.ok(Method::POST, "/public-certs", Some(slow)).await;
    let other = json!({ "name": "web", "directory_url": roll_secrets::public_certs::PUBLIC_CAS[0], "domains": ["web.roll-fake.test"], "dns_provider": "cloudflare", "dns_credential": "fake-cf-dns-token", "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
    api.ok(Method::POST, "/public-certs", Some(other)).await;
    dns.stall.store(true, std::sync::atomic::Ordering::SeqCst);
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap() }
    };
    let started = std::time::Instant::now();
    let out = sweep().await;
    assert!(started.elapsed() < roll_dns_update::TIMEOUT, "{:?}", started.elapsed());
    assert_eq!((out.rotated, out.failed), (1, 1));
    let listed = api.ok(Method::GET, "/public-certs", None).await;
    let status = |name: &str| listed.as_array().unwrap().iter().find(|c| c["name"] == name).unwrap().clone();
    let slow = status("slow");
    assert!(slow["status"] == "failing" && slow["last_error"].as_str().unwrap().contains("answers too slowly"), "{slow}");
    assert_eq!(status("web")["status"], "issued");
    let orders = ca.orders.lock().unwrap().len();
    sweep().await;
    assert_eq!(ca.orders.lock().unwrap().len(), orders, "not tried again within the hour");
}

/// Two of roll's orders writing one Route 53 name (`*.example.com` and `example.com`, which share
/// `_acme-challenge.example.com`), as two nodes' sweeps at once: each read-and-UPSERT of the set
/// could drop the other's value, so an order holds its record names in the shared database and the
/// other waits for the next pass. Both are issued, and no order fails.
#[tokio::test]
async fn two_orders_on_one_route53_name_never_write_it_at_once() {
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    for (name, domain) in [("wild", "*.roll-fake.test"), ("apex", "roll-fake.test")] {
        let body = json!({ "name": name, "directory_url": roll_secrets::public_certs::PUBLIC_CAS[0], "domains": [domain], "dns_provider": "route53", "dns_credential": "AKIAROLLFAKE00000001:fake-secret", "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
        api.ok(Method::POST, "/public-certs", Some(body)).await;
    }
    for _ in 0..3 {
        let sweep = || {
            let s = api.secrets.clone();
            tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap())
        };
        let (a, b) = tokio::join!(sweep(), sweep());
        assert_eq!(a.unwrap().failed + b.unwrap().failed, 0, "no order lost its value: {:?}", ca.orders.lock().unwrap());
        if api.ok(Method::GET, "/public-certs", None).await.as_array().unwrap().iter().all(|c| c["status"] == "issued") {
            break;
        }
    }
    let certs = api.ok(Method::GET, "/public-certs", None).await;
    assert!(certs.as_array().unwrap().iter().all(|c| c["status"] == "issued"), "{certs}");
    assert_eq!(ca.orders.lock().unwrap().len(), 2, "each ordered once");
}

/// Route 53 record sets are per hosted zone, and anyone can make a public zone of any name in their
/// own AWS account: an order holds its zone's set, never every project's same-named one. A
/// registration held past an hour by an order in its own zone says so.
#[tokio::test]
async fn route53_orders_in_same_named_zones_of_other_accounts_never_wait_for_each_other() {
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    let new = |name: &str, key: &str| json!({ "name": name, "directory_url": roll_secrets::public_certs::PUBLIC_CAS[0], "domains": ["roll-fake.test"], "dns_provider": "route53", "dns_credential": key, "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap() }
    };
    api.ok(Method::POST, "/public-certs", Some(new("web", "AKIAROLLFAKE00000001:fake-secret"))).await;
    // This project's order holds ZROLLFAKE1's set while another project's, in its own account's
    // zone of the same name, and one more of this account's come due.
    let (held, go) = Pause::arm(&ca.pause, "ZROLLFAKE1");
    let first = sweep();
    let others = async {
        Pause::reached(held).await;
        let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
        let team = format!("/v1/secrets/projects/{}/public-certs", p["id"].as_str().unwrap());
        let (s, e) = api.as_ada(Method::POST, &team, Some(new("web", "AKIAROLLFAKE00000002:fake-secret-2"))).await;
        assert!(s.is_success(), "{e}");
        api.ok(Method::POST, "/public-certs", Some(new("web-2", "AKIAROLLFAKE00000001:fake-secret"))).await;
        let out = sweep().await;
        assert_eq!((out.rotated, out.failed), (1, 0), "the other account's zone's order went at once");
        assert_eq!(api.as_ada(Method::GET, &team, None).await.1[0]["status"], "issued");
        // The same zone's waits; held past an hour, that's its problem.
        let p = api.project.clone();
        api.db.write(move |c| c.execute("UPDATE public_certs SET dns_held_since = 1 WHERE project_id = ? AND name = 'web-2'", [p.as_str()])).unwrap();
        assert_eq!(sweep().await.rotated, 0);
        let listed = api.ok(Method::GET, "/public-certs", None).await;
        let held = listed.as_array().unwrap().iter().find(|c| c["name"] == "web-2").unwrap();
        assert!(held["status"] == "failing" && held["last_error"].as_str().unwrap().contains("held its Route 53 challenge records for over an hour"), "{held}");
        go.send(()).unwrap();
    };
    let (out, ()) = tokio::join!(first, others);
    assert_eq!((out.rotated, out.failed), (1, 0));
    let listed = api.ok(Method::GET, "/public-certs", None).await;
    assert_eq!(listed.as_array().unwrap().iter().find(|c| c["name"] == "web").unwrap()["status"], "issued", "{listed}");
}

/// docs/secrets.md, "Publicly trusted certificates": a leak of a linked key revokes its certificate
/// and renews at once, but leaks' renewals count toward the registration's caps, so a writer who
/// keeps reporting each new key can't spend the CA's limit for the names: a held leak revokes and
/// orders nothing, and its event says `already rotated`.
#[tokio::test]
async fn a_leaks_renewals_count_toward_the_public_certificates_caps() {
    let api = Api::new().await;
    let ca = Arc::new(FakeCa::new());
    api.secrets.set_public_ca(ca.clone());
    let le = roll_secrets::public_certs::PUBLIC_CAS[0];
    let cert = api.ok(Method::POST, "/public-certs", Some(json!({ "name": "web", "directory_url": le, "domains": ["www.roll-fake.test"], "dns_provider": "cloudflare", "dns_credential": "fake-cf-dns-token", "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" }))).await;
    let id = cert["id"].as_str().unwrap().to_string();
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap() }
    };
    sweep().await;
    api.ok(Method::PUT, "/environments/production/secrets/TLS_KEY", Some(json!({ "link": { "kind": "public_cert", "ref": id, "field": "private_key", "mode": "managed" } }))).await;
    api.ok(Method::PATCH, "", Some(json!({ "leaks": { "rotate": "managed" } }))).await;
    let writer = api.token(json!({ "name": "deploy", "actions": ["read", "reveal", "write"] }));
    let report = |key: Value| json!({ "candidates": [key], "leaked": true });
    let start = api.ok(Method::GET, "/events?latest=1", None).await["next"].as_i64().unwrap();

    // The week's first leak: revoked at once and replaced.
    let first = api.values("production", "/").await["values"]["TLS_KEY"].clone();
    api.req(Method::POST, "/leaks", Some(report(first.clone())), Some(writer.as_str())).await;
    assert_eq!(ca.revoked.lock().unwrap().len(), 1);
    sweep().await;
    let second = api.values("production", "/").await["values"]["TLS_KEY"].clone();
    assert_ne!(second, first, "replaced");
    let orders = ca.orders.lock().unwrap().len();

    // Later the same week, two renewals asked for since: the cap is spent, and the next report of
    // the new key revokes and orders nothing.
    let p = api.project.clone();
    api.db
        .write(move |c| {
            let asked: String = c.query_row("SELECT asked_renewals FROM public_certs WHERE project_id = ?", [&p], |r| r.get(0))?;
            let at = serde_json::from_str::<Vec<(i64, bool)>>(&asked).unwrap()[0].0 - 2 * 3_600_000;
            let asked = json!([[at - 2 * 86_400_000i64, false], [at - 86_400_000i64, false], [at, true]]).to_string();
            c.execute("UPDATE public_certs SET asked_renewals = ? WHERE project_id = ?", [&asked, &p])?;
            c.execute("UPDATE leak_rotations SET at = at - ? WHERE project_id = ?", code_sql::params![2 * 3_600_000i64, p])
        })
        .unwrap();
    api.req(Method::POST, "/leaks", Some(report(second.clone())), Some(writer.as_str())).await;
    sweep().await;
    assert_eq!((ca.revoked.lock().unwrap().len(), ca.orders.lock().unwrap().len()), (1, orders), "nothing revoked or ordered");
    assert_eq!(api.values("production", "/").await["values"]["TLS_KEY"], second);
    let leaked = api.ok(Method::GET, &format!("/events?after={start}&kinds=secret.leaked"), None).await;
    let last = leaked["events"].as_array().unwrap().last().unwrap().clone();
    assert_eq!((&last["data"]["rotating"], &last["data"]["reason"]), (&json!(false), &json!("already rotated")), "{leaked}");
    let audit = api.ok(Method::GET, "/audit?action=secrets.leaked", None).await;
    assert!(audit[0]["summary"].as_str().unwrap().contains("already renewed for a leak this week"), "audited, saying when: {audit}");
    let (s, e) = api.call(Method::POST, &format!("/public-certs/{id}/renew"), None).await;
    assert!(s == StatusCode::TOO_MANY_REQUESTS && e.to_string().contains("3 renewals"), "leaks count toward people's cap: {s} {e}");
}

/// docs/secrets.md, "Publicly trusted certificates": a new DNS credential is the registration made anew, so
/// orders act at its replacer's rights from then on, never at the old maker's; a rename keeps the
/// maker.
#[tokio::test]
async fn replacing_a_public_certificates_dns_credential_makes_the_replacer_its_maker() {
    let api = Api::new().await;
    api.secrets.set_public_ca(Arc::new(FakeCa::new()));
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "cat", "admin", None).await;
    api.join(&team, "bob", "admin", None).await;
    let le = roll_secrets::public_certs::PUBLIC_CAS[0];
    let new = json!({ "name": "web", "directory_url": le, "domains": ["www.roll-fake.test"], "dns_provider": "cloudflare", "dns_credential": "fake-cf-dns-token", "eab_kid": "kid-roll-fake", "eab_hmac_key": "cm9sbC1mYWtlLWhtYWM" });
    let (s, cert) = api.signed_in("cat", false, Method::POST, &at("/public-certs"), Some(new)).await;
    assert!(s.is_success(), "{s} {cert}");
    let id = cert["id"].as_str().unwrap().to_string();
    let (s, cert) = api.signed_in("bob", false, Method::PATCH, &at(&format!("/public-certs/{id}")), Some(json!({ "dns_credential": "fake-cf-dns-token" }))).await;
    assert!(s.is_success() && cert["created_by"] == "usr_bob", "{s} {cert}");
    let (_, cert) = api.as_ada(Method::PATCH, &at(&format!("/public-certs/{id}")), Some(json!({ "name": "web-2" }))).await;
    assert_eq!(cert["created_by"], "usr_bob", "a rename keeps the maker: {cert}");
    let (_, audit) = api.as_ada(Method::GET, &at("/audit?action=public_cert.update"), None).await;
    assert!(audit.to_string().contains("its maker moved from usr_cat to usr_bob"), "{audit}");
    let sweep = || {
        let s = api.secrets.clone();
        async move { tokio::task::spawn_blocking(move || s.sweep_public_certs().unwrap()).await.unwrap() }
    };
    // The first maker leaving no longer stops it; the replacer leaving does.
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_cat"), None).await.0, StatusCode::NO_CONTENT);
    sweep().await;
    assert_eq!(api.as_ada(Method::GET, &at("/public-certs"), None).await.1[0]["status"], "issued");
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    assert!(api.as_ada(Method::POST, &at(&format!("/public-certs/{id}/renew")), None).await.0.is_success());
    sweep().await;
    let (_, listed) = api.as_ada(Method::GET, &at("/public-certs"), None).await;
    let why = listed[0]["last_error"].as_str().unwrap_or_default();
    assert!(why.contains("usr_bob") && why.contains("may no longer manage"), "{listed}");
}

/// What rolld's notifier would send, recorded: chat posts and mails. Only `usr_bob` may use a chat
/// install, his own Slack one (`ci_fake1`).
#[derive(Default)]
struct FakeNotifier {
    posts: Mutex<Vec<(String, String, String)>>,
    mails: Mutex<Vec<(String, String, String)>>,
}

impl roll_secrets::Notifier for FakeNotifier {
    fn may_use(&self, user: &str, platform: &str, install: &str) -> roll_secrets::Result<bool> {
        Ok((user, platform, install) == ("usr_bob", "slack", "ci_fake1"))
    }
    fn mail_on(&self) -> bool {
        true
    }
    fn chat(&self, install: &str, channel: &str, text: &str) -> roll_secrets::Result<()> {
        self.posts.lock().unwrap().push((install.into(), channel.into(), text.into()));
        Ok(())
    }
    fn mail(&self, user: &str, subject: &str, text: &str) -> roll_secrets::Result<()> {
        self.mails.lock().unwrap().push((user.into(), subject.into(), text.into()));
        Ok(())
    }
}

/// docs/secrets.md, "Being told": a person's subscription delivers each matching event once,
/// through a chat install of their own or to their own address, with names and never a value; a
/// member who leaves gets nothing more, and their subscription shows it's disabled.
#[tokio::test]
async fn a_subscriber_is_told_of_production_changes_once_and_never_a_value() {
    let api = Api::new().await;
    let fake = Arc::new(FakeNotifier::default());
    api.secrets.set_notifier(fake.clone());
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "bob", "admin", None).await;
    let slack = json!({ "slack": { "install": "ci_fake1", "channel": "C0FAKE01" } });
    let (s, n) = api.signed_in("bob", false, Method::POST, &at("/notifications"), Some(json!({ "kinds": ["secret.changed"], "environment": "production", "channel": slack }))).await;
    assert_eq!(s, StatusCode::CREATED, "{n}");
    assert_eq!((n["user"].as_str(), n["state"].as_str()), (Some("usr_bob"), Some("active")));
    // Only through an install of one's own, only to one's own address, and only a person's.
    assert_eq!(api.as_ada(Method::POST, &at("/notifications"), Some(json!({ "channel": slack }))).await.0, StatusCode::FORBIDDEN);
    assert_eq!(api.as_ada(Method::POST, &at("/notifications"), Some(json!({ "channel": { "email": "someone@example.com" } }))).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(api.call(Method::POST, &at("/notifications"), Some(json!({ "channel": { "email": "own" } }))).await.0, StatusCode::BAD_REQUEST);
    let (s, m) = api.as_ada(Method::POST, &at("/notifications"), Some(json!({ "kinds": ["secret.*"], "channel": { "email": "own" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{m}");
    // A token of hers limited to development subscribes her to development, never to the whole
    // project or production: she'd be told as herself, of what the token can't read.
    let narrow = api.gate.issue("ada's dev", roll_secrets::access::rule(&team, Some(vec!["development".into()]), None, &[roll_secrets::Action::Read]), Some("usr_ada"));
    for (environment, status) in [(json!(null), StatusCode::FORBIDDEN), (json!("production"), StatusCode::FORBIDDEN), (json!("development"), StatusCode::CREATED)] {
        let (s, e) = api.req(Method::POST, &at("/notifications"), Some(json!({ "environment": environment, "channel": { "email": "own" } })), Some(&narrow)).await;
        assert_eq!(s, status, "{environment}: {e}");
        if s == StatusCode::CREATED {
            assert_eq!(api.req(Method::DELETE, &at(&format!("/notifications/{}", e["id"].as_str().unwrap())), None, Some(&narrow)).await.0, StatusCode::NO_CONTENT);
        }
    }

    let values = ["fake-prod-value-7Q2", "fake-dev-value-3K9", "fake-prod-value-8R3"];
    for (env, value) in [("production", values[0]), ("development", values[1])] {
        let (s, w) = api.as_ada(Method::PUT, &at(&format!("/environments/{env}/secrets/DB_PASSWORD")), Some(json!({ "value": value }))).await;
        assert!(s.is_success(), "{s} {w}");
    }
    for _ in 0..2 {
        api.secrets.sweep_notifications().unwrap();
    }
    let posts = fake.posts.lock().unwrap().clone();
    assert_eq!(posts.len(), 1, "production's change, once: {posts:?}");
    let (install, channel, text) = &posts[0];
    assert_eq!((install.as_str(), channel.as_str()), ("ci_fake1", "C0FAKE01"));
    for part in ["secret.changed", "team/production", "DB_PASSWORD", "usr_ada", "view=events"] {
        assert!(text.contains(part), "{part} in {text}");
    }
    let mails = fake.mails.lock().unwrap().clone();
    assert_eq!(mails.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["usr_ada", "usr_ada"], "both changes, to her own account");

    // Bob leaves: nothing more reaches him, and his subscription says why.
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    api.as_ada(Method::PUT, &at("/environments/production/secrets/DB_PASSWORD"), Some(json!({ "value": values[2] }))).await;
    for _ in 0..2 {
        api.secrets.sweep_notifications().unwrap();
    }
    assert_eq!(fake.posts.lock().unwrap().len(), 1);
    assert_eq!(fake.mails.lock().unwrap().len(), 3);
    let (_, all) = api.as_ada(Method::GET, &at("/notifications"), None).await;
    let his = all.as_array().unwrap().iter().find(|n| n["user"] == "usr_bob").expect("an admin sees every one in the project");
    assert_eq!(his["state"], "disabled", "{his}");
    assert!(his["error"].as_str().unwrap().contains("no longer"), "{his}");

    // Never a value, nor anything as long as a hash of one.
    let sent: Vec<String> = fake.posts.lock().unwrap().iter().map(|p| p.2.clone()).chain(fake.mails.lock().unwrap().iter().flat_map(|m| [m.1.clone(), m.2.clone()])).collect();
    for t in &sent {
        assert!(values.iter().all(|v| !t.contains(v)), "{t}");
        assert!(t.split(|c: char| !c.is_ascii_hexdigit()).all(|w| w.len() < 32), "{t}");
    }
}

/// A pass takes the subscriptions that have waited longest first: on a busy server, the ones past
/// a pass's limit are served on the next pass, not starved by the same first ones every time.
#[tokio::test]
async fn every_due_subscription_is_served_within_two_passes() {
    let api = Api::new().await;
    let fake = Arc::new(FakeNotifier::default());
    api.secrets.set_notifier(fake.clone());
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "busy" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    let (s, n) = api.as_ada(Method::POST, &at("/notifications"), Some(json!({ "kinds": ["secret.changed"], "channel": { "email": "own" } }))).await;
    assert_eq!(s, StatusCode::CREATED, "{n}");
    // 220 in all, past a pass's 200, as many people's would be (one person has at most 20).
    let id = n["id"].as_str().unwrap().to_string();
    api.db
        .write(move |c| {
            for i in 0..219 {
                c.execute(
                    "INSERT INTO notifications (id, project_id, user_id, kinds, environment, channel, install, target, cursor, state, error, error_at, tries, running_until, retry_at, delivered, delivered_at, created_at)
                     SELECT ?, project_id, user_id, kinds, environment, channel, install, target, cursor, state, error, error_at, tries, running_until, retry_at, delivered, delivered_at, created_at FROM notifications WHERE id = ?",
                    code_sql::params![format!("ntf_busy{i:03}"), id],
                )?;
            }
            Ok::<_, code_sql::Error>(())
        })
        .unwrap();
    // Every one has something new before each pass.
    for value in ["fake-busy-value-1", "fake-busy-value-2"] {
        let mut worker = api.secrets.worker(roll_secrets::Sweep::Notifications);
        api.as_ada(Method::PUT, &at("/environments/production/secrets/DB_PASSWORD"), Some(json!({ "value": value }))).await;
        tokio::time::timeout(std::time::Duration::from_secs(2), worker.wait(code_sql::Worker::SAFETY)).await.expect("Notifications worker woke");
        assert!(api.secrets.sweep_delay(roll_secrets::Sweep::Notifications).unwrap() < std::time::Duration::from_secs(1));
        api.secrets.sweep_notifications().unwrap();
    }
    let p = team.clone();
    let starved: i64 = api.db.read(move |c| c.query_row("SELECT COUNT(*) FROM notifications WHERE project_id = ? AND delivered = 0", [&p], |r| r.get(0))).unwrap();
    assert_eq!(starved, 0, "every subscription told within two passes ({} mails)", fake.mails.lock().unwrap().len());
    // A read moves the audit head but carries no event: no subscription is taken for it.
    let taken = |p: String| api.db.read(move |c| c.query_row("SELECT MAX(due_at) FROM notifications WHERE project_id = ?", [&p], |r| r.get::<_, i64>(0))).unwrap();
    for _ in 0..2 {
        api.secrets.sweep_notifications().unwrap();
    }
    let was = taken(team.clone());
    let (s, _) = api.as_ada(Method::GET, &at("/environments/production/values?path=/"), None).await;
    assert!(s.is_success());
    api.secrets.sweep_notifications().unwrap();
    assert_eq!(taken(team.clone()), was, "a read makes no subscription due");
}

/// docs/members-v1-1.md, "What an elevation gives" (D16), as roll secrets reads it: an elevation
/// does the work and never decides for others. Vic, a developer elevated to admin on production
/// (roll-access's live elevation, faked here beside their role), reveals production; she sees no
/// decoys, can't review a change request or apply one without approval, and the operator's apply
/// doesn't count an approval of hers. Nor, elevated on every environment, does she restore a
/// backup that sets protection, rename an environment, open break-glass or lift a freeze (66th
/// review). As a standing admin she does all of it, from her session, never an agent's call
/// through roll MCP on it.
#[tokio::test]
async fn an_elevated_admin_does_the_work_and_never_decides_for_others() {
    let api = Api::new().await;
    let p = api.project.clone();
    let base = format!("/v1/secrets/projects/{p}");
    api.set("production", "KEY", "old").await;
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": true, "approvals": 1 }))).await;
    // A backup whose production is protected, for an empty project she's a developer of.
    let secret = [5u8; 32];
    let b = api.ok(Method::POST, "/backup", Some(json!({ "recipient": roll_secrets::crypto::public_key(&secret) }))).await;
    let sealed: roll_secrets::crypto::Sealed = serde_json::from_value(b["sealed"].clone()).unwrap();
    let archive: Value = serde_json::from_slice(&roll_secrets::crypto::open_sealed(&secret, b["context"].as_str().unwrap(), &sealed).unwrap()).unwrap();
    let (_, empty) = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "empty" }))).await;
    let p2 = empty["id"].as_str().unwrap().to_string();
    let (s, planted) = api.signed_in("root", true, Method::POST, &format!("{base}/environments/production/decoys"), Some(json!({ "key": "BACKUP_DB_TOKEN", "kind": "rlt" }))).await;
    assert!(s.is_success(), "{s} {planted}");
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "vic@example.com", "role": "developer" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("vic", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p2}/invites"), Some(json!({ "email": "vic@example.com", "role": "developer" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("vic", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    let vic = |m: Method, path: &str, body: Option<Value>| {
        let (api, path) = (&api, format!("{base}{path}"));
        async move { api.signed_in("vic", false, m, &path, body).await }
    };
    let restore = format!("/v1/secrets/projects/{p2}/restore");
    assert_eq!(vic(Method::GET, "/environments/production/values", None).await.0, StatusCode::FORBIDDEN, "a developer: not production");

    api.gate.elevated.lock().unwrap().insert("usr_vic".into(), roll_auth::roles::elevation_rules(&p, roll_auth::roles::Role::Admin, Some("production")));
    let (s, values) = vic(Method::GET, "/environments/production/values", None).await;
    assert_eq!((s, &values["values"]["KEY"]), (StatusCode::OK, &json!("old")), "elevated: she does the work");
    let decoy_shown = |listed: &Value| listed.as_array().unwrap().iter().find(|s| s["key"] == "BACKUP_DB_TOKEN").unwrap().get("decoy").is_some();
    assert!(!decoy_shown(&vic(Method::GET, "/environments/production/secrets", None).await.1), "an elevated admin sees no decoys");
    let r = api.ok(Method::POST, "/environments/production/requests", Some(json!({ "ops": [{ "op": "set", "key": "KEY", "value": "new" }] }))).await;
    let req = format!("/environments/production/requests/{}", r["id"].as_str().unwrap());
    assert_eq!(vic(Method::POST, &format!("{req}/review"), Some(json!({ "verdict": "approve" }))).await.0, StatusCode::FORBIDDEN, "never reviews");
    let (s, e) = vic(Method::POST, &format!("{req}/apply"), Some(json!({ "bypass": true, "reason": "incident" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "never bypasses: {e}");
    // Elevated on every environment of both projects, she still decides nothing that outlasts it:
    // rules name environments by slug, break-glass lets pushers past the hook, and a restore would
    // set production's approvers.
    let mut all = roll_auth::roles::elevation_rules(&p, roll_auth::roles::Role::Admin, None);
    all.extend(roll_auth::roles::elevation_rules(&p2, roll_auth::roles::Role::Admin, None));
    api.gate.elevated.lock().unwrap().insert("usr_vic".into(), all);
    assert_eq!(vic(Method::PATCH, "/environments/staging", Some(json!({ "slug": "staging-old" }))).await.0, StatusCode::FORBIDDEN, "never renames");
    assert_eq!(vic(Method::PATCH, "/environments/staging", Some(json!({ "name": "Staging" }))).await.0, StatusCode::OK, "a name is the work");
    assert_eq!(vic(Method::PATCH, "", Some(json!({ "breakglass": ["*"] }))).await.0, StatusCode::FORBIDDEN, "never opens break-glass");
    api.ok(Method::POST, "/environments/development/reach/cut-off?path=/", Some(json!({ "why": "fake incident", "tokens": false, "freeze": true }))).await;
    let unfreeze = "/environments/development/reach/cut-off?path=/";
    assert_eq!(vic(Method::DELETE, unfreeze, None).await.0, StatusCode::FORBIDDEN, "never lifts an incident's freeze");
    let (s, e) = api.signed_in("vic", false, Method::POST, &restore, Some(archive.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "never restores protection: {e}");
    // A token with admin on the project is told to sign in.
    let admin = api.token(json!({ "actions": ["read", "reveal", "write", "admin"] }));
    let (s, e) = api.req(Method::PATCH, "/environments/staging", Some(json!({ "slug": "staging-old" })), Some(&admin)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{e}");
    // Nor does either choose what protected production imports (71st review, 1.1): that changes
    // what it resolves to without a change request.
    api.set("staging", "STAGING_ONLY", "fake-staging-only").await;
    let imports = json!([{ "environment": "staging", "path": "/" }]);
    let set_imports = "/environments/production/imports?path=/";
    assert_eq!(vic(Method::PUT, set_imports, Some(imports.clone())).await.0, StatusCode::FORBIDDEN, "never sets a protected environment's imports");
    let (s, e) = api.req(Method::PUT, set_imports, Some(imports.clone()), Some(&admin)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{e}");
    // Nor shares protected production with another project (72nd review, 1.1): every reader of an
    // importing folder there would read it.
    let set_exports = "/environments/production/exports?path=/";
    let to_p2 = json!([{ "project": p2 }]);
    assert_eq!(vic(Method::PUT, set_exports, Some(to_p2.clone())).await.0, StatusCode::FORBIDDEN, "never shares a protected folder");
    let (s, e) = api.req(Method::PUT, set_exports, Some(to_p2.clone()), Some(&admin)).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{e}");

    // Made an admin for good, she does: reviews (which then count), sees decoys, bypasses, sets
    // production's imports.
    api.gate.elevated.lock().unwrap().clear();
    assert_eq!(api.call(Method::PATCH, &format!("/v1/workspace/projects/{p}/members/usr_vic"), Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
    assert_eq!(vic(Method::PUT, set_imports, Some(imports)).await.0, StatusCode::OK);
    assert_eq!(vic(Method::PUT, set_exports, Some(to_p2)).await.0, StatusCode::OK);
    assert_eq!(api.values("production", "/").await["values"]["STAGING_ONLY"], "fake-staging-only");
    assert!(decoy_shown(&vic(Method::GET, "/environments/production/secrets", None).await.1));
    let (s, reviewed) = vic(Method::POST, &format!("{req}/review"), Some(json!({ "verdict": "approve" }))).await;
    assert_eq!((s, reviewed["state"].as_str()), (StatusCode::OK, Some("approved")), "{reviewed}");
    assert_eq!(vic(Method::PATCH, "", Some(json!({ "breakglass": ["*"] }))).await.0, StatusCode::OK);
    assert!(vic(Method::DELETE, unfreeze, None).await.0.is_success());
    // A rename re-points what names either slug, so it's refused while something does, naming it,
    // until it's confirmed.
    api.token(json!({ "name": "ci-staging", "environments": ["staging"], "actions": ["read"] }));
    let (s, e) = vic(Method::PATCH, "/environments/staging", Some(json!({ "slug": "staging-old" }))).await;
    assert_eq!((s, e["code"].as_str()), (StatusCode::CONFLICT, Some("confirm_required")), "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("token ci-staging")), "{e}");
    // An agent's tool call through roll MCP on her standing admin's session decides nothing for
    // others either (`secrets_update_environment` with `confirm`): told to do it signed in.
    let mut mcp = Request::builder().method(Method::PATCH).uri(format!("{base}/environments/staging?confirm=staging-old")).header("content-type", "application/json").body(Body::from(json!({ "slug": "staging-old" }).to_string())).unwrap();
    mcp.extensions_mut().insert(roll_auth::SignedIn { user: "usr_vic".into(), handle: "vic".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_vic".into() });
    mcp.extensions_mut().insert(api.gate.elevate(session_of(&api.ws, "usr_vic")));
    mcp.extensions_mut().insert(roll_secrets::ThroughMcp);
    let resp = api.router.clone().oneshot(mcp).await.unwrap();
    let s = resp.status();
    let e: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!((s, e["code"].as_str()), (StatusCode::FORBIDDEN, Some("needs_session")), "{e}");
    assert!(e["error"].as_str().is_some_and(|m| m.contains("signed in")), "{e}");
    assert_eq!(vic(Method::PATCH, "/environments/staging?confirm=staging-old", Some(json!({ "slug": "staging-old" }))).await.0, StatusCode::OK);
    assert_eq!(api.call(Method::PATCH, &format!("/v1/workspace/projects/{p2}/members/usr_vic"), Some(json!({ "role": "admin" }))).await.0, StatusCode::OK);
    let (s, e) = api.signed_in("vic", false, Method::POST, &restore, Some(archive)).await;
    assert_eq!(s, StatusCode::OK, "{e}");
    let (_, env) = api.call(Method::GET, &format!("/v1/secrets/projects/{p2}/environments/production"), None).await;
    assert_eq!(env["protected"], true, "{env}");
    let shared = format!("/v1/secrets/projects/{p2}/shared");
    assert_eq!(api.call(Method::GET, &shared, None).await.1.as_array().map(Vec::len), Some(1));
    // Her approval stands while her role does: elevated back down to it, it no longer counts.
    assert_eq!(api.call(Method::PATCH, &format!("/v1/workspace/projects/{p}/members/usr_vic"), Some(json!({ "role": "developer" }))).await.0, StatusCode::OK);
    api.gate.elevated.lock().unwrap().insert("usr_vic".into(), roll_auth::roles::elevation_rules(&p, roll_auth::roles::Role::Admin, Some("production")));
    assert_eq!(api.call(Method::POST, &format!("{req}/apply"), None).await.0, StatusCode::CONFLICT, "an elevated approver counts for nothing");
    // Nor do the imports she chose: they follow her standing role, not the elevation.
    assert!(api.values("production", "/").await["values"].get("STAGING_ONLY").is_none(), "her imports end with her role");
    // Nor the folder she shared: an elevation never brings it back.
    assert_eq!(api.call(Method::GET, &shared, None).await.1, json!([]), "her export ends with her role");
}

/// 71st review, 1.2: a reject is a veto its author can't step around. Reopening drops every
/// review, approvals as well, so each approver decides again before it applies.
#[tokio::test]
async fn a_reject_isnt_undone_by_its_author() {
    let api = Api::new().await;
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "bob", "admin", None).await;
    api.join(&team, "cat", "admin", None).await;
    let (s, e) = api.as_ada(Method::PUT, &at("/environments/production/policy"), Some(json!({ "protected": true, "approvals": 1 }))).await;
    assert!(s.is_success(), "{e}");
    let (s, r) = api.as_ada(Method::POST, &at("/environments/production/requests"), Some(json!({ "ops": [{ "op": "set", "key": "PAYMENTS_DSN", "value": "fake-dsn-staging" }] }))).await;
    assert!(s.is_success(), "{r}");
    let req = at(&format!("/environments/production/requests/{}", r["id"].as_str().unwrap()));
    let review = |who: &'static str, verdict: &'static str| {
        let (api, path) = (&api, format!("{req}/review"));
        async move { api.signed_in(who, false, Method::POST, &path, Some(json!({ "verdict": verdict }))).await.1["state"].clone() }
    };
    assert_eq!(review("bob", "approve").await, "approved");
    assert_eq!(review("cat", "reject").await, "rejected");
    let (s, r) = api.as_ada(Method::POST, &format!("{req}/reopen"), None).await;
    assert_eq!((s, r["state"].as_str(), r["reviews"].as_array().map(Vec::len), r["approvals"].as_i64()), (StatusCode::OK, Some("open"), Some(0), Some(0)), "{r}");
    assert_eq!(api.as_ada(Method::POST, &format!("{req}/apply"), None).await.0, StatusCode::CONFLICT, "bob's earlier approval doesn't carry it past cat's reject");
    assert_eq!(review("bob", "approve").await, "approved");
    assert_eq!(api.as_ada(Method::POST, &format!("{req}/apply"), None).await.1["state"], "applied");
}

/// 71st review, 1.3: an environment's delete deletes its covered keys too, so a folder policy in
/// an environment that isn't protected makes it a change request, as a key's delete would be.
#[tokio::test]
async fn deleting_an_environment_with_a_folder_policy_asks_its_approvers() {
    let api = Api::new().await;
    api.ok(Method::PUT, "/environments/staging/secrets/STRIPE_KEY?path=/pay", Some(json!({ "value": "fake-stripe-staging" }))).await;
    api.ok(Method::PUT, "/environments/staging/folder-policies?path=/pay", Some(json!({ "approvals": 1 }))).await;
    let (s, d) = api.call(Method::DELETE, "/environments/staging?confirm=staging", None).await;
    assert_eq!((s, d["request"]["action"].as_str(), d["request"]["gates"][0]["path"].as_str()), (StatusCode::ACCEPTED, Some("delete_environment"), Some("/pay")), "{d}");
    assert_eq!(api.values("staging", "/pay").await["values"]["STRIPE_KEY"], "fake-stripe-staging", "kept until it's approved");
}

/// 71st review, 1.4: approvers are members who may review, checked when they're named and again
/// as each mail goes: one who left the project by then is mailed nothing of it.
#[tokio::test]
async fn an_approver_who_left_is_mailed_nothing() {
    let api = Api::new().await;
    let mails = Arc::new(FakeNotifier::default());
    api.secrets.set_notifier(mails.clone());
    let (_, p) = api.as_ada(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "team" }))).await;
    let team = p["id"].as_str().unwrap().to_string();
    let at = |rest: &str| format!("/v1/secrets/projects/{team}{rest}");
    api.join(&team, "bob", "admin", None).await;
    api.join(&team, "cat", "admin", None).await;
    let policy = at("/environments/production/policy");
    let (s, e) = api.as_ada(Method::PUT, &policy, Some(json!({ "protected": true, "approvals": 1, "approvers": ["usr_zed_fake"] }))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "not a member: {e}");
    // Nor a group with nobody in it: its gate could never be met (72nd round, 71st 2.1's leftover).
    let (_, g) = api.call(Method::POST, "/v1/workspace/groups", Some(json!({ "name": "fake-empty" }))).await;
    let (s, e) = api.as_ada(Method::PUT, &policy, Some(json!({ "protected": true, "approvals": 1, "approvers": [format!("group:{}", g["id"].as_str().unwrap())] }))).await;
    assert!(s == StatusCode::BAD_REQUEST && e["error"].as_str().is_some_and(|m| m.contains("nobody")), "{s} {e}");
    let (s, e) = api.as_ada(Method::PUT, &policy, Some(json!({ "protected": true, "approvals": 1, "approvers": ["usr_bob", "usr_cat"] }))).await;
    assert!(s.is_success(), "{e}");
    let (s, r) = api.as_ada(Method::POST, &at("/environments/production/requests"), Some(json!({ "ops": [{ "op": "set", "key": "API_TOKEN", "value": "fake-token-1" }] }))).await;
    assert!(s.is_success(), "{r}");
    assert_eq!(api.as_ada(Method::DELETE, &format!("/v1/workspace/projects/{team}/members/usr_bob"), None).await.0, StatusCode::NO_CONTENT);
    for _ in 0..2 {
        api.secrets.sweep_notifications().unwrap();
    }
    let to: Vec<String> = mails.mails.lock().unwrap().iter().map(|m| m.0.clone()).collect();
    assert_eq!(to, ["usr_cat"], "{:?}", mails.mails.lock().unwrap());
}

/// docs/members-v1-1.md, "Ending" and "Audit": what roll secrets issues under an approval that ends
/// (a time-boxed elevation's `until`) ends by then: a dynamic lease (and its renewal) and a one-time
/// share. Each elevation's start and end is a row in the project's chain, with who asked, who
/// approved, the role, the environment and why.
#[tokio::test]
async fn what_an_elevation_issues_ends_with_it_and_its_start_and_end_are_chained() {
    use base64::Engine as _;
    let api = Api::new().await;
    let p = api.project.clone();
    api.ok(Method::PUT, &format!("/v1/workspace/projects/{p}/resources/bucket/assets"), Some(json!({ "x": 0, "y": 0 }))).await;
    api.ok(Method::PUT, "/environments/staging/secrets/TEMP_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic", "options": { "ttl_minutes": 120 } } }))).await;
    let token = api.token(json!({ "actions": ["read", "reveal", "write"] }));
    let until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 30 * 60_000;
    let approved = |path: String, body: Value| {
        let (api, token) = (&api, token.clone());
        async move {
            let mut req = Request::builder().method(Method::POST).uri(path).header("content-type", "application/json").header("authorization", format!("Bearer {token}")).body(Body::from(body.to_string())).unwrap();
            req.extensions_mut().insert(roll_auth::Approved { id: "apr_fakeelevation".into(), by: vec!["usr_cy".into()], until: Some(until) });
            let resp = api.router.clone().oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null))
        }
    };
    let (s, got) = approved(format!("/v1/secrets/projects/{p}/environments/staging/resolve"), json!({ "consumer": "app:laptop" })).await;
    assert_eq!(s, StatusCode::OK, "{got}");
    let lease = got["leases"][0].as_str().unwrap().to_string();
    let leases = api.ok(Method::GET, "/leases", None).await;
    let expires = leases.as_array().unwrap().iter().find(|l| l["id"] == lease.as_str()).unwrap()["expires_at"].as_i64().unwrap();
    assert!(expires <= until, "a 2-hour lease ends with the elevation: {expires} > {until}");
    let (s, renewed) = approved(format!("/v1/secrets/projects/{p}/leases/{lease}/renew"), json!({ "ttl_minutes": 120 })).await;
    assert_eq!(s, StatusCode::CONFLICT, "never renewed past it: {renewed}");
    let blob = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([7u8; 40]);
    let (s, share) = approved(format!("/v1/secrets/projects/{p}/shares"), json!({ "ciphertext": blob })).await;
    assert_eq!(s, StatusCode::CREATED, "{share}");
    assert!(share["expires_at"].as_i64().unwrap() <= until, "{share}");

    // 58th review, item 3: a production credential reached through a reference from development
    // (which the person's own role reads) ends with the elevation that let production be read, and
    // its row names that elevation.
    let (_, inv) = api.call(Method::POST, &format!("/v1/workspace/projects/{p}/invites"), Some(json!({ "email": "vic@example.com", "role": "developer" }))).await;
    let t = inv["url"].as_str().unwrap().split("token=").nth(1).unwrap().to_string();
    assert_eq!(api.signed_in("vic", false, Method::POST, &format!("/v1/workspace/invites/{t}/accept"), None).await.0, StatusCode::OK);
    api.ok(Method::PUT, "/environments/production/policy", Some(json!({ "protected": false }))).await;
    api.ok(Method::PUT, "/environments/production/secrets/PROD_KEY", Some(json!({ "link": { "kind": "bucket", "ref": "assets", "field": "access_key_id", "mode": "dynamic", "options": { "ttl_minutes": 120 } } }))).await;
    api.ok(Method::PUT, "/environments/development/secrets/VIA", Some(json!({ "value": "${production.PROD_KEY}" }))).await;
    api.gate.elevation_until.store(until, std::sync::atomic::Ordering::SeqCst);
    api.gate.elevated.lock().unwrap().insert("usr_vic".into(), roll_auth::roles::elevation_rules(&p, roll_auth::roles::Role::Developer, Some("production")));
    let (s, got) = api.signed_in("vic", false, Method::GET, &format!("/v1/secrets/projects/{p}/environments/development/values"), None).await;
    assert!(s.is_success() && got["values"]["VIA"].is_string(), "{s} {got}");
    let leases = api.ok(Method::GET, "/leases", None).await;
    let theirs: Vec<&Value> = leases.as_array().unwrap().iter().filter(|l| l["key"] == "PROD_KEY").collect();
    assert!(!theirs.is_empty() && theirs.iter().all(|l| l["expires_at"].as_i64().unwrap() <= until), "a 2-hour credential ends with the 30-minute elevation: {leases}");
    let issued = api.ok(Method::GET, "/audit?action=lease.issue", None).await;
    assert_eq!(issued[0]["approval"]["id"], "apr_fakeelevation", "{issued}");
    // 59th review, item 2: the request itself let through by a second, longer elevation (on
    // development) still clamps production's credential to production's elevation, and names it.
    let longer = until + 8 * 3_600_000;
    let dev = roll_auth::roles::elevation_rules(&p, roll_auth::roles::Role::Developer, Some("development"));
    api.gate.more_elevations.lock().unwrap().push(roll_auth::Elevated { rules: dev.clone(), until: longer, approval: "apr_longerdev".into(), by: vec!["usr_cy".into()] });
    api.gate.elevated.lock().unwrap().get_mut("usr_vic").unwrap().extend(dev);
    let mut req = Request::builder().uri(format!("/v1/secrets/projects/{p}/environments/development/values")).body(Body::empty()).unwrap();
    req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_vic".into(), handle: "vic".into(), admin: false, code_owner: None, fresh_until: 0, session: "ses_vic".into() });
    req.extensions_mut().insert(api.gate.elevate(session_of(&api.ws, "usr_vic")));
    req.extensions_mut().insert(roll_auth::Approved { id: "apr_longerdev".into(), by: vec!["usr_cy".into()], until: Some(longer) });
    let before = issued.as_array().unwrap().len();
    assert!(api.router.clone().oneshot(req).await.unwrap().status().is_success());
    let leases = api.ok(Method::GET, "/leases", None).await;
    let theirs: Vec<&Value> = leases.as_array().unwrap().iter().filter(|l| l["key"] == "PROD_KEY").collect();
    assert!(theirs.iter().all(|l| l["expires_at"].as_i64().unwrap() <= until), "never the development elevation's end: {leases}");
    let issued = api.ok(Method::GET, "/audit?action=lease.issue", None).await;
    assert!(issued.as_array().unwrap().len() > before && issued.as_array().unwrap().iter().all(|r| r["approval"]["id"] == "apr_fakeelevation"), "{issued}");
    api.gate.more_elevations.lock().unwrap().clear();
    api.gate.elevated.lock().unwrap().clear();

    let by = vec!["usr_cy".to_string()];
    // 59th review, item 1: another elevation whose reason quotes this one's id doesn't keep this
    // one's start out of the chain; telling it twice writes it once.
    let quoting = roll_secrets::ElevationChange { id: "apr_quoting", user: "usr_bob", project: &p, role: "developer", environment: Some("staging"), reason: "follow-up to (apr_fakeelevation)", approved_by: &by, until, ended: None };
    api.secrets.elevation_changed(&quoting).unwrap();
    let mut e = roll_secrets::ElevationChange { id: "apr_fakeelevation", user: "usr_bob", project: &p, role: "admin", environment: Some("production"), reason: "rotate the leaked key", approved_by: &by, until, ended: None };
    api.secrets.elevation_changed(&e).unwrap();
    api.secrets.elevation_changed(&e).unwrap();
    let starts = api.ok(Method::GET, "/audit?action=elevation.start", None).await;
    assert_eq!(starts.as_array().unwrap().iter().filter(|r| r["summary"].as_str().is_some_and(|s| s.contains("usr_bob elevated to admin in production"))).count(), 1, "{starts}");
    e.ended = Some(roll_secrets::Ended { by: Some("usr_bob"), why: Some("done") });
    api.secrets.elevation_changed(&e).unwrap();
    let audit = api.ok(Method::GET, "/audit?action=elevation", None).await;
    let rows: Vec<(&str, &str)> = audit.as_array().unwrap().iter().map(|r| (r["action"].as_str().unwrap(), r["summary"].as_str().unwrap())).collect();
    assert!(rows.iter().any(|(a, s)| *a == "elevation.start" && s.contains("usr_bob elevated to admin in production") && s.contains("approved by usr_cy") && s.contains("rotate the leaked key")), "{audit}");
    assert!(rows.iter().any(|(a, s)| *a == "elevation.end" && s.contains("by usr_bob: done")), "{audit}");
}
