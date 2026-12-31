//! ACME on a project's CA (docs/secrets.md, "ACME"), driven by a real ACME client (instant-acme)
//! in process: its HTTP goes straight to the router, and challenges are answered by a fake web
//! server, a fake DNS zone and fake `acme-tls/1` servers; devices' attestations by fake vendors
//! whose roots the test trusts in place of Apple's and Google's, and Google's revocation list by a
//! fake. Nothing here reaches the internet. On SQLite by default;
//! `ROLL_CODE_TEST_DATABASE=postgres://…` runs it on Postgres.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use instant_acme::{Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, DeviceAttestation, ExternalAccountKey, HttpClient, Identifier, NewAccount, NewOrder, Order, OrderStatus, RetryPolicy, RevocationRequest};
use rcgen::{BasicConstraints, CertificateParams, CustomExtension, DnType, IsCa, Issuer, KeyPair, SigningKey};
use roll_crypto::sha2::{Digest, Sha256};
use roll_secrets::acme::AlpnFailure;
use roll_secrets::{Keyring, Options, Secrets};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

mod common;
use common::{fresh_secrets_db, scratch};

const API: &str = "https://roll.example";

/// The internet as far as challenges go: web pages by URL, TXT records by name, and the digest
/// each name's `acme-tls/1` certificate carries.
#[derive(Default)]
struct World {
    pages: Mutex<HashMap<String, String>>,
    txt: Mutex<HashMap<String, Vec<String>>>,
    alpn: Mutex<HashMap<String, Vec<u8>>>,
}

impl roll_secrets::acme::Checks for World {
    fn txt(&self, name: &str) -> Result<Vec<String>, String> {
        self.txt.lock().unwrap().get(name).cloned().ok_or_else(|| "NXDOMAIN".into())
    }
    fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>, String> {
        let page = self.pages.lock().unwrap().get(url).cloned().ok_or("404 Not Found")?;
        Ok(page.into_bytes().into_iter().take(limit).collect())
    }
    fn tls_alpn(&self, name: &str, digest: &[u8; 32]) -> Result<(), AlpnFailure> {
        match self.alpn.lock().unwrap().get(name) {
            None => Err(AlpnFailure::Tls("connection refused".into())),
            Some(d) if d[..] == digest[..] => Ok(()),
            Some(_) => Err(AlpnFailure::Incorrect("the acmeIdentifier isn't the key authorization's digest".into())),
        }
    }
}

/// Google's revocation list of attestation certificates, as rolld's guarded client would fetch it.
struct Google(Mutex<Vec<String>>);

impl roll_secrets::Deliver for Google {
    fn check(&self, _: &str) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn post(&self, _: &str, _: &str, _: &roll_secrets::Value, _: &Value) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn get(&self, url: &str, _: usize) -> roll_secrets::Result<Vec<u8>> {
        assert_eq!(url, "https://android.googleapis.com/attestation/status");
        let entries: serde_json::Map<String, Value> = self.0.lock().unwrap().iter().map(|s| (s.clone(), json!({ "status": "REVOKED", "reason": "KEY_COMPROMISE" }))).collect();
        Ok(json!({ "entries": entries }).to_string().into_bytes())
    }
}

/// Every POST sent: its path and body.
type Posts = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// instant-acme's HTTP, answered by the router; every POST is kept, to replay one.
#[derive(Clone)]
struct InProcess {
    router: Router,
    posts: Posts,
}

impl HttpClient for InProcess {
    fn request(&self, req: Request<BodyWrapper<bytes::Bytes>>) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let (router, posts) = (self.router.clone(), self.posts.clone());
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
            let path = parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default();
            if parts.method == Method::POST {
                posts.lock().unwrap().push((path.clone(), body.to_vec()));
            }
            let mut req = Request::builder().method(parts.method).uri(path);
            for (k, v) in &parts.headers {
                req = req.header(k, v);
            }
            let resp = router.oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
            Ok(BytesResponse::from(resp))
        })
    }
}

/// One account, `usr_root`, an admin until demoted.
#[derive(Default)]
struct Root {
    demoted: std::sync::atomic::AtomicBool,
}

impl roll_secrets::People for Root {
    fn person(&self, user: &str) -> Result<Option<roll_secrets::Person>, String> {
        Ok((user == "usr_root").then(|| roll_secrets::Person { admin: !self.demoted.load(std::sync::atomic::Ordering::SeqCst), code_owner: None }))
    }
}

struct Setup {
    router: Router,
    client: InProcess,
    world: Arc<World>,
    root: Arc<Root>,
    db: code_sql::Db,
    project: String,
    secrets: Arc<Secrets>,
    _dir: tempfile::TempDir,
}


