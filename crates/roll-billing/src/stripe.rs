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
}

/// A month's overage, added to the customer's next invoice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvoiceItem {
    pub customer: String,
    pub cents: i64,
    pub description: String,
    pub account: String,
    pub period: String,
    /// One per account and period: Stripe answers a repeat with the first item.
    pub idempotency_key: String,
}

/// The last invoice of a subscription that ended: what the customer still owes for usage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinalInvoice {
    pub customer: String,
    pub account: String,
    /// What the subscription was paid with; without it Stripe emails the invoice.
    pub payment_method: Option<String>,
    /// One per ended subscription.
    pub idempotency_key: String,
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
    /// The invoice item's id.
    async fn invoice_item(&self, item: &InvoiceItem) -> Result<String, StripeError>;
    /// Charges the customer's invoice items that no subscription will any more: the invoice's id,
    /// or `None` with nothing waiting.
    async fn final_invoice(&self, i: &FinalInvoice) -> Result<Option<String>, StripeError>;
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
        let form = [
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
            (
                "subscription_data[metadata][roll_account]",
                c.account.clone(),
            ),
        ];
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

    async fn invoice_item(&self, i: &InvoiceItem) -> Result<String, StripeError> {
        let form = [
            ("customer", i.customer.clone()),
            ("amount", i.cents.to_string()),
            ("currency", "usd".into()),
            ("description", i.description.clone()),
            ("metadata[roll_account]", i.account.clone()),
            ("metadata[roll_period]", i.period.clone()),
        ];
        let v = self
            .post("/v1/invoiceitems", &form, Some(&i.idempotency_key))
            .await?;
        Self::field(&v, "id")
    }

    async fn final_invoice(&self, i: &FinalInvoice) -> Result<Option<String>, StripeError> {
        // Asked first: Stripe makes an empty invoice when nothing waits.
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs([("customer", i.customer.as_str()), ("pending", "true"), ("limit", "1")])
            .finish();
        let waiting = self.send(self.http.get(format!("{}/v1/invoiceitems?{query}", self.api_url))).await?;
        if waiting["data"].as_array().is_none_or(Vec::is_empty) {
            return Ok(None);
        }
        let mut form = vec![
            ("customer", i.customer.clone()),
            ("currency", "usd".into()),
            ("auto_advance", "true".into()),
            ("pending_invoice_items_behavior", "include".into()),
            ("metadata[roll_account]", i.account.clone()),
        ];
        match &i.payment_method {
            Some(pm) => form.extend([("collection_method", "charge_automatically".into()), ("default_payment_method", pm.clone())]),
            None => form.extend([("collection_method", "send_invoice".into()), ("days_until_due", "14".into())]),
        }
        let v = self.post("/v1/invoices", &form, Some(&i.idempotency_key)).await?;
        Self::field(&v, "id").map(Some)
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
