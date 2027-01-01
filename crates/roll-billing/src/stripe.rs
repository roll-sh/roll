//! Stripe (docs/billing.md, "Stripe"): Checkout for a plan's subscription, the billing portal,
//! overage as an invoice item, and the webhook. Behind [`Stripe`]; tests use a fake. Stripe's URL
//! is roll's choice, never a tenant's.
//!
//! `ROLL_STRIPE_SECRET_KEY` and `ROLL_STRIPE_WEBHOOK_SECRET` are never logged, returned or put in
//! an error: `Debug` leaves them out, and reqwest's errors are stripped of their URL.

use async_trait::async_trait;
use roll_crypto::hmac::{Hmac, Mac};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

/// How old a webhook's signed timestamp may be (either way), in seconds.
pub const TOLERANCE_SECS: i64 = 300;

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct StripeError(pub String);

/// A Checkout session for a plan's subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkout {
    pub customer: String,
    pub price: String,
    /// roll's billing account (`org_…`, `usr_…`): the subscription's `metadata.roll_account`.
    pub account: String,
    pub success_url: String,
    pub cancel_url: String,
    /// roll's terms, which the buyer agrees to before paying.
    pub terms_url: String,
    /// When the next month begins (Unix seconds): plans renew with it.
    pub renews: i64,
    /// Too little of this month is left to charge for: the plan starts, and is first paid, then.
    pub starts_then: bool,
    /// When the page stops working.
    pub expires: Option<i64>,
    /// Said above the button: what's paid now, and how usage past the plan's is charged.
    pub note: String,
}

/// Usage past what a plan includes, charged by itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charge {
    pub customer: String,
    pub cents: i64,
    pub description: String,
    pub account: String,
    pub period: String,
    /// What the subscription is paid with; without it, the customer's own default.
    pub payment_method: Option<String>,
    /// One per account, month and charge: a retry is the same invoice.
    pub idempotency_key: String,
}

/// The invoice a [`Charge`] made, and whether the money came.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Charged {
    pub invoice: String,
    pub paid: bool,
}

#[async_trait]
pub trait Stripe: Send + Sync {
    /// A customer for a billing account; `idempotency_key` makes a retry the same customer.
    async fn create_customer(
        &self,
        account: &str,
        idempotency_key: &str,
    ) -> Result<String, StripeError>;
    /// A Checkout session's URL.
    async fn checkout(&self, c: &Checkout) -> Result<String, StripeError>;
    /// A billing portal session's URL.
    async fn portal(&self, customer: &str, return_url: &str) -> Result<String, StripeError>;
    /// Invoices usage and takes the payment at once.
    async fn charge(&self, c: &Charge) -> Result<Charged, StripeError>;
    /// Whose payment a charge (`ch_…`) was: a dispute names only that.
    async fn customer_of(&self, charge: &str) -> Result<Option<String>, StripeError>;
}

/// `ROLL_STRIPE_*`: both secrets or neither, and the paid plans' prices.
#[derive(Clone)]
pub struct StripeConfig {
    pub secret_key: String,
    pub webhook_secret: String,
    /// Plan id → Stripe price id (`ROLL_STRIPE_PRICE_PRO`, `_TEAM`, `_SCALE`).
    pub prices: BTreeMap<String, String>,
    /// The billing portal's configuration (`ROLL_STRIPE_PORTAL`, `bpc_…`); without it, the
    /// Stripe account's default.
    pub portal: Option<String>,
    /// `https://api.stripe.com`, or `ROLL_STRIPE_API_URL`.
    pub api_url: String,
}

impl std::fmt::Debug for StripeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StripeConfig")
            .field("prices", &self.prices)
            .field("api_url", &self.api_url)
            .finish_non_exhaustive()
    }
}

