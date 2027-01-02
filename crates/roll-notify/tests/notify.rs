//! Problems from start to end in process: a place that listens on loopback and people whose mail
//! is kept in memory. Nothing outside is reached.

use async_trait::async_trait;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use roll_notify::{Alone, Config, GATEWAY_NO_ACCOUNT, GATEWAY_SIGNED_OUT, Mine, Notice, Notify, OnCall, People, Person, Sealer, Topic, api, send};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const ORG: &str = "org_acme";

/// To whom, the subject, the text and the link that stops them.
type Sent = (String, String, String, Option<String>);

#[derive(Default)]
struct Mail(Mutex<Vec<Sent>>);

#[async_trait]
impl People for Mail {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        Ok((org == "acme" || org == ORG).then(|| ORG.to_string()))
    }
    fn accounts_of(&self, user: &str) -> Result<Vec<Mine>, String> {
        let org = Mine { account: ORG.into(), org: Some("acme".into()), admin: user == "usr_ada" };
        Ok(vec![Mine { account: user.into(), org: None, admin: true }, org])
    }
    fn of(&self, account: &str) -> Result<Vec<Person>, String> {
        let person = |user: &str, admin| Person { user: user.into(), admin };
        Ok(if account == ORG { vec![person("usr_ada", true), person("usr_bob", false), person("usr_cy", false)] } else { vec![person(account, true)] })
    }
    fn mail_on(&self) -> bool {
        true
    }
    async fn mail(&self, user: &str, subject: &str, text: &str, stop: Option<&str>) -> Result<(), String> {
        self.0.lock().unwrap().push((user.into(), subject.into(), text.into(), stop.map(Into::into)));
        Ok(())
    }
}

impl Mail {
    /// Who was mailed what since the last time this was asked.
    fn took(&self) -> Vec<(String, String, String, Option<String>)> {
        let mut all = std::mem::take(&mut *self.0.lock().unwrap());
        all.sort();
        all
    }
}

#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<(HeaderMap, String)>>>);

struct Setup {
    n: Arc<Notify>,
    mail: Arc<Mail>,
    heard: Heard,
    url: String,
    _dir: tempfile::TempDir,
}

async fn setup() -> Setup {
    let heard = Heard::default();
    async fn hear(State(h): State<Heard>, headers: HeaderMap, body: String) -> StatusCode {
        h.0.lock().unwrap().push((headers, body));
        StatusCode::ACCEPTED
    }
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/in", l.local_addr().unwrap());
    let app = Router::new().route("/in", post(hear)).with_state(heard.clone());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(dir.path().join("notify.db")), "notify").unwrap();
    let keys = roll_keyring::DeploymentKeys::new("k".repeat(32).into(), None, None).unwrap();
    let mail = Arc::new(Mail::default());
    let on_call = OnCall { pagerduty_us: url.clone(), ..Default::default() };
    let cfg = Config { web_url: "https://roll.test".into(), api_url: Some("https://api.roll.test".into()), on_call, allow_private: true };
    let n = Notify::open(db, cfg, Sealer::new(&keys), mail.clone(), Arc::new(Alone)).unwrap();
    Setup { n, mail, heard, url, _dir: dir }
}

fn notice(topic: &'static Topic, key: &str) -> Notice {
    Notice {
        topic,
        key: key.into(),
        title: "A Claude account needs a new sign-in".into(),
        text: "The gateway stopped using it.".into(),
        detail: Some("The account: bob@example.com".into()),
        path: "/dashboard/agents".into(),
        people: vec!["usr_bob".into()],
        admins: topic == &GATEWAY_NO_ACCOUNT,
        wait_ms: 0,
    }
}

