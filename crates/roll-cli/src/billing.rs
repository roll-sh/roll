//! `roll billing …` (docs/billing.md): an org's plan, where its month stands, its statements and
//! its spend cap; with no `--org`, the signed-in person's own account. Choosing a plan and the
//! billing portal are a person's signed-in session's (their URLs act as the account), so the CLI
//! hands back the dashboard's billing page when the token can't open them. `accounts` and `terms`
//! are the operator's.

use crate::{Api, s};
use clap::{Args, Subcommand};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

#[derive(Args)]
pub struct Billing {
    /// The org (name or `org_…`); without it, your own account.
    #[arg(long, global = true)]
    org: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// The plan, this month's usage against its included usage, and the spend cap.
    Show,
    /// A month's statement: every line, included usage, overage and what's due.
    Statement {
        /// `YYYY-MM`, `current` or `last`.
        #[arg(default_value = "current")]
        period: String,
    },
    /// Set the monthly spend cap past included usage, in dollars, or `default` (twice the plan's
    /// price).
    Cap { usd: String },
    /// Choose a paid plan (pro, team or scale): Stripe Checkout's URL, or the dashboard's billing page.
    Plan { plan: String },
    /// Payment methods, invoices, plan changes and cancelling: Stripe's billing portal.
    Portal,
    /// roll's plans and machines' list prices.
    Plans,
    /// Every billing account (the operator's).
    Accounts,
    /// Set an account's terms (the operator's): the plan (enterprise too), its price, included
    /// usage, cap, big VMs and CI at once, and whether it's roll's own. `default` puts one back to the plan's.
    ///   roll billing terms org_… --plan enterprise --price 5000 --included 5000 --cap default
    ///   roll billing terms org_… --internal on
    Terms {
        account: String,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        price: Option<String>,
        #[arg(long)]
        included: Option<String>,
        #[arg(long)]
        cap: Option<String>,
        /// Allow VMs of 64 GB and up before a paid invoice.
        #[arg(long)]
        big_vms: Option<bool>,
        /// vCPUs its CI may use at once, or `default`.
        #[arg(long)]
        ci_vcpus: Option<String>,
        /// roll's own, free and held to no plan: `on`, `off` (billed like a customer's, an
        /// admin's too), or `auto` (roll's org, admins and orgs the operator made are).
        #[arg(long, value_parser = ["on", "off", "auto"])]
        internal: Option<String>,
    },
}

/// `"23.100000000"` as `$23.10` (rounded to the cent for reading; statements keep every digit).
fn usd(v: &Value) -> String {
    let Some(t) = v.as_str() else { return "-".into() };
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    let nanos = whole.parse::<i128>().unwrap_or(0) * 1_000_000_000 + format!("{frac:0<9}")[..9].parse::<i128>().unwrap_or(0);
    let cents = (nanos + 5_000_000) / 10_000_000;
    format!("${}.{:02}", cents / 100, cents % 100)
}