impl StripeConfig {
    /// `Ok(None)` with neither secret; an error with one alone.
    pub fn from_lookup(
        get: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<StripeConfig>, String> {
        let val = |k: &str| {
            get(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        match (
            val("ROLL_STRIPE_SECRET_KEY"),
            val("ROLL_STRIPE_WEBHOOK_SECRET"),
        ) {
            (None, None) => Ok(None),
            (Some(_), None) | (None, Some(_)) => Err(
                "set both ROLL_STRIPE_SECRET_KEY and ROLL_STRIPE_WEBHOOK_SECRET, or neither".into(),
            ),
            (Some(secret_key), Some(webhook_secret)) => {
                let prices = ["pro", "team", "scale"]
                    .iter()
                    .filter_map(|p| {
                        val(&format!("ROLL_STRIPE_PRICE_{}", p.to_uppercase()))
                            .map(|id| (p.to_string(), id))
                    })
                    .collect();
                Ok(Some(StripeConfig {
                    secret_key,
                    webhook_secret,
                    prices,
                    portal: val("ROLL_STRIPE_PORTAL"),
                    // A stand-in only for local development (docs/billing.md, "Local
                    // development"): the operator's setting, never a tenant's.
                    api_url: val("ROLL_STRIPE_API_URL")
                        .unwrap_or_else(|| "https://api.stripe.com".into()),
                }))
            }
        }
    }
}

/// Checks `Stripe-Signature` (`t=<unix>,v1=<hex>[,v1=…]`): an HMAC-SHA256 of `"<t>.<body>"` under
/// the webhook secret, signed within [`TOLERANCE_SECS`] of `now`.
pub fn verify(secret: &str, header: &str, body: &[u8], now_secs: i64) -> Result<(), String> {
    let mut t = None;
    let mut sigs = Vec::new();
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) => t = v.parse::<i64>().ok(),
            Some(("v1", v)) => sigs.extend(hex::decode(v).ok()),
            _ => {}
        }
    }
    let t = t.ok_or("the Stripe-Signature header has no timestamp")?;
    if sigs.is_empty() {
        return Err("the Stripe-Signature header has no v1 signature".into());
    }
    if (now_secs - t).abs() > TOLERANCE_SECS {
        return Err("the webhook's timestamp is outside the 5-minute tolerance".into());
    }
    // The body is hashed once, however many signatures the header lists.
    let mut mac = Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes())
        .map_err(|_| "bad webhook secret")?;
    mac.update(t.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    if sigs.iter().any(|sig| mac.clone().verify_slice(sig).is_ok()) {
        return Ok(());
    }
    Err("no signature matches".into())
}

/// The header Stripe would send for `body` at `t` (tests and fakes).
pub fn sign(secret: &str, body: &[u8], t: i64) -> String {
    let mut mac = Hmac::<roll_crypto::sha2::Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{t}.").as_bytes());
    mac.update(body);
    format!("t={t},v1={}", hex::encode(mac.finalize().into_bytes()))
}

const MAX_BODY: usize = 1 << 20;

/// roll's mark on Checkout's page, which Stripe fetches.
const ICON: &str = "https://roll.sh/apple-touch-icon.png";

/// The version of Stripe's API these calls are written for, whatever the account's default is.
/// The webhook endpoint is made with the same one (docs/billing.md, "Turning it on").
pub const API_VERSION: &str = "2026-12-16.endive";

/// Stripe's API, form-encoded, with the secret key as bearer.
pub struct Http {
    secret_key: String,
    portal: Option<String>,
    api_url: String,
    http: reqwest::Client,
}

impl Http {
    pub fn new(c: &StripeConfig) -> Result<Http, String> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Http {
            secret_key: c.secret_key.clone(),
            portal: c.portal.clone(),
            api_url: c.api_url.trim_end_matches('/').to_string(),
            http,
        })
    }

    async fn post(
        &self,
        path: &str,
        form: &[(&str, String)],
        idempotency_key: Option<&str>,
    ) -> Result<Value, StripeError> {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str())))
            .finish();
        let mut req = self
            .http
            .post(format!("{}{path}", self.api_url))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        if let Some(k) = idempotency_key {
            req = req.header("idempotency-key", k);
        }
        self.send(req).await
    }

    async fn send(&self, req: reqwest::RequestBuilder) -> Result<Value, StripeError> {
        let req = req.bearer_auth(&self.secret_key).header("stripe-version", API_VERSION);
        let failed =
            |e: reqwest::Error| StripeError(format!("Stripe is unreachable: {}", e.without_url()));
        let mut resp = req.send().await.map_err(failed)?;
        let status = resp.status();
        let mut bytes = Vec::new();
        while let Some(c) = resp.chunk().await.map_err(failed)? {
            if bytes.len() + c.len() > MAX_BODY {
                return Err(StripeError("Stripe's answer is too large".into()));
            }
            bytes.extend_from_slice(&c);
        }
        let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if !status.is_success() {
            let msg: String = v["error"]["message"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(300)
                .collect();
            return Err(StripeError(format!("Stripe answered {status}: {msg}")));
        }
        Ok(v)
    }

    fn field(v: &Value, name: &str) -> Result<String, StripeError> {
        v[name]
            .as_str()
            .map(String::from)
            .ok_or_else(|| StripeError(format!("Stripe's answer has no {name}")))
    }
}