impl Setup {
    async fn new() -> Setup {
        let dir = scratch();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        fresh_secrets_db(&dir.path().join("secrets.db"));
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let opts = Options { keyring: Ok(Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: None, grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, gateways: None, clouds: None, workloads: None };
        let root = Arc::new(Root::default());
        let opts = Options { people: Some(root.clone()), deliver: Some(Arc::new(Google(Mutex::new(vec!["fe1e".into()])))), ..opts };
        let secrets = Arc::new(Secrets::new(db.clone(), ws.clone(), opts).unwrap());
        secrets.watch_workspace();
        secrets.set_public_api(API.into());
        let world = Arc::new(World::default());
        secrets.set_acme_checks(world.clone());
        let router = roll_workspace::router(ws).merge(roll_secrets::router(secrets.clone()));
        let client = InProcess { router: router.clone(), posts: Default::default() };
        let mut s = Setup { router, client, world, root, db, project: String::new(), secrets, _dir: dir };
        s.project = s.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "shop" }))).await.1["id"].as_str().unwrap().to_string();
        s
    }

    /// The operator, on the project's routes (`/cas…`) or any other (`/v1/…`).
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.send(method, path, body, false).await
    }

    /// As [`Setup::call`], or from root's session (as rolld's gate marks an admin's).
    async fn send(&self, method: Method, path: &str, body: Option<Value>, as_root: bool) -> (StatusCode, Value) {
        let path = if path.starts_with("/v1/") { path.to_string() } else { format!("/v1/secrets/projects/{}{path}", self.project) };
        let mut req = Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
        if as_root {
            // Signed in just now: making a binding asks for that.
            let fresh_until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 3_600_000;
            req.extensions_mut().insert(roll_auth::SignedIn { user: "usr_root".into(), handle: "root".into(), admin: true, code_owner: None, fresh_until, session: "ses_root".into() });
            req.extensions_mut().insert(roll_auth::Operator);
        }
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into())))
    }

    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let (s, v) = self.call(method.clone(), path, body).await;
        assert!(s.is_success(), "{method} {path}: {s} {v}");
        v
    }

    /// An ACME account made with a binding's key (or none).
    async fn account(&self, directory: &str, eab: Option<&Value>) -> Result<Account, instant_acme::Error> {
        let key = eab.map(|k| {
            use base64::Engine;
            ExternalAccountKey::new(k["key_id"].as_str().unwrap().into(), &base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(k["hmac_key"].as_str().unwrap()).unwrap())
        });
        let new = NewAccount { contact: &["mailto:ops@svc.internal"], terms_of_service_agreed: true, only_return_existing: false };
        Account::builder_with_http(Box::new(self.client.clone())).create(&new, directory.into(), key.as_ref()).await.map(|(a, _)| a)
    }
}

/// The problem type an ACME error carries.
fn problem(e: instant_acme::Error) -> String {
    match e {
        instant_acme::Error::Api(p) => p.r#type.unwrap_or_default().trim_start_matches("urn:ietf:params:acme:error:").to_string(),
        e => panic!("not a problem document: {e}"),
    }
}

fn dns(name: &str) -> Identifier {
    Identifier::Dns(name.into())
}

