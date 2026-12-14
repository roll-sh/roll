//! `roll run --fallback FILE` (docs/secrets.md, "Running through an outage"): every successful
//! fetch also writes the values to `FILE`, encrypted, and when rolld can't be reached `roll run`
//! starts from it. A deploy or a cron job keeps starting through an outage; a revoked token or a
//! refused request never falls back.
//!
//! The file is JSON: `{v, project, environment, path, fetched_at, salt, nonce, ct}`. The key is
//! HKDF-SHA256 of the secret [`keys`] picks, with the file's own salt and info `roll-fallback-v1`;
//! AES-256-GCM seals the values with everything else in the file as associated data, so none of it
//! can be swapped or edited.
//!
//! A dynamic credential (a lease's) is kept only until its lease ends ([`lease_ends`], under
//! [`LEASE_ENDS`] among the values), and never served after: an outage doesn't make a short-lived
//! credential outlive what roll issued it for. A file from before has no ends, and reads as it did.

use roll_crypto::aead::Aes256Gcm;
use anyhow::{Context, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::Path;

const INFO: &[u8] = b"roll-fallback-v1";

/// What a file is for: which values, fetched when.
#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
pub struct Header {
    pub v: u8,
    /// The project as `roll run` was asked for it (`-p`, or empty for the token's own): a file kept
    /// for one project can't stand in when another is asked for, even when rolld can't say which.
    pub asked: String,
    pub project: String,
    pub environment: String,
    pub path: String,
    /// Unix ms.
    pub fetched_at: i64,
}

#[derive(Serialize, Deserialize)]
struct File {
    #[serde(flatten)]
    header: Header,
    salt: String,
    nonce: String,
    ct: String,
}

/// A secret a file's key comes from. Never printed: its `Debug` says nothing.
pub struct Key(zeroize::Zeroizing<String>);

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    pub fn new(secret: impl Into<String>) -> Key {
        Key(zeroize::Zeroizing::new(secret.into()))
    }
}

/// The secrets a file's key may come from, the one to write with first: `ROLL_FALLBACK_KEY`; else,
/// with `roll login`'s credential for `api`, the login's own fallback secret (kept with it, so a
/// login that can't be refreshed in an outage still opens the file), then its access token (what a
/// file written before that opens with); else the token in use (`ROLL_TOKEN`).
pub fn keys(api: &str, token: Option<&str>) -> anyhow::Result<Vec<Key>> {
    match std::env::var("ROLL_FALLBACK_KEY").ok().filter(|k| !k.trim().is_empty()) {
        // A file can be copied and tried offline: no key a person would choose.
        Some(k) if k.trim().chars().count() < 32 => bail!("ROLL_FALLBACK_KEY is at least 32 characters (openssl rand -base64 32)"),
        Some(k) => Ok(vec![Key::new(k)]),
        None => match crate::login::fallback_secret(api) {
            Some(login) => Ok(std::iter::once(login.map(Key::new)?).chain(token.map(Key::new)).collect()),
            None => Ok(vec![Key::new(token.context("--fallback needs ROLL_TOKEN, a `roll login`, or ROLL_FALLBACK_KEY (a workload identity's tokens change at every login)")?)]),
        },
    }
}

fn cipher(secret: &Key, salt: &[u8]) -> Aes256Gcm {
    let mut key = zeroize::Zeroizing::new([0u8; 32]);
    roll_crypto::kdf::hkdf_sha256(Some(salt), secret.0.as_bytes(), INFO, key.as_mut());
    Aes256Gcm::new(&key)
}

fn aad(h: &Header) -> Vec<u8> {
    serde_json::to_vec(h).expect("a header serializes")
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::URL_SAFE_NO_PAD
}

