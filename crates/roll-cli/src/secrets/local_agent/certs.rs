//! `roll secrets agent --cert CA:NAMES=DIR` (docs/secrets.md, "A local agent"): a certificate from
//! one of the project's CAs on disk, renewed before it ends, as Vault Agent's `pkiCert` templates and
//! `step ca renew --daemon` keep one. The agent makes an ECDSA P-256 key here (`roll_crypto`), sends
//! only a CSR to the CA's own `…/cas/{id}/sign` as its login (for its own environment, which a CA
//! listing it signs for with `write` there alone), and writes `cert.pem`, `key.pem` and
//! `chain.pem` into DIR, each atomically. It renews at two thirds of the certificate's life with a
//! fresh key (a key lives no longer than its certificate), retrying with backoff while the one on
//! disk is still valid. The key never leaves the machine and never goes in a log, an error or a
//! `Debug`; nothing here has a `Debug`.

use super::writer::{OnRender, write_atomic};
use super::{Access, roll_status};
use crate::Api;
use crate::secrets::{enc, now_ms};
use anyhow::Context;
use reqwest::Method;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use zeroize::Zeroizing;

/// The most `--cert`s one agent keeps.
pub(super) const MAX_CERTS: usize = 8;
/// The files each writes (cert.pem, key.pem, chain.pem): they count toward `--render`'s cap.
pub(super) const FILES_EACH: usize = 3;
/// The most names one certificate asks for.
const MAX_NAMES: usize = 100;
/// After a failed issue: the first wait, doubled each time up to [`RETRY_MOST`].
const RETRY_FIRST: Duration = Duration::from_secs(5);
const RETRY_MOST: Duration = Duration::from_secs(300);

/// One `--cert`: the CA (its name, or its `ca_…` id), the names, and the directory.
pub(super) struct Spec {
    ca: String,
    names: Vec<String>,
    dir: PathBuf,
    /// How messages name it: `--cert CA:NAMES=DIR`.
    flag: String,
}

impl Spec {
    /// `CA:NAMES=DIR`: the CA up to the first `:` (so an IPv6 name keeps its colons), the names
    /// comma-separated up to the first `=`, the directory after it.
    pub(super) fn parse(s: &str) -> anyhow::Result<Spec> {
        let flag = format!("--cert {s}");
        let shape = || format!("{flag}: CA:NAMES=DIR, the CA's name (or ca_… id), the certificate's names comma-separated, and the directory its cert.pem, key.pem and chain.pem go in");
        let (left, dir) = s.split_once('=').filter(|(l, d)| !l.is_empty() && !d.is_empty()).with_context(shape)?;
        let (ca, names) = left.split_once(':').filter(|(c, n)| !c.trim().is_empty() && !n.is_empty()).with_context(shape)?;
        let names: Vec<String> = names.split(',').map(str::trim).filter(|n| !n.is_empty()).map(str::to_string).collect();
        anyhow::ensure!(!names.is_empty(), "{}", shape());
        anyhow::ensure!(names.len() <= MAX_NAMES, "{flag}: {} names, {MAX_NAMES} at most", names.len());
        // Checked here so a typo stops the agent at start; the CA's policy is roll's to check.
        rcgen::CertificateParams::new(names.clone()).map_err(|e| anyhow::anyhow!("{flag}: a name isn't a DNS name or an IP address ({e})"))?;
        Ok(Spec { ca: ca.trim().to_string(), names, dir: PathBuf::from(dir), flag })
    }

    /// cert.pem, key.pem and chain.pem in its directory.
    pub(super) fn files(&self) -> [PathBuf; FILES_EACH] {
        [self.dir.join("cert.pem"), self.dir.join("key.pem"), self.dir.join("chain.pem")]
    }
}

/// A key made here: PKCS#8 DER, and its public point. No `Debug`: it holds the key.
struct Key {
    pkcs8: Zeroizing<Vec<u8>>,
    public: Vec<u8>,
}

