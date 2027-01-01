//! Cloudflare for SaaS custom hostnames (docs/apps/README.md, "Networking"): on the fleet a
//! custom domain is a custom hostname on the site zone, whose certificate Cloudflare issues over
//! HTTP DCV and renews at its edge once the customer's CNAME points at the fallback origin
//! (`up.<site>`). Traffic reaches the edge from Cloudflare with the custom hostname as SNI and
//! `Host`; the edge answers it with the fallback origin's certificate
//! ([`crate::tls::CertStore::set_unknown_name`]).
//!
//! rolld adapts this to roll apps' certificate seam; nothing here knows roll apps. Only call it
//! with hostnames roll apps has accepted, and only [`crate::domains::acceptable`] ones are sent.

use crate::acme::{Cloudflare, short};
use crate::domains::acceptable;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A custom hostname's certificate, as Cloudflare reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostnameCert {
    /// Waiting for DCV or issuance, or for Cloudflare to see whose the name is.
    Pending(Pending),
    /// It answers, over HTTPS.
    Issued,
    Failed(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pending {
    /// Cloudflare's reason when it gives one (never that the name has no CNAME yet: roll apps
    /// looks at its DNS itself).
    pub why: Option<String>,
    /// The TXT record (name, value) that says whose the name is where it can't have a CNAME: an
    /// apex whose DNS answers with the target's addresses (ALIAS, ANAME). Cloudflare issues the
    /// certificate without it, and answers 403 there until it has seen it. Not needed where a
    /// CNAME is seen.
    pub proof: Option<(String, String)>,
}

#[derive(serde::Deserialize)]
struct CustomHostname {
    id: String,
    hostname: String,
    /// The hostname's own state: it answers only once this is `active` too.
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    ownership_verification: Option<Ownership>,
    #[serde(default)]
    ssl: Option<Ssl>,
    #[serde(default)]
    verification_errors: Vec<String>,
}

#[derive(serde::Deserialize)]
struct Ownership {
    name: String,
    value: String,
}

#[derive(serde::Deserialize)]
struct Ssl {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    validation_errors: Vec<ValidationError>,
}

#[derive(serde::Deserialize)]
struct ValidationError {
    #[serde(default)]
    message: String,
}

#[derive(serde::Deserialize)]
struct Deleted {
    #[allow(dead_code)]
    id: String,
}

/// Not a reason to show: every new hostname has it until Cloudflare looks again.
const NO_CNAME: &str = "does not CNAME to this zone";
/// What it says of a name whose own zone is on Cloudflare too, with addresses there.
const USES_CLOUDFLARE: &str = "The hostname is using Cloudflare";

impl CustomHostname {
    fn ssl_status(&self) -> &str {
        self.ssl.as_ref().and_then(|s| s.status.as_deref()).unwrap_or("initializing")
    }

    fn cert(&self) -> HostnameCert {
        let ssl = self.ssl.iter().flat_map(|s| s.validation_errors.iter().map(|e| e.message.as_str()));
        let reason = ssl.chain(self.verification_errors.iter().map(String::as_str)).find(|m| !m.is_empty() && !m.contains(NO_CNAME)).map(|m| match m.contains(USES_CLOUDFLARE) {
            true => "its DNS is on Cloudflare, where the name needs a CNAME, not addresses or a TXT record".to_string(),
            false => short(m, 300),
        });
        let status = self.status.as_deref().unwrap_or("pending");
        if matches!(status, "blocked" | "pending_blocked") {
            return HostnameCert::Failed(reason.unwrap_or_else(|| "Cloudflare doesn't allow this name".into()));
        }
        match self.ssl_status() {
            "active" if matches!(status, "active" | "active_redeploying") => HostnameCert::Issued,
            s @ ("expired" | "deleted" | "inactive" | "deactivating" | "pending_deletion") => HostnameCert::Failed(reason.unwrap_or_else(|| format!("the certificate is {s}"))),
            s if s.ends_with("timed_out") => HostnameCert::Failed(reason.unwrap_or_else(|| format!("Cloudflare gave up: {s}"))),
            _ => {
                let proof = self.ownership_verification.as_ref().filter(|_| status != "active" && status != "active_redeploying");
                HostnameCert::Pending(Pending { why: reason, proof: proof.map(|o| (short(&o.name, 300), short(&o.value, 300))) })
            }
        }
    }
}

/// How a certificate is asked for, and asked for again.
fn ssl() -> serde_json::Value {
    serde_json::json!({ "method": "http", "type": "dv", "settings": { "min_tls_version": "1.2" } })
}

/// How long until Cloudflare is asked to look again, for a hostname that has waited `waited`.
/// Cloudflare looks less and less often, up to 4 hours apart, so a record added late would wait
/// for hours.
fn again_after(waited: Duration) -> Duration {
    (waited / 10).clamp(Duration::from_secs(60), Duration::from_secs(900))
}

/// An id Cloudflare returned, before it goes in a path.
fn hostname_id(id: &str) -> anyhow::Result<&str> {
    anyhow::ensure!(!id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'), "Cloudflare: a custom hostname id that isn't one");
    Ok(id)
}

/// Custom hostnames on one zone.
pub struct CustomHostnames {
    cf: Arc<Cloudflare>,
    /// The site zone's name (`roll.site`).
    zone: String,
    /// roll's own zones: never sent.
    refuse: Vec<String>,
    /// The hostnames that wait: since when, and when Cloudflare last was asked to look.
    waiting: Mutex<HashMap<String, (Instant, Instant)>>,
}

impl std::fmt::Debug for CustomHostnames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomHostnames").field("zone", &self.zone).finish_non_exhaustive()
    }
}

