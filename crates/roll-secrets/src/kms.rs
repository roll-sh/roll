//! Customer-managed keys (docs/secrets.md, "Customer-managed keys"): a project's data key, already
//! sealed by the deployment key, wrapped once more by a KMS key in the customer's own account.
//! Opening it then needs both: roll's deployment key and the customer's key, which they can revoke
//! (or disable) to make the project's values unreadable to roll.
//!
//! Stored as `kms:v1:<key, base64url>:<deployment key id>:<ciphertext, base64>`; the KMS
//! encryption context names roll secrets and the project, so a wrapped key opens for nothing else,
//! and the deployment key's id tells a rotation's progress without asking KMS. An unwrapped key
//! (still sealed by the deployment key) is kept in memory for [`CACHE_TTL`], so a revocation takes
//! effect within that and a request doesn't wait on KMS; a refusal is kept as long, so a revoked
//! project doesn't ask KMS at every request. Changing the wrapping always asks KMS.

use crate::{Error, Result};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an unwrapped data key is kept before KMS is asked again.
pub const CACHE_TTL: Duration = Duration::from_secs(60);
const PREFIX: &str = "kms:v1:";

/// The customer's KMS (rolld: AWS KMS, cross-account). Calls block; errors name the KMS's reason,
/// never key material.
pub trait ProjectKms: Send + Sync {
    /// `plain` encrypted with `key` (a key ARN) for `project`.
    fn encrypt(&self, key: &str, project: &str, plain: &[u8]) -> std::result::Result<Vec<u8>, String>;
    /// What `encrypt` made, decrypted.
    fn decrypt(&self, key: &str, project: &str, ciphertext: &[u8]) -> std::result::Result<zeroize::Zeroizing<Vec<u8>>, String>;
}

/// A key ARN as roll accepts one: an AWS KMS key or alias in some account.
pub fn check_key(key: &str) -> Result<()> {
    let ok = key.len() <= 256 && key.starts_with("arn:aws") && key.split(':').count() >= 6 && (key.contains(":key/") || key.contains(":alias/")) && key.chars().all(|c| c.is_ascii_graphic());
    if ok { Ok(()) } else { Err(Error::BadRequest("a customer-managed key is a KMS key's ARN: arn:aws:kms:<region>:<account>:key/<id> (or alias/<name>)".into())) }
}

/// KMS's codes that mean "no", not "not now": the key is revoked, disabled, gone or not this one.
const DENIALS: &[&str] = &["AccessDeniedException", "DisabledException", "KMSInvalidStateException", "NotFoundException", "InvalidCiphertextException", "IncorrectKeyException", "InvalidKeyUsageException"];

fn kms_error(key: &str, why: String) -> Error {
    if DENIALS.contains(&why.as_str()) {
        Error::KeyDenied(format!("the project's customer-managed key ({key}) refused to open its data key: {why}"))
    } else {
        Error::Unavailable(format!("the project's customer-managed key ({key}) didn't answer: {why}"))
    }
}

/// A wrapped key's parts: the customer's key, the deployment key's id, the ciphertext.
fn parts(stored: &str) -> Option<(String, &str, &str)> {
    let rest = stored.strip_prefix(PREFIX)?;
    let mut it = rest.splitn(3, ':');
    let key = String::from_utf8(URL_SAFE_NO_PAD.decode(it.next()?).ok()?).ok()?;
    Some((key, it.next()?, it.next()?))
}

/// The key a stored data key is wrapped by, if it is.
pub fn wrapped_by(stored: &str) -> Option<String> {
    parts(stored).map(|(k, ..)| k)
}

/// The id of the deployment key sealing a wrapped data key inside, if it is wrapped.
pub fn sealed_by(stored: &str) -> Option<String> {
    parts(stored).map(|(_, id, _)| id.to_string())
}

#[derive(Clone)]
enum Cached {
    Inner(String),
    Denied(String),
}

/// Unwraps stored data keys, caching what it unwrapped (and what KMS refused).
#[derive(Clone, Default)]
pub(crate) struct Unwrapper {
    pub kms: Option<Arc<dyn ProjectKms>>,
    cache: Arc<Mutex<HashMap<String, (Instant, Cached)>>>,
    /// The KMS call under way for each stored key: requests that miss the cache together wait for
    /// one answer rather than each asking KMS (its request quota is shared).
    flights: Arc<Mutex<HashMap<String, Arc<Flight>>>>,
}

/// One KMS call's answer, for whoever waits on it.
#[derive(Default)]
struct Flight {
    answer: Mutex<Option<std::result::Result<String, Error>>>,
    cv: std::sync::Condvar,
}

/// An unwrap's error again, for another waiter (only these come out of [`Unwrapper::inner_fresh`]).
fn again(e: &Error) -> Error {
    match e {
        Error::KeyDenied(why) => Error::KeyDenied(why.clone()),
        Error::Unavailable(why) => Error::Unavailable(why.clone()),
        e => Error::Internal(e.to_string()),
    }
}