#[async_trait]
impl Stripe for Http {
    async fn create_customer(
        &self,
        account: &str,
        idempotency_key: &str,
    ) -> Result<String, StripeError> {
        let v = self
            .post(
                "/v1/customers",
                &[("metadata[roll_account]", account.to_string())],
                Some(idempotency_key),
            )
            .await?;
        Self::field(&v, "id")
    }

    async fn checkout(&self, c: &Checkout) -> Result<String, StripeError> {
        let mut form = vec![
            ("mode", "subscription".to_string()),
            ("customer", c.customer.clone()),
            ("line_items[0][price]", c.price.clone()),
            ("line_items[0][quantity]", "1".into()),
            ("success_url", c.success_url.clone()),
            ("cancel_url", c.cancel_url.clone()),
            ("client_reference_id", c.account.clone()),
            // No list of ways to pay: Stripe shows every one that's on and works for the buyer
            // (`scripts/stripe-setup.mjs` turns them on).
            // In dollars, as the prices and the overage are: not in the buyer's own currency with
            // Stripe's conversion fee on top.
            ("adaptive_pricing[enabled]", "false".into()),
            ("branding_settings[display_name]", "roll".into()),
            ("branding_settings[icon][type]", "url".into()),
            ("branding_settings[icon][url]", ICON.into()),
            ("branding_settings[background_color]", "#000000".into()),
            ("branding_settings[button_color]", "#000000".into()),
            ("branding_settings[border_style]", "rounded".into()),
            // Paid plans are for businesses (the terms, "Paying for roll"): the buyer names theirs,
            // gives its VAT number if it has one, and agrees to the terms.
            ("name_collection[business][enabled]", "true".into()),
            ("tax_id_collection[enabled]", "true".into()),
            ("billing_address_collection", "required".into()),
            ("customer_update[name]", "auto".into()),
            ("customer_update[address]", "auto".into()),
            ("consent_collection[terms_of_service]", "required".into()),
            (
                "custom_text[terms_of_service_acceptance][message]",
                format!("I'm buying this for a business, and I agree to [roll's terms]({}).", c.terms_url),
            ),
            // Plans run with the calendar month, as usage does: the first payment is for the days
            // left of this one.
            ("subscription_data[billing_cycle_anchor]", c.renews.to_string()),
            ("subscription_data[proration_behavior]", if c.starts_then { "none" } else { "create_prorations" }.into()),
            ("custom_text[submit][message]", c.note.clone()),
            (
                "subscription_data[metadata][roll_account]",
                c.account.clone(),
            ),
        ];
        if let Some(at) = c.expires {
            form.push(("expires_at", at.to_string()));
        }
        let v = self.post("/v1/checkout/sessions", &form, None).await?;
        Self::field(&v, "url")
    }

    async fn portal(&self, customer: &str, return_url: &str) -> Result<String, StripeError> {
        let mut form = vec![("customer", customer.to_string()), ("return_url", return_url.to_string())];
        if let Some(c) = &self.portal {
            form.push(("configuration", c.clone()));
        }
        let v = self.post("/v1/billing_portal/sessions", &form, None).await?;
        Self::field(&v, "url")
    }