#[tokio::test]
async fn an_acme_client_gets_certificates_from_a_projects_ca_only_with_a_live_binding() {
    let s = Setup::new().await;
    let ca = s.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    let settings = s.ok(Method::GET, &format!("/cas/{id}/acme"), None).await;
    let directory = settings["directory"].as_str().unwrap().to_string();
    assert_eq!(directory, format!("{API}/v1/secrets/acme/{id}/directory"));
    assert_eq!(s.ok(Method::GET, &directory[API.len()..], None).await["meta"]["externalAccountRequired"], true);

    // No account without a binding.
    assert_eq!(problem(s.account(&directory, None).await.err().unwrap()), "externalAccountRequired");
    let eab = s.ok(Method::POST, &format!("/cas/{id}/acme/eab"), Some(json!({ "label": "cluster-a" }))).await;
    let account = s.account(&directory, Some(&eab)).await.unwrap();

    // Names outside the CA's policy are refused.
    assert_eq!(problem(account.new_order(&NewOrder::new(&[dns("api.example.com")])).await.err().unwrap()), "rejectedIdentifier");

    // http-01 for a name, dns-01 for a wildcard, tls-alpn-01 for another name, through the fake
    // web server, zone and acme-tls/1 server.
    let mut order = account.new_order(&NewOrder::new(&[dns("api.svc.internal"), dns("*.web.svc.internal"), dns("edge.svc.internal")])).await.unwrap();
    let mut edge_authz = String::new();
    let mut authzs = order.authorizations();
    while let Some(a) = authzs.next().await {
        let mut a = a.unwrap();
        assert_eq!(a.status, AuthorizationStatus::Pending);
        let name = a.identifier().to_string();
        let kind = match name.as_str() {
            "*.web.svc.internal" => ChallengeType::Dns01,
            "edge.svc.internal" => ChallengeType::TlsAlpn01,
            _ => ChallengeType::Http01,
        };
        if kind == ChallengeType::TlsAlpn01 {
            edge_authz = a.url().to_string();
        }
        let mut ch = a.challenge(kind.clone()).unwrap();
        match kind {
            ChallengeType::Dns01 => drop(s.world.txt.lock().unwrap().insert("_acme-challenge.web.svc.internal".into(), vec!["unrelated".into(), ch.key_authorization().dns_value()])),
            ChallengeType::TlsAlpn01 => drop(s.world.alpn.lock().unwrap().insert("edge.svc.internal".into(), ch.key_authorization().digest().as_ref().to_vec())),
            _ => drop(s.world.pages.lock().unwrap().insert(format!("http://api.svc.internal/.well-known/acme-challenge/{}", ch.token), ch.key_authorization().as_str().to_string())),
        }
        ch.set_ready().await.unwrap();
    }
    let fast = RetryPolicy::new().initial_delay(std::time::Duration::from_millis(10));
    assert_eq!(order.poll_ready(&fast).await.unwrap(), OrderStatus::Ready);
    // Replaying a request (its nonce) is refused, whatever it says.
    let (path, body) = s.client.posts.lock().unwrap().last().cloned().unwrap();
    let replay = Request::post(path).header("content-type", "application/jose+json").body(Body::from(body)).unwrap();
    let resp = s.router.clone().oneshot(replay).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(resp.headers().contains_key("replay-nonce"));
    let replayed: Value = serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(replayed["type"], "urn:ietf:params:acme:error:badNonce", "{replayed}");

    // Finalized to a certificate for exactly those names, chaining to the CA, on its list.
    order.finalize().await.unwrap();
    let chain = order.poll_certificate(&fast).await.unwrap();
    let pems: Vec<_> = x509_parser::pem::Pem::iter_from_buffer(chain.as_bytes()).map(|p| p.unwrap()).collect();
    let leaf = pems[0].parse_x509().unwrap();
    let ca_cert = x509_parser::pem::parse_x509_pem(ca["certificate"].as_str().unwrap().as_bytes()).unwrap().1;
    let ca_cert = ca_cert.parse_x509().unwrap();
    leaf.verify_signature(Some(ca_cert.public_key())).expect("the certificate chains to the CA");
    assert_eq!(pems[1].contents, x509_parser::pem::parse_x509_pem(ca["certificate"].as_str().unwrap().as_bytes()).unwrap().1.contents);
    let serial: String = leaf.raw_serial().iter().map(|b| format!("{b:02x}")).collect();
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    let row = listed.as_array().unwrap().iter().find(|c| c["serial"] == serial.as_str()).expect("listed");
    assert_eq!((row["source"].as_str(), row["names"].clone()), (Some("acme"), json!(["*.web.svc.internal", "api.svc.internal", "edge.svc.internal"])));
    assert_eq!(row["issued_by"], format!("acme:{}", eab["key_id"].as_str().unwrap()));

    // revoke-cert by the ordering account puts it on the CA's CRL.
    let der = tokio_rustls::rustls::pki_types::CertificateDer::from(pems[0].contents.clone());
    account.revoke(&RevocationRequest { certificate: &der, reason: Some(instant_acme::RevocationReason::Superseded) }).await.unwrap();
    let crl = s.router.clone().oneshot(Request::get(format!("/v1/secrets/crl/{id}")).body(Body::empty()).unwrap()).await.unwrap();
    let crl = crl.into_body().collect().await.unwrap().to_bytes();
    let (_, crl) = x509_parser::parse_x509_crl(&crl).unwrap();
    let entry = crl.iter_revoked_certificates().find(|r| r.raw_serial() == leaf.raw_serial()).expect("the CRL lists the revoked certificate");
    assert_eq!(entry.reason_code().map(|(_, r)| r.0), Some(4), "with the reason it was revoked for (superseded)");
    let audit = s.ok(Method::GET, "/audit", None).await;
    let actions: Vec<&str> = audit.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
    assert!(actions.contains(&"ca.acme.issue") && actions.contains(&"ca.revoke"), "{actions:?}");

    // A name the account proved is ready again at once: the order lists the same authorization.
    let mut again = account.new_order(&NewOrder::new(&[dns("edge.svc.internal")])).await.unwrap();
    assert_eq!(again.state().status, OrderStatus::Ready);
    let reused = {
        let mut authzs = again.authorizations();
        let a = authzs.next().await.unwrap().unwrap();
        (a.url().to_string(), a.status)
    };
    assert_eq!(reused, (edge_authz, AuthorizationStatus::Valid));
    // A binding narrowed since (no route narrows one yet; the row stands for it) stops it at finalize.
    let narrowed = s.db.write(|c| c.execute("UPDATE acme_bindings SET names = ? WHERE id = ?", [r#"["api.svc.internal"]"#, eab["key_id"].as_str().unwrap()]));
    assert_eq!(narrowed.unwrap(), 1);
    assert_eq!(problem(again.finalize().await.err().unwrap()), "unauthorized");

    // Pre-authorized names: a binding's names are valid at once, nothing else is.
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "pre_authorize": true }))).await;
    let narrow = s.ok(Method::POST, &format!("/cas/{id}/acme/eab"), Some(json!({ "label": "db", "names": ["db.svc.internal"], "days": 30 }))).await;
    let mut db_account = s.account(&directory, Some(&narrow)).await.unwrap();
    // The account rolls its key (key-change): the new one signs from now on.
    let _credentials = db_account.update_key().await.unwrap();
    assert_eq!(problem(db_account.new_order(&NewOrder::new(&[dns("api.svc.internal")])).await.err().unwrap()), "rejectedIdentifier");
    let mut order = db_account.new_order(&NewOrder::new(&[dns("primary.db.svc.internal")])).await.unwrap();
    assert_eq!(order.state().status, OrderStatus::Ready);
    order.finalize().await.unwrap();
    assert!(order.poll_certificate(&fast).await.unwrap().contains("BEGIN CERTIFICATE"));
    // Turned off, the names it took on the binding's word end at once: the same name is proven again.
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "pre_authorize": false }))).await;
    assert_eq!(db_account.new_order(&NewOrder::new(&[dns("primary.db.svc.internal")])).await.unwrap().state().status, OrderStatus::Pending);
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "pre_authorize": true }))).await;

    // The project deleted: its CA issues nothing while it's recoverable (its CRL is still
    // served), and again once it's back.
    let (status, _) = s.call(Method::DELETE, &format!("/v1/workspace/projects/{}?confirm=shop", s.project), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(problem(db_account.new_order(&NewOrder::new(&[dns("primary.db.svc.internal")])).await.err().unwrap()), "unauthorized");
    let crl = s.router.clone().oneshot(Request::get(format!("/v1/secrets/crl/{id}")).body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(crl.status(), StatusCode::OK);
    s.ok(Method::POST, &format!("/v1/secrets/projects/{}/recover", s.project), None).await;
    assert_eq!(db_account.new_order(&NewOrder::new(&[dns("primary.db.svc.internal")])).await.unwrap().state().status, OrderStatus::Ready);

    // Revoking a binding stops its account at once.
    let (status, _) = s.call(Method::DELETE, &format!("/cas/{id}/acme/eab/{}", eab["key_id"].as_str().unwrap()), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(problem(account.new_order(&NewOrder::new(&[dns("api.svc.internal")])).await.err().unwrap()), "unauthorized");
    let listed = s.ok(Method::GET, &format!("/cas/{id}/acme"), None).await;
    assert!(listed["bindings"].as_array().unwrap().iter().any(|b| b["id"] == eab["key_id"] && b["revoked_at"].is_i64() && b["accounts"] == 1));

    // A binding made from an admin's session is theirs: its account stops once they're no admin.
    let (status, theirs) = s.send(Method::POST, &format!("/cas/{id}/acme/eab"), Some(json!({ "label": "root's" })), true).await;
    assert_eq!((status, theirs["created_by"].as_str()), (StatusCode::CREATED, Some("usr_root")), "{theirs}");
    let root_account = s.account(&directory, Some(&theirs)).await.unwrap();
    s.root.demoted.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(problem(root_account.new_order(&NewOrder::new(&[dns("primary.db.svc.internal")])).await.err().unwrap()), "unauthorized");
}

// ── devices (device-attest-01) ──

/// A fake device vendor: a root and an intermediate made here, standing in for Apple's or Google's.
struct Vendor {
    root: String,
    intermediate: Vec<u8>,
    issuer: Issuer<'static, KeyPair>,
}

impl Vendor {
    fn new(name: &str) -> Vendor {
        let ca = |cn: String| {
            let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
            p.distinguished_name.push(DnType::CommonName, cn);
            p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            p
        };
        let (root_params, root_key) = (ca(format!("{name} Test Attestation Root")), KeyPair::generate().unwrap());
        let root = root_params.self_signed(&root_key).unwrap();
        let (params, key) = (ca(format!("{name} Test Attestation Sub CA")), KeyPair::generate().unwrap());
        let intermediate = params.signed_by(&key, &Issuer::new(root_params, root_key)).unwrap();
        Vendor { root: root.pem(), intermediate: intermediate.der().to_vec(), issuer: Issuer::new(params, key) }
    }

    /// A device key's attestation certificate with `extensions` (OID, value): `x5c`, leaf first.
    fn x5c(&self, device: &KeyPair, extensions: &[(&[u64], Vec<u8>)]) -> Vec<Vec<u8>> {
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.custom_extensions = extensions.iter().map(|(oid, v)| CustomExtension::from_oid_content(oid, v.clone())).collect();
        vec![p.signed_by(device, &self.issuer).unwrap().der().to_vec(), self.intermediate.clone()]
    }
}

/// Just enough CBOR to write an attestation object.
fn cbor_head(major: u8, n: u64) -> Vec<u8> {
    match n {
        0..=23 => vec![major << 5 | n as u8],
        24..=255 => vec![major << 5 | 24, n as u8],
        256..=65535 => [vec![major << 5 | 25], (n as u16).to_be_bytes().to_vec()].concat(),
        _ => [vec![major << 5 | 26], (n as u32).to_be_bytes().to_vec()].concat(),
    }
}

fn cbor_text(s: &str) -> Vec<u8> {
    [cbor_head(3, s.len() as u64), s.as_bytes().to_vec()].concat()
}

fn cbor_bytes(b: &[u8]) -> Vec<u8> {
    [cbor_head(2, b.len() as u64), b.to_vec()].concat()
}

fn cbor_map(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    [cbor_head(5, entries.len() as u64), entries.iter().flat_map(|(k, v)| [cbor_text(k), v.clone()].concat()).collect()].concat()
}

fn att_obj(fmt: &str, mut stmt: Vec<(&str, Vec<u8>)>, x5c: &[Vec<u8>]) -> Vec<u8> {
    stmt.push(("x5c", [cbor_head(4, x5c.len() as u64), x5c.iter().flat_map(|c| cbor_bytes(c)).collect()].concat()));
    cbor_map(&[("fmt", cbor_text(fmt)), ("attStmt", cbor_map(&stmt)), ("authData", cbor_bytes(b""))])
}

/// Apple's Managed Device Attestation: the nonce (SHA-256 of `token`) and the serial number.
fn apple(vendor: &Vendor, device: &KeyPair, token: &str, serial: &str) -> Vec<u8> {
    let x5c = vendor.x5c(device, &[(&[1, 2, 840, 113635, 100, 8, 11, 1], Sha256::digest(token.as_bytes()).to_vec()), (&[1, 2, 840, 113635, 100, 8, 9, 1], serial.as_bytes().to_vec())]);
    att_obj("apple", vec![], &x5c)
}

/// DER, just enough for Android's key description.
fn der(tag: &[u8], body: &[u8]) -> Vec<u8> {
    let len = if body.len() < 128 { vec![body.len() as u8] } else { vec![0x82, (body.len() >> 8) as u8, body.len() as u8] };
    [tag.to_vec(), len, body.to_vec()].concat()
}

/// `[n] EXPLICIT` around `inner`.
fn tagged(n: u32, inner: Vec<u8>) -> Vec<u8> {
    let tag = if n < 31 {
        vec![0xa0 | n as u8]
    } else {
        let mut t = vec![(n & 0x7f) as u8];
        let mut m = n >> 7;
        while m > 0 {
            t.insert(0, 0x80 | (m & 0x7f) as u8);
            m >>= 7;
        }
        [vec![0xbf], t].concat()
    };
    der(&tag, &inner)
}

/// Android Key Attestation at `level` (1 a TEE, 2 StrongBox): the key description's challenge is
/// SHA-256 of the key authorization, `sig` the device key's signature over it, and the serial
/// number hardware-attested.
fn android(vendor: &Vendor, device: &KeyPair, key_auth: &str, serial: &str, level: u8) -> Vec<u8> {
    let x5c = android_x5c(vendor, device, key_auth, serial, level);
    att_obj("android-key", vec![("alg", cbor_head(1, 6)), ("sig", cbor_bytes(&device.sign(key_auth.as_bytes()).unwrap()))], &x5c)
}

/// [`android`]'s `x5c`, leaf first.
fn android_x5c(vendor: &Vendor, device: &KeyPair, key_auth: &str, serial: &str, level: u8) -> Vec<Vec<u8>> {
    vendor.x5c(device, &[(&[1, 3, 6, 1, 4, 1, 11129, 2, 1, 17], key_description(key_auth, serial, level))])
}

/// A key description attesting `serial` at `level`, its challenge SHA-256 of `key_auth`.
fn key_description(key_auth: &str, serial: &str, level: u8) -> Vec<u8> {
    let enumerated = |n: u8| der(&[10], &[n]);
    let int = |n: u8| der(&[2], &[n]);
    let root_of_trust = der(&[0x30], &[der(&[4], &[7; 32]), der(&[1], &[0xff]), enumerated(0)].concat());
    let hardware = [tagged(1, der(&[0x31], &int(2))), tagged(702, int(0)), tagged(704, root_of_trust), tagged(713, der(&[4], serial.as_bytes()))].concat();
    let challenge = Sha256::digest(key_auth.as_bytes());
    der(&[0x30], &[int(100), enumerated(level), int(100), enumerated(level), der(&[4], &challenge), der(&[4], b""), der(&[0x30], b""), der(&[0x30], &hardware)].concat())
}

/// A device's CSR for `key` (its subject isn't read; it names nothing).
fn device_csr(key: &KeyPair) -> Vec<u8> {
    let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
    p.distinguished_name.push(DnType::CommonName, "whatever the MDM profile says");
    p.serialize_request(key).unwrap().der().to_vec()
}

impl Setup {
    /// A CA taking `device_attest`, the fake vendors' roots trusted, and an account.
    async fn devices(&self, device_attest: Value, apple: &Vendor, google: &Vendor) -> (String, Account) {
        let ca = self.ok(Method::POST, "/cas", Some(json!({ "name": "devices", "domains": ["svc.internal"] }))).await;
        let id = ca["id"].as_str().unwrap().to_string();
        self.secrets.trust_device_attest_roots_for_tests(&[&apple.root], &[&google.root]).unwrap();
        let eab = self.ok(Method::POST, &format!("/cas/{id}/acme/eab"), Some(json!({ "label": "mdm" }))).await;
        let account = self.account(&format!("{API}/v1/secrets/acme/{id}/directory"), Some(&eab)).await.unwrap();
        // Off by default: no device is ordered.
        assert_eq!(problem(account.new_order(&NewOrder::new(&[device("C02TEST0001")])).await.err().unwrap()), "rejectedIdentifier");
        let set = self.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "device_attest": device_attest }))).await;
        assert_eq!(set["device_attest"], device_attest);
        (id, account)
    }
}