/// Answers the flight's waiters and takes it off the map, even if the call panicked.
struct Land<'a> {
    u: &'a Unwrapper,
    stored: &'a str,
    flight: Arc<Flight>,
}

impl Drop for Land<'_> {
    fn drop(&mut self) {
        let mut answer = self.flight.answer.lock().unwrap_or_else(|p| p.into_inner());
        if answer.is_none() {
            *answer = Some(Err(Error::Internal("unwrapping a data key failed".into())));
        }
        drop(answer);
        self.flight.cv.notify_all();
        self.u.flights.lock().unwrap_or_else(|p| p.into_inner()).remove(self.stored);
    }
}

impl Unwrapper {
    pub fn new(kms: Option<Arc<dyn ProjectKms>>) -> Unwrapper {
        Unwrapper { kms, cache: Default::default(), flights: Default::default() }
    }

    fn kms(&self) -> Result<&Arc<dyn ProjectKms>> {
        self.kms.as_ref().ok_or_else(|| Error::Unavailable("this project's data key is wrapped by a customer-managed key, and this server has no KMS".into()))
    }

    /// `stored` as the key ring opens it: as is, or unwrapped by the customer's key (from memory
    /// for up to a minute). One call to KMS per stored key at a time: the requests that miss
    /// together take its answer.
    pub fn inner(&self, project: &str, stored: &str) -> Result<String> {
        if !stored.starts_with(PREFIX) {
            return Ok(stored.to_string());
        }
        if let Some(hit) = self.cached(stored) {
            return hit;
        }
        let (flight, leads) = {
            let mut flights = self.flights.lock().unwrap_or_else(|p| p.into_inner());
            match flights.get(stored) {
                Some(f) => (f.clone(), false),
                None => {
                    let f = Arc::new(Flight::default());
                    flights.insert(stored.to_string(), f.clone());
                    (f, true)
                }
            }
        };
        if !leads {
            let mut answer = flight.answer.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                match answer.as_ref() {
                    Some(Ok(inner)) => return Ok(inner.clone()),
                    Some(Err(e)) => return Err(again(e)),
                    None => {}
                }
                answer = flight.cv.wait(answer).unwrap_or_else(|p| p.into_inner());
            }
        }
        let land = Land { u: self, stored, flight };
        // Another flight may have landed between the cache check and taking this one.
        let res = self.cached(stored).unwrap_or_else(|| self.inner_fresh(project, stored));
        *land.flight.answer.lock().unwrap_or_else(|p| p.into_inner()) = Some(res.as_ref().map(Clone::clone).map_err(again));
        res
    }

    fn cached(&self, stored: &str) -> Option<Result<String>> {
        let (at, c) = self.cache.lock().expect("kms cache").get(stored).cloned()?;
        (at.elapsed() < CACHE_TTL).then(|| match c {
            Cached::Inner(inner) => Ok(inner),
            Cached::Denied(why) => Err(Error::KeyDenied(why)),
        })
    }

    /// `stored` unwrapped by asking KMS now: what changes the wrapping never rides on the cache.
    pub fn inner_fresh(&self, project: &str, stored: &str) -> Result<String> {
        let Some((key, _, ct)) = parts(stored) else {
            return if stored.starts_with(PREFIX) { Err(Error::Internal("a wrapped data key is damaged".into())) } else { Ok(stored.to_string()) };
        };
        let ct = STANDARD.decode(ct).map_err(|_| Error::Internal("a wrapped data key is damaged".into()))?;
        let opened = self.kms()?.decrypt(&key, project, &ct).map_err(|why| kms_error(&key, why));
        let inner = match opened {
            Ok(plain) => String::from_utf8(plain.to_vec()).map_err(|_| Error::Internal("a wrapped data key is damaged".into()))?,
            Err(Error::KeyDenied(why)) => {
                self.cache.lock().expect("kms cache").insert(stored.to_string(), (Instant::now(), Cached::Denied(why.clone())));
                return Err(Error::KeyDenied(why));
            }
            Err(e) => return Err(e),
        };
        self.cache.lock().expect("kms cache").insert(stored.to_string(), (Instant::now(), Cached::Inner(inner.clone())));
        Ok(inner)
    }

    fn sealed(&self, key: &str, project: &str, kek_id: &str, inner: &str) -> Result<String> {
        let ct = self.kms()?.encrypt(key, project, inner.as_bytes()).map_err(|why| kms_error(key, why))?;
        Ok(format!("{PREFIX}{}:{kek_id}:{}", URL_SAFE_NO_PAD.encode(key), STANDARD.encode(ct)))
    }

    /// `inner` (sealed by the deployment key `kek_id`) wrapped by a new customer key for
    /// `project`, after proving roll can use it and that its policy pins the project: a key that
    /// would wrap any project's data key (another customer's, say) is refused.
    pub fn wrap_new(&self, key: &str, project: &str, kek_id: &str, inner: &str) -> Result<String> {
        let kms = self.kms()?;
        let refused = |why: String| Error::BadRequest(format!("roll couldn't use {key}: {why} (its key policy must let roll's role use it with the encryption context roll=secrets, project={project})"));
        // Only a refusal proves the pin: a key that didn't answer (a throttle, a timeout, a 5xx)
        // proves nothing, and binding it would let an unpinned key through once KMS answers.
        let probe = format!("prj_probe_{}", crate::names::new_id("p", 12));
        match kms.encrypt(key, &probe, b"probe") {
            Ok(_) => return Err(Error::BadRequest(format!("{key}'s key policy doesn't pin the project: add the condition kms:EncryptionContext:project = {project}, so the key wraps this project's data key and nothing else's"))),
            Err(why) if DENIALS.contains(&why.as_str()) => {}
            Err(why) => return Err(Error::Unavailable(format!("couldn't check {key}'s key policy (KMS didn't answer: {why}): try again"))),
        }
        let ct = kms.encrypt(key, project, inner.as_bytes()).map_err(refused)?;
        let back = kms.decrypt(key, project, &ct).map_err(refused)?;
        if back.as_slice() != inner.as_bytes() {
            return Err(Error::BadRequest(format!("{key} didn't give back what it encrypted")));
        }
        Ok(format!("{PREFIX}{}:{kek_id}:{}", URL_SAFE_NO_PAD.encode(key), STANDARD.encode(ct)))
    }

    /// The same customer key around an inner key a rotation resealed.
    pub fn rewrap(&self, key: &str, project: &str, kek_id: &str, inner: &str) -> Result<String> {
        self.sealed(key, project, kek_id, inner)
    }

    /// Forget a project's unwrapped key (its wrapping changed).
    pub fn forget(&self, stored: &str) {
        self.cache.lock().expect("kms cache").remove(stored);
    }
}

