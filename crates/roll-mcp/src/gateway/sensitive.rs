//! Sensitive data in an upstream's calls (docs/mcp.md, "Sensitive data in the gateway"), as
//! Lasso's Presidio masking and Cloudflare's portal DLP find it, with roll's own deterministic
//! detectors ([`roll_auth::sensitive`]: cards, IBANs, emails in bulk, SSNs, national ids).
//!
//! - **On what goes out**, beside the credential guard: a call's arguments are scanned and what's
//!   found is counted in the audit log. Never refused: tools that send mail and take payments are
//!   meant to be sent addresses and cards.
//! - **On what comes back**, before anyone reads it: the upstream's kinds to mask
//!   ([`Upstream::mask`], opt-in) are masked first, so the hook, the recording and the model only
//!   ever read `[card ••••1234]`; then what was found is counted in the audit log and said in the
//!   route's envelope (`sensitive`), which `/v1/mcp` reads to mark the grant `private` for the
//!   flow guard. Text only: pictures and blobs are counted as `unscanned`.
//! - **Never a value.** Audit rows and answers carry kinds and counts; nothing is logged.

use super::{Gateway, hook, recording::Seen};
use roll_access::upstreams::SensitiveAudit;
use roll_auth::sensitive::{self, Findings};
use serde_json::Value;

impl Gateway {
    /// What a call sends out, counted in the audit log and toward its record (`seen`) when it
    /// holds sensitive data. It never stops the call.
    pub(super) async fn screen_arguments(&self, c: &hook::Call<'_>, seen: &mut Option<Seen>) {
        // Arguments aren't an answer: no shape in them is a content block's bytes.
        let found = sensitive::scan_at(c.arguments, sensitive::At::Inside);
        Seen::found(seen, &found);
        self.sensitive_audit(c, "arguments", &found, Vec::new()).await;
    }

    /// An upstream's answer as it may be read: its kinds to mask masked in place, what it held
    /// counted in the audit log and toward its record (`seen`), and what it held (for the
    /// envelope).
    pub(super) async fn screen_answer(&self, c: &hook::Call<'_>, answer: &mut Value, seen: &mut Option<Seen>) -> Findings {
        let found = sensitive::mask(answer, &c.up.mask);
        Seen::found(seen, &found);
        let masked = c.up.mask.iter().filter(|k| found.counts.contains_key(k)).map(|k| k.as_str()).collect();
        self.sensitive_audit(c, "answer", &found, masked).await;
        found
    }

    async fn sensitive_audit(&self, c: &hook::Call<'_>, found_in: &'static str, found: &Findings, masked: Vec<&'static str>) {
        if found.is_empty() {
            return;
        }
        let grant = roll_auth::Grant::on(c.ext);
        let (upstream, name, method) = (c.up.id.clone(), c.name.to_string(), c.method.to_string());
        let (counts, unscanned) = (found.counts_json(), found.unscanned);
        let call = c.ext.get::<roll_auth::AuditRow>().map(|r| r.0.clone());
        let (grant_id, grant_name) = (grant.map(|g| g.id.to_string()), grant.map(|g| g.name.to_string()));
        let user = c.ext.get::<roll_auth::SignedIn>().map(|p| p.user.clone()).or_else(|| grant.and_then(|g| g.user.as_deref().map(str::to_string)));
        let access = self.access.clone();
        let _ = tokio::task::spawn_blocking(move || {
            access.sensitive_audit(SensitiveAudit {
                upstream: &upstream,
                name: &name,
                method: &method,
                found_in,
                counts,
                unscanned,
                masked,
                call: call.as_deref(),
                grant_id: grant_id.as_deref(),
                grant_name: grant_name.as_deref(),
                user: user.as_deref(),
            })
        })
        .await;
    }
}

/// What the route's envelope says it found (`sensitive`, `{kind: count}`), when it found any:
/// roll's own field beside the upstream's, so an upstream can't claim or hide a finding.
pub(super) fn said(envelope: &mut Value, found: &Findings) {
    if !found.is_empty() {
        envelope["sensitive"] = found.counts_json();
    }
}
