//! `roll secrets agent --cert CA:NAMES=DIR` (docs/secrets.md, "A local agent"): a certificate from
//! one of the project's CAs on disk, renewed before it ends, as Vault Agent's `pkiCert` templates and
//! `step ca renew --daemon` keep one. The agent makes an ECDSA P-256 key here (`roll_crypto`), sends
//! only a CSR to the CA's own `…/cas/{id}/sign` as its login (for its own environment, which a CA
//! listing it signs for with `write` there alone), and writes `cert.pem`, `key.pem` and
//! `chain.pem` into DIR as one set ([`write_set`]). It renews at two thirds of the certificate's
//! own life (its notBefore to its notAfter, counted from when it arrived, so a machine's clock that's
//! off moves nothing) with a fresh key (a key lives no longer than its certificate), retrying with
//! backoff while the one on disk is still valid. The key never leaves the machine and never goes in a log, an error or a
//! `Debug`; nothing here has a `Debug`.

use super::writer::OnRender;
use super::{Access, roll_status};
use crate::Api;
use crate::secrets::{enc, now_ms};
use anyhow::Context;
use reqwest::Method;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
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
/// The soonest a renewal follows an issue, however short the certificate.
const RENEW_FLOOR: Duration = Duration::from_secs(30);
/// The longest the renewals sleep before looking at the wall clock: a machine that was suspended
/// has a monotonic clock that stood still meanwhile.
const WAKE: Duration = Duration::from_secs(30);
/// The directories a set is written in ([`write_set`]): `..cert-` and a random tail.
#[cfg(unix)]
const VERSION_PREFIX: &str = "..cert-";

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
    /// When it's issued next, on the monotonic clock and on the wall clock (ms; whichever comes
    /// first), and the wait after the next failure.
    next: tokio::time::Instant,
    next_wall: i64,
    backoff: Duration,
}

impl Cert {
    fn due(&self, now: tokio::time::Instant, wall: i64) -> bool {
        now >= self.next || wall >= self.next_wall
    }

    /// The next issue `after` from now.
    fn schedule(&mut self, after: Duration) {
        self.next = tokio::time::Instant::now() + after;
        self.next_wall = now_ms().saturating_add(after.as_millis() as i64);
    }
}