/// A list price an hour: every digit it has (`$0.0007`), as whole cents would show $0.00.
fn rate(v: &Value) -> String {
    v.as_str().map_or("-".into(), |t| format!("${}", if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.') } else { t }))
}

/// An amount, or `null` for `default`.
fn amount(a: &str) -> Value {
    if a == "default" { Value::Null } else { json!(a.trim_start_matches('$')) }
}

fn print_summary(v: &Value) {
    let past_due = match (&v["past_due_since"], v["on_free_limits"].as_bool()) {
        (Value::Null, _) => String::new(),
        _ => "  unpaid invoice: on free's limits until it's paid (roll billing portal)".into(),
    };
    if v["internal"].is_string() {
        println!("{}  {} · free (roll's own: {}): never charged, no plan limits", s(&v["account"]), s(&v["plan_name"]), s(&v["internal"]));
        println!("{}: {} used, $0.00 due", s(&v["period"]), usd(&v["usage_usd"]));
        return;
    }
    println!("{}  {} ({}/month){past_due}", s(&v["account"]), s(&v["plan_name"]), usd(&v["price_usd"]));
    let cap = match &v["cap_usd"] {
        _ if v["plan"] == "free" => "stops at its included usage".to_string(),
        Value::Null => "no cap".to_string(),
        c => format!("cap {}{}", usd(c), if v["cap_default"].as_bool() == Some(true) { " (default)" } else { "" }),
    };
    println!("{}: {} used of {} included, overage {}, {cap}", s(&v["period"]), usd(&v["usage_usd"]), usd(&v["included_usd"]), usd(&v["overage_usd"]));
    if v["elsewhere_usd"].as_str().and_then(|e| e.parse::<f64>().ok()).is_some_and(|e| e > 0.0) {
        println!("{} more of it used by accounts that share it: one person and the free organisations they made", usd(&v["elsewhere_usd"]));
    }
    if let Some(gb) = v["asleep_free_gb"].as_u64().filter(|gb| *gb > 0) {
        println!("sleeping machines are free up to {gb} GB of disk");
    }
    if v["capped"].as_bool() == Some(true) {
        println!("spend cap reached: machines are suspended and new paid usage is refused until the cap is raised or the month turns");
    }
}

fn print_statement(v: &Value) {
    println!("{} {} ({}, {})", s(&v["account"]), s(&v["period"]), s(&v["plan"]), s(&v["state"]));
    for l in v["lines"].as_array().into_iter().flatten() {
        let q = l["quantity"].as_f64().unwrap_or(0.0);
        println!("  {:<10} {:<24} {:<52} {:>10.3} {:<6} {:>12}", s(&l["product"]), s(&l["resource"]), s(&l["description"]), q, s(&l["unit"]), s(&l["amount_usd"]));
    }
    if v["asleep_free_gb"].as_u64().unwrap_or(0) > 0 {
        println!("sleeping disk: {} free, taken off above (the plan's {} GB)", s(&v["asleep_free_usd"]), v["asleep_free_gb"]);
    }
    println!("usage {}  included {} (applied {})  overage {}  cap {}", s(&v["usage_usd"]), s(&v["included_usd"]), s(&v["included_applied_usd"]), s(&v["overage_usd"]), s(&v["cap_usd"]));
    println!("due: plan {} + overage {} = {}", usd(&v["price_usd"]), usd(&v["overage_due_usd"]), usd(&v["total_due_usd"]));
}

pub async fn billing(api: &Api, as_json: bool, b: Billing) -> anyhow::Result<()> {
    let base = match &b.org {
        Some(org) => format!("/v1/orgs/{org}/billing"),
        None => "/v1/billing/me".to_string(),
    };
    let web = std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| api.base.clone());
    let page = match &b.org {
        Some(org) => format!("{}/dashboard/orgs/{org}/billing", web.trim_end_matches('/')),
        None => format!("{}/dashboard/settings/billing", web.trim_end_matches('/')),
    };
    // Your own account is your signed-in session's: a token is pointed at the page.
    let mine = |e: anyhow::Error| if b.org.is_none() { e.context(format!("your own account's billing is read signed in ({page}); for an org's, pass --org")) } else { e };
    let (out, print): (Value, fn(&Value)) = match b.cmd {
        Cmd::Show => (api.get(&base).await.map_err(mine)?, print_summary),
        Cmd::Statement { period } => (api.get(&format!("{base}/statements/{period}")).await.map_err(mine)?, print_statement),
        Cmd::Cap { usd } => (api.call(Method::PUT, &format!("{base}/cap"), Some(json!({ "cap_usd": amount(&usd) }))).await.map_err(mine)?, print_summary),
        Cmd::Plan { plan } => return session_page(api, as_json, b.org.is_none(), &format!("{base}/checkout"), json!({ "plan": plan }), &format!("{page}?plan={plan}"), "pay for it at").await,
        Cmd::Portal => return session_page(api, as_json, b.org.is_none(), &format!("{base}/portal"), json!({}), &page, "open").await,
        Cmd::Plans => {
            let v = api.get("/v1/billing/plans").await?;
            if !as_json {
                for p in v["plans"].as_array().into_iter().flatten() {
                    let q = &p["quotas"];
                    println!("{:<12} {:>9}/month  included {:>9}  asleep free {:>7}  awake {:<4} machines {:<6} {}", s(&p["id"]), usd(&p["price_usd"]), usd(&p["included_usd"]), format!("{} GB", p["asleep_free_gb"]), s(&q["awake"]), s(&q["machines"]), if p["checkout"].as_bool() == Some(true) { "" } else { "(the operator's)" });
                }
                let m = &v["machines"];
                for t in ["shared", "vm"] {
                    let r = &m[t];
                    println!("{t:<6} vCPU {} · memory {}/GB · disk {}/GB per {}", rate(&r["vcpu_usd"]), rate(&r["memory_gb_usd"]), rate(&r["disk_gb_usd"]), s(&m["per"]));
                }
                return Ok(());
            }
            (v, |_| {})
        }
        Cmd::Accounts => {
            let v = api.get("/v1/billing/accounts").await?;
            if !as_json {
                for a in v.as_array().into_iter().flatten() {
                    let flags = [("subscribed", a["subscribed"].as_bool() == Some(true)), ("past due", !a["past_due_since"].is_null()), ("suspended", a["suspended"].as_bool() == Some(true)), ("roll's own", a["internal"].is_string())];
                    let flags: Vec<&str> = flags.iter().filter(|(_, on)| *on).map(|(f, _)| *f).collect();
                    println!("{:<32} {:<6} {:<12} {}", s(&a["account"]), s(&a["kind"]), s(&a["plan"]), flags.join(", "));
                }
                return Ok(());
            }
            (v, |_| {})
        }
        Cmd::Terms { account, plan, price, included, cap, big_vms, ci_vcpus, internal } => {
            let mut body = serde_json::Map::new();
            if let Some(p) = plan {
                body.insert("plan".into(), json!(p));
            }
            for (k, v) in [("price_usd", price), ("included_usd", included), ("cap_usd", cap)] {
                if let Some(v) = v {
                    body.insert(k.into(), amount(&v));
                }
            }
            if let Some(b) = big_vms {
                body.insert("big_vms".into(), json!(b));
            }
            if let Some(v) = ci_vcpus {
                let own = match v.as_str() {
                    "default" => Value::Null,
                    n => json!(n.parse::<u32>().map_err(|_| anyhow::anyhow!("--ci-vcpus is a whole number, or `default`"))?),
                };
                body.insert("ci_vcpus".into(), own);
            }
            if let Some(i) = internal {
                body.insert("internal".into(), match i.as_str() { "on" => json!(true), "off" => json!(false), _ => Value::Null });
            }
            (api.call(Method::PATCH, &format!("/v1/billing/accounts/{account}"), Some(Value::Object(body))).await?, print_summary)
        }
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print(&out);
    }
    Ok(())
}

/// Checkout and the portal: Stripe's URL when this credential may open it, else (`needs_session`,
/// or a token at a person's own account) the dashboard's page, where the person does it signed in.
async fn session_page(api: &Api, as_json: bool, own: bool, path: &str, body: Value, page: &str, verb: &str) -> anyhow::Result<()> {
    let url = match api.refusal(Method::POST, path, Some(body)).await? {
        Ok(v) => s(&v["url"]),
        Err(r) if r.code.as_deref() == Some("needs_session") || (own && r.status == StatusCode::FORBIDDEN) => page.to_string(),
        Err(r) => return Err(anyhow::Error::new(r)),
    };
    if as_json {
        println!("{}", serde_json::to_string_pretty(&json!({ "url": url }))?);
    } else {
        println!("{verb}: {url}");
    }
    Ok(())
}
