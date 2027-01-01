//! roll billing's flows in process: a fake Stripe (in memory) and a fake machines server (HTTP on
//! loopback, driven through the real client). No test reaches an outside service.

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Path, Query, State};
use axum::routing::{get, post, put};
use roll_billing::machines::{self, Interval, MachinesConfig};
use roll_billing::money::{NANOS_PER_USD, usd};
use roll_billing::stripe::{self, Charge, Charged, Checkout, Stripe, StripeError};
use roll_billing::{
    Alone, Billing, Config, DAY_MS, Directory, Internal, StripeSetup, period_start_ms,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const WEBHOOK_SECRET: &str = "whsec_test_billing";
const KEY: &str = "mk_test_billing";

#[derive(Default)]
struct FakeStripe {
    calls: Mutex<Vec<String>>,
    charges: Mutex<Vec<Charge>>,
    /// Cards are refused.
    refused: Mutex<bool>,
    /// Stripe can't be reached.
    down: Mutex<bool>,
    checkouts: Mutex<Vec<Checkout>>,
    n: Mutex<u64>,
}

impl FakeStripe {
    fn next(&self) -> u64 {
        let mut n = self.n.lock().unwrap();
        *n += 1;
        *n
    }
}

#[async_trait]
impl Stripe for FakeStripe {
    async fn create_customer(&self, account: &str, _key: &str) -> Result<String, StripeError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("customer {account}"));
        Ok(format!("cus_{}", self.next()))
    }
    async fn checkout(&self, c: &Checkout) -> Result<String, StripeError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("checkout {} {} {}", c.customer, c.price, c.account));
        self.checkouts.lock().unwrap().push(c.clone());
        Ok(format!("https://checkout.stripe.test/c/{}", self.next()))
    }
    async fn portal(&self, customer: &str, return_url: &str) -> Result<String, StripeError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("portal {customer} {return_url}"));
        Ok(format!("https://billing.stripe.test/p/{}", self.next()))
    }
    async fn charge(&self, c: &Charge) -> Result<Charged, StripeError> {
        if *self.down.lock().unwrap() {
            return Err(StripeError("Stripe is unreachable".into()));
        }
        self.charges.lock().unwrap().push(c.clone());
        Ok(Charged { invoice: format!("in_use_{}", self.next()), paid: !*self.refused.lock().unwrap() })
    }
    async fn customer_of(&self, charge: &str) -> Result<Option<String>, StripeError> {
        Ok((charge == "ch_1").then(|| "cus_9".into()))
    }
}

/// What the fake machines server saw and holds.
#[derive(Default)]
struct Machines {
    quotas: HashMap<String, Value>,
    suspended: HashMap<String, bool>,
    calls: Vec<String>,
    intervals: Vec<Interval>,
}

type M = Arc<Mutex<Machines>>;

fn authorized(h: &axum::http::HeaderMap) -> bool {
    h.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {KEY}"))
}

async fn fake_machines() -> (String, M) {
    let state: M = Arc::default();
    let r =
        Router::new()
            .route(
                "/v1/accounts/{a}/quotas",
                put(
                    |State(m): State<M>,
                     h: axum::http::HeaderMap,
                     Path(a): Path<String>,
                     axum::Json(q): axum::Json<Value>| async move {
                        assert!(authorized(&h));
                        let mut m = m.lock().unwrap();
                        m.calls.push(format!("quotas {a}"));
                        m.quotas.insert(a.clone(), q.clone());
                        axum::Json(json!({ "account": a, "quotas": q }))
                    },
                ),
            )
            .route(
                "/v1/accounts/{a}/suspend",
                post(
                    |State(m): State<M>,
                     Path(a): Path<String>,
                     axum::Json(b): axum::Json<Value>| async move {
                        let mut m = m.lock().unwrap();
                        m.calls.push(format!(
                            "suspend {a} {}",
                            b["reason"].as_str().unwrap_or("")
                        ));
                        m.suspended.insert(a.clone(), true);
                        axum::Json(json!({ "account": a, "suspended": true }))
                    },
                ),
            )
            .route(
                "/v1/accounts/{a}/resume",
                post(|State(m): State<M>, Path(a): Path<String>| async move {
                    let mut m = m.lock().unwrap();
                    m.calls.push(format!("resume {a}"));
                    m.suspended.insert(a.clone(), false);
                    axum::Json(json!({ "account": a, "suspended": false }))
                }),
            )
            .route(
                "/v1/usage",
                get(
                    |State(m): State<M>,
                     h: axum::http::HeaderMap,
                     Query(q): Query<HashMap<String, String>>| async move {
                        assert!(authorized(&h));
                        let after: u64 = q.get("after").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let limit: usize =
                            q.get("limit").and_then(|v| v.parse().ok()).unwrap_or(100);
                        let m = m.lock().unwrap();
                        let page: Vec<Interval> = m
                            .intervals
                            .iter()
                            .filter(|i| i.cursor > after)
                            .take(limit)
                            .cloned()
                            .collect();
                        let next = page.last().map_or(after, |i| i.cursor);
                        axum::Json(json!({ "intervals": page, "next": next }))
                    },
                ),
            )
            .with_state(state.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, r).await.unwrap() });
    (url, state)
}

struct Orgs;

impl Directory for Orgs {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        Ok(match org {
            "acme" | "org_acme" => Some("org_acme".into()),
            "roll" | "rollsh" | "org_roll" => Some("org_roll".into()),
            "rocket" | "org_rocket" => Some("org_rocket".into()),
            _ => None,
        })
    }

    /// roll's org, an admin (`usr_root`), and an org the operator made (`org_ops`).
    fn internal(&self, account: &str) -> Result<Option<Internal>, String> {
        Ok(match account {
            "org_roll" => Some(Internal::Roll),
            "usr_root" => Some(Internal::Admin),
            "org_ops" => Some(Internal::Operator),
            _ => None,
        })
    }

    /// Cy made `org_cy1`, `org_cy2` and `org_cy3`.
    fn maker(&self, account: &str) -> Result<Option<String>, String> {
        Ok(match account {
            a if a.starts_with("org_cy") => Some("usr_cy".into()),
            a => a.starts_with("usr_").then(|| a.to_string()),
        })
    }

    /// `org_rocket` is affiliated with acme, which has paid for it since the fifth.
    fn payers(&self, account: &str) -> Result<Vec<roll_billing::Paid>, String> {
        Ok(if account == "org_rocket" { vec![roll_billing::Paid { payer: "org_acme".into(), since: at("2026-12", 4 * 86_400_000), until: None }] } else { vec![] })
    }

    fn pays_for(&self, account: &str) -> Result<Vec<String>, String> {
        Ok(if account == "org_acme" { vec!["org_rocket".into()] } else { vec![] })
    }

    fn names(&self, org: &str) -> Result<Option<(String, String)>, String> {
        Ok(org.strip_prefix("org_").map(|n| (n.into(), n.to_uppercase())))
    }

    /// `usr_guest` is in rocket alone.
    fn knows(&self, user: &str, _: &str, _: &str) -> Result<bool, String> {
        Ok(user != "usr_guest")
    }
}

struct World {
    b: Arc<Billing>,
    stripe: Arc<FakeStripe>,
    machines: M,
    router: Router,
    _dir: tempfile::TempDir,
}

fn prices() -> std::collections::BTreeMap<String, String> {
    [
        ("pro", "price_pro"),
        ("team", "price_team"),
        ("scale", "price_scale"),
    ]
    .into_iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

async fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let (url, machines) = fake_machines().await;
    world_at(dir, url, machines).await
}

async fn world_at(dir: tempfile::TempDir, url: String, machines: M) -> World {
    let db = code_sql_db(&dir);
    let stripe = Arc::new(FakeStripe::default());
    let api = machines::Http::new(MachinesConfig {
        url,
        api_key: KEY.into(),
        timeout: std::time::Duration::from_secs(5),
    })
    .unwrap();
    let cfg = Config::new(
        StripeSetup {
            api: stripe.clone(),
            webhook_secret: WEBHOOK_SECRET.into(),
            prices: prices(),
        },
        Some(Arc::new(api)),
        "https://roll.test",
    );
    let b = Billing::open(db, cfg, Arc::new(Orgs), Arc::new(Alone)).unwrap();
    b.set_now(Some(at("2026-12", 0)));
    let router = roll_billing::api::router(b.clone());
    World {
        b,
        stripe,
        machines,
        router,
        _dir: dir,
    }
}

fn code_sql_db(dir: &tempfile::TempDir) -> code_sql::Db {
    code_sql::Db::open_or_test(
        &code_sql::Target::Sqlite(dir.path().join("billing.db")),
        "billing",
    )
    .unwrap()
}

/// A time `ms` into a month.
fn at(period: &str, ms: i64) -> i64 {
    period_start_ms(period).unwrap() + ms
}

