//! SCEP (RFC 8894) on a project's CA (docs/secrets.md, "SCEP"), driven by a SCEP client written
//! here from the RFC with roll_crypto's primitives (not roll's own CMS code): it builds PKCSReq and
//! RenewalReq messages (one in BER with indefinite lengths and a chunked envelope, as Windows writes
//! them), sends them to the router, and checks every CertRep's signature, nonce and envelope. A
//! challenge webhook is a fake behind roll_secrets::Deliver. Every key, challenge and name here is
//! made up. On SQLite by default; `ROLL_CODE_TEST_DATABASE=postgres://…` runs it on Postgres.

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use roll_crypto::sha2::{Digest, Sha256};
use roll_secrets::{Keyring, Options, Secrets};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;
use x509_parser::prelude::*;

mod common;
use common::{fresh_secrets_db, scratch};

const API: &str = "https://roll.example";
const HOOK: &str = "https://hooks.example/scep-check";

// ── a SCEP client ──

const DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x01];
const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x02];
const ENVELOPED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x07, 0x03];
const CONTENT_TYPE: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x03];
const MESSAGE_DIGEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x04];
const CHALLENGE_PASSWORD: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x07];
const EXTENSION_REQUEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e];
const RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
const SHA256_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const AES128_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x02];
const AES256_CBC: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01, 0x2a];
const SAN: &[u8] = &[0x55, 0x1d, 0x11];
/// 2.16.840.1.113733.1.9.<n>: messageType 2, pkiStatus 3, failInfo 4, senderNonce 5,
/// recipientNonce 6, transactionID 7.
fn scep_attr(n: u8) -> Vec<u8> {
    vec![0x60, 0x86, 0x48, 0x01, 0x86, 0xf8, 0x45, 0x01, 0x09, n]
}
const FAIL_INFO_TEXT: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x18, 0x01];

fn tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let n = content.len();
    let mut out = vec![tag];
    if n < 0x80 {
        out.push(n as u8);
    } else if n < 0x100 {
        out.extend([0x81, n as u8]);
    } else {
        out.extend([0x82, (n >> 8) as u8, n as u8]);
    }
    out.extend_from_slice(content);
    out
}

/// BER with an indefinite length.
fn indefinite(tag: u8, content: &[u8]) -> Vec<u8> {
    [&[tag, 0x80][..], content, &[0, 0]].concat()
}

fn seq(parts: &[&[u8]]) -> Vec<u8> {
    tlv(0x30, &parts.concat())
}

fn alg(oid: &[u8]) -> Vec<u8> {
    seq(&[&tlv(0x06, oid), &[0x05, 0x00]])
}

fn attr(oid: &[u8], value: Vec<u8>) -> Vec<u8> {
    seq(&[&tlv(0x06, oid), &tlv(0x31, &value)])
}

/// One DER element: tag, content, the rest.
fn read(b: &[u8]) -> (u8, &[u8], &[u8]) {
    let (tag, first) = (b[0], b[1] as usize);
    let (len, at) = if first < 0x80 { (first, 2) } else { (b[2..2 + (first & 0x7f)].iter().fold(0usize, |n, x| n << 8 | *x as usize), 2 + (first & 0x7f)) };
    (tag, &b[at..at + len], &b[at + len..])
}

fn items(mut b: &[u8]) -> Vec<(u8, &[u8], &[u8])> {
    let mut out = vec![];
    while !b.is_empty() {
        let (t, c, rest) = read(b);
        out.push((t, c, &b[..b.len() - rest.len()]));
        b = rest;
    }
    out
}

fn sign(pkcs8: &[u8], msg: &[u8]) -> Vec<u8> {
    use roll_crypto::ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
    let pair = RsaKeyPair::from_pkcs8(pkcs8).unwrap();
    let mut sig = vec![0u8; roll_crypto::ring::rsa_modulus_len(&pair)];
    pair.sign(&RSA_PKCS1_SHA256, &roll_crypto::ring::rand::SystemRandom::new(), msg, &mut sig).unwrap();
    sig
}

/// A device: its RSA key (PKCS#8 DER) and that key as rcgen holds it.
struct Device {
    pkcs8: Vec<u8>,
    key: rcgen::KeyPair,
}