impl crate::Secrets {
    /// The customer-managed key wrapping `project`'s data key, if one does.
    pub fn kms_key(&self, project: &str, caller: &crate::Caller) -> Result<Option<String>> {
        caller.need(crate::Action::Admin, &crate::Scope::project(project))?;
        self.project(project)?;
        let stored = self.stored_dek(project)?;
        Ok(wrapped_by(&stored))
    }

    /// Wrap `project`'s data key with `key` (checked to encrypt and decrypt first), or, with
    /// `None`, unwrap it back to roll's deployment key alone. The values themselves don't change.
    pub fn set_kms_key(&self, project: &str, key: Option<String>, caller: &crate::Caller) -> Result<Option<String>> {
        caller.need(crate::Action::Admin, &crate::Scope::project(project))?;
        self.project(project)?;
        let stored = self.stored_dek(project)?;
        // Always KMS's answer now, never the cache: a revoked key can't be swapped or removed.
        let inner = self.unwrap.inner_fresh(project, &stored)?;
        let next = match &key {
            Some(k) => {
                check_key(k)?;
                let kek = self.keys.as_ref().map_err(|why| Error::Unavailable(why.clone()))?;
                self.unwrap.wrap_new(k, project, kek.current_id(), &inner)?
            }
            None => inner,
        };
        let now = self.db.now_ms()?;
        let summary = match &key {
            Some(k) => format!("wrapped the project's data key with the customer-managed key {k}"),
            None => match wrapped_by(&stored) {
                Some(k) => format!("unwrapped the project's data key from {k}: roll's deployment key alone seals it"),
                None => return Ok(None),
            },
        };
        self.db.write(|c| {
            // Which deployment key seals it inside isn't known here (a rotation may not have reached
            // it): the sweeper records it (sweep.rs, `reseal_keys`).
            if c.execute("UPDATE projects SET dek = ?, kek_id = NULL WHERE project_id = ? AND dek = ?", [next.as_str(), project, stored.as_str()])? == 0 {
                return Err(Error::Conflict("conflict", "the project's data key changed meanwhile: try again".into()));
            }
            crate::audit::record(c, self.keys()?, project, caller, "project.kms", None, None, &[], &summary, now)
        })?;
        self.unwrap.forget(&stored);
        Ok(key)
    }

    fn stored_dek(&self, project: &str) -> Result<String> {
        Ok(self.db.read(|c| c.query_row("SELECT dek FROM projects WHERE project_id = ?", [project], |r| r.get::<_, String>(0)))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_arn_is_checked_and_read_back_from_a_wrapped_key() {
        assert!(check_key("arn:aws:kms:eu-west-1:123456789012:key/1234abcd-12ab-34cd-56ef-1234567890ab").is_ok());
        assert!(check_key("arn:aws:kms:eu-west-1:123456789012:alias/roll").is_ok());
        assert!(check_key("1234abcd").is_err() && check_key("arn:aws:s3:::bucket").is_err());
        let stored = format!("{PREFIX}{}:0a1b2c3d4e5f:AAAA", URL_SAFE_NO_PAD.encode("arn:aws:kms:eu-west-1:1:key/k"));
        assert_eq!(wrapped_by(&stored).as_deref(), Some("arn:aws:kms:eu-west-1:1:key/k"));
        assert_eq!(sealed_by(&stored).as_deref(), Some("0a1b2c3d4e5f"));
        assert_eq!(wrapped_by("v1:abc"), None);
    }
}