impl CustomHostnames {
    /// `zone`: the zone the fallback origin is on; `refuse`: roll's own zones.
    pub fn new(cf: Arc<Cloudflare>, zone: &str, refuse: Vec<String>) -> Self {
        Self { cf, zone: zone.trim_matches('.').to_ascii_lowercase(), refuse, waiting: Mutex::default() }
    }

    async fn zone_id(&self) -> anyhow::Result<String> {
        self.cf.zone_id(&self.zone).await?.ok_or_else(|| anyhow::anyhow!("Cloudflare: no zone {} (does the token see it?)", self.zone))
    }

    fn check(&self, host: &str) -> anyhow::Result<()> {
        anyhow::ensure!(acceptable(host, &self.refuse), "{host:?} isn't a hostname roll sends to Cloudflare");
        Ok(())
    }

    async fn find(&self, zone: &str, host: &str) -> anyhow::Result<Option<CustomHostname>> {
        // `acceptable` hostnames are `[a-z0-9.-]`: nothing to escape.
        let url = self.cf.url(&format!("/zones/{zone}/custom_hostnames?hostname={host}"));
        let found: Vec<CustomHostname> = self.cf.call(self.cf.http().get(url), &format!("find custom hostname {host}")).await?;
        Ok(found.into_iter().find(|h| h.hostname.eq_ignore_ascii_case(host)))
    }

    /// Make sure `host` is a custom hostname (HTTP DCV, a DV certificate), creating it if it
    /// isn't, and say where its certificate is.
    pub async fn ensure(&self, host: &str) -> anyhow::Result<HostnameCert> {
        self.check(host)?;
        let zone = self.zone_id().await?;
        if let Some(h) = self.find(&zone, host).await? {
            let cert = h.cert();
            let stalled = h.ssl_status().ends_with("timed_out");
            if (self.due(host, &cert, Instant::now()) || stalled)
                && let Err(e) = self.look_again(&zone, &h.id, host).await
            {
                tracing::debug!(host, error = %e, "edge: Cloudflare wasn't asked to look at a custom hostname again");
            }
            return Ok(cert);
        }
        let body = serde_json::json!({ "hostname": host, "ssl": ssl() });
        let url = self.cf.url(&format!("/zones/{zone}/custom_hostnames"));
        let created: CustomHostname = self.cf.call(self.cf.http().post(url).json(&body), &format!("create custom hostname {host}")).await?;
        Ok(created.cert())
    }

    /// Whether a hostname that waits is due another look ([`again_after`]); one that doesn't wait
    /// is forgotten.
    fn due(&self, host: &str, cert: &HostnameCert, now: Instant) -> bool {
        let mut waiting = self.waiting.lock().unwrap();
        if !matches!(cert, HostnameCert::Pending(_)) {
            waiting.remove(host);
            return false;
        }
        let (since, asked) = waiting.entry(host.to_string()).or_insert((now, now));
        let due = now.duration_since(*asked) >= again_after(now.duration_since(*since));
        if due {
            *asked = now;
        }
        due
    }

    /// A PATCH that changes nothing starts Cloudflare's checks over (its docs' "Real-time
    /// validation"), and a validation that timed out.
    async fn look_again(&self, zone: &str, id: &str, host: &str) -> anyhow::Result<()> {
        let url = self.cf.url(&format!("/zones/{zone}/custom_hostnames/{}", hostname_id(id)?));
        let _: CustomHostname = self.cf.call(self.cf.http().patch(url).json(&serde_json::json!({ "ssl": ssl() })), &format!("check custom hostname {host} again")).await?;
        Ok(())
    }

    /// Delete `host`'s custom hostname, if there is one.
    pub async fn delete(&self, host: &str) -> anyhow::Result<()> {
        self.check(host)?;
        self.waiting.lock().unwrap().remove(host);
        let zone = self.zone_id().await?;
        let Some(h) = self.find(&zone, host).await? else { return Ok(()) };
        let url = self.cf.url(&format!("/zones/{zone}/custom_hostnames/{}", hostname_id(&h.id)?));
        let _: Deleted = self.cf.call(self.cf.http().delete(url), &format!("delete custom hostname {host}")).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostname_that_waits_is_looked_at_again_less_often() {
        let cf = Arc::new(Cloudflare::new("t", "http://127.0.0.1:1").unwrap());
        let saas = CustomHostnames::new(cf, "roll.test", vec![]);
        let waits = HostnameCert::Pending(Pending::default());
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let asked: Vec<u64> = (0..7200).step_by(15).filter(|s| saas.due("a.example.com", &waits, at(*s))).collect();
        assert_eq!(asked[..3], [60, 120, 180], "every minute at first");
        assert!(asked.len() < 45 && asked.windows(2).all(|w| w[1] - w[0] <= 900), "{asked:?}");
        assert!(!saas.due("a.example.com", &HostnameCert::Issued, at(9000)) && saas.waiting.lock().unwrap().is_empty());
    }
}