impl Key {
    fn new() -> anyhow::Result<Key> {
        let pkcs8 = roll_crypto::ecdsa::generate_pkcs8();
        let public = roll_crypto::ecdsa::public_key(&pkcs8).context("a P-256 key made here has no public key")?;
        Ok(Key { pkcs8, public })
    }

    /// `-----BEGIN PRIVATE KEY-----` (PKCS#8), as every TLS server reads one.
    fn pem(&self) -> Zeroizing<String> {
        use base64::Engine as _;
        let b64 = Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(&*self.pkcs8));
        let mut out = Zeroizing::new(String::from("-----BEGIN PRIVATE KEY-----\n"));
        for line in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(line).unwrap_or_default());
            out.push('\n');
        }
        out.push_str("-----END PRIVATE KEY-----\n");
        out
    }
}

impl rcgen::PublicKeyData for Key {
    fn der_bytes(&self) -> &[u8] {
        &self.public
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl rcgen::SigningKey for Key {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        roll_crypto::ecdsa::sign(&self.pkcs8, msg, roll_crypto::ecdsa::Format::Der).ok_or(rcgen::Error::RemoteKeyError)
    }
}

/// What `/health` reads: each certificate's end once written, whether its last renewal failed,
/// and a counter moved on every change (so `/health`'s reused answer is dropped).
#[derive(Default)]
pub(super) struct Status {
    each: std::sync::Mutex<Vec<State>>,
    moved: AtomicU64,
}

#[derive(Clone, Copy, Default)]
struct State {
    /// When the certificate on disk ends (ms), once one is written.
    not_after: Option<i64>,
    /// Its last issue failed.
    failing: bool,
}

/// What the certificates say about the agent being ready.
pub(super) enum Ready {
    Ok,
    /// Every one written and valid, but a renewal fails.
    Renewing,
    /// One isn't written yet.
    Writing,
    /// One has ended, and renewing it fails.
    Expired,
}

impl Status {
    pub(super) fn ready(&self) -> Ready {
        let each = self.each.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        if each.iter().any(|s| s.not_after.is_none()) {
            Ready::Writing
        } else if each.iter().any(|s| s.not_after.is_some_and(|end| end <= now)) {
            Ready::Expired
        } else if each.iter().any(|s| s.failing) {
            Ready::Renewing
        } else {
            Ready::Ok
        }
    }

    pub(super) fn moved(&self) -> u64 {
        self.moved.load(Ordering::SeqCst)
    }

    fn set(&self, i: usize, change: impl FnOnce(&mut State)) {
        let mut each = self.each.lock().unwrap_or_else(|e| e.into_inner());
        change(&mut each[i]);
        self.moved.fetch_add(1, Ordering::SeqCst);
    }
}

/// The agent's certificates, each issued and renewed on its own schedule.
pub(super) struct Certs {
    api: Api,
    /// `/v1/secrets/projects/{project}`.
    project: String,
    access: Access,
    /// `--cert-lifetime`, in minutes: none asks for the CA's default.
    lifetime: Option<u64>,
    /// The agent's own environment (`-e`), which each CSR is signed for: a CA that lists it signs
    /// for a login that may write there.
    environment: Option<String>,
    /// A test's hook: renew this long after an issue at the latest (only ever sooner).
    renew_after: Option<Duration>,
    on_render: Option<Arc<OnRender>>,
    each: Vec<Cert>,
    status: Arc<Status>,
}

struct Cert {
    spec: Spec,
    /// The CA's id, once found from its name.
    ca_id: Option<String>,
    /// A cert.pem this agent (or an earlier run) wrote is there: replacing it runs `--on-render`.
    replaces: bool,
    /// When it's issued next, and the wait after the next failure.
    next: tokio::time::Instant,
    backoff: Duration,
}

impl Certs {
    pub(super) fn new(api: Api, project: &str, specs: Vec<Spec>, access: Access, lifetime: Option<u64>, environment: Option<String>, on_render: Option<Arc<OnRender>>) -> Certs {
        let renew_after = std::env::var("ROLL_AGENT_CERT_RENEW_AFTER").ok().and_then(|v| crate::fallback::duration_ms(&v).ok()).map(|ms| Duration::from_millis(ms.max(1000) as u64));
        let status = Arc::new(Status { each: std::sync::Mutex::new(vec![State::default(); specs.len()]), moved: Default::default() });
        let now = tokio::time::Instant::now();
        let each = specs.into_iter().map(|spec| Cert { replaces: spec.files()[0].exists(), spec, ca_id: None, next: now, backoff: RETRY_FIRST }).collect();
        Certs { api, project: format!("/v1/secrets/projects/{}", enc(project)), access, lifetime, environment, renew_after, on_render, each, status }
    }