async fn call(n: &Arc<Notify>, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let req = axum::http::Request::builder().method(method).uri(path).body(body.map_or_else(axum::body::Body::empty, |b| b.to_string().into())).unwrap();
    let res = api::router(n.clone()).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = http_body_util::BodyExt::collect(res.into_body()).await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Nobody set anything up: whoever it's about is mailed once, hears that it's over, and an
/// address stays between them and roll.
#[tokio::test]
async fn a_problem_is_mailed_once_and_so_is_its_end() {
    let s = setup().await;
    let wrong = [notice(&GATEWAY_SIGNED_OUT, "gateway:gwa_1")];
    s.n.sync(ORG, "gateway:", &wrong).unwrap();
    s.n.pass().await;
    let mails = s.mail.took();
    assert_eq!(mails.iter().map(|m| (m.0.as_str(), m.1.as_str())).collect::<Vec<_>>(), [("usr_bob", "[roll] A Claude account needs a new sign-in")]);
    assert!(mails[0].2.contains("bob@example.com") && mails[0].2.contains("https://roll.test/dashboard/agents"), "{}", mails[0].2);

    // Whoever it's about has it on their Home, and nobody else.
    assert_eq!(s.n.waiting("usr_bob").unwrap()[0]["org"], "acme");
    assert!(s.n.waiting("usr_ada").unwrap().is_empty() && s.n.waiting("usr_cy").unwrap().is_empty());

    // The same said again is the same problem.
    s.n.sync(ORG, "gateway:", &wrong).unwrap();
    s.n.pass().await;
    assert!(s.mail.took().is_empty());

    // Another that stops everybody is the admins' too, without whose account it was.
    s.n.sync(ORG, "gateway:", &[wrong[0].clone(), notice(&GATEWAY_NO_ACCOUNT, "gateway:none:claude")]).unwrap();
    s.n.pass().await;
    let mails = s.mail.took();
    assert_eq!(mails.iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["usr_ada", "usr_bob"]);
    assert!(!mails[0].2.contains("bob@example.com"));
    assert_eq!((s.n.waiting("usr_ada").unwrap().len(), s.n.waiting("usr_bob").unwrap().len()), (1, 2));

    s.n.sync(ORG, "gateway:", &[]).unwrap();
    s.n.pass().await;
    let mails = s.mail.took();
    assert_eq!(mails.len(), 3);
    assert!(mails.iter().all(|m| m.1.starts_with("[roll] Solved: ")));

    // It comes back: that's news again.
    s.n.sync(ORG, "gateway:", &wrong).unwrap();
    s.n.pass().await;
    assert_eq!(s.mail.took().len(), 1);
}

/// What's over before anybody had to hear of it is never told.
#[tokio::test]
async fn a_short_problem_is_nobodys() {
    let s = setup().await;
    s.n.sync(ORG, "gateway:", &[Notice { wait_ms: 60_000, ..notice(&GATEWAY_NO_ACCOUNT, "gateway:none:claude") }]).unwrap();
    s.n.pass().await;
    s.n.sync(ORG, "gateway:", &[]).unwrap();
    s.n.pass().await;
    assert!(s.mail.took().is_empty());
}

/// Each place hears what was picked for it, a webhook signed and an on-call service as one
/// incident that opens and closes. Neither's address nor key is ever read back.
#[tokio::test]
async fn places_hear_what_was_picked_for_them() {
    let s = setup().await;
    let base = "/v1/orgs/acme/notifications";
    let (st, hook) = call(&s.n, "POST", &format!("{base}/places"), Some(json!({ "kind": "webhook", "url": format!("{}?token=hush", s.url), "follows": "all" }))).await;
    assert_eq!(st, StatusCode::CREATED, "{hook}");
    let (st, pager) = call(&s.n, "POST", &format!("{base}/places"), Some(json!({ "kind": "pagerduty", "key": "pdkey", "follows": ["gateway.no_account"] }))).await;
    assert_eq!(st, StatusCode::CREATED, "{pager}");
    let (_, v) = call(&s.n, "GET", base, None).await;
    assert_eq!(v["places"].as_array().unwrap().iter().map(|p| p["kind"].as_str().unwrap()).collect::<std::collections::HashSet<_>>(), ["email", "webhook", "pagerduty"].into());
    assert_eq!(v["places"][0]["kind"], "email");
    assert!(!v.to_string().contains("hush") && !v.to_string().contains("pdkey") && !v.to_string().contains("whsec_"), "{v}");

    s.n.sync(ORG, "gateway:", &[notice(&GATEWAY_SIGNED_OUT, "gateway:gwa_1")]).unwrap();
    s.n.pass().await;
    let got = std::mem::take(&mut *s.heard.0.lock().unwrap());
    assert_eq!(got.len(), 1, "PagerDuty isn't woken by a sign-in");
    let (h, body) = &got[0];
    assert_eq!(h["x-roll-signature-256"], send::signature(hook["secret"].as_str().unwrap(), h["x-roll-timestamp"].to_str().unwrap(), body.as_bytes()));
    assert!(body.contains("\"state\":\"open\"") && !body.contains("bob@example.com"), "{body}");

    s.n.sync(ORG, "gateway:", &[notice(&GATEWAY_NO_ACCOUNT, "gateway:none:claude")]).unwrap();
    s.n.pass().await;
    s.n.sync(ORG, "gateway:", &[]).unwrap();
    s.n.pass().await;
    let got: Vec<Value> = s.heard.0.lock().unwrap().iter().filter_map(|(_, b)| serde_json::from_str::<Value>(b).ok()).filter(|b| b["routing_key"] == "pdkey").collect();
    assert_eq!(got.iter().map(|b| b["event_action"].as_str().unwrap()).collect::<Vec<_>>(), ["trigger", "resolve"]);
    assert_eq!(got[0]["dedup_key"], got[1]["dedup_key"]);

    // What each was sent is kept, another account's place isn't there, and a removed email stays so.
    let (_, log) = call(&s.n, "GET", &format!("{base}/places/{}/deliveries", pager["id"].as_str().unwrap()), None).await;
    assert!(log.as_array().unwrap().iter().all(|d| d["status"] == "delivered") && log.as_array().unwrap().len() == 2, "{log}");
    assert!(s.n.deliveries("usr_ada", pager["id"].as_str().unwrap()).is_err());
    let email = v["places"][0]["id"].as_str().unwrap();
    assert_eq!(call(&s.n, "DELETE", &format!("{base}/places/{email}"), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(call(&s.n, "GET", base, None).await.1["places"].as_array().unwrap().len(), 2);
}

/// A place that doesn't answer is tried again later, and what it said is in its log.
#[tokio::test]
async fn a_place_that_fails_is_tried_again() {
    let s = setup().await;
    let (_, p) = call(&s.n, "POST", "/v1/orgs/acme/notifications/places", Some(json!({ "kind": "slack", "name": " #ops ", "url": "http://127.0.0.1:1/x" }))).await;
    s.n.sync(ORG, "gateway:", &[notice(&GATEWAY_SIGNED_OUT, "gateway:gwa_1")]).unwrap();
    s.n.pass().await;
    let d = s.n.deliveries(ORG, p["id"].as_str().unwrap()).unwrap();
    assert_eq!((d[0].status.as_str(), d[0].attempts), ("pending", 1));
    assert!(d[0].error.is_some());
}

/// The link in a mail stops that person's email and nobody else's; opening it does nothing, and
/// one roll didn't sign is refused.
#[tokio::test]
async fn one_click_stops_ones_own_email() {
    let s = setup().await;
    s.n.sync(ORG, "gateway:", &[notice(&GATEWAY_NO_ACCOUNT, "gateway:none:claude")]).unwrap();
    s.n.pass().await;
    let link = s.mail.took().into_iter().find(|m| m.0 == "usr_bob").unwrap().3.unwrap();
    let path = link.strip_prefix("https://api.roll.test").unwrap();
    assert_eq!(call(&s.n, "GET", path, None).await.0, StatusCode::OK);
    assert_eq!(call(&s.n, "POST", &path.replace("usr_bob", "usr_ada"), None).await.0, StatusCode::BAD_REQUEST);
    s.n.sync(ORG, "gateway:", &[]).unwrap();
    s.n.pass().await;
    assert_eq!(s.mail.took().len(), 2, "neither opening the link nor a forged one stopped anybody's");
    assert_eq!(call(&s.n, "POST", path, None).await.0, StatusCode::OK);
    s.n.sync(ORG, "gateway:", &[notice(&GATEWAY_NO_ACCOUNT, "gateway:none:claude")]).unwrap();
    s.n.pass().await;
    assert_eq!(s.mail.took().iter().map(|m| m.0.as_str()).collect::<Vec<_>>(), ["usr_ada"]);
}
