//! Ed25519 (FIPS 186-5): `ed25519-dalek` in an ordinary build, the module's in a FIPS build
//! (aws-lc's FIPS 3.0 module has it inside its boundary, self-tested). Signatures are
//! deterministic, so both builds sign the same bytes with the same seed.

use zeroize::Zeroizing;

/// An Ed25519 key from its 32-byte seed. `Debug` names nothing.
pub struct SigningKey {
    seed: Zeroizing<[u8; 32]>,
    #[cfg(not(feature = "fips"))]
    key: ed25519_dalek::SigningKey,
    #[cfg(feature = "fips")]
    key: aws_lc_rs::signature::Ed25519KeyPair,
}

impl std::fmt::Debug for SigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SigningKey(..)")
    }
}

impl SigningKey {
    pub fn from_bytes(seed: &[u8; 32]) -> SigningKey {
        #[cfg(not(feature = "fips"))]
        let key = ed25519_dalek::SigningKey::from_bytes(seed);
        #[cfg(feature = "fips")]
        let key = aws_lc_rs::signature::Ed25519KeyPair::from_seed_unchecked(seed).expect("any 32 bytes are an Ed25519 seed");
        SigningKey { seed: Zeroizing::new(*seed), key }
    }

    /// A new random key.
    pub fn generate() -> SigningKey {
        let seed = Zeroizing::new(crate::random_array::<32>());
        SigningKey::from_bytes(&seed)
    }

    /// The seed.
    pub fn to_bytes(&self) -> Zeroizing<[u8; 32]> {
        self.seed.clone()
    }

    /// The public key.
    pub fn public(&self) -> [u8; 32] {
        #[cfg(not(feature = "fips"))]
        return self.key.verifying_key().to_bytes();
        #[cfg(feature = "fips")]
        {
            use aws_lc_rs::signature::KeyPair as _;
            self.key.public_key().as_ref().try_into().expect("32 bytes")
        }
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        #[cfg(not(feature = "fips"))]
        {
            use ed25519_dalek::Signer as _;
            self.key.sign(msg).to_bytes()
        }
        #[cfg(feature = "fips")]
        self.key.sign(msg).as_ref().try_into().expect("64 bytes")
    }
}

/// Whether `sig` is `public`'s signature of `msg`.
pub fn verify(public: &[u8; 32], msg: &[u8], sig: &[u8]) -> bool {
    crate::ring::signature::UnparsedPublicKey::new(&crate::ring::signature::ED25519, public).verify(msg, sig).is_ok()
}