fn device(serial: &str) -> Identifier {
    Identifier::PermanentIdentifier(serial.into())
}

/// An order for `serial`, its device-attest-01 answered with what `attest` makes of the token and
/// key authorization: the order, and the challenge's outcome (its problem type).
async fn attested(account: &Account, serial: &str, attest: impl FnOnce(&str, &str) -> Vec<u8>) -> (Order, Result<(), String>) {
    let (order, outcome) = attested_problem(account, serial, attest).await;
    (order, outcome.map_err(problem))
}

/// [`attested`], with the challenge's whole problem.
async fn attested_problem(account: &Account, serial: &str, attest: impl FnOnce(&str, &str) -> Vec<u8>) -> (Order, Result<(), instant_acme::Error>) {
    let mut order = account.new_order(&NewOrder::new(&[device(serial)])).await.unwrap();
    let outcome = {
        let mut authzs = order.authorizations();
        let mut a = authzs.next().await.unwrap().unwrap();
        let mut ch = a.challenge(ChallengeType::DeviceAttest01).expect("a device-attest-01 challenge");
        let att = attest(&ch.token.clone(), ch.key_authorization().as_str());
        ch.send_device_attestation(&DeviceAttestation { att_obj: att.into() }).await.map(|_| ())
    };
    (order, outcome)
}