    async fn charge(&self, c: &Charge) -> Result<Charged, StripeError> {
        let mut form = vec![
            ("customer", c.customer.clone()),
            ("currency", "usd".into()),
            // Stripe tries again by itself when it isn't paid.
            ("auto_advance", "true".into()),
            ("collection_method", "charge_automatically".into()),
            ("pending_invoice_items_behavior", "exclude".into()),
            ("metadata[roll_account]", c.account.clone()),
            ("metadata[roll_period]", c.period.clone()),
        ];
        if let Some(pm) = &c.payment_method {
            form.push(("default_payment_method", pm.clone()));
        }
        let made = match self.post("/v1/invoices", &form, Some(&c.idempotency_key)).await {
            // What the plan was paid with was taken off since: the customer's default pays, or
            // nothing does and it's owed.
            Err(StripeError(why)) if c.payment_method.is_some() && why.starts_with("Stripe answered 400") => {
                form.retain(|(k, _)| *k != "default_payment_method");
                self.post("/v1/invoices", &form, Some(&format!("{}-default", c.idempotency_key))).await?
            }
            made => made?,
        };
        let invoice = Self::field(&made, "id")?;
        let item = [
            ("customer", c.customer.clone()),
            ("invoice", invoice.clone()),
            ("amount", c.cents.to_string()),
            ("currency", "usd".into()),
            ("description", c.description.clone()),
            ("metadata[roll_account]", c.account.clone()),
            ("metadata[roll_period]", c.period.clone()),
        ];
        self.post("/v1/invoiceitems", &item, Some(&format!("{}-item", c.idempotency_key))).await?;
        // A card that's refused is an error here, and so is an invoice an earlier try already
        // paid: what it is now says which.
        let tried = self.post(&format!("/v1/invoices/{invoice}/pay"), &[("off_session", "true".into())], None).await;
        let now = match tried {
            Ok(v) => v,
            Err(e) => {
                let v = self.send(self.http.get(format!("{}/v1/invoices/{invoice}", self.api_url))).await?;
                if v["status"] == "draft" || (v["status"] == "open" && v["attempt_count"].as_i64().unwrap_or(0) == 0) {
                    return Err(e);
                }
                v
            }
        };
        Ok(Charged { invoice, paid: now["status"] == "paid" })
    }

    async fn customer_of(&self, charge: &str) -> Result<Option<String>, StripeError> {
        if !charge.starts_with("ch_") && !charge.starts_with("py_") || !charge.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Ok(None);
        }
        let v = self.send(self.http.get(format!("{}/v1/charges/{charge}", self.api_url))).await?;
        Ok(v["customer"].as_str().map(String::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_checks_its_secret_body_and_time() {
        let body = br#"{"id":"evt_1"}"#;
        let h = sign("whsec_x", body, 1_000);
        assert!(verify("whsec_x", &h, body, 1_000).is_ok());
        assert!(verify("whsec_x", &h, body, 1_300).is_ok());
        assert!(
            verify("whsec_x", &h, body, 1_301).is_err(),
            "past the tolerance"
        );
        assert!(
            verify("whsec_y", &h, body, 1_000).is_err(),
            "another secret"
        );
        assert!(
            verify("whsec_x", &h, br#"{"id":"evt_2"}"#, 1_000).is_err(),
            "another body"
        );
        assert!(verify("whsec_x", "t=1000", body, 1_000).is_err());
        // Any of those the header lists, as while a secret is replaced.
        let (_, sig) = h.split_once(',').unwrap();
        assert!(verify("whsec_x", &format!("t=1000,v1=00,{sig}"), body, 1_000).is_ok());
        assert!(verify("whsec_x", "t=1000,v1=00,v1=", body, 1_000).is_err());
    }

    #[test]
    fn both_secrets_or_neither() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        assert!(StripeConfig::from_lookup(env(&[])).unwrap().is_none());
        assert!(
            StripeConfig::from_lookup(env(&[("ROLL_STRIPE_SECRET_KEY", "sk_test_1")])).is_err()
        );
        let c = StripeConfig::from_lookup(env(&[
            ("ROLL_STRIPE_SECRET_KEY", "sk_test_1"),
            ("ROLL_STRIPE_WEBHOOK_SECRET", "whsec_1"),
            ("ROLL_STRIPE_PRICE_PRO", "price_pro"),
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(c.prices.get("pro").map(String::as_str), Some("price_pro"));
        let d = format!("{c:?}");
        assert!(!d.contains("sk_test_1") && !d.contains("whsec_1"), "{d}");
    }
}