impl Device {
    fn new() -> Device {
        let pkcs8 = roll_crypto::rsa::generate_pkcs8(2048).unwrap().to_vec();
        let key = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(&rustls_pki_types::PrivatePkcs8KeyDer::from(pkcs8.as_slice()), &rcgen::PKCS_RSA_SHA256).unwrap();
        Device { pkcs8, key }
    }

    /// The self-signed certificate a device signs its first request with.
    fn self_signed(&self) -> Vec<u8> {
        let mut p = rcgen::CertificateParams::new(vec![]).unwrap();
        p.distinguished_name.push(rcgen::DnType::CommonName, "fake-device-transient");
        p.self_signed(&self.key).unwrap().der().to_vec()
    }

    /// A PKCS#10 CSR for `names`, with `challenge` as its challengePassword, signed with SHA-256.
    fn csr(&self, names: &[&str], challenge: Option<&str>) -> Vec<u8> {
        let subject = seq(&[&tlv(0x31, &seq(&[&tlv(0x06, &[0x55, 0x04, 0x03]), &tlv(0x0c, names[0].as_bytes())]))]);
        let general: Vec<u8> = names.iter().flat_map(|n| tlv(0x82, n.as_bytes())).collect();
        let ext = seq(&[&tlv(0x06, SAN), &tlv(0x04, &tlv(0x30, &general))]);
        let mut attrs = vec![attr(EXTENSION_REQUEST, seq(&[&ext]))];
        if let Some(c) = challenge {
            attrs.push(attr(CHALLENGE_PASSWORD, tlv(0x13, c.as_bytes())));
        }
        let info = seq(&[&[0x02, 0x01, 0x00], &subject, rcgen::PublicKeyData::subject_public_key_info(&self.key).as_slice(), &tlv(0xa0, &attrs.concat())]);
        seq(&[&info, &alg(SHA256_RSA), &tlv(0x03, &[&[0u8][..], &sign(&self.pkcs8, &info)].concat())])
    }
}

fn issuer_and_serial(cert: &[u8]) -> Vec<u8> {
    let (_, x) = parse_x509_certificate(cert).unwrap();
    seq(&[x.tbs_certificate.issuer.as_raw(), &tlv(0x02, x.raw_serial())])
}

/// A pkiMessage: `csr` encrypted to `ra` (AES-128 or AES-256 for `aes_len` 16 or 32), signed by
/// `signer` (a certificate, DER) with `key`. `ber`: indefinite lengths and a chunked envelope.
struct Message<'a> {
    message_type: &'a str,
    csr: Vec<u8>,
    ra: &'a [u8],
    signer: &'a [u8],
    key: &'a [u8],
    aes_len: usize,
    ber: bool,
}

const TRANSACTION: &str = "fake-transaction-0001";
const NONCE: [u8; 16] = *b"fake-nonce-00001";

impl Message<'_> {
    fn encode(&self) -> Vec<u8> {
        let (_, ra) = parse_x509_certificate(self.ra).unwrap();
        let cek: Vec<u8> = (0..self.aes_len).map(|i| i as u8 ^ 0x5a).collect();
        let wrapped = roll_crypto::envelope::wrap_key(ra.public_key().raw, &cek).unwrap();
        let (iv, ct) = roll_crypto::envelope::aes_cbc_encrypt(&cek, &self.csr).unwrap();
        let recipient = seq(&[&[0x02, 0x01, 0x00], &issuer_and_serial(self.ra), &alg(RSA), &tlv(0x04, &wrapped)]);
        let cbc = if self.aes_len == 16 { AES128_CBC } else { AES256_CBC };
        let encrypted = if self.ber { indefinite(0xa0, &ct.chunks(100).flat_map(|c| tlv(0x04, c)).collect::<Vec<_>>()) } else { tlv(0x80, &ct) };
        let eci = seq(&[&tlv(0x06, DATA), &seq(&[&tlv(0x06, cbc), &tlv(0x04, &iv)]), &encrypted]);
        let env = seq(&[&tlv(0x06, ENVELOPED_DATA), &tlv(0xa0, &seq(&[&[0x02, 0x01, 0x00], &tlv(0x31, &recipient), &eci]))]);
        let mut attrs = [
            attr(CONTENT_TYPE, tlv(0x06, DATA)),
            attr(MESSAGE_DIGEST, tlv(0x04, &Sha256::digest(&env))),
            attr(&scep_attr(2), tlv(0x13, self.message_type.as_bytes())),
            attr(&scep_attr(7), tlv(0x13, TRANSACTION.as_bytes())),
            attr(&scep_attr(5), tlv(0x04, &NONCE)),
        ];
        attrs.sort();
        let attrs = attrs.concat();
        let signature = sign(self.key, &tlv(0x31, &attrs));
        let signer_info = seq(&[&[0x02, 0x01, 0x01], &issuer_and_serial(self.signer), &alg(SHA256), &tlv(0xa0, &attrs), &alg(RSA), &tlv(0x04, &signature)]);
        let content = if self.ber { indefinite(0x24, &env.chunks(200).flat_map(|c| tlv(0x04, c)).collect::<Vec<_>>()) } else { tlv(0x04, &env) };
        let body = [&[0x02, 0x01, 0x01][..], &tlv(0x31, &alg(SHA256)), &seq(&[&tlv(0x06, DATA), &tlv(0xa0, &content)]), &tlv(0xa0, self.signer), &tlv(0x31, &signer_info)].concat();
        if self.ber { indefinite(0x30, &[tlv(0x06, SIGNED_DATA), indefinite(0xa0, &indefinite(0x30, &body))].concat()) } else { seq(&[&tlv(0x06, SIGNED_DATA), &tlv(0xa0, &tlv(0x30, &body))]) }
    }
}