/// An Apple device `serial` (holding `key`) ordered, attested and finalized: its certificate's
/// serial, or finalize's problem.
async fn enroll(account: &Account, vendor: &Vendor, key: &KeyPair, serial: &str) -> Result<String, instant_acme::Error> {
    let (mut order, outcome) = attested(account, serial, |token, _| apple(vendor, key, token, serial)).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(order.poll_ready(&RetryPolicy::new().initial_delay(FAST)).await.unwrap(), OrderStatus::Ready);
    order.finalize_csr(&device_csr(key)).await?;
    let chain = order.poll_certificate(&RetryPolicy::new().initial_delay(FAST)).await.unwrap();
    let leaf = x509_parser::pem::Pem::iter_from_buffer(chain.as_bytes()).next().unwrap().unwrap();
    Ok(leaf.parse_x509().unwrap().raw_serial().iter().map(|b| format!("{b:02x}")).collect())
}

/// A problem's type and detail.
fn api(e: instant_acme::Error) -> (String, String) {
    match e {
        instant_acme::Error::Api(p) => (p.r#type.unwrap_or_default().trim_start_matches("urn:ietf:params:acme:error:").to_string(), p.detail.unwrap_or_default()),
        e => panic!("not a problem document: {e}"),
    }
}

const FAST: std::time::Duration = std::time::Duration::from_millis(10);

#[tokio::test]
async fn an_apple_device_gets_a_certificate_for_the_key_it_attested() {
    let s = Setup::new().await;
    let (apple_vendor, google) = (Vendor::new("Apple"), Vendor::new("Google"));
    let (id, account) = s.devices(json!({ "apple": true, "android": false, "require_strongbox": false, "no_binding": false }), &apple_vendor, &google).await;
    let key = KeyPair::generate().unwrap();

    // Issued: the certificate carries the attested key and names the device.
    let (mut order, outcome) = attested(&account, "C02TEST0001", |token, _| apple(&apple_vendor, &key, token, "C02TEST0001")).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(order.poll_ready(&RetryPolicy::new().initial_delay(FAST)).await.unwrap(), OrderStatus::Ready);
    order.finalize_csr(&device_csr(&key)).await.unwrap();
    let chain = order.poll_certificate(&RetryPolicy::new().initial_delay(FAST)).await.unwrap();
    let pem = x509_parser::pem::Pem::iter_from_buffer(chain.as_bytes()).next().unwrap().unwrap();
    let leaf = pem.parse_x509().unwrap();
    assert_eq!(leaf.public_key().subject_public_key.data.as_ref(), key.public_key_raw());
    assert_eq!(leaf.subject().iter_common_name().next().and_then(|c| c.as_str().ok()), Some("C02TEST0001"));
    let san = leaf.subject_alternative_name().unwrap().unwrap().value;
    assert!(matches!(&san.general_names[..], [x509_parser::extensions::GeneralName::OtherName(oid, _)] if oid.to_id_string() == "1.3.6.1.5.5.7.8.3"), "{san:?}");
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert_eq!(listed[0]["names"], json!(["permanent-identifier:C02TEST0001"]));
    let audit = s.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "ca.acme.issue" && e["summary"].as_str().unwrap().contains("device C02TEST0001 (apple attestation)")), "{audit}");

    // Refused: an attestation made for another challenge's token, of another device, or under a
    // root that isn't the vendor's.
    let (_, outcome) = attested(&account, "C02TEST0001", |_, _| apple(&apple_vendor, &key, "another challenge's token", "C02TEST0001")).await;
    assert_eq!(outcome, Err("badAttestationStatement".into()));
    let (_, outcome) = attested(&account, "C02TEST0001", |token, _| apple(&apple_vendor, &key, token, "C02OTHER0002")).await;
    assert_eq!(outcome, Err("badAttestationStatement".into()));
    let (_, outcome) = attested(&account, "C02TEST0001", |token, _| apple(&Vendor::new("Apple"), &key, token, "C02TEST0001")).await;
    assert_eq!(outcome, Err("badAttestationStatement".into()));

    // Refused at finalize: a CSR with another key than the one the device attested.
    let (mut order, outcome) = attested(&account, "C02TEST0001", |token, _| apple(&apple_vendor, &key, token, "C02TEST0001")).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(problem(order.finalize_csr(&device_csr(&KeyPair::generate().unwrap())).await.err().unwrap()), "badCSR");
}