    pub(super) fn status(&self) -> Arc<Status> {
        self.status.clone()
    }

    /// Issues every certificate once, before the agent answers. roll's refusal (a CA it can't find,
    /// names outside the CA's policy, a login without `write`) stops the agent naming the flag; no
    /// answer from roll leaves that certificate to [`Certs::run`]'s retries, unless `once`, where
    /// anything that isn't written is an error.
    pub(super) async fn first(&mut self, once: bool) -> anyhow::Result<()> {
        for i in 0..self.each.len() {
            if let Err(e) = self.issue(i).await {
                let flag = &self.each[i].spec.flag;
                let refused = roll_status(&e).is_some_and(|s| (400..500).contains(&s) && s != 408 && s != 429);
                anyhow::ensure!(!once && !refused, "{flag}: {e:#}");
                eprintln!("roll secrets agent: {flag}: {e:#}; trying again in {} s", self.each[i].backoff.as_secs());
            }
        }
        Ok(())
    }

    /// Renews each certificate when it's due, for as long as the agent runs.
    pub(super) async fn run(mut self) {
        loop {
            let Some(i) = (0..self.each.len()).min_by_key(|i| self.each[*i].next) else { return };
            tokio::time::sleep_until(self.each[i].next).await;
            if let Err(e) = self.issue(i).await {
                let c = &self.each[i];
                eprintln!("roll secrets agent: {}: renewing: {e:#}; trying again in {} s (the certificate on disk is used until it ends)", c.spec.flag, c.backoff.as_secs());
            }
        }
    }

    /// A new key, a CSR for it signed by the CA, and the three files written; then the next
    /// renewal at two thirds of the certificate's life. A failure leaves the files as they were and
    /// sets the next try after a backoff.
    async fn issue(&mut self, i: usize) -> anyhow::Result<()> {
        let got = self.sign(i).await;
        let c = &mut self.each[i];
        let (not_after, issued) = match got {
            Ok(v) => v,
            Err(e) => {
                c.next = tokio::time::Instant::now() + c.backoff;
                c.backoff = (c.backoff * 2).min(RETRY_MOST);
                self.status.set(i, |s| s.failing = true);
                return Err(e);
            }
        };
        let life = Duration::from_millis((not_after - issued).max(0) as u64);
        let mut renew = (life * 2 / 3).max(Duration::from_secs(1));
        if let Some(r) = self.renew_after {
            renew = renew.min(r);
        }
        c.next = tokio::time::Instant::now() + renew;
        c.backoff = RETRY_FIRST;
        let replaced = std::mem::replace(&mut c.replaces, true);
        self.status.set(i, |s| *s = State { not_after: Some(not_after), failing: false });
        if replaced && let Some(cmd) = &self.on_render {
            cmd.run(&self.each[i].spec.files()).await;
        }
        Ok(())
    }