/// What a CertRep said: the certificate (SUCCESS), or failInfo and failInfoText (FAILURE).
#[derive(Debug)]
enum Answer {
    Success(Vec<u8>),
    Failure(String, String),
}

/// A CertRep checked as a client would: signed by `ra` over its attributes, echoing the
/// transaction and nonce, its digest the content's; a SUCCESS's envelope opened with `device`.
fn answer(der: &[u8], ra: &[u8], device: &Device) -> Answer {
    let (_, info, _) = read(der);
    let parts = items(info);
    assert_eq!(parts[0].1, SIGNED_DATA);
    let signed = items(read(parts[1].1).1);
    let (_, encap, _) = read(signed[2].2);
    let encap = items(encap);
    let content = read(encap[1].1).1;
    assert_eq!(signed[3].0, 0xa0, "the RA's certificate comes with it");
    let si = items(read(items(signed[4].1)[0].2).1);
    assert_eq!(si[1].2, issuer_and_serial(ra).as_slice(), "signed by the RA");
    let attrs = si[3].1;
    let (_, x) = parse_x509_certificate(ra).unwrap();
    roll_crypto::ring::signature::UnparsedPublicKey::new(&roll_crypto::ring::signature::RSA_PKCS1_2048_8192_SHA256, x.public_key().subject_public_key.data.as_ref())
        .verify(&tlv(0x31, attrs), si[5].1)
        .expect("the CertRep's signature verifies with the RA's certificate");
    let attr = |oid: &[u8]| items(attrs).into_iter().find_map(|(_, a, _)| {
        let a = items(a);
        (a[0].1 == oid).then(|| read(a[1].1).1.to_vec())
    });
    assert_eq!(attr(MESSAGE_DIGEST).unwrap(), Sha256::digest(content).to_vec());
    assert_eq!(attr(&scep_attr(2)).unwrap(), b"3", "a CertRep");
    assert_eq!(attr(&scep_attr(7)).unwrap(), TRANSACTION.as_bytes());
    assert_eq!(attr(&scep_attr(6)).unwrap(), NONCE, "recipientNonce is our senderNonce");
    match attr(&scep_attr(3)).unwrap().as_slice() {
        b"0" => {
            let env = items(read(items(read(content).1)[1].1).1);
            let recipient = items(items(env[1].1)[0].1);
            let eci = items(env[2].1);
            let cea = items(eci[1].1);
            let len = if cea[0].1 == AES128_CBC { 16 } else { 32 };
            let key = roll_crypto::envelope::unwrap_key(&device.pkcs8, recipient[3].1, len).unwrap();
            let plain = roll_crypto::envelope::aes_cbc_decrypt(&key, cea[1].1.try_into().unwrap(), eci[2].1).expect("the answer opens with the device's key");
            let signed = items(read(items(read(&plain).1)[1].1).1);
            let certs = signed.iter().find(|c| c.0 == 0xa0).unwrap().1;
            Answer::Success(items(certs)[0].2.to_vec())
        }
        b"2" => Answer::Failure(String::from_utf8(attr(&scep_attr(4)).unwrap()).unwrap(), String::from_utf8(attr(FAIL_INFO_TEXT).unwrap_or_default()).unwrap()),
        s => panic!("pkiStatus {s:?}"),
    }
}