#[tokio::test]
async fn an_android_device_gets_a_certificate_for_the_key_its_tee_attested() {
    let s = Setup::new().await;
    let (apple_vendor, google) = (Vendor::new("Apple"), Vendor::new("Google"));
    let (id, account) = s.devices(json!({ "apple": false, "android": true, "require_strongbox": false, "no_binding": false }), &apple_vendor, &google).await;
    let key = KeyPair::generate().unwrap();
    let (mut order, outcome) = attested(&account, "R5CT00TEST1", |_, key_auth| android(&google, &key, key_auth, "R5CT00TEST1", 1)).await;
    assert_eq!(outcome, Ok(()));
    assert_eq!(order.poll_ready(&RetryPolicy::new().initial_delay(FAST)).await.unwrap(), OrderStatus::Ready);
    order.finalize_csr(&device_csr(&key)).await.unwrap();
    assert!(order.poll_certificate(&RetryPolicy::new().initial_delay(FAST)).await.unwrap().contains("BEGIN CERTIFICATE"));
    let audit = s.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["summary"].as_str().unwrap().contains("device R5CT00TEST1 (android-key attestation, TEE)")), "{audit}");

    // An attested key's own certificate never issues: a device's app signing a certificate that
    // claims another device's serial (and a key it holds in software) with its attested key is
    // refused, though every signature in it checks.
    let (attested_der, forged_key) = (android_x5c(&google, &key, "attacker-key-auth", "R5CT00TEST1", 1).remove(0), KeyPair::generate().unwrap());
    let (_, outcome) = attested(&account, "R5CT00VICTIM", |_, key_auth| {
        let issuer = Issuer::from_ca_cert_der(&attested_der.clone().into(), &key).unwrap();
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.custom_extensions = vec![CustomExtension::from_oid_content(&[1, 3, 6, 1, 4, 1, 11129, 2, 1, 17], key_description(key_auth, "R5CT00VICTIM", 1))];
        let x5c = vec![p.signed_by(&forged_key, &issuer).unwrap().der().to_vec(), attested_der.clone(), google.intermediate.clone()];
        att_obj("android-key", vec![("alg", cbor_head(1, 6)), ("sig", cbor_bytes(&forged_key.sign(key_auth.as_bytes()).unwrap()))], &x5c)
    })
    .await;
    assert_eq!(outcome, Err("badAttestationStatement".into()));

    // A CA that requires StrongBox refuses the same TEE attestation.
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "device_attest": { "android": true, "require_strongbox": true } }))).await;
    let (_, outcome) = attested(&account, "R5CT00TEST1", |_, key_auth| android(&google, &key, key_auth, "R5CT00TEST1", 1)).await;
    assert_eq!(outcome, Err("badAttestationStatement".into()));
}