/// Write `values` for `header` to `file`: a new file beside it, 0600 (owner-only on Windows), renamed over the old one.
pub fn write(file: &Path, secret: &Key, header: Header, values: &Map<String, Value>) -> anyhow::Result<()> {
    let mut salt = [0u8; 16];
    roll_crypto::random(&mut salt);
    let plain = zeroize::Zeroizing::new(serde_json::to_vec(values)?);
    let sealed = cipher(secret, &salt).seal(&aad(&header), &plain);
    let (nonce, ct) = sealed.split_at(roll_crypto::aead::NONCE);
    let out = File { header, salt: b64().encode(salt), nonce: b64().encode(nonce), ct: b64().encode(ct) };
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir).with_context(|| format!("writing next to {}", file.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    // On Windows, owner-only before anything is in it, as every other private file `roll` writes.
    #[cfg(windows)]
    crate::sys::acl::private(tmp.as_file()).with_context(|| format!("making {} private", tmp.path().display()))?;
    std::io::Write::write_all(&mut tmp, &serde_json::to_vec(&out)?)?;
    tmp.persist(file).with_context(|| format!("writing {}", file.display()))?;
    Ok(())
}

/// The file's header, before it's opened (which project it is for when rolld can't say).
pub fn header(file: &Path) -> anyhow::Result<Header> {
    let f: File = serde_json::from_slice(&std::fs::read(file).with_context(|| format!("reading {}", file.display()))?).context("the fallback file isn't one")?;
    Ok(f.header)
}

/// The values in `file`, if it is for `want` (but its time) and opens with one of `keys`, and isn't
/// older than `max_age_ms` at `now` (Unix ms).
pub fn read(file: &Path, keys: &[Key], want: &Header, now: i64, max_age_ms: i64) -> anyhow::Result<(Map<String, Value>, Header)> {
    let f: File = serde_json::from_slice(&std::fs::read(file).with_context(|| format!("reading {}", file.display()))?).context("the fallback file isn't one")?;
    let h = &f.header;
    if h.v != 1 || (h.asked.as_str(), h.project.as_str(), h.environment.as_str(), h.path.as_str()) != (want.asked.as_str(), want.project.as_str(), want.environment.as_str(), want.path.as_str()) {
        bail!("{} is for {} {}:{}, not this", file.display(), h.project, h.environment, h.path);
    }
    if now - h.fetched_at > max_age_ms {
        bail!("{} is from {} minutes ago, older than --fallback-max-age", file.display(), (now - h.fetched_at) / 60_000);
    }
    let unb64 = |s: &str| b64().decode(s).context("the fallback file is damaged");
    let (salt, nonce, ct) = (unb64(&f.salt)?, unb64(&f.nonce)?, unb64(&f.ct)?);
    let Ok(nonce) = <[u8; roll_crypto::aead::NONCE]>::try_from(nonce.as_slice()) else { bail!("the fallback file is damaged") };
    let plain = keys.iter().find_map(|k| cipher(k, &salt).open_with_nonce(&nonce, &aad(h), &ct)).ok_or_else(|| anyhow::anyhow!("{} doesn't open with this credential (or ROLL_FALLBACK_KEY), or was changed", file.display()))?;
    let values: Map<String, Value> = serde_json::from_slice(&plain).context("the fallback file is damaged")?;
    Ok((values, f.header))
}

/// Where `roll run`'s file keeps its dynamic credentials' [`lease_ends`] among the values: no
/// variable's name or `roll://…` reference is spelt so.
pub const LEASE_ENDS: &str = "roll:lease_ends";

/// When each of a values answer's dynamic credentials (`dynamic`, ending with their lease) ends,
/// in Unix ms, for a fallback file that never serves one past it. The answer says when each lease
/// ends (`lease_ends`) but not whose it is, so each takes the soonest: one renewed since ends
/// later, and the file errs early. With no end said (a server before `lease_ends`), 0: never kept.
pub fn lease_ends(dynamic: impl IntoIterator<Item = String>, ends: impl IntoIterator<Item = i64>) -> std::collections::BTreeMap<String, i64> {
    let soonest = ends.into_iter().min().unwrap_or(0);
    dynamic.into_iter().map(|k| (k, soonest)).collect()
}

/// [`lease_ends`] of a values answer as JSON.
pub fn lease_ends_of(answer: &Value) -> std::collections::BTreeMap<String, i64> {
    let dynamic = answer["dynamic"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string);
    lease_ends(dynamic, answer["lease_ends"].as_object().into_iter().flatten().filter_map(|(_, t)| t.as_i64()))
}

/// Why a fallback leaves a key out: it's a dynamic credential whose lease ended at `end`.
pub fn ended(end: i64, now: i64) -> String {
    format!("a dynamic credential whose lease ended {} minutes ago: roll issues a new one once it answers", (now - end).max(0) / 60_000)
}

/// `72h`, `30m`, `7d`, or seconds.
pub fn duration_ms(s: &str) -> anyhow::Result<i64> {
    let (n, unit) = s.trim().split_at(s.trim().find(|c: char| !c.is_ascii_digit()).unwrap_or(s.trim().len()));
    let n: i64 = n.parse().with_context(|| format!("{s} isn't a duration (72h, 30m, 7d)"))?;
    let unit = match unit {
        "" | "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => bail!("{s} isn't a duration (72h, 30m, 7d)"),
    };
    Ok(n.saturating_mul(unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(at: i64) -> Header {
        Header { v: 1, asked: "shop".into(), project: "prj_a".into(), environment: "production".into(), path: "/".into(), fetched_at: at }
    }

    #[test]
    fn a_fallback_opens_only_with_its_key_for_its_environment_and_while_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("prod.fallback");
        let values: Map<String, Value> = serde_json::from_str(r#"{"DB_URL":"postgres://db/shop"}"#).unwrap();
        let (token, other) = (Key::new("rlt_token"), Key::new("rlt_other"));
        write(&file, &token, header(1_000), &values).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(!std::fs::read_to_string(&file).unwrap().contains("postgres://"), "values are sealed");
        let day = 86_400_000;
        let (got, h) = read(&file, std::slice::from_ref(&token), &header(0), 1_000 + 60_000, day).unwrap();
        assert_eq!((got, h.fetched_at), (values.clone(), 1_000));
        assert!(read(&file, std::slice::from_ref(&other), &header(0), 2_000, day).is_err(), "another token");
        // A file written with an older key opens while that key is still offered after the new one.
        assert_eq!(read(&file, &[Key::new("rlt_new"), Key::new("rlt_token")], &header(0), 2_000, day).unwrap().0, values);
        assert!(read(&file, std::slice::from_ref(&token), &Header { environment: "staging".into(), ..header(0) }, 2_000, day).is_err(), "another environment");
        assert!(read(&file, std::slice::from_ref(&token), &Header { asked: "billing".into(), ..header(0) }, 2_000, day).is_err(), "another project asked for");
        assert!(read(&file, std::slice::from_ref(&token), &header(0), 1_000 + 2 * day, day).is_err(), "too old");
        assert_eq!(format!("{token:?}"), "Key(..)");
        // Its header can't be edited to look fresher: it's bound to the values.
        let edited = std::fs::read_to_string(&file).unwrap().replace("\"fetched_at\":1000", "\"fetched_at\":2000");
        std::fs::write(&file, edited).unwrap();
        assert!(read(&file, &[token], &header(0), 3_000, day).is_err(), "edited");
        assert_eq!(duration_ms("72h").unwrap(), 72 * 3_600_000);
        assert!(duration_ms("soon").is_err());
    }
}