// ── the server ──

/// A webhook request: its headers and JSON body.
type Sent = (Vec<(String, String)>, Value);

/// A challenge webhook at [`HOOK`]: what it was sent, and whether it allows.
#[derive(Default)]
struct Hook {
    sent: Mutex<Vec<Sent>>,
    /// `allow`, `deny` (403) or `other` (200, but for another request's id).
    mode: Mutex<String>,
}

impl roll_secrets::Deliver for Hook {
    fn check(&self, url: &str) -> roll_secrets::Result<()> {
        if url.starts_with("https://") { Ok(()) } else { Err(roll_secrets::Error::BadRequest("a webhook is a public https:// URL".into())) }
    }
    fn post(&self, _: &str, _: &str, _: &roll_secrets::Value, _: &Value) -> roll_secrets::Result<()> {
        Ok(())
    }
    fn request(&self, method: &str, url: &str, headers: &[(&str, &roll_secrets::Value)], body: Option<(&str, &roll_secrets::Value)>, _: usize) -> roll_secrets::Result<(u16, zeroize::Zeroizing<Vec<u8>>)> {
        assert_eq!((method, url), ("POST", HOOK));
        let sent: Value = serde_json::from_str(body.unwrap().1.expose()).unwrap();
        self.sent.lock().unwrap().push((headers.iter().map(|(k, v)| (k.to_string(), v.expose().to_string())).collect(), sent.clone()));
        let (status, answer) = match self.mode.lock().unwrap().as_str() {
            "allow" => (200, json!({ "allow": true, "id": sent["id"] })),
            "other" => (200, json!({ "allow": true, "id": "scepq_someone_else" })),
            _ => (403, json!({ "allow": false })),
        };
        Ok((status, answer.to_string().into_bytes().into()))
    }
}

struct Setup {
    router: Router,
    hook: Arc<Hook>,
    project: String,
    _dir: tempfile::TempDir,
}