/// Apple's MDM ACME payload sends no External Account Binding: with `no_binding` on, such an account
/// orders only a device on the CA's inventory, read only once the device's hardware attested it. A
/// device renews once its certificate has used half its life, a few times a day at most, and keeps
/// two certificates through it (a third supersedes the oldest); taking it off, or moving its end
/// earlier, revokes what it got.
#[tokio::test]
async fn a_device_on_the_inventory_enrolls_without_a_binding() {
    let s = Setup::new().await;
    let (apple_vendor, google) = (Vendor::new("Apple"), Vendor::new("Google"));
    let (id, _) = s.devices(json!({ "apple": true, "android": false, "require_strongbox": false, "no_binding": false }), &apple_vendor, &google).await;
    let directory = format!("{API}/v1/secrets/acme/{id}/directory");

    // Off (the default): no account without a binding, as before.
    assert_eq!(problem(s.account(&directory, None).await.err().unwrap()), "externalAccountRequired");
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "device_attest": { "apple": true, "no_binding": true } }))).await;
    assert_eq!(s.ok(Method::GET, &directory[API.len()..], None).await["meta"]["externalAccountRequired"], false);
    let account = s.account(&directory, None).await.unwrap();
    let key = KeyPair::generate().unwrap();

    // Refused: any DNS name; and a device that isn't on the inventory, only once its own hardware
    // attested it (its order is made: ordering can't read the inventory).
    assert_eq!(problem(account.new_order(&NewOrder::new(&[dns("api.svc.internal")])).await.err().unwrap()), "rejectedIdentifier");
    let (_, outcome) = attested(&account, "FAKE-SERIAL-0001", |token, _| apple(&apple_vendor, &key, token, "FAKE-SERIAL-0001")).await;
    assert_eq!(outcome, Err("rejectedIdentifier".into()));

    // On the inventory (matched without regard to case): issued for the key it attested.
    let added = s.ok(Method::POST, &format!("/cas/{id}/acme/devices"), Some(json!({ "devices": [{ "identifier": "fake-serial-0001", "label": "test ipad" }, { "identifier": "FAKE-SERIAL-0002" }] }))).await;
    assert_eq!((added["added"].as_u64(), added["total"].as_i64()), (Some(2), Some(2)), "{added}");
    let oldest = enroll(&account, &apple_vendor, &key, "FAKE-SERIAL-0001").await.unwrap();

    // It renews once its certificate has used half its life; two live at once, a third supersedes.
    let (kind, why) = api(enroll(&account, &apple_vendor, &key, "FAKE-SERIAL-0001").await.err().unwrap());
    assert_eq!(kind, "rateLimited", "{why}");
    assert!(why.contains("more than half its life left"), "{why}");
    let age = || s.db.write(|c| c.execute("UPDATE ca_certs SET issued_at = issued_at - ? WHERE ca_id = ?", code_sql::params![60 * 86_400_000_i64, id.as_str()]));
    age().unwrap();
    let renewed = enroll(&account, &apple_vendor, &key, "FAKE-SERIAL-0001").await.unwrap();
    age().unwrap();
    let serial = enroll(&account, &apple_vendor, &key, "FAKE-SERIAL-0001").await.unwrap();
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    let revoked = |serial: &str| listed.as_array().unwrap().iter().find(|c| c["serial"] == serial).unwrap()["reason"].as_str().map(String::from);
    assert_eq!((revoked(&oldest).as_deref(), revoked(&renewed), revoked(&serial)), (Some("superseded"), None, None), "{listed}");

    // Revoking its own to order again stops at a few a day (each would be on the CRL).
    let looping = s.account(&directory, None).await.unwrap();
    let (mut newest, mut issued) = (serial, 0);
    let (kind, why) = loop {
        assert_eq!(s.call(Method::POST, &format!("/cas/{id}/revoke"), Some(json!({ "serial": newest }))).await.0, StatusCode::NO_CONTENT);
        match enroll(&looping, &apple_vendor, &key, "FAKE-SERIAL-0001").await {
            Ok(next) => (newest, issued) = (next, issued + 1),
            Err(e) => break api(e),
        }
        assert!(issued < 10, "never refused");
    };
    assert_eq!((kind.as_str(), issued), ("rateLimited", roll_secrets::acme::DEVICE_ISSUES_PER_DAY - 1), "{why}");

    // Taken off: no new certificate, and the one it still holds (the loop revoked its newest) is
    // revoked.
    let page = s.ok(Method::GET, &format!("/cas/{id}/acme/devices?limit=1"), None).await;
    assert_eq!((page["devices"][0]["identifier"].as_str(), page["next"].as_str(), page["total"].as_i64()), (Some("FAKE-SERIAL-0001"), Some("FAKE-SERIAL-0001"), Some(2)), "{page}");
    let removed = s.ok(Method::POST, &format!("/cas/{id}/acme/devices/remove"), Some(json!({ "identifiers": ["FAKE-SERIAL-0001"] }))).await;
    assert_eq!((removed["removed"].as_u64(), removed["revoked"].as_u64()), (Some(1), Some(1)), "{removed}");
    let (_, outcome) = attested(&looping, "FAKE-SERIAL-0001", |token, _| apple(&apple_vendor, &key, token, "FAKE-SERIAL-0001")).await;
    assert_eq!(outcome, Err("rejectedIdentifier".into()));
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert!(listed.as_array().unwrap().iter().any(|c| c["serial"] == renewed.as_str() && c["revoked_at"].is_i64()), "{listed}");

    // A device the inventory doesn't take gets one answer, whatever the reason (never on it, its
    // place ended): asking can't read the inventory. Why is in the project's audit log.
    let fresh = s.account(&directory, None).await.unwrap();
    let soon = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 1_500;
    s.ok(Method::POST, &format!("/cas/{id}/acme/devices"), Some(json!({ "devices": [{ "identifier": "FAKE-SERIAL-0003", "expires_at": soon }] }))).await;
    tokio::time::sleep(std::time::Duration::from_millis(1_600)).await;
    let refused = |serial: &'static str| attested_problem(&fresh, serial, |token, _| apple(&apple_vendor, &key, token, serial));
    let (never, ended) = (refused("FAKE-SERIAL-0009").await.1.err().map(api).unwrap(), refused("FAKE-SERIAL-0003").await.1.err().map(api).unwrap());
    assert_eq!((never.0.as_str(), &never), ("rejectedIdentifier", &ended));
    let audit = s.ok(Method::GET, "/audit", None).await;
    assert!(audit.as_array().unwrap().iter().any(|e| e["action"] == "ca.acme.device.refused" && e["summary"].as_str().unwrap().contains("has ended")), "{audit}");

    // Its end moved earlier: what it holds that would outlive it is revoked.
    let other = enroll(&fresh, &apple_vendor, &key, "FAKE-SERIAL-0002").await.unwrap();
    let earlier = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64 + 3_600_000;
    let added = s.ok(Method::POST, &format!("/cas/{id}/acme/devices"), Some(json!({ "devices": [{ "identifier": "FAKE-SERIAL-0002", "expires_at": earlier }] }))).await;
    assert_eq!(added["revoked"].as_u64(), Some(1), "{added}");
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert!(listed.as_array().unwrap().iter().any(|c| c["serial"] == other.as_str() && c["reason"] == "cessationOfOperation"), "{listed}");

    // Turned off again: the account stops at once.
    s.ok(Method::PATCH, &format!("/cas/{id}/acme"), Some(json!({ "device_attest": { "apple": true } }))).await;
    assert_eq!(problem(account.new_order(&NewOrder::new(&[device("FAKE-SERIAL-0002")])).await.err().unwrap()), "unauthorized");
}

