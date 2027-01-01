//! `roll billing …` against roll billing's router in process (docs/billing.md), with a fake
//! Stripe and no machines: the operator puts acme on pro, the org's cap is set, its statement
//! read, a paid plan's Checkout URL handed back, and the org marked roll's own and back.

use async_trait::async_trait;
use roll_billing::stripe::{Charge, Charged, Checkout, Stripe, StripeError};
use std::sync::Arc;

struct FakeStripe;

#[async_trait]
impl Stripe for FakeStripe {
    async fn create_customer(&self, _: &str, _: &str) -> Result<String, StripeError> {
        Ok("cus_1".into())
    }
    async fn checkout(&self, c: &Checkout) -> Result<String, StripeError> {
        Ok(format!("https://checkout.stripe.test/{}", c.price))
    }
    async fn portal(&self, _: &str, _: &str) -> Result<String, StripeError> {
        Ok("https://billing.stripe.test/p".into())
    }
    async fn charge(&self, _: &Charge) -> Result<Charged, StripeError> {
        Ok(Charged { invoice: "in_1".into(), paid: true })
    }
    async fn customer_of(&self, _: &str) -> Result<Option<String>, StripeError> {
        Ok(None)
    }
}

struct Orgs;

impl roll_billing::Directory for Orgs {
    fn org_id(&self, org: &str) -> Result<Option<String>, String> {
        Ok(matches!(org, "acme" | "org_acme").then(|| "org_acme".into()))
    }
}

struct Server {
    api: String,
    home: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

fn server() -> Server {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let home = tempfile::tempdir().unwrap();
    let db = code_sql::Db::open_or_test(&code_sql::Target::Sqlite(home.path().join("billing.db")), "billing").unwrap();
    let prices = [("pro", "price_pro"), ("team", "price_team")].map(|(k, v)| (k.to_string(), v.to_string())).into();
    let setup = roll_billing::StripeSetup { api: Arc::new(FakeStripe), webhook_secret: "whsec_cli".into(), prices };
    let cfg = roll_billing::Config::new(setup, None, "https://roll.example");
    let api = rt.block_on(async move {
        let b = roll_billing::Billing::open(db, cfg, Arc::new(Orgs), Arc::new(roll_billing::Alone)).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, roll_billing::api::router(b)).await });
        format!("http://{addr}")
    });
    Server { api, home, _rt: rt }
}

impl Server {
    fn roll(&self, args: &[&str]) -> String {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_roll")).env("ROLL_API_URL", &self.api).env("HOME", self.home.path()).env_remove("ROLL_TOKEN").env_remove("ROLL_ADMIN_TOKEN").env_remove("ROLL_WEB_URL").args(args).output().unwrap();
        let (out, err) = (String::from_utf8_lossy(&o.stdout).to_string(), String::from_utf8_lossy(&o.stderr).to_string());
        assert!(o.status.success(), "roll {args:?}: {out}{err}");
        out
    }
}

#[test]
fn an_orgs_plan_cap_and_statement_from_the_cli() {
    let s = server();
    let plans = s.roll(&["billing", "plans"]);
    assert!(plans.contains("pro") && plans.contains("$20.00/month") && plans.contains("asleep free   40 GB") && plans.contains("vCPU $0.0007"), "{plans}");
    let show = s.roll(&["billing", "--org", "acme", "show"]);
    assert!(show.contains("org_acme  Free") && show.contains("stops at its included usage"), "{show}");
    let terms = s.roll(&["billing", "terms", "org_acme", "--plan", "pro"]);
    assert!(terms.contains("Pro ($20.00/month)") && terms.contains("cap $40.00 (default)"), "{terms}");
    let cap = s.roll(&["billing", "--org", "acme", "cap", "60"]);
    assert!(cap.contains("cap $60.00") && !cap.contains("(default)"), "{cap}");
    let statement = s.roll(&["billing", "--org", "acme", "statement"]);
    assert!(statement.contains("org_acme") && statement.contains("due: plan $20.00 + overage $0.00 = $20.00"), "{statement}");
    let plan = s.roll(&["billing", "--org", "acme", "plan", "team"]);
    assert_eq!(plan.trim(), "pay for it at: https://checkout.stripe.test/price_team");
    assert!(s.roll(&["billing", "accounts"]).contains("org_acme"));
    // The operator marks it roll's own: free, never charged; `auto` puts it back.
    let own = s.roll(&["billing", "terms", "org_acme", "--internal", "on"]);
    assert!(own.contains("Internal · free (roll's own: marked)") && own.contains("$0.00 due"), "{own}");
    assert!(s.roll(&["billing", "terms", "org_acme", "--internal", "auto"]).contains("Pro ($20.00/month)"));
}