    /// Signs and writes one certificate: when it ends and when it was answered (ms).
    async fn sign(&mut self, i: usize) -> anyhow::Result<(i64, i64)> {
        let ca = match self.each[i].ca_id.clone() {
            Some(id) => id,
            None => {
                let id = self.ca_id(&self.each[i].spec.ca).await?;
                self.each[i].ca_id = Some(id.clone());
                id
            }
        };
        let spec = &self.each[i].spec;
        let key = Key::new()?;
        let mut params = rcgen::CertificateParams::new(spec.names.clone()).map_err(|e| anyhow::anyhow!("the names: {e}"))?;
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, spec.names[0].as_str());
        let csr = params.serialize_request(&key).and_then(|r| r.pem()).map_err(|e| anyhow::anyhow!("making the CSR: {e}"))?;
        let v = self.api.call(Method::POST, &format!("{}/cas/{}/sign", self.project, enc(&ca)), Some(json!({ "csr": csr, "ttl_minutes": self.lifetime, "environment": self.environment }))).await?;
        let issued = now_ms();
        let text = |k: &str| v[k].as_str().filter(|s| s.contains("-----BEGIN CERTIFICATE-----")).map(str::to_string);
        let cert = text("certificate").context("roll's answer has no certificate")?;
        let chain = text("ca_chain").or_else(|| text("ca")).context("roll's answer has no CA certificate")?;
        let not_after = v["not_after"].as_i64().context("roll's answer doesn't say when the certificate ends")?;
        std::fs::create_dir_all(&spec.dir).with_context(|| format!("making {}", spec.dir.display()))?;
        let [cert_file, key_file, chain_file] = spec.files();
        // One after another, the key just before its certificate: a server that reloads on
        // `--on-render` (after all three) never sees them apart.
        write_atomic(&chain_file, &chain, self.access)?;
        write_atomic(&key_file, &key.pem(), self.access)?;
        write_atomic(&cert_file, &cert, self.access)?;
        let names = v["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        let until = chrono::DateTime::from_timestamp_millis(not_after).map(|t| t.format("%Y-%m-%d %H:%M:%SZ").to_string()).unwrap_or_default();
        eprintln!("roll secrets agent: {}: wrote {} ({names}, until {until}, serial {})", spec.flag, spec.dir.display(), v["serial"].as_str().unwrap_or_default());
        Ok((not_after, issued))
    }

    /// The CA's id: a `ca_…` id as it is, else found by name (which needs `read` on the project).
    async fn ca_id(&self, ca: &str) -> anyhow::Result<String> {
        if ca.starts_with("ca_") {
            return Ok(ca.to_string());
        }
        let list = self.api.call(Method::GET, &format!("{}/cas", self.project), None).await.context("finding the CA by its name (give its ca_… id to skip this)")?;
        let found = list.as_array().into_iter().flatten().find(|a| a["name"] == ca).and_then(|a| a["id"].as_str());
        found.map(str::to_string).with_context(|| format!("the project has no CA named {ca}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CA ends at the first `:`, the names at the first `=`: an IPv6 name keeps its colons.
    #[test]
    fn a_cert_flag_splits_into_its_ca_names_and_directory() {
        let s = Spec::parse("mesh:api.svc.internal, ::1 ,10.0.0.5=/run/tls/a=b").unwrap();
        assert_eq!((s.ca.as_str(), s.names.clone(), s.dir.clone()), ("mesh", vec!["api.svc.internal".to_string(), "::1".into(), "10.0.0.5".into()], PathBuf::from("/run/tls/a=b")));
        for bad in ["mesh=/run/tls", "mesh:=/run/tls", ":api=/run/tls", "mesh:api=", "mesh:api"] {
            assert!(Spec::parse(bad).is_err(), "{bad}");
        }
        // A key's PEM is PKCS#8, whole lines of 64.
        let pem = Key::new().unwrap().pem();
        assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n") && pem.ends_with("-----END PRIVATE KEY-----\n") && pem.lines().all(|l| l.len() <= 64));
    }
}
