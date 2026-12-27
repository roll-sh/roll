//! Signed URLs: an HMAC over the method, what's named and when it expires, under a key every node
//! has. The parameters are Azure's (`se`, `sig`), because the toolkit masks `sig` in a job's log
//! (`packages/cache/src/internal/shared/util.ts`).

use roll_crypto::hmac;

pub(crate) struct Signer([u8; 32]);

impl Signer {
    pub fn new(key: [u8; 32]) -> Signer {
        Signer(key)
    }

    /// The query string that lets `method` be used on `name` until `expires` (seconds).
    pub fn sign(&self, method: &str, name: &str, expires: i64) -> String {
        format!("se={expires}&sig={}", hex::encode(hmac::sha256(&self.0, &message(method, name, expires))))
    }

    pub fn verify(&self, method: &str, name: &str, expires: i64, sig: &str, now: i64) -> bool {
        let Ok(sig) = hex::decode(sig) else { return false };
        now < expires && hmac::sha256_verify(&self.0, &message(method, name, expires), &sig)
    }
}

fn message(method: &str, name: &str, expires: i64) -> Vec<u8> {
    format!("ci-cache\n{method}\n{name}\n{expires}").into_bytes()
}