impl Certs {
    pub(super) fn new(api: Api, project: &str, specs: Vec<Spec>, access: Access, lifetime: Option<u64>, environment: Option<String>, on_render: Option<Arc<OnRender>>) -> Certs {
        let renew_after = std::env::var("ROLL_AGENT_CERT_RENEW_AFTER").ok().and_then(|v| crate::fallback::duration_ms(&v).ok()).map(|ms| Duration::from_millis(ms.max(1000) as u64));
        let status = Arc::new(Status { each: std::sync::Mutex::new(vec![State::default(); specs.len()]), moved: Default::default() });
        let now = tokio::time::Instant::now();
        let each = specs.into_iter().map(|spec| Cert { replaces: spec.files()[0].exists(), spec, ca_id: None, next: now, next_wall: 0, backoff: RETRY_FIRST }).collect();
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

    /// Renews each certificate when it's due, for as long as the agent runs: when its time has
    /// passed on the monotonic clock or on the wall clock, looked at least every [`WAKE`] (after a
    /// suspend only the wall clock has moved).
    pub(super) async fn run(mut self) {
        loop {
            let now = tokio::time::Instant::now();
            if let Some(i) = (0..self.each.len()).find(|i| self.each[*i].due(now, now_ms())) {
                if let Err(e) = self.issue(i).await {
                    let c = &self.each[i];
                    eprintln!("roll secrets agent: {}: renewing: {e:#}; trying again in {} s (the certificate on disk is used until it ends)", c.spec.flag, c.backoff.as_secs());
                }
                continue;
            }
            let Some(next) = self.each.iter().map(|c| c.next).min() else { return };
            tokio::time::sleep_until(next.min(now + WAKE)).await;
        }
    }

    /// A new key, a CSR for it signed by the CA, and the three files written; then the next
    /// renewal at two thirds of the certificate's own life from now ([`RENEW_FLOOR`] at the
    /// soonest). A failure, or a certificate that has ended by this machine's clock, leaves the
    /// files as they were and sets the next try after a backoff.
    async fn issue(&mut self, i: usize) -> anyhow::Result<()> {
        let got = self.sign(i).await;
        let c = &mut self.each[i];
        let (not_before, not_after) = match got {
            Ok(v) => v,
            Err(e) => {
                c.schedule(c.backoff);
                c.backoff = (c.backoff * 2).min(RETRY_MOST);
                self.status.set(i, |s| s.failing = true);
                return Err(e);
            }
        };
        let life = Duration::from_millis((not_after - not_before).max(0) as u64);
        let mut renew = (life * 2 / 3).max(RENEW_FLOOR);
        if let Some(r) = self.renew_after {
            renew = renew.min(r);
        }
        c.schedule(renew);
        c.backoff = RETRY_FIRST;
        let replaced = std::mem::replace(&mut c.replaces, true);
        self.status.set(i, |s| *s = State { not_after: Some(not_after), failing: false });
        if replaced && let Some(cmd) = &self.on_render {
            cmd.run(&self.each[i].spec.files()).await;
        }
        Ok(())
    }

    /// Signs and writes one certificate: its notBefore and notAfter (ms), as it says itself.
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
        let text = |k: &str| v[k].as_str().filter(|s| s.contains("-----BEGIN CERTIFICATE-----")).map(str::to_string);
        let cert = text("certificate").context("roll's answer has no certificate")?;
        let chain = text("ca_chain").or_else(|| text("ca")).context("roll's answer has no CA certificate")?;
        let (not_before, not_after) = validity(&cert)?;
        let until = chrono::DateTime::from_timestamp_millis(not_after).map(|t| t.format("%Y-%m-%d %H:%M:%SZ").to_string()).unwrap_or_default();
        // A machine whose clock is past the certificate's end: issuing again at once would only
        // make another (and audit it), so it's a failure, tried again after the backoff.
        anyhow::ensure!(not_after > now_ms(), "the certificate roll signed ends {until}, already past by this machine's clock: is the clock right? Nothing was written");
        write_set(&spec.dir, &[("chain.pem", chain.as_bytes()), ("key.pem", key.pem().as_bytes()), ("cert.pem", cert.as_bytes())], self.access)?;
        let names = v["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        eprintln!("roll secrets agent: {}: wrote {} ({names}, until {until}, serial {})", spec.flag, spec.dir.display(), v["serial"].as_str().unwrap_or_default());
        Ok((not_before, not_after))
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

/// A certificate's notBefore and notAfter (ms), read from the certificate itself.
fn validity(pem: &str) -> anyhow::Result<(i64, i64)> {
    let (_, pem) = x509_parser::pem::parse_x509_pem(pem.as_bytes()).map_err(|e| anyhow::anyhow!("roll's certificate isn't PEM: {e}"))?;
    let cert = pem.parse_x509().map_err(|e| anyhow::anyhow!("roll's certificate doesn't parse: {e}"))?;
    let v = cert.validity();
    Ok((v.not_before.timestamp().saturating_mul(1000), v.not_after.timestamp().saturating_mul(1000)))
}

/// `files` (names and contents) in `dir` as one set: a reader sees the old set or the new one,
/// never a key beside another key's certificate, and a write that fails partway (a full disk, a
/// crash) leaves the old set whole.
///
/// On Unix as Kubernetes' atomic writer does: every file is written and synced in a new directory
/// `..cert-…` in `dir` (as open as `dir`; the files 0600, or as `access` says), then one symlink,
/// `..data`, is swapped to it with a rename, and each name in `dir` is a symlink through it
/// (`cert.pem` → `..data/cert.pem`, made once; a directory an older agent wrote held plain files).
/// The sets before it are removed after.
#[cfg(unix)]
fn write_set(dir: &Path, files: &[(&str, &[u8])], access: Access) -> anyhow::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let fail = |what: &str| format!("{what} in {}", dir.display());
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    let version = tempfile::Builder::new().prefix(VERSION_PREFIX).tempdir_in(dir).with_context(|| fail("making a directory for the new files"))?;
    // Made 0700: as open as `dir` is to the files' readers (and `--file-group`'s), never writable
    // by them.
    if let Some(g) = access.group {
        std::os::unix::fs::chown(version.path(), None, Some(g)).with_context(|| format!("giving {} to group {g} (--file-group: the agent's user must be in it)", version.path().display()))?;
    }
    let open = std::fs::metadata(dir).with_context(|| fail("reading the directory's mode"))?.permissions().mode() & 0o755;
    std::fs::set_permissions(version.path(), std::fs::Permissions::from_mode(open)).with_context(|| fail("setting the new files' directory's mode"))?;
    for (name, text) in files {
        let path = version.path().join(name);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).with_context(|| format!("writing {}", path.display()))?;
        access.apply(&f, &path)?;
        f.write_all(text).and_then(|()| f.sync_all()).with_context(|| format!("writing {}", path.display()))?;
    }
    sync_dir(version.path())?;
    // Kept from here: until `..data` names it, the next write removes it.
    let version = version.keep();
    let version_name = version.file_name().context("a directory with no name")?.to_os_string();
    let data = Path::new("..data");
    swap_link(dir, Path::new(&version_name), data).with_context(|| fail("switching ..data to the new files"))?;
    for (name, _) in files {
        let through = data.join(name);
        if std::fs::read_link(dir.join(name)).ok().as_deref() != Some(&*through) {
            swap_link(dir, &through, Path::new(name)).with_context(|| fail(&format!("making {name} a link through ..data")))?;
        }
    }
    sync_dir(dir)?;
    for e in std::fs::read_dir(dir).with_context(|| fail("listing the files"))?.flatten() {
        let name = e.file_name();
        if name != version_name
            && name.to_str().is_some_and(|n| n.starts_with(VERSION_PREFIX))
            && e.file_type().is_ok_and(|t| t.is_dir())
            && let Err(x) = std::fs::remove_dir_all(e.path())
        {
            eprintln!("roll secrets agent: removing an old set, {}: {x}", e.path().display());
        }
    }
    Ok(())
}

/// `dir/name` made a symlink to `target` in one rename (a link beside it, renamed over it).
#[cfg(unix)]
fn swap_link(dir: &Path, target: &Path, name: &Path) -> std::io::Result<()> {
    let mut tmp = name.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = dir.join(format!("..{}", tmp.to_string_lossy()));
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    std::os::unix::fs::symlink(target, &tmp)?;
    std::fs::rename(&tmp, dir.join(name))
}

#[cfg(unix)]
fn sync_dir(dir: &Path) -> anyhow::Result<()> {
    std::fs::File::open(dir).and_then(|d| d.sync_all()).with_context(|| format!("syncing {}", dir.display()))
}

/// Elsewhere (Windows, where a symlink needs a privilege): every file written and synced beside its
/// name before any is renamed over its name, in turn (the key just before its certificate), so a
/// failed write changes nothing. Only a crash between two renames parts them, and the agent issues
/// a new set when it starts again, before it answers.
#[cfg(not(unix))]
fn write_set(dir: &Path, files: &[(&str, &[u8])], access: Access) -> anyhow::Result<()> {
    use std::io::Write;
    let _ = access;
    std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    let mut ready = vec![];
    for (name, text) in files {
        let file = dir.join(name);
        let beside = file.parent().unwrap_or(dir);
        let mut tmp = tempfile::NamedTempFile::new_in(beside).with_context(|| format!("writing next to {}", file.display()))?;
        crate::sys::acl::private(tmp.as_file()).with_context(|| format!("making {} private", tmp.path().display()))?;
        tmp.write_all(text).and_then(|()| tmp.as_file().sync_all()).with_context(|| format!("writing {}", file.display()))?;
        ready.push((tmp, file));
    }
    for (tmp, file) in ready {
        tmp.persist(&file).with_context(|| format!("writing {}", file.display()))?;
    }
    Ok(())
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

    /// A set written over an older agent's plain files replaces them; one that fails partway leaves
    /// the set before it whole, and the next replaces it, leaving nothing of the sets before.
    #[test]
    fn a_set_that_fails_partway_leaves_the_one_before_whole() {
        let dir = tempfile::tempdir().unwrap();
        let access = Access::from(None, None).unwrap();
        let read = |f: &str| std::fs::read_to_string(dir.path().join(f)).unwrap();
        std::fs::write(dir.path().join("cert.pem"), "fake-plain-cert").unwrap();
        write_set(dir.path(), &[("key.pem", b"fake-key-1"), ("cert.pem", b"fake-cert-1")], access).unwrap();
        assert_eq!((read("key.pem"), read("cert.pem")), ("fake-key-1".into(), "fake-cert-1".into()));
        let failed = write_set(dir.path(), &[("key.pem", b"fake-key-2"), ("cert.pem", b"fake-cert-2"), ("no-such-dir/chain.pem", b"fake-chain-2")], access);
        assert!(failed.is_err());
        assert_eq!((read("key.pem"), read("cert.pem")), ("fake-key-1".into(), "fake-cert-1".into()), "the set before, whole");
        write_set(dir.path(), &[("key.pem", b"fake-key-3"), ("cert.pem", b"fake-cert-3")], access).unwrap();
        assert_eq!((read("key.pem"), read("cert.pem")), ("fake-key-3".into(), "fake-cert-3".into()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            names.sort();
            assert_eq!(names.len(), 4, "{names:?}");
            assert!(names[0].starts_with(VERSION_PREFIX) && names[1..] == ["..data", "cert.pem", "key.pem"], "{names:?}");
            assert_eq!(std::fs::metadata(dir.path().join("key.pem")).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }
}