fn rfc(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[allow(clippy::too_many_arguments)]
fn iv(
    cursor: u64,
    account: &str,
    machine: &str,
    tier: &str,
    vcpus: u32,
    gb: u64,
    disk: u32,
    state: &str,
    reserved: bool,
    run: u64,
    start: i64,
    ms: i64,
) -> Interval {
    Interval {
        cursor,
        account: account.into(),
        machine: machine.into(),
        tier: tier.into(),
        vcpus,
        memory_mb: gb * 1024,
        disk_gb: disk,
        state: state.into(),
        reserved,
        dedicated: false,
        run,
        started_at: rfc(start),
        ended_at: rfc(start + ms),
        ms: ms as u64,
    }
}

const HOUR: i64 = 3_600_000;
const MONTH: i64 = 730 * HOUR;

impl World {
    fn feed(&self, list: Vec<Interval>) {
        self.machines.lock().unwrap().intervals.extend(list);
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        person: Option<&str>,
    ) -> (u16, Value) {
        let mut req = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        if let Some(p) = person {
            req = req.extension(roll_auth::SignedIn {
                user: p.into(),
                handle: "ada".into(),
                admin: false,
                code_owner: None,
                fresh_until: 0,
                session: "ses_1".into(),
            });
        }
        let req = req
            .body(axum::body::Body::from(
                body.map(|b| b.to_string()).unwrap_or_default(),
            ))
            .unwrap();
        let resp = self.router.clone().oneshot(req).await.unwrap();
        let status = resp.status().as_u16();
        let bytes = http_body_util::BodyExt::collect(resp.into_body())
            .await
            .unwrap()
            .to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn set_plan(&self, account: &str, plan: &str) {
        let (s, v) = self
            .call(
                "PATCH",
                &format!("/v1/billing/accounts/{account}"),
                Some(json!({ "plan": plan })),
                None,
            )
            .await;
        assert_eq!(s, 200, "{v}");
    }

    fn statement(&self, account: &str, period: &str) -> Value {
        self.b.statement(account, period).unwrap()
    }

    /// Cents charged for usage so far.
    fn charged(&self) -> Vec<i64> {
        self.stripe.charges.lock().unwrap().iter().map(|c| c.cents).collect()
    }

    /// An event of Stripe's, signed.
    async fn stripe_says(&self, id: &str, kind: &str, object: Value) {
        let body = event(id, kind, object);
        assert_eq!(hook(self, &body, Some(stripe::sign(WEBHOOK_SECRET, &body, self.b.now() / 1000))).await, 200, "{id}");
    }

    /// `org_acme` buys a plan and pays `cents` for this month.
    async fn buys(&self, price: &str, cents: i64) {
        // Stripe may tell of the payment before the subscription, which is what names its customer.
        let mut first = plan_invoice(&format!("in_{price}"), "subscription_create", price, cents, self.b.now());
        first["parent"] = json!({ "subscription_details": { "metadata": { "roll_account": "org_acme" } } });
        self.stripe_says(&format!("evt_in_{price}"), "invoice.paid", first).await;
        self.stripe_says(&format!("evt_sub_{price}"), "customer.subscription.created", subscription("org_acme", price, "active")).await;
    }

    /// Hours of 2 vCPU / 4 GB VMs ($0.0162 each) from the start of a month.
    fn runs(&self, cursor: u64, period: &str, hours: i64) {
        self.feed(vec![iv(cursor, "org_acme", &format!("v{cursor}"), "vm", 2, 4, 8, "running", false, 1, at(period, 0), hours * HOUR)]);
    }

    fn awake(&self) -> u64 {
        self.machines.lock().unwrap().quotas["org_acme"]["awake"].as_u64().unwrap()
    }

    fn calls(&self) -> Vec<String> {
        self.machines.lock().unwrap().calls.clone()
    }
}

fn line<'a>(st: &'a Value, resource: &str, has: &str) -> &'a Value {
    st["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["resource"] == resource && l["description"].as_str().unwrap().contains(has))
        .unwrap_or_else(|| panic!("no line {resource} {has}: {st}"))
}

#[tokio::test]
async fn prices_to_the_nanodollar() {
    let w = world().await;
    let p = machines::Prices::default();
    let size = |vm, vcpus, gb: u64, disk| machines::Size {
        vm,
        vcpus,
        memory_mb: gb * 1024,
        disk_gb: disk,
    };
    assert_eq!(usd(p.month(size(false, 2, 4, 8), true)), "4.818000000");
    assert_eq!(usd(p.month(size(true, 2, 4, 8), true)), "11.826000000");
    assert_eq!(
        usd(p.month(size(true, 16, 64, 256), true)),
        "186.704800000",
        "the ×1.05 premium on vCPU and memory, not disk"
    );
    let (nov, mid) = (at("2026-12", 0), at("2026-12", 15 * 24 * HOUR));
    w.feed(vec![
        // A whole 730-hour month of each: running, asleep (disk only), reserved while asleep.
        iv(
            1, "org_acme", "m_run", "shared", 2, 4, 8, "running", false, 1, nov, MONTH,
        ),
        iv(
            2, "org_acme", "m_sleep", "shared", 2, 4, 8, "asleep", false, 1, nov, MONTH,
        ),
        iv(
            3, "org_acme", "m_res", "shared", 2, 4, 8, "asleep", true, 1, nov, MONTH,
        ),
        iv(
            4, "org_acme", "m_vm", "vm", 16, 64, 256, "running", false, 1, nov, MONTH,
        ),
        // One second, rounded once.
        iv(
            5, "org_acme", "m_sec", "shared", 2, 4, 8, "running", false, 1, nov, 1_000,
        ),
        // Reserved from the 16th, stopped: its first month prorated from then, at the full rate.
        iv(
            6,
            "org_acme",
            "m_late",
            "shared",
            2,
            4,
            8,
            "stopped",
            true,
            1,
            mid,
            360 * HOUR,
        ),
    ]);
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    assert_eq!(line(&st, "m_run", "running")["amount_usd"], "4.818000000");
    // Asleep is its disk alone, and free's 16 GB covers it.
    let asleep = line(&st, "m_sleep", "disk only");
    assert_eq!(
        (&asleep["amount_usd"], &asleep["free_usd"]),
        (&json!("0.000000000"), &json!("0.584000000"))
    );
    assert_eq!(
        line(&st, "m_res", "reserved")["amount_usd"],
        "4.818000000",
        "reserved pays list whatever its state"
    );
    assert_eq!(line(&st, "m_vm", "running")["amount_usd"], "186.704800000");
    // $0.0066 an hour is 6.6e6 / 3,600 s = 1833.33… nano-dollars a second.
    assert_eq!(line(&st, "m_sec", "running")["amount_usd"], "0.000001833");
    // 360 hours at $0.0066.
    assert_eq!(line(&st, "m_late", "reserved")["amount_usd"], "2.376000000");
    assert_eq!(st["usage_usd"], "198.716801833", "{st}");
    // An interval over a month's end is split: each part its own month's.
    w.feed(vec![iv(
        7,
        "org_acme",
        "m_edge",
        "shared",
        2,
        4,
        8,
        "running",
        false,
        2,
        at("2027-01", -HOUR),
        2 * HOUR,
    )]);
    w.b.tick().await.unwrap();
    let (nov, dec) = (
        w.statement("org_acme", "2026-12"),
        w.statement("org_acme", "2027-01"),
    );
    assert_eq!(
        (
            line(&nov, "m_edge", "running")["quantity"].as_f64(),
            line(&dec, "m_edge", "running")["quantity"].as_f64()
        ),
        (Some(1.0), Some(1.0))
    );
    // Polling again records nothing twice.
    w.b.tick().await.unwrap();
    assert_eq!(
        w.statement("org_acme", "2026-12")["usage_usd"],
        nov["usage_usd"]
    );
    // By day (UTC), today the last: hours over a midnight (and a month's end) are each day's own.
    w.feed(vec![iv(9, "org_days", "m_long", "shared", 2, 4, 8, "running", false, 1, at("2026-12", -36 * HOUR), 48 * HOUR)]);
    w.b.tick().await.unwrap();
    let d = w.b.days("org_days").unwrap();
    let used: Vec<&str> = d["usd"].as_array().unwrap().iter().filter_map(Value::as_str).filter(|v| v.parse::<f64>().unwrap() > 0.0).collect();
    assert_eq!(d["usd"].as_array().map(Vec::len), Some(30));
    assert_eq!(used, ["0.079200000", "0.158400000", "0.079200000"], "{d}");
    // roll's own machines (the operator's sandboxes, account `roll`) aren't billed: no account,
    // no quotas pushed.
    w.feed(vec![iv(
        8,
        "roll",
        "m_roll",
        "shared",
        2,
        4,
        8,
        "running",
        false,
        1,
        at("2026-12", 0),
        HOUR,
    )]);
    w.b.tick().await.unwrap();
    assert!(!w.b.list().unwrap().to_string().contains("\"roll\""));
    assert!(!w.machines.lock().unwrap().quotas.contains_key("roll"));
}

/// Sleeping disk is free up to the plan's, added up over the month; past it, every sleeping
/// machine pays the same share, and a settled month keeps the plan it ended on.
#[tokio::test]
async fn sleeping_disk_is_free_up_to_the_plans() {
    let w = world().await;
    let (dec, days31) = (at("2026-12", 0), 31 * 24 * HOUR);
    let asleep = |cursor, account: &str, machine: &str, disk, state: &str, ms| {
        iv(cursor, account, machine, "shared", 2, 4, disk, state, false, 1, dec, ms)
    };
    w.feed(vec![
        // Free: both of its machines asleep all month.
        asleep(1, "usr_ada", "m_a", 8, "asleep", days31),
        asleep(2, "usr_ada", "m_b", 8, "stopped", days31),
        // Pro (40 GB): 160 GB for a quarter of the month is free, 80 GB all month half of it.
        asleep(3, "org_burst", "m_big", 160, "asleep", days31 / 4),
        asleep(4, "org_acme", "m_c", 60, "asleep", days31),
        asleep(5, "org_acme", "m_d", 20, "stopped", days31),
    ]);
    for org in ["org_burst", "org_acme"] {
        w.set_plan(org, "pro").await;
    }
    w.b.tick().await.unwrap();
    for account in ["usr_ada", "org_burst"] {
        let st = w.statement(account, "2026-12");
        assert_eq!(st["usage_usd"], "0.000000000", "{st}");
        w.b.check_spend(account).unwrap();
    }
    // 744 hours at $0.0001 a GB.
    let st = w.statement("org_acme", "2026-12");
    let amounts = |st: &Value| {
        ["m_c", "m_d"].map(|m| line(st, m, "disk only")["amount_usd"].as_str().unwrap().to_string())
    };
    assert_eq!(amounts(&st), ["2.232000000", "0.744000000"]);
    assert_eq!(
        (&st["asleep_free_gb"], &st["asleep_free_usd"], &st["usage_usd"]),
        (&json!(40), &json!("2.976000000"), &json!("2.976000000"))
    );
    // Settled on pro: a bigger plan later changes nothing in it.
    w.b.set_now(Some(at("2027-01", 2 * HOUR)));
    w.b.tick().await.unwrap();
    w.set_plan("org_acme", "team").await;
    let settled = w.statement("org_acme", "2026-12");
    assert_eq!((&settled["state"], &settled["asleep_free_gb"]), (&json!("settled"), &json!(40)));
    assert_eq!(settled["usage_usd"], st["usage_usd"]);
    // Its days are charged as the month was: December's 29 in the last 30, half of each free.
    let days = |account| w.b.days(account).unwrap()["usd"].as_array().unwrap().iter().map(|d| d.as_str().unwrap().to_string()).collect::<Vec<_>>();
    let charged = [vec!["0.096000000"; 29], vec!["0.000000000"]].concat();
    assert_eq!(days("org_acme"), charged);
    assert_eq!(days("usr_ada"), ["0.000000000"; 30]);
}

/// A free month is a person's: making another org is no second one. An org with a plan is out of it.
#[tokio::test]
async fn a_persons_orgs_share_one_free_month() {
    let w = world().await;
    let dec = at("2026-12", 0);
    let awake = |cursor, account: &str, hours| iv(cursor, account, &format!("m{cursor}"), "shared", 2, 4, 8, "running", false, 1, dec, hours * HOUR);
    // Free has 20 such hours: 9 on cy's own, 9 in one org, and an org that has used nothing.
    w.feed(vec![awake(1, "usr_cy", 9), awake(2, "org_cy1", 9), awake(3, "usr_dee", 9)]);
    w.b.ensure_account("org_cy2").await.unwrap();
    w.b.tick().await.unwrap();
    for account in ["usr_cy", "org_cy1", "org_cy2"] {
        w.b.check_spend(account).unwrap();
    }
    assert_eq!(w.b.summary("org_cy2").unwrap()["usage_usd"], "0.000000000");
    assert_eq!(w.b.summary("org_cy2").unwrap()["elsewhere_usd"], "0.118800000");
    assert_eq!(w.b.summary("usr_dee").unwrap()["elsewhere_usd"], "0.000000000", "another person's is another");
    // Two hours more anywhere, and it's used up everywhere, in an org billing never heard of too.
    w.feed(vec![awake(4, "org_cy2", 2)]);
    w.b.tick().await.unwrap();
    for account in ["usr_cy", "org_cy1", "org_cy2", "org_cy3"] {
        assert!(matches!(w.b.check_spend(account), Err(roll_billing::Error::SpendCap(_))), "{account}");
        assert_eq!(w.b.summary(account).unwrap()["capped"], true);
    }
    w.b.check_spend("usr_dee").unwrap();
    // One that buys a plan has its own, and what it used is no part of theirs any more.
    w.set_plan("org_cy1", "pro").await;
    for account in ["org_cy1", "usr_cy", "org_cy2"] {
        w.b.check_spend(account).unwrap();
    }
    // Free CI minutes are shared the same way.
    w.b.record(&[ci("org_cy2", "toy", 0, 1_999)]).await.unwrap();
    w.b.check_ci("usr_cy", 0).unwrap();
    w.b.record(&[ci("usr_cy", "toy", 1, 1)]).await.unwrap();
    assert!(matches!(w.b.check_ci("org_cy3", 0), Err(roll_billing::Error::CiMinutes(_))));
}

#[tokio::test]
async fn included_usage_then_overage() {
    let w = world().await;
    w.set_plan("org_acme", "pro").await;
    let nov = at("2026-12", 0);
    // Three shared 2/4 machines all month: $14.454 of pro's $20 included.
    w.feed(
        (1..=3)
            .map(|i| {
                iv(
                    i,
                    "org_acme",
                    &format!("m{i}"),
                    "shared",
                    2,
                    4,
                    8,
                    "running",
                    false,
                    1,
                    nov,
                    MONTH,
                )
            })
            .collect(),
    );
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    assert_eq!(
        (
            st["usage_usd"].as_str(),
            st["included_applied_usd"].as_str(),
            st["overage_usd"].as_str()
        ),
        (
            Some("14.454000000"),
            Some("14.454000000"),
            Some("0.000000000")
        )
    );
    assert_eq!(
        st["total_due_usd"], "20.000000000",
        "the plan's price, nothing more"
    );
    // Two more VMs 2/4: $23.652 more, $18.106 past the included $20, charged in whole cents.
    w.feed(
        (4..=5)
            .map(|i| {
                iv(
                    i,
                    "org_acme",
                    &format!("v{i}"),
                    "vm",
                    2,
                    4,
                    8,
                    "running",
                    false,
                    1,
                    nov,
                    MONTH,
                )
            })
            .collect(),
    );
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    assert_eq!(
        (
            st["usage_usd"].as_str(),
            st["included_applied_usd"].as_str(),
            st["overage_usd"].as_str()
        ),
        (
            Some("38.106000000"),
            Some("20.000000000"),
            Some("18.106000000")
        )
    );
    assert_eq!(
        (st["overage_due_usd"].as_str(), st["total_due_usd"].as_str()),
        (Some("18.110000000"), Some("38.110000000"))
    );
    // Members read the summary through the API, without lines.
    let (s, v) = w
        .call("GET", "/v1/orgs/acme/billing", None, Some("usr_bob"))
        .await;
    assert_eq!(
        (
            s,
            v["plan"].as_str(),
            v["overage_usd"].as_str(),
            v.get("lines")
        ),
        (200, Some("pro"), Some("18.106000000"), None),
        "{v}"
    );
}

#[tokio::test]
async fn a_big_vm_pays_ten_minutes_a_start_counted_by_run() {
    let w = world().await;
    let nov = at("2026-12", 0);
    let min = 60_000;
    w.feed(vec![
        // Run 1 of a 16/64 VM: 2 minutes, a move, 3 more minutes. One start: 5 minutes short.
        iv(
            1,
            "org_acme",
            "m_big",
            "vm",
            16,
            64,
            128,
            "running",
            false,
            1,
            nov,
            2 * min,
        ),
        iv(
            2,
            "org_acme",
            "m_big",
            "vm",
            16,
            64,
            128,
            "running",
            false,
            1,
            nov + 2 * min,
            3 * min,
        ),
        // Asleep between runs: disk only, no minimum.
        iv(
            3,
            "org_acme",
            "m_big",
            "vm",
            16,
            64,
            128,
            "asleep",
            false,
            1,
            nov + 5 * min,
            10 * min,
        ),
        // Run 2: woken for one minute. 9 short.
        iv(
            4,
            "org_acme",
            "m_big",
            "vm",
            16,
            64,
            128,
            "running",
            false,
            2,
            nov + 15 * min,
            min,
        ),
        // Reserved and 32 GB VMs have no minimum.
        iv(
            5, "org_acme", "m_res", "vm", 16, 64, 128, "running", true, 1, nov, min,
        ),
        iv(
            6, "org_acme", "m_mid", "vm", 8, 32, 64, "running", false, 1, nov, min,
        ),
    ]);
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    let minimums: Vec<(&str, f64)> = st["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["description"].as_str().unwrap().contains("minimum"))
        .map(|l| {
            (
                l["resource"].as_str().unwrap(),
                l["quantity"].as_f64().unwrap() * 60.0,
            )
        })
        .collect();
    let rounded: Vec<(&str, i64)> = minimums
        .iter()
        .map(|(r, m)| (*r, m.round() as i64))
        .collect();
    assert_eq!(
        rounded,
        [("m_big", 5), ("m_big", 9)],
        "one minimum per run, a move inside a run counts once: {st}"
    );
    // A 16/64 VM is $177.3608 a month: 5 minutes of it, rounded once.
    let five = line(&st, "m_big", "minimum")["amount_usd"]
        .as_str()
        .unwrap()
        .to_string();
    let rate = roll_billing::machines::Prices::default().per_ms(
        machines::Size {
            vm: true,
            vcpus: 16,
            memory_mb: 64 * 1024,
            disk_gb: 128,
        },
        true,
    );
    assert_eq!(five, usd(rate.amount(5 * min)));
    // The run going on past 10 minutes owes no minimum any more.
    w.feed(vec![iv(
        7,
        "org_acme",
        "m_big",
        "vm",
        16,
        64,
        128,
        "running",
        false,
        2,
        nov + 16 * min,
        20 * min,
    )]);
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    let left = st["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["description"].as_str().unwrap().contains("minimum"))
        .count();
    assert_eq!(left, 1, "{st}");
}

#[tokio::test]
async fn the_spend_cap_suspends_and_resumes_the_machines_account() {
    let w = world().await;
    w.set_plan("org_acme", "pro").await;
    let nov = at("2026-12", 0);
    // $70.96: past the included $20 and the default cap, twice pro's price ($40).
    w.feed(
        (1..=6)
            .map(|i| {
                iv(
                    i,
                    "org_acme",
                    &format!("v{i}"),
                    "vm",
                    2,
                    4,
                    8,
                    "running",
                    false,
                    1,
                    nov,
                    MONTH,
                )
            })
            .collect(),
    );
    w.b.tick().await.unwrap();
    assert!(
        w.calls()
            .contains(&"suspend org_acme spend_cap".to_string()),
        "{:?}",
        w.calls()
    );
    assert!(matches!(
        w.b.check_spend("org_acme"),
        Err(roll_billing::Error::SpendCap(_))
    ));
    let (s, v) = w
        .call("GET", "/v1/orgs/acme/billing", None, Some("usr_ada"))
        .await;
    assert_eq!(
        (s, v["capped"].as_bool(), v["cap_usd"].as_str()),
        (200, Some(true), Some("40.000000000"))
    );
    // Raising the cap resumes it at once.
    let (s, v) = w
        .call(
            "PUT",
            "/v1/orgs/acme/billing/cap",
            Some(json!({ "cap_usd": "100" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!((s, v["capped"].as_bool()), (200, Some(false)), "{v}");
    assert_eq!(
        w.calls().last().map(String::as_str),
        Some("resume org_acme")
    );
    assert!(w.b.check_spend("org_acme").is_ok());
    // Lowered under what's spent: suspended again; a new month resumes it.
    let (s, v) = w
        .call(
            "PUT",
            "/v1/orgs/acme/billing/cap",
            Some(json!({ "cap_usd": "10" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(
        (s, v["overage_usd"].as_str()),
        (200, Some("10.000000000")),
        "never charged past the cap: {v}"
    );
    assert!(w.b.check_spend("org_acme").is_err());
    w.b.set_now(Some(at("2027-01", HOUR)));
    w.b.tick().await.unwrap();
    assert_eq!(
        w.calls().last().map(String::as_str),
        Some("resume org_acme")
    );
    assert!(w.b.check_spend("org_acme").is_ok());
    // Free has no cap to set: it stops at its included usage (20 awake hours of a shared 2/4).
    let (s, v) = w
        .call(
            "PUT",
            "/v1/billing/me/cap",
            Some(json!({ "cap_usd": "5" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 409, "{v}");
    w.feed(vec![iv(
        10,
        "usr_ada",
        "m_free",
        "shared",
        2,
        4,
        8,
        "running",
        false,
        1,
        at("2027-01", 0),
        19 * HOUR,
    )]);
    w.b.tick().await.unwrap();
    assert!(w.b.check_spend("usr_ada").is_ok(), "19 hours in");
    w.feed(vec![iv(
        11,
        "usr_ada",
        "m_free",
        "shared",
        2,
        4,
        8,
        "running",
        false,
        1,
        at("2027-01", 19 * HOUR),
        HOUR,
    )]);
    w.b.tick().await.unwrap();
    assert!(
        w.calls().contains(&"suspend usr_ada spend_cap".to_string()),
        "{:?}",
        w.calls()
    );
    let (s, v) = w.call("GET", "/v1/billing/me", None, Some("usr_ada")).await;
    assert_eq!(
        (s, v["capped"].as_bool(), v["plan"].as_str()),
        (200, Some(true), Some("free")),
        "{v}"
    );
    assert_eq!(
        w.statement("usr_ada", "2027-01")["overage_due_usd"],
        "0.000000000",
        "free is never charged"
    );
}

#[tokio::test]
async fn plan_quotas_are_pushed_on_change_and_at_boot() {
    let dir = tempfile::tempdir().unwrap();
    let (url, machines) = fake_machines().await;
    let w = world_at(dir, url.clone(), machines.clone()).await;
    // A new account is held to free's quotas before anything else.
    w.b.ensure_account("org_acme").await.unwrap();
    let q = machines.lock().unwrap().quotas["org_acme"].clone();
    assert_eq!(
        (
            q["awake"].as_u64(),
            q["machines"].as_u64(),
            q["tiers"].clone(),
            q["idle_sleep_secs"].as_u64(),
            q["max_disk_gb"].as_u64()
        ),
        (Some(1), Some(2), json!(["shared"]), Some(300), Some(8)),
        "{q}"
    );
    w.set_plan("org_acme", "team").await;
    let q = machines.lock().unwrap().quotas["org_acme"].clone();
    assert_eq!(
        (
            q["awake"].as_u64(),
            q["creates_per_minute"].as_u64(),
            q["vm_memory_gb"].as_u64(),
            q["max_disk_gb"].as_u64()
        ),
        (Some(150), Some(30), Some(512), Some(256)),
        "{q}"
    );
    assert_eq!(
        q["max_vm"],
        json!({ "vcpus": 16, "memory_gb": 32 }),
        "64 GB VMs wait for a paid invoice or the operator"
    );
    let (s, _) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/org_acme",
            Some(json!({ "big_vms": true })),
            None,
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(
        machines.lock().unwrap().quotas["org_acme"]["max_vm"],
        json!({ "vcpus": 16, "memory_gb": 64 })
    );
    // Enterprise before its contract: machines' largest disk, nothing else held.
    w.set_plan("org_new", "enterprise").await;
    assert_eq!(
        machines.lock().unwrap().quotas["org_new"],
        json!({ "max_disk_gb": 256, "max_vm": { "vcpus": 16, "memory_gb": 32 } })
    );
    // No disk past machines' 256 GB, which machines would refuse.
    let (s, v) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/org_big",
            Some(json!({ "quotas": { "max_disk_gb": 512 } })),
            None,
        )
        .await;
    assert_eq!(s, 400, "{v}");
    // Enterprise: the operator's own quotas and price.
    let (s, v) = w.call("PATCH", "/v1/billing/accounts/org_big", Some(json!({ "plan": "enterprise", "price_usd": "5000", "included_usd": "5000", "quotas": { "awake": 5000 }, "big_vms": true })), None).await;
    assert_eq!(
        (s, v["price_usd"].as_str(), v["custom"].as_bool()),
        (200, Some("5000.000000000"), Some(true)),
        "{v}"
    );
    assert_eq!(
        machines.lock().unwrap().quotas["org_big"],
        json!({ "awake": 5000 })
    );
    // At boot every account's quotas go again, whatever machines holds.
    machines.lock().unwrap().quotas.clear();
    let again = Billing::open(
        code_sql_db(&w._dir),
        Config::new(
            StripeSetup {
                api: w.stripe.clone(),
                webhook_secret: WEBHOOK_SECRET.into(),
                prices: prices(),
            },
            Some(Arc::new(
                machines::Http::new(MachinesConfig {
                    url,
                    api_key: KEY.into(),
                    timeout: std::time::Duration::from_secs(5),
                })
                .unwrap(),
            )),
            "https://roll.test",
        ),
        Arc::new(Orgs),
        Arc::new(Alone),
    )
    .unwrap();
    again.tick().await.unwrap();
    let held = machines
        .lock()
        .unwrap()
        .quotas
        .keys()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        held,
        ["org_acme", "org_big", "org_new"].map(String::from).into()
    );
}

#[tokio::test]
async fn checkout_and_portal() {
    let w = world().await;
    let (s, v) = w
        .call(
            "POST",
            "/v1/orgs/acme/billing/checkout",
            Some(json!({ "plan": "team" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(
        (
            s,
            v["url"]
                .as_str()
                .map(|u| u.starts_with("https://checkout.stripe.test/"))
        ),
        (200, Some(true)),
        "{v}"
    );
    assert_eq!(
        w.stripe.calls.lock().unwrap().clone(),
        ["customer org_acme", "checkout cus_1 price_team org_acme"]
    );
    // Plans run with the calendar month: the first payment is for what's left of this one.
    let asked = |w: &World| w.stripe.checkouts.lock().unwrap().last().cloned().unwrap();
    let c = asked(&w);
    assert_eq!((c.renews, c.starts_then, c.expires), (at("2027-01", 0) / 1000, false, None));
    assert!(c.note.contains("$100 on the 1st"), "{}", c.note);
    // Hours before the month ends, what's left is less than Stripe charges; the page ends with it.
    w.b.set_now(Some(at("2027-01", -2 * HOUR)));
    let buy = |plan: &str| w.call("POST", "/v1/orgs/acme/billing/checkout", Some(json!({ "plan": plan })), Some("usr_ada"));
    assert_eq!(buy("pro").await.0, 200);
    let c = asked(&w);
    assert!(c.starts_then && c.expires.is_some_and(|e| e < c.renews) && c.note.starts_with("Pro starts on the 1st"), "{}", c.note);
    w.b.set_now(Some(at("2027-01", -10 * 60_000)));
    assert_eq!(buy("pro").await.0, 409, "too close to the 1st for a page to stay open");
    w.b.set_now(Some(at("2026-12", 0)));
    let (s, v) = w
        .call(
            "POST",
            "/v1/orgs/acme/billing/checkout",
            Some(json!({ "plan": "enterprise" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 400, "enterprise is the operator's: {v}");
    let (s, v) = w
        .call(
            "POST",
            "/v1/orgs/acme/billing/portal",
            None,
            Some("usr_ada"),
        )
        .await;
    assert_eq!(
        (
            s,
            v["url"]
                .as_str()
                .map(|u| u.starts_with("https://billing.stripe.test/"))
        ),
        (200, Some(true)),
        "{v}"
    );
    assert_eq!(
        w.stripe.calls.lock().unwrap().last().map(String::as_str),
        Some("portal cus_1 https://roll.test/dashboard/orgs/acme/billing"),
        "the customer is made once"
    );
    let (s, _) = w
        .call(
            "POST",
            "/v1/orgs/nope/billing/portal",
            None,
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 404);
    // A person's own: their personal org.
    let (s, _) = w
        .call(
            "POST",
            "/v1/billing/me/checkout",
            Some(json!({ "plan": "pro" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 200);
    assert_eq!(
        w.stripe.calls.lock().unwrap().last().map(String::as_str),
        Some("checkout cus_5 price_pro usr_ada")
    );
    // Without Stripe every billing route is a 503.
    let off = roll_billing::api::off_router();
    let resp = off
        .oneshot(
            axum::http::Request::builder()
                .uri("/v1/orgs/acme/billing")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 503);
}

fn event(id: &str, kind: &str, object: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({ "id": id, "type": kind, "data": { "object": object } })).unwrap()
}

async fn hook(w: &World, body: &[u8], sig: Option<String>) -> u16 {
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/billing/stripe/webhook");
    if let Some(s) = sig {
        req = req.header("stripe-signature", s);
    }
    w.router
        .clone()
        .oneshot(req.body(axum::body::Body::from(body.to_vec())).unwrap())
        .await
        .unwrap()
        .status()
        .as_u16()
}

fn subscription(account: &str, price: &str, status: &str) -> Value {
    json!({ "id": "sub_1", "customer": "cus_9", "status": status, "default_payment_method": "pm_1", "metadata": { "roll_account": account }, "items": { "data": [{ "price": { "id": price } }] } })
}

/// An invoice for a plan, as Stripe's events carry it.
fn plan_invoice(id: &str, why: &str, price: &str, cents: i64, made: i64) -> Value {
    json!({
        "id": id, "customer": "cus_9", "billing_reason": why, "created": made / 1000,
        "amount_paid": cents.max(0), "total": cents, "total_excluding_tax": cents,
        "lines": { "data": [{ "amount": cents, "pricing": { "price_details": { "price": price } } }] },
    })
}

#[tokio::test]
async fn the_webhook_is_refused_unsigned_and_applied_once() {
    let w = world().await;
    let now = w.b.now() / 1000;
    let body = event(
        "evt_1",
        "customer.subscription.created",
        subscription("org_acme", "price_team", "active"),
    );
    assert_eq!(hook(&w, &body, None).await, 400, "unsigned");
    assert_eq!(
        hook(&w, &body, Some(stripe::sign("whsec_other", &body, now))).await,
        400,
        "another secret"
    );
    assert_eq!(
        hook(
            &w,
            &body,
            Some(stripe::sign(WEBHOOK_SECRET, &body, now - 301))
        )
        .await,
        400,
        "older than 5 minutes"
    );
    assert_eq!(w.b.summary("org_acme").unwrap()["plan"], "free");
    assert_eq!(
        hook(
            &w,
            &body,
            Some(stripe::sign(WEBHOOK_SECRET, &body, now - 299))
        )
        .await,
        200
    );
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!(
        (s["plan"].as_str(), s["subscribed"].as_bool()),
        (Some("team"), Some(true)),
        "{s}"
    );
    assert_eq!(w.awake(), 1, "bought, and not paid for yet");
    w.stripe_says("evt_paid", "invoice.paid", plan_invoice("in_1", "subscription_create", "price_team", 10_000, now * 1000)).await;
    assert_eq!(w.awake(), 150, "team's quotas pushed");
    // Applied once per event id: a replay of evt_1 after a downgrade changes nothing.
    let down = event(
        "evt_2",
        "customer.subscription.updated",
        subscription("org_acme", "price_pro", "active"),
    );
    assert_eq!(
        hook(&w, &down, Some(stripe::sign(WEBHOOK_SECRET, &down, now))).await,
        200
    );
    assert_eq!(
        hook(&w, &body, Some(stripe::sign(WEBHOOK_SECRET, &body, now))).await,
        200
    );
    assert_eq!(w.b.summary("org_acme").unwrap()["plan"], "pro");
    let gone = event(
        "evt_3",
        "customer.subscription.deleted",
        subscription("org_acme", "price_pro", "canceled"),
    );
    assert_eq!(
        hook(&w, &gone, Some(stripe::sign(WEBHOOK_SECRET, &gone, now))).await,
        200
    );
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!(
        (s["plan"].as_str(), s["subscribed"].as_bool()),
        (Some("team"), Some(false)),
        "what December was paid for, to its end"
    );
}

/// Nobody uses a plan that isn't paid for: a payment that fails puts the account on free's limits
/// at once, it can't buy its way around that, and paying brings the plan back.
#[tokio::test]
async fn an_unpaid_invoice_is_frees_limits_at_once() {
    let w = world().await;
    w.buys("price_team", 10_000).await;
    // $16.20 of usage, well within what Team includes and past what free does.
    w.runs(1, "2026-12", 1000);
    w.b.tick().await.unwrap();
    assert!((w.b.check_spend("org_acme").is_ok(), w.awake()) == (true, 150));
    // The new month: until its payment comes, in an hour or so, the plan goes on.
    let jan = at("2027-01", HOUR / 2);
    w.b.set_now(Some(jan));
    w.b.tick().await.unwrap();
    assert!((w.b.check_spend("org_acme").is_ok(), w.awake()) == (true, 150));
    assert_eq!(w.b.summary("org_acme").unwrap()["included_usd"], "100.000000000");
    w.runs(2, "2027-01", 10);
    let renewal = plan_invoice("in_2", "subscription_cycle", "price_team", 10_000, at("2027-01", 0));
    w.stripe_says("evt_f", "invoice.payment_failed", renewal.clone()).await;
    w.b.tick().await.unwrap();
    assert_eq!(w.awake(), 1, "free's limits");
    assert!(w.b.check_spend("org_acme").is_err() && w.calls().contains(&"suspend org_acme past_due".to_string()), "{:?}", w.calls());
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!((&s["plan"], &s["on_free_limits"], &s["starts"]), (&json!("team"), &json!(true), &Value::Null), "{s}");
    let calls = w.calls().len();
    w.b.tick().await.unwrap();
    assert_eq!(w.calls().len(), calls, "once");
    // The subscription ends for it: it still owes, and can't just buy another.
    let mut gone = subscription("org_acme", "price_team", "canceled");
    gone["id"] = json!("sub_0");
    w.stripe_says("evt_other", "customer.subscription.deleted", gone).await;
    w.stripe_says("evt_gone", "customer.subscription.deleted", subscription("org_acme", "price_team", "canceled")).await;
    let buy = || w.call("POST", "/v1/orgs/acme/billing/checkout", Some(json!({ "plan": "pro" })), Some("usr_ada"));
    let (s, v) = buy().await;
    assert!(s == 409 && v.to_string().contains("unpaid"), "{v}");
    // Paid: its plan for what's left of the month, big VMs earned, and a late failure changes nothing.
    w.stripe_says("evt_p", "invoice.paid", renewal.clone()).await;
    w.stripe_says("evt_late", "invoice.payment_failed", renewal).await;
    assert!(w.b.check_spend("org_acme").is_ok());
    assert_eq!((w.awake(), w.machines.lock().unwrap().quotas["org_acme"]["max_vm"].clone()), (150, json!({ "vcpus": 16, "memory_gb": 64 })));
    assert_eq!(w.calls().last().map(String::as_str), Some("resume org_acme"));
    assert_eq!(buy().await.0, 200);
}

/// What a month includes is what was paid in it: no full month's usage for a day's price.
#[tokio::test]
async fn a_month_includes_what_was_paid_for_it() {
    let w = world().await;
    let day30 = at("2026-12", 30 * DAY_MS);
    w.b.set_now(Some(day30));
    // Team for the 31st: $3.23. A first payment that failed before it owes nothing.
    w.stripe_says("evt_no", "invoice.payment_failed", plan_invoice("in_0", "subscription_create", "price_team", 323, day30)).await;
    w.buys("price_team", 323).await;
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!((&s["plan"], &s["included_usd"], &s["past_due_since"]), (&json!("team"), &json!("3.230000000"), &Value::Null), "{s}");
    assert_eq!((&s["price_usd"], &s["charged_every_usd"]), (&json!("100.000000000"), &json!("100.000000000")));
    // A bigger plan adds what it cost, and a smaller one taken up at once takes its share back.
    w.stripe_says("evt_up", "customer.subscription.updated", subscription("org_acme", "price_scale", "active")).await;
    let mut up = plan_invoice("in_up", "subscription_update", "price_scale", 1290, day30);
    up["lines"]["data"] = json!([
        { "amount": -323, "pricing": { "price_details": { "price": "price_team" } } },
        { "amount": 1613, "pricing": { "price_details": { "price": "price_scale" } } },
    ]);
    w.stripe_says("evt_up_in", "invoice.paid", up).await;
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!((&s["plan"], &s["included_usd"]), (&json!("scale"), &json!("16.130000000")), "{s}");
    w.stripe_says("evt_down", "customer.subscription.updated", subscription("org_acme", "price_pro", "active")).await;
    w.stripe_says("evt_down_in", "invoice.paid", plan_invoice("in_down", "subscription_update", "price_pro", -1548, day30)).await;
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!((&s["plan"], &s["included_usd"]), (&json!("pro"), &json!("0.650000000")), "{s}");
    assert_eq!(w.statement("org_acme", "2026-12")["price_usd"], "0.650000000");
}

/// Usage past the plan is charged while the month goes on, each time it adds up to the plan's
/// price; the rest as the month ends. All of it once, and together what the statement says.
#[tokio::test]
async fn usage_past_the_plan_is_charged_as_it_adds_up() {
    let w = world().await;
    w.buys("price_pro", 2_000).await;
    // $32.40: $12.40 past the plan, not yet enough to charge.
    w.runs(1, "2026-12", 2_000 / 4);
    w.feed((2..=4).map(|i| iv(i, "org_acme", &format!("v{i}"), "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 500 * HOUR)).collect());
    w.b.tick().await.unwrap();
    assert_eq!(w.charged(), [] as [i64; 0]);
    // $48.60: $28.60 past it.
    w.feed((5..=6).map(|i| iv(i, "org_acme", &format!("v{i}"), "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 500 * HOUR)).collect());
    w.b.tick().await.unwrap();
    w.b.tick().await.unwrap();
    assert_eq!(w.charged(), [2_860]);
    let ch = w.stripe.charges.lock().unwrap()[0].clone();
    assert_eq!(
        (ch.customer.as_str(), ch.payment_method.as_deref(), ch.period.as_str(), ch.idempotency_key.as_str()),
        ("cus_9", Some("pm_1"), "2026-12", "roll-usage-org_acme-2026-12-1")
    );
    assert_eq!(w.b.summary("org_acme").unwrap()["charged_usd"], "28.600000000");
    // $4.86 more, and a second that isn't a whole cent: charged when the month is over.
    w.runs(7, "2026-12", 300);
    w.feed(vec![iv(8, "org_acme", "v8", "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 1_000)]);
    w.b.tick().await.unwrap();
    assert_eq!(w.charged().len(), 1);
    w.b.set_now(Some(at("2027-01", 2 * HOUR)));
    w.b.tick().await.unwrap();
    w.b.tick().await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    assert_eq!((w.charged(), &st["state"], &st["invoice"]["state"]), (vec![2_860, 486], &json!("settled"), &json!("charged")), "{st}");
    let due = roll_billing::money::parse_usd(st["overage_due_usd"].as_str().unwrap()).unwrap();
    assert_eq!((due / 10_000_000, &st["charged_usd"]), (3_346, &st["overage_due_usd"]));
    assert!(st["overage_usd"] != st["overage_due_usd"] && st["price_usd"] == "20.000000000", "exact usage, charged in cents: {st}");
    // Late usage for December goes on January: the settled month stays what was charged.
    w.runs(9, "2026-12", 1);
    w.b.tick().await.unwrap();
    assert_eq!(w.statement("org_acme", "2026-12")["usage_usd"], st["usage_usd"]);
    assert_ne!(line(&w.statement("org_acme", "2027-01"), "v9", "(late)")["amount_usd"], "0.000000000");
    assert_eq!(w.charged().len(), 2);
    let _ = NANOS_PER_USD;
}

/// A card that's refused for usage stops the account there, and so does usage that Stripe couldn't
/// be told of for long.
#[tokio::test]
async fn usage_that_cant_be_charged_stops_the_account() {
    let w = world().await;
    w.buys("price_pro", 2_000).await;
    *w.stripe.refused.lock().unwrap() = true;
    w.feed((1..=6).map(|i| iv(i, "org_acme", &format!("v{i}"), "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 500 * HOUR)).collect());
    w.b.tick().await.unwrap();
    assert_eq!((w.charged(), w.awake()), (vec![2_860], 1));
    assert!(w.b.check_spend("org_acme").is_err() && w.calls().contains(&"suspend org_acme past_due".to_string()));
    // More usage isn't charged onto a card that was refused.
    w.runs(7, "2026-12", 700);
    w.feed(vec![iv(8, "org_acme", "v8", "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 700 * HOUR)]);
    w.b.tick().await.unwrap();
    assert_eq!(w.charged(), [2_860]);
    // The operator lets it go, and sets no more than that.
    let patch = |v: Value| w.call("PATCH", "/v1/billing/accounts/org_acme", Some(v), None);
    assert_eq!(patch(json!({ "unpaid": true })).await.0, 400);
    let (s, v) = patch(json!({ "unpaid": false, "cap_usd": "500" })).await;
    assert_eq!((s, &v["past_due_since"], &v["capped"]), (200, &Value::Null, &json!(false)), "{v}");
    // Stripe is down: what's charged waits, and the account stops at three charges' worth.
    *w.stripe.refused.lock().unwrap() = false;
    *w.stripe.down.lock().unwrap() = true;
    w.b.tick().await.unwrap();
    assert!(w.b.check_spend("org_acme").is_ok(), "one charge waits");
    w.feed((9..=12).map(|i| iv(i, "org_acme", &format!("v{i}"), "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 700 * HOUR)).collect());
    w.b.tick().await.unwrap();
    assert!(w.b.check_spend("org_acme").is_err(), "{}", w.b.summary("org_acme").unwrap());
    *w.stripe.down.lock().unwrap() = false;
    w.b.tick().await.unwrap();
    assert!(w.b.check_spend("org_acme").is_ok());
    let st = w.statement("org_acme", "2026-12");
    assert_eq!(st["charged_usd"], st["overage_due_usd"], "{st}");
    assert_eq!(w.charged().len(), 3);
}

/// A payment taken back through the bank is owed again, until the bank decides for roll.
#[tokio::test]
async fn a_disputed_payment_is_owed() {
    let w = world().await;
    w.buys("price_team", 10_000).await;
    let about = |status: &str| json!({ "id": "du_1", "object": "dispute", "charge": "ch_1", "status": status });
    w.stripe_says("evt_w", "charge.dispute.created", about("warning_needs_response")).await;
    assert_eq!(w.awake(), 150, "only a question");
    w.stripe_says("evt_d", "charge.dispute.created", about("needs_response")).await;
    assert_eq!(w.awake(), 1);
    w.stripe_says("evt_l", "charge.dispute.closed", about("lost")).await;
    assert_eq!(w.awake(), 1);
    w.stripe_says("evt_won", "charge.dispute.closed", about("won")).await;
    assert_eq!(w.awake(), 150);
}

/// Ending a plan doesn't make what was used on it free: its month stays what was paid for, what's
/// past that is charged, and events of the subscription that come late don't bring it back.
#[tokio::test]
async fn a_plan_that_ends_is_charged_for_its_last_month_once() {
    let w = world().await;
    w.buys("price_pro", 2_000).await;
    // $24.30 by the 30th: $4.30 past what was paid.
    w.feed((1..=3).map(|i| iv(i, "org_acme", &format!("v{i}"), "vm", 2, 4, 8, "running", false, 1, at("2026-12", 0), 500 * HOUR)).collect());
    w.b.set_now(Some(at("2026-12", 30 * DAY_MS)));
    w.b.tick().await.unwrap();
    // Another card, chosen in Stripe's portal: it's the customer's default, and the subscription
    // names none.
    let on_default = |status| {
        let mut s = subscription("org_acme", "price_pro", status);
        s["default_payment_method"] = Value::Null;
        s
    };
    w.stripe_says("evt_card", "customer.subscription.updated", on_default("active")).await;
    w.stripe_says("evt_b", "customer.subscription.deleted", on_default("canceled")).await;
    w.stripe_says("evt_c", "customer.subscription.updated", subscription("org_acme", "price_pro", "active")).await;
    let s = w.b.summary("org_acme").unwrap();
    assert_eq!((&s["plan"], &s["subscribed"]), (&json!("pro"), &json!(false)), "what it paid for, to the month's end: {s}");
    w.b.set_now(Some(at("2027-01", 2 * HOUR)));
    w.b.tick().await.unwrap();
    w.b.tick().await.unwrap();
    assert_eq!(w.charged(), [430]);
    assert_eq!(w.stripe.charges.lock().unwrap()[0].payment_method, None);
    assert_eq!(w.statement("org_acme", "2027-01")["plan"], "free");
    assert!(w.awake() == 1);
}

#[tokio::test]
async fn rolls_own_accounts_are_free_and_never_limited() {
    let w = world().await;
    let dec = at("2026-12", 0);
    // Six VM-months each ($70.96): far past free's included usage, and past pro's cap.
    let vms = |from: u64, account: &str| -> Vec<Interval> {
        (0..6)
            .map(|i| {
                iv(
                    from + i,
                    account,
                    &format!("{account}-v{i}"),
                    "vm",
                    2,
                    4,
                    8,
                    "running",
                    false,
                    1,
                    dec,
                    MONTH,
                )
            })
            .collect()
    };
    w.set_plan("org_acme", "pro").await;
    w.feed([vms(1, "org_roll"), vms(10, "usr_root"), vms(20, "org_acme")].concat());
    w.b.tick().await.unwrap();
    let calls = w.calls();
    assert!(
        calls.contains(&"suspend org_acme spend_cap".to_string()),
        "{calls:?}"
    );
    for a in ["org_roll", "usr_root"] {
        assert!(
            !calls.iter().any(|c| c.starts_with(&format!("suspend {a}"))),
            "{calls:?}"
        );
        assert!(
            w.b.check_spend(a).is_ok() && w.b.unlimited(a).unwrap(),
            "{a}"
        );
        // No plan limit at machines but its own largest disk, and big VMs from the start.
        assert_eq!(
            w.machines.lock().unwrap().quotas[a],
            json!({ "max_disk_gb": 256 }),
            "{a}"
        );
    }
    assert!(!w.b.unlimited("org_acme").unwrap() && w.b.unlimited("roll").unwrap());
    // Usage is shown; nothing is charged, nor capped.
    let (s, v) = w
        .call("GET", "/v1/orgs/rollsh/billing", None, Some("usr_ada"))
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(
        (
            &v["plan"],
            &v["plan_name"],
            &v["internal"],
            &v["price_usd"],
            &v["overage_usd"],
            &v["cap_usd"],
            &v["capped"]
        ),
        (
            &json!("internal"),
            &json!("Internal"),
            &json!("roll"),
            &json!("0.000000000"),
            &json!("0.000000000"),
            &Value::Null,
            &json!(false)
        ),
        "{v}"
    );
    assert_eq!(
        v["usage_usd"],
        w.b.summary("org_acme").unwrap()["usage_usd"]
    );
    // Nothing to buy and no cap to set; the plan isn't on offer, nor the operator's to pick.
    let (s, _) = w
        .call(
            "POST",
            "/v1/orgs/roll/billing/checkout",
            Some(json!({ "plan": "pro" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 409);
    let (s, _) = w
        .call(
            "PUT",
            "/v1/orgs/roll/billing/cap",
            Some(json!({ "cap_usd": "5" })),
            Some("usr_ada"),
        )
        .await;
    assert_eq!(s, 409);
    let (_, plans) = w.call("GET", "/v1/billing/plans", None, None).await;
    assert!(
        !plans["plans"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "internal"),
        "{plans}"
    );
    let (s, _) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/org_acme",
            Some(json!({ "plan": "internal" })),
            None,
        )
        .await;
    assert_eq!(s, 400);
    // The operator marks a customer's account roll's own: under no cap at once.
    let (s, v) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/org_acme",
            Some(json!({ "internal": true })),
            None,
        )
        .await;
    assert_eq!(
        (s, &v["internal"], &v["capped"]),
        (200, &json!("marked"), &json!(false)),
        "{v}"
    );
    assert_eq!(
        w.calls().last().map(String::as_str),
        Some("resume org_acme")
    );
    // …and an admin's off: billed as a customer, free's limits, held at free's included usage.
    let (s, v) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/usr_root",
            Some(json!({ "internal": false })),
            None,
        )
        .await;
    assert_eq!(
        (s, &v["plan"], &v["internal"], &v["capped"]),
        (200, &json!("free"), &Value::Null, &json!(true)),
        "{v}"
    );
    assert!(
        w.calls()
            .contains(&"suspend usr_root spend_cap".to_string())
    );
    let (s, v) = w
        .call(
            "PATCH",
            "/v1/billing/accounts/usr_root",
            Some(json!({ "internal": null })),
            None,
        )
        .await;
    assert_eq!((s, &v["internal"]), (200, &json!("admin")), "{v}");
    // The month settles with nothing to send Stripe for roll's own: its usage kept, $0 due.
    w.b.set_now(Some(at("2027-01", 2 * HOUR)));
    w.b.tick().await.unwrap();
    assert!(
        w.charged().is_empty(),
        "{:?}",
        w.charged()
    );
    let st = w.statement("org_roll", "2026-12");
    assert_eq!(
        (
            &st["state"],
            &st["plan"],
            &st["total_due_usd"],
            &st["invoice"]
        ),
        (
            &json!("settled"),
            &json!("internal"),
            &json!("0.000000000"),
            &Value::Null
        ),
        "{st}"
    );
    assert_ne!(st["usage_usd"], "0.000000000");
}

/// A repo's block of CI time: `minutes` of a 2 vCPU check.
fn ci(account: &str, repo: &str, block: i64, minutes: i64) -> roll_billing::Usage {
    roll_billing::ci::Block {
        account: account.into(),
        owner_id: account.into(),
        repo_id: repo.into(),
        repo_name: format!("acme/{repo}"),
        at_ms: at("2026-12", block * roll_billing::ci::BLOCK_MS),
        millicpu_ms: minutes * 60_000 * 2_000,
    }
    .usage()
}

#[tokio::test]
async fn ci_uses_the_free_minutes_then_the_plan() {
    let w = world().await;
    w.b.set_now(Some(at("2026-12", 20 * 86_400_000)));
    w.set_plan("org_acme", "pro").await;
    // Pro's 4,000 free minutes, then $0.0012 each. A block sent twice counts once.
    w.b.record(&[ci("org_acme", "api", 0, 3_000)]).await.unwrap();
    w.b.record(&[ci("org_acme", "api", 0, 3_000)]).await.unwrap();
    assert_eq!(w.statement("org_acme", "2026-12")["usage_usd"], "0.000000000");
    w.b.record(&[ci("org_acme", "web", 1, 2_000)]).await.unwrap();
    let st = w.statement("org_acme", "2026-12");
    assert_eq!(st["usage_usd"], "1.200000000", "1,000 past the free ones: {st}");
    let free = st["lines"].as_array().unwrap().last().unwrap();
    assert_eq!(
        (free["amount_usd"].as_str(), free["quantity"].as_f64()),
        (Some("-4.800000000"), Some(-4_000.0)),
        "{st}"
    );
    // What still runs, or isn't reported yet, counts too: $1.20 is used of the $20 and the $40 cap.
    w.b.check_ci("org_acme", 58_799_999_999).unwrap();
    assert!(matches!(w.b.check_ci("org_acme", 58_800_000_000), Err(roll_billing::Error::SpendCap(_))));
    w.b.check_spend("org_acme").unwrap();
    // Past the free minutes and the $20, it's overage up to the cap, which stops CI.
    w.b.record(&[ci("org_acme", "web", 2, 60_000)]).await.unwrap();
    assert!(matches!(
        w.b.check_ci("org_acme", 0),
        Err(roll_billing::Error::SpendCap(_))
    ));
    assert_eq!(w.b.ci_vcpus("org_acme").unwrap(), None);
    // The operator holds one account to a number, and lets it go.
    assert!(matches!(w.b.set_terms("org_acme", &json!({ "ci_vcpus": 2 })).await, Err(roll_billing::Error::BadRequest(_))));
    assert_eq!(w.b.set_terms("org_acme", &json!({ "ci_vcpus": 512 })).await.unwrap()["ci"]["vcpus"], 512);
    assert_eq!(w.b.ci_vcpus("org_acme").unwrap(), Some(512));
    w.b.set_terms("org_acme", &json!({ "ci_vcpus": null })).await.unwrap();
    assert_eq!(w.b.ci_vcpus("org_acme").unwrap(), None);

    // Free stops at its minutes, and CI never uses up what its sandboxes have.
    w.b.record(&[ci("usr_bob", "toy", 0, 1_999)]).await.unwrap();
    w.b.check_ci("usr_bob", 0).unwrap();
    w.b.record(&[ci("usr_bob", "toy", 1, 500)]).await.unwrap();
    assert!(matches!(
        w.b.check_ci("usr_bob", 0),
        Err(roll_billing::Error::CiMinutes(_))
    ));
    w.b.check_spend("usr_bob").unwrap();
    assert_eq!(w.b.ci_vcpus("usr_bob").unwrap(), Some(16));
    assert_eq!(w.statement("usr_bob", "2026-12")["usage_usd"], "0.000000000");

    // A settled month keeps the free minutes it had, whatever the plan is later.
    w.b.set_now(Some(at("2027-01", 7_200_000)));
    w.b.tick().await.unwrap();
    let before = w.statement("org_acme", "2026-12");
    assert_eq!(before["state"], "settled");
    w.set_plan("org_acme", "scale").await;
    assert_eq!(w.statement("org_acme", "2026-12")["usage_usd"], before["usage_usd"]);
}

/// An org another pays for (docs/orgs.md, "Affiliated organisations"): on that one's plan and cap,
/// its use on that one's bill from the day it began, and each sees no more of the other than that.
#[tokio::test]
async fn an_affiliated_orgs_use_is_on_the_bill_of_who_pays() {
    let w = world().await;
    w.b.set_now(Some(at("2026-12", 20 * 86_400_000)));
    w.set_plan("org_acme", "pro").await;
    // Before and after the fifth (the blocks are ten minutes), and acme's own.
    let day = 86_400_000 / roll_billing::ci::BLOCK_MS;
    w.b.record(&[ci("org_rocket", "old", day, 100), ci("org_rocket", "app", 6 * day, 3_000), ci("org_acme", "api", 6 * day, 3_000)]).await.unwrap();
    let acme = w.statement("org_acme", "2026-12");
    // 6,000 minutes between them, 4,000 free, and the rest at $0.0012, half of it each's.
    assert_eq!(acme["usage_usd"], "2.400000000", "{acme}");
    let split: Vec<(&str, &str)> = acme["orgs"].as_array().unwrap().iter().map(|o| (o["name"].as_str().unwrap(), o["usage_usd"].as_str().unwrap())).collect();
    assert_eq!(split, [("acme", "1.200000000"), ("rocket", "1.200000000")]);
    let rocket = w.statement("org_rocket", "2026-12");
    assert_eq!((rocket["usage_usd"].as_str(), rocket["paid_usd"].as_str(), rocket["total_due_usd"].as_str()), (Some("0.000000000"), Some("1.200000000"), Some("0.000000000")), "{rocket}");
    assert!(!rocket.to_string().contains("api"), "nothing of acme's: {rocket}");

    let (_, s) = w.call("GET", "/v1/orgs/rocket/billing", None, Some("usr_ada")).await;
    assert_eq!((s["plan"].as_str(), s["paid_by"]["name"].as_str(), s["usage_usd"].as_str(), s["cap_usd"].is_null()), (Some("pro"), Some("acme"), Some("1.200000000"), true), "{s}");
    let (_, s) = w.call("GET", "/v1/orgs/rocket/billing", None, Some("usr_guest")).await;
    assert_eq!((s["paid_for"].as_bool(), s["paid_by"].is_null()), (Some(true), true), "who pays isn't theirs to know: {s}");
    let (_, s) = w.call("GET", "/v1/orgs/acme/billing", None, Some("usr_guest")).await;
    assert_eq!((s["orgs"][1]["name"].is_null(), s["orgs"][1]["usage_usd"].as_str()), (true, Some("1.200000000")), "{s}");
    let (code, e) = w.call("POST", "/v1/orgs/rocket/billing/checkout", Some(json!({ "plan": "pro" })), Some("usr_ada")).await;
    assert_eq!(code, 409, "{e}");
    let sum = |v: Value| v["usd"].as_array().unwrap().iter().map(|d| d.as_str().unwrap().parse::<f64>().unwrap()).sum::<f64>();
    assert!((sum(w.b.days("org_acme").unwrap()) - 2.4).abs() < 1e-6 && (sum(w.b.days("org_rocket").unwrap()) - 1.2).abs() < 1e-6);

    // Its machines have acme's limits, and stop at acme's cap with acme's.
    w.b.tick().await.unwrap();
    {
        let m = w.machines.lock().unwrap();
        assert_eq!(m.quotas["org_rocket"], m.quotas["org_acme"]);
    }
    w.b.record(&[ci("org_acme", "api", 7 * day, 100_000)]).await.unwrap();
    assert!(matches!(w.b.check_spend("org_rocket"), Err(roll_billing::Error::SpendCap(_))));
    w.b.tick().await.unwrap();
    assert!(w.calls().contains(&"suspend org_rocket spend_cap".into()), "{:?}", w.calls());
    w.call("PUT", "/v1/orgs/acme/billing/cap", Some(json!({ "cap_usd": "1000" })), Some("usr_ada")).await;
    assert!(w.calls().contains(&"resume org_rocket".into()), "at once: {:?}", w.calls());
    // Settled on acme's account alone.
    w.b.set_now(Some(at("2027-01", 7_200_000)));
    w.b.tick().await.unwrap();
    assert_eq!(w.statement("org_rocket", "2026-12")["overage_usd"], "0.000000000");
}

/// A product that says what it has counted so far (roll apps): what that grew by is billed once, to
/// whoever had it then, and what was used on `free` isn't there once a plan is bought.
#[tokio::test]
async fn a_meter_is_billed_for_what_it_grew_by() {
    let w = world().await;
    let day = at("2026-12", 9 * DAY_MS);
    w.b.set_now(Some(day + HOUR));
    let meter = |account: &str, day_ms: i64, cents: i64, billed: bool| roll_billing::Metered {
        billed,
        usage: roll_billing::Usage {
            key: format!("apps:prj_1:cpu:{}", day_ms / DAY_MS),
            account: account.into(),
            product: "apps".into(),
            resource: "prj_1".into(),
            description: "shop: CPU".into(),
            quantity: cents as f64,
            unit: "vCPU-hours".into(),
            amount_nanos: cents * 10_000_000,
            asleep_gb_ms: 0,
            at_ms: day_ms + HOUR,
            floor: None,
        },
    };
    let used = |account: &str| w.statement(account, "2026-12")["usage_usd"].as_str().unwrap()[..4].to_string();
    assert!(!w.b.bills("org_acme").unwrap());
    // The day before billing first heard of it, and what was used before the plan.
    w.b.meter("apps", &[meter("org_acme", day - DAY_MS, 700, true), meter("org_acme", day, 100, false)]).await.unwrap();
    w.buys("price_pro", 2_000).await;
    assert!(w.b.bills("org_acme").unwrap());
    for cents in [150, 150, 180] {
        w.b.meter("apps", &[meter("org_acme", day, cents, true)]).await.unwrap();
    }
    assert_eq!(used("org_acme"), "0.80");
    // The project went to someone else within the day.
    w.b.meter("apps", &[meter("usr_ada", day, 200, true)]).await.unwrap();
    assert_eq!((used("org_acme"), used("usr_ada")), ("0.80".into(), "0.20".into()));
    assert_eq!(w.statement("org_acme", "2026-12")["lines"].as_array().unwrap().len(), 1);
    // An account that owes still pays for what it uses.
    w.stripe_says("evt_f", "invoice.payment_failed", json!({ "id": "in_9", "customer": "cus_9", "billing_reason": "manual", "total": 500, "metadata": { "roll_account": "org_acme" } })).await;
    assert!(w.b.bills("org_acme").unwrap() && matches!(w.b.check_spend("org_acme"), Err(roll_billing::Error::SpendCap(_))));
}
