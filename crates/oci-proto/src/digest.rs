//! Digests (`sha256:<64 lowercase hex>`; other algorithms are refused in v1) and the hasher
//! that computes one over bytes as they stream.

use roll_crypto::sha2::Digest as _;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(String);

/// Why a digest was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DigestError {
    /// Not `<algorithm>:<encoded>`.
    Malformed,
    /// An algorithm roll doesn't take (only sha256).
    Unsupported,
    /// sha256 with something other than 64 lowercase hex characters.
    BadHex,
}

impl Digest {
    pub fn parse(s: &str) -> Result<Digest, DigestError> {
        let (alg, enc) = s.split_once(':').ok_or(DigestError::Malformed)?;
        let alg_ok = !alg.is_empty() && alg.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+._-".contains(&b));
        if !alg_ok || enc.is_empty() || !enc.bytes().all(|b| b.is_ascii_alphanumeric() || b"=_-".contains(&b)) {
            return Err(DigestError::Malformed);
        }
        if alg != "sha256" {
            return Err(DigestError::Unsupported);
        }
        if enc.len() != 64 || !enc.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return Err(DigestError::BadHex);
        }
        Ok(Digest(s.to_string()))
    }

    /// The digest of `bytes`.
    pub fn of(bytes: &[u8]) -> Digest {
        Digest(format!("sha256:{}", hex::encode(roll_crypto::sha2::Sha256::digest(bytes))))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The 64 hex characters.
    pub fn hex(&self) -> &str {
        &self.0["sha256:".len()..]
    }

    /// The tag the referrers API's fallback names it by (`sha256-<hex>`).
    pub fn fallback_tag(&self) -> String {
        format!("sha256-{}", self.hex())
    }
}

impl std::fmt::Display for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// SHA-256 over bytes as they arrive, and how many there were.
#[derive(Clone, Default)]
pub struct Hasher {
    h: roll_crypto::sha2::Sha256,
    len: u64,
}

impl Hasher {
    pub fn new() -> Hasher {
        Hasher::default()
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.h.update(bytes);
        self.len += bytes.len() as u64;
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn finish(self) -> Digest {
        Digest(format!("sha256:{}", hex::encode(self.h.finalize())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMPTY: &str = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn digests_parse_and_refuse() {
        assert_eq!(Digest::parse(EMPTY).unwrap().hex().len(), 64);
        assert_eq!(Digest::of(b""), Digest::parse(EMPTY).unwrap());
        assert_eq!(Digest::parse("sha256"), Err(DigestError::Malformed));
        assert_eq!(Digest::parse(":abc"), Err(DigestError::Malformed));
        assert_eq!(Digest::parse("sha256:"), Err(DigestError::Malformed));
        assert_eq!(Digest::parse("sha256:a b"), Err(DigestError::Malformed));
        assert_eq!(Digest::parse("SHA256:abc"), Err(DigestError::Malformed));
        assert_eq!(Digest::parse(&format!("sha512:{}", "a".repeat(128))), Err(DigestError::Unsupported));
        assert_eq!(Digest::parse(&EMPTY.to_uppercase().replace("SHA256", "sha256")), Err(DigestError::BadHex));
        assert_eq!(Digest::parse("sha256:abc"), Err(DigestError::BadHex));
        assert_eq!(Digest::parse(&format!("sha256:{}", "g".repeat(64))), Err(DigestError::BadHex));
    }

    #[test]
    fn the_hasher_streams() {
        let mut h = Hasher::new();
        h.update(b"hello ");
        h.update(b"world");
        assert_eq!(h.len(), 11);
        assert_eq!(h.finish(), Digest::of(b"hello world"));
    }
}
