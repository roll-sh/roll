//! AES by itself, block after block (ECB): RustCrypto's `aes` in an ordinary build, the module's in a
//! FIPS build.
//!
//! It is what other modes are made of, for formats that fix one: roll mysql's `AES_ENCRYPT`, whose
//! mode the client chooses. It protects nothing alone (equal blocks look equal, and nobody notices a
//! change), so nothing of roll's own uses it: that is [`crate::aead`]'s.

/// An AES key of 16, 24 or 32 bytes. `Debug` names nothing.
pub struct AesBlocks(Inner);

pub const BLOCK: usize = 16;

#[cfg(not(feature = "fips"))]
enum Inner {
    Aes128(Box<aes_gcm::aes::Aes128>),
    Aes192(Box<aes_gcm::aes::Aes192>),
    Aes256(Box<aes_gcm::aes::Aes256>),
}

#[cfg(feature = "fips")]
struct Inner {
    encrypt: aws_lc_rs::cipher::EncryptingKey,
    decrypt: aws_lc_rs::cipher::DecryptingKey,
}

impl std::fmt::Debug for AesBlocks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AesBlocks(..)")
    }
}

impl AesBlocks {
    /// `None` for a key of another length.
    pub fn new(key: &[u8]) -> Option<AesBlocks> {
        #[cfg(not(feature = "fips"))]
        {
            use aes_gcm::aes::cipher::KeyInit as _;
            Some(AesBlocks(match key.len() {
                16 => Inner::Aes128(Box::new(aes_gcm::aes::Aes128::new_from_slice(key).ok()?)),
                24 => Inner::Aes192(Box::new(aes_gcm::aes::Aes192::new_from_slice(key).ok()?)),
                32 => Inner::Aes256(Box::new(aes_gcm::aes::Aes256::new_from_slice(key).ok()?)),
                _ => return None,
            }))
        }
        #[cfg(feature = "fips")]
        {
            use aws_lc_rs::cipher::{AES_128, AES_192, AES_256, DecryptingKey, EncryptingKey, UnboundCipherKey};
            let algorithm = match key.len() {
                16 => &AES_128,
                24 => &AES_192,
                32 => &AES_256,
                _ => return None,
            };
            let new = || UnboundCipherKey::new(algorithm, key).ok();
            Some(AesBlocks(Inner { encrypt: EncryptingKey::ecb(new()?).ok()?, decrypt: DecryptingKey::ecb(new()?).ok()? }))
        }
    }

    /// Each block of `data` in its place. Its length is a multiple of [`BLOCK`].
    pub fn encrypt(&self, data: &mut [u8]) {
        assert!(data.len().is_multiple_of(BLOCK), "whole blocks");
        #[cfg(not(feature = "fips"))]
        {
            use aes_gcm::aes::cipher::{BlockEncrypt as _, generic_array::GenericArray};
            for b in data.as_chunks_mut::<BLOCK>().0.iter_mut().map(|b| GenericArray::from_mut_slice(b)) {
                match &self.0 {
                    Inner::Aes128(k) => k.encrypt_block(b),
                    Inner::Aes192(k) => k.encrypt_block(b),
                    Inner::Aes256(k) => k.encrypt_block(b),
                }
            }
        }
        #[cfg(feature = "fips")]
        self.0.encrypt.encrypt(data).expect("whole blocks");
    }

    pub fn decrypt(&self, data: &mut [u8]) {
        assert!(data.len().is_multiple_of(BLOCK), "whole blocks");
        #[cfg(not(feature = "fips"))]
        {
            use aes_gcm::aes::cipher::{BlockDecrypt as _, generic_array::GenericArray};
            for b in data.as_chunks_mut::<BLOCK>().0.iter_mut().map(|b| GenericArray::from_mut_slice(b)) {
                match &self.0 {
                    Inner::Aes128(k) => k.decrypt_block(b),
                    Inner::Aes192(k) => k.decrypt_block(b),
                    Inner::Aes256(k) => k.decrypt_block(b),
                }
            }
        }
        #[cfg(feature = "fips")]
        self.0.decrypt.decrypt(data, aws_lc_rs::cipher::DecryptionContext::None).expect("whole blocks");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FIPS 197, appendix C: one block under a key of each length.
    #[test]
    fn the_standards_own_examples() {
        let key: Vec<u8> = (0..32).collect();
        let plain: Vec<u8> = (0..16).map(|n| n * 0x11).collect();
        for (n, first) in [(16, [0x69, 0xc4, 0xe0, 0xd8]), (24, [0xdd, 0xa9, 0x7c, 0xa4]), (32, [0x8e, 0xa2, 0xb7, 0xca])] {
            let k = AesBlocks::new(&key[..n]).unwrap();
            let mut b = plain.clone();
            k.encrypt(&mut b);
            assert_eq!(b[..4], first);
            k.decrypt(&mut b);
            assert_eq!(b, plain);
        }
        assert!(AesBlocks::new(&key[..20]).is_none());
    }
}