/// Text with a NUL in it, which Postgres can't look for, names nobody, wherever somebody without a credential sends it: it gets the
/// answer that any id gets that isn't there, in the protocol's own format, and never a 500.
#[tokio::test]
async fn an_id_with_a_nul_is_unknown_like_any_other() {
    use base64::Engine;
    let b64 = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    let s = Setup::new().await;
    let ca = s.ok(Method::POST, "/cas", Some(json!({ "name": "internal", "domains": ["svc.internal"] }))).await["id"].as_str().unwrap().to_string();
    let send = async |path: String, kind: &str, authorization: Option<String>, body: String| {
        let mut req = Request::post(&path).header("content-type", kind);
        if let Some(a) = authorization {
            req = req.header("authorization", a);
        }
        let r = s.router.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        let status = r.status();
        (status, String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap())
    };
    for path in ["login", "login/bootstrap", "login/refresh"] {
        let proof = if path == "login/refresh" { "credential" } else { "token" };
        let ask = async |id: &str| send(format!("/v1/secrets/{path}"), "application/json", None, json!({ "identity": id, proof: "x" }).to_string()).await;
        let (known, nul) = (ask("idn_nobody").await, ask("idn_\0").await);
        assert_eq!((known.0, nul.0), (StatusCode::UNAUTHORIZED, StatusCode::UNAUTHORIZED), "{path}: {} {}", known.1, nul.1);
    }
    // ACME: an account's URL, before anything of it is checked.
    let path = format!("/v1/secrets/acme/{ca}/new-order");
    let ask = async |id: &str| {
        let head = json!({ "alg": "ES256", "kid": format!("{API}/v1/secrets/acme/{ca}/acct/{id}"), "nonce": "x", "url": format!("{API}{path}") });
        send(path.clone(), "application/jose+json", None, json!({ "protected": b64(head.to_string().as_bytes()), "payload": "", "signature": b64(&[1; 64]) }).to_string()).await
    };
    let (known, nul) = (ask("nobody").await, ask("a\0b").await);
    assert!(known.1.contains("acme:error:accountDoesNotExist"), "{}", known.1);
    assert_eq!(known, nul);
    // EST: a binding's id.
    let ask = async |id: &str| send(format!("/v1/secrets/est/{ca}/simpleenroll"), "application/pkcs10", Some(format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("{id}:x")))), String::new()).await;
    let (known, nul) = (ask("nobody").await, ask("a\0b").await);
    assert_eq!(known.0, StatusCode::UNAUTHORIZED, "{}", known.1);
    assert_eq!(known, nul);
}