impl Setup {
    async fn new() -> Setup {
        let dir = scratch();
        let ws_db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("workspace.db")), "workspace").unwrap();
        let ws = Arc::new(roll_workspace::Workspace::new(ws_db).unwrap());
        fresh_secrets_db(&dir.path().join("secrets.db"));
        let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("secrets.db")), "secrets").unwrap();
        let hook = Arc::new(Hook::default());
        let opts = Options { keyring: Ok(Keyring::new(&"k".repeat(32), None).unwrap()), key_source: roll_secrets::KeySource::Env, links: Default::default(), syncs: Default::default(), open: true, trust_forwarded_for: false, web_url: None, deliver: Some(hook.clone()), grants: None, people: None, kms: None, sts: None, outside: None, directory: None, github: None, gateways: None, clouds: None, workloads: None };
        let secrets = Arc::new(Secrets::new(db, ws.clone(), opts).unwrap());
        secrets.set_public_api(API.into());
        let router = roll_workspace::router(ws).merge(roll_secrets::router(secrets));
        let mut s = Setup { router, hook, project: String::new(), _dir: dir };
        s.project = s.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": "fleet" }))).await.1["id"].as_str().unwrap().to_string();
        s
    }

    /// The operator, on the project's routes (`/cas…`) or any other (`/v1/…`).
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        let path = if path.starts_with("/v1/") { path.to_string() } else { format!("/v1/secrets/projects/{}{path}", self.project) };
        let req = Request::builder().method(method).uri(path).header("content-type", "application/json").body(body.map_or(Body::empty(), |b| Body::from(b.to_string()))).unwrap();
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

    /// A SCEP request as a client sends it: its status, content type and body.
    async fn scep(&self, method: Method, path_and_query: &str, body: Option<Vec<u8>>) -> (StatusCode, String, Vec<u8>) {
        let req = Request::builder().method(method).uri(path_and_query).header("content-type", "application/x-pki-message").body(body.map_or(Body::empty(), Body::from)).unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let (status, ct) = (resp.status(), resp.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default());
        (status, ct, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    /// GetCACert: the RA's certificate first, then the CA's.
    async fn ca_cert(&self, url: &str) -> Vec<Vec<u8>> {
        let (s, ct, body) = self.scep(Method::GET, &format!("{url}?operation=GetCACert"), None).await;
        assert_eq!((s, ct.as_str()), (StatusCode::OK, "application/x-x509-ca-ra-cert"));
        let signed = items(read(items(read(&body).1)[1].1).1);
        let certs = signed.iter().find(|c| c.0 == 0xa0).unwrap().1;
        items(certs).into_iter().map(|c| c.2.to_vec()).collect()
    }

    /// One PKIOperation, POSTed, its CertRep checked.
    async fn operation(&self, url: &str, m: &Message<'_>, device: &Device) -> Answer {
        let (s, ct, body) = self.scep(Method::POST, &format!("{url}?operation=PKIOperation"), Some(m.encode())).await;
        assert_eq!((s, ct.as_str()), (StatusCode::OK, "application/x-pki-message"), "{}", String::from_utf8_lossy(&body));
        answer(&body, m.ra, device)
    }
}

fn names_of(cert: &[u8]) -> Vec<String> {
    let (_, c) = parse_x509_certificate(cert).unwrap();
    c.subject_alternative_name().unwrap().unwrap().value.general_names.iter().map(|n| match n {
        GeneralName::DNSName(d) => d.to_string(),
        n => panic!("{n:?}"),
    }).collect()
}

fn failed(a: &Answer, info: &str, text: &str) {
    match a {
        Answer::Failure(i, t) if i == info && t.contains(text) => {}
        a => panic!("expected failInfo {info} with {text:?}: {a:?}"),
    }
}

#[tokio::test]
async fn a_device_enrols_and_renews_over_scep_only_with_a_live_challenge() {
    let s = Setup::new().await;
    let ca = s.ok(Method::POST, "/cas", Some(json!({ "name": "fleet", "domains": ["dev.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    let ca_der = parse_x509_pem(ca["certificate"].as_str().unwrap().as_bytes()).unwrap().1.contents;
    let settings = s.ok(Method::GET, &format!("/cas/{id}/scep"), None).await;
    let url = format!("/v1/secrets/scep/{id}");
    assert_eq!(settings["url"], format!("{API}{url}"));

    // GetCACaps says only what roll does; GetCACert: the RA's certificate, issued by the CA for
    // key encipherment, then the CA's.
    let (status, _, caps) = s.scep(Method::GET, &format!("{url}?operation=GetCACaps"), None).await;
    assert_eq!((status, String::from_utf8(caps).unwrap()), (StatusCode::OK, "POSTPKIOperation\nSHA-256\nSHA-512\nAES\nRenewal\nSCEPStandard\n".to_string()));
    let chain = s.ca_cert(&url).await;
    assert_eq!((chain.len(), &chain[1]), (2, &ca_der));
    let ra = chain[0].clone();
    let (_, ra_cert) = parse_x509_certificate(&ra).unwrap();
    ra_cert.verify_signature(Some(parse_x509_certificate(&ca_der).unwrap().1.public_key())).expect("the RA's certificate is the CA's");
    assert!(ra_cert.key_usage().unwrap().unwrap().value.key_encipherment());
    assert_eq!(s.ok(Method::GET, &format!("/cas/{id}/scep"), None).await["ra"]["serial"], ra_cert.raw_serial().iter().map(|b| format!("{b:02x}")).collect::<String>());

    // A one-time binding for the laptops.
    let made = s.ok(Method::POST, &format!("/cas/{id}/scep/bindings"), Some(json!({ "label": "laptops", "names": ["laptops.dev.internal"] }))).await;
    let challenge = made["challenge"].as_str().unwrap().to_string();
    assert_eq!((made["max_uses"].as_i64(), made["url"].as_str()), (Some(1), Some(&*format!("{API}{url}"))));
    let device = Device::new();
    let first = device.self_signed();
    let enrol = |csr: Vec<u8>, ber: bool| Message { message_type: "19", csr, ra: &ra, signer: &first, key: &device.pkcs8, aes_len: if ber { 32 } else { 16 }, ber };

    // A wrong challenge, over GET too: FAILURE, nothing issued.
    let wrong = enrol(device.csr(&["l1.laptops.dev.internal"], Some("fake-wrong-challenge")), false);
    failed(&s.operation(&url, &wrong, &device).await, "2", "isn't one of this CA's SCEP bindings");
    let message = { use base64::Engine; base64::engine::general_purpose::STANDARD.encode(wrong.encode()) };
    let (status, _, body) = s.scep(Method::GET, &format!("{url}?operation=PKIOperation&message={}", message.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D")), None).await;
    assert_eq!(status, StatusCode::OK);
    failed(&answer(&body, &ra, &device), "2", "isn't one of this CA's SCEP bindings");
    // A name outside the binding's takes no use.
    failed(&s.operation(&url, &enrol(device.csr(&["printer.dev.internal"], Some(&challenge)), false), &device).await, "2", "laptops.dev.internal");

    // Enrolled (BER with indefinite lengths, AES-256): the device's key, its name, from the CA.
    let issued = match s.operation(&url, &enrol(device.csr(&["l1.laptops.dev.internal"], Some(&challenge)), true), &device).await {
        Answer::Success(c) => c,
        a => panic!("{a:?}"),
    };
    let (_, leaf) = parse_x509_certificate(&issued).unwrap();
    leaf.verify_signature(Some(parse_x509_certificate(&ca_der).unwrap().1.public_key())).expect("signed by the project's CA");
    assert_eq!(leaf.public_key().raw, rcgen::PublicKeyData::subject_public_key_info(&device.key).as_slice(), "the device's own key");
    assert_eq!(names_of(&issued), ["l1.laptops.dev.internal"]);
    // A one-time binding is spent.
    failed(&s.operation(&url, &enrol(device.csr(&["l2.laptops.dev.internal"], Some(&challenge)), false), &device).await, "2", "all 1 of its enrolments");

    // A renewal, signed by the certificate it renews with its key, onto a new key: once.
    let renewed_key = Device::new();
    let renew = |csr: Vec<u8>, signer: &[u8], key: &[u8]| Message { message_type: "17", csr, ra: &ra, signer, key, aes_len: 16, ber: false }.encode();
    let body = renew(renewed_key.csr(&["l1.laptops.dev.internal"], None), &issued, &device.pkcs8);
    let (_, _, rep) = s.scep(Method::POST, &format!("{url}?operation=PKIOperation"), Some(body)).await;
    let renewed = match answer(&rep, &ra, &device) {
        Answer::Success(c) => c,
        a => panic!("{a:?}"),
    };
    assert_eq!(parse_x509_certificate(&renewed).unwrap().1.public_key().raw, rcgen::PublicKeyData::subject_public_key_info(&renewed_key.key).as_slice());
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    let scep: Vec<&Value> = listed.as_array().unwrap().iter().filter(|c| c["source"] == "scep").collect();
    assert_eq!((scep.len(), scep.iter().filter(|c| c["reason"] == "superseded").count()), (2, 1), "{listed}");
    let (_, _, rep) = s.scep(Method::POST, &format!("{url}?operation=PKIOperation"), Some(renew(renewed_key.csr(&["l1.laptops.dev.internal"], None), &issued, &device.pkcs8))).await;
    failed(&answer(&rep, &ra, &device), "4", "renewed before");
    let audit = s.ok(Method::GET, "/audit?action=ca.scep.enroll", None).await.to_string() + &s.ok(Method::GET, "/audit?action=ca.scep.renew", None).await.to_string();
    assert!(audit.contains("l1.laptops.dev.internal") && audit.contains("superseded") && !audit.contains(&challenge), "{audit}");

    // A rekeyed CA makes a new RA; a request still encrypted to the old one opens.
    s.ok(Method::POST, &format!("/cas/{id}/renew"), Some(json!({ "rekey": true }))).await;
    let chain = s.ca_cert(&url).await;
    assert_ne!(chain[0], ra, "a new RA for the new key");
    let more = s.ok(Method::POST, &format!("/cas/{id}/scep/bindings"), Some(json!({ "reusable": true }))).await;
    let other = Device::new();
    let other_first = other.self_signed();
    let to_old = Message { message_type: "19", csr: other.csr(&["edge.dev.internal"], more["challenge"].as_str()), ra: &ra, signer: &other_first, key: &other.pkcs8, aes_len: 16, ber: false };
    assert!(matches!(s.operation(&url, &to_old, &other).await, Answer::Success(_)));

    // A PKCSReq with no challenge, signed by the current certificate (sscep's renewal) renews it
    // as a RenewalReq does.
    let as_pkcsreq = Message { message_type: "19", csr: renewed_key.csr(&["l1.laptops.dev.internal"], None), ra: &ra, signer: &renewed, key: &renewed_key.pkcs8, aes_len: 16, ber: false };
    let third = match s.operation(&url, &as_pkcsreq, &renewed_key).await {
        Answer::Success(c) => c,
        a => panic!("{a:?}"),
    };

    // Revoked: its renewals stop too.
    assert_eq!(s.call(Method::DELETE, &format!("/cas/{id}/scep/bindings/{}", made["id"].as_str().unwrap()), None).await.0, StatusCode::NO_CONTENT);
    let (_, _, rep) = s.scep(Method::POST, &format!("{url}?operation=PKIOperation"), Some(renew(renewed_key.csr(&["l1.laptops.dev.internal"], None), &third, &renewed_key.pkcs8))).await;
    failed(&answer(&rep, &ra, &device), "2", "revoked");
}

#[tokio::test]
async fn a_webhook_binding_enrols_only_when_its_webhook_allows_that_request() {
    use roll_crypto::hmac::Mac as _;
    let s = Setup::new().await;
    let ca = s.ok(Method::POST, "/cas", Some(json!({ "name": "mdm", "domains": ["mdm.internal"] }))).await;
    let id = ca["id"].as_str().unwrap().to_string();
    let (status, e) = s.call(Method::POST, &format!("/cas/{id}/scep/bindings"), Some(json!({ "webhook": HOOK }))).await;
    assert!(status == StatusCode::BAD_REQUEST && e.to_string().contains("reusable"), "a fleet's cap is said: {status} {e}");
    let made = s.ok(Method::POST, &format!("/cas/{id}/scep/bindings"), Some(json!({ "webhook": HOOK, "reusable": true }))).await;
    let (binding, secret) = (made["id"].as_str().unwrap().to_string(), made["webhook_secret"].as_str().unwrap().to_string());
    assert!(made["challenge"].is_null() && made["webhook"] == "hooks.example");
    let url = format!("/v1/secrets/scep/{id}/{binding}");
    assert_eq!(made["url"], format!("{API}{url}"));
    let ra = s.ca_cert(&url).await.remove(0);
    let device = Device::new();
    let first = device.self_signed();
    let enrol = |name: &str| Message { message_type: "19", csr: device.csr(&[name], Some("fake-intune-challenge-blob")), ra: &ra, signer: &first, key: &device.pkcs8, aes_len: 16, ber: false };

    // Allowed: the webhook got the challenge and the CSR, signed with the binding's secret.
    *s.hook.mode.lock().unwrap() = "allow".into();
    assert!(matches!(s.operation(&url, &enrol("phone-1.mdm.internal"), &device).await, Answer::Success(_)));
    let (headers, sent) = s.hook.sent.lock().unwrap().last().cloned().unwrap();
    assert_eq!((sent["challenge"].as_str(), sent["binding"].as_str(), sent["names"].clone()), (Some("fake-intune-challenge-blob"), Some(binding.as_str()), json!(["phone-1.mdm.internal"])));
    let header = |k: &str| headers.iter().find(|(h, _)| h == k).unwrap().1.clone();
    let mut mac = roll_crypto::hmac::Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("{}.{}", header("x-roll-timestamp"), serde_json::to_string(&sent).unwrap()).as_bytes());
    let expected: String = mac.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(header("x-roll-signature-256"), format!("sha256={expected}"));

    // Refused (403), or allowed for another request's id: FAILURE, nothing issued.
    *s.hook.mode.lock().unwrap() = "deny".into();
    failed(&s.operation(&url, &enrol("phone-2.mdm.internal"), &device).await, "2", "didn't allow");
    *s.hook.mode.lock().unwrap() = "other".into();
    failed(&s.operation(&url, &enrol("phone-2.mdm.internal"), &device).await, "2", "didn't allow");
    // At the CA's URL a webhook binding isn't found by a challenge.
    *s.hook.mode.lock().unwrap() = "allow".into();
    failed(&s.operation(&format!("/v1/secrets/scep/{id}"), &enrol("phone-2.mdm.internal"), &device).await, "2", "isn't one of this CA's SCEP bindings");
    let listed = s.ok(Method::GET, &format!("/cas/{id}/certificates"), None).await;
    assert_eq!(listed.as_array().unwrap().iter().filter(|c| c["source"] == "scep").count(), 1, "{listed}");
}
