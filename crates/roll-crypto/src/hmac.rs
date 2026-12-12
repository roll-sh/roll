//! HMAC: RustCrypto's `hmac` in an ordinary build; in a FIPS build `Hmac<Sha256>` (and 224, 384,
//! 512) on the module's HMAC, with the `Mac` trait RustCrypto's has (`new_from_slice`, `update`,
//! `finalize().into_bytes()`, `verify_slice` in constant time).

pub use ::hmac::digest;
pub use ::hmac::Mac;

#[cfg(not(feature = "fips"))]
pub use ::hmac::Hmac;

#[cfg(feature = "fips")]
pub use fips::Hmac;

/// `key`'s HMAC-SHA256 of `msg`.
pub fn sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut m = <Hmac<crate::sha2::Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

/// Whether `tag` is `key`'s HMAC-SHA256 of `msg`, in constant time.
pub fn sha256_verify(key: &[u8], msg: &[u8], tag: &[u8]) -> bool {
    let mut m = <Hmac<crate::sha2::Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(msg);
    m.verify_slice(tag).is_ok()
}

#[cfg(feature = "fips")]
mod fips {
    use crate::sha2::ModuleHash;
    use ::hmac::digest::crypto_common::KeySizeUser;
    use ::hmac::digest::{self, FixedOutput, FixedOutputReset, InvalidLength, Key, KeyInit, MacMarker, Output, OutputSizeUser, Reset, Update};
    use std::marker::PhantomData;

    /// HMAC over one of the module's hashes.
    pub struct Hmac<D: ModuleHash> {
        key: aws_lc_rs::hmac::Key,
        ctx: aws_lc_rs::hmac::Context,
        hash: PhantomData<D>,
    }

    impl<D: ModuleHash> Clone for Hmac<D> {
        fn clone(&self) -> Self {
            Hmac { key: self.key.clone(), ctx: self.ctx.clone(), hash: PhantomData }
        }
    }

    impl<D: ModuleHash> std::fmt::Debug for Hmac<D> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("Hmac { .. }")
        }
    }

    impl<D: ModuleHash> KeySizeUser for Hmac<D> {
        type KeySize = <D as digest::core_api::BlockSizeUser>::BlockSize;
    }

    impl<D: ModuleHash> KeyInit for Hmac<D> {
        fn new(key: &Key<Self>) -> Self {
            Self::new_from_slice(key).expect("HMAC takes any key length")
        }

        fn new_from_slice(key: &[u8]) -> Result<Self, InvalidLength> {
            let key = aws_lc_rs::hmac::Key::new(D::HMAC, key);
            Ok(Hmac { ctx: aws_lc_rs::hmac::Context::with_key(&key), key, hash: PhantomData })
        }
    }

    impl<D: ModuleHash> Update for Hmac<D> {
        fn update(&mut self, data: &[u8]) {
            self.ctx.update(data);
        }
    }

    impl<D: ModuleHash> OutputSizeUser for Hmac<D> {
        type OutputSize = <D as OutputSizeUser>::OutputSize;
    }

    impl<D: ModuleHash> FixedOutput for Hmac<D> {
        fn finalize_into(self, out: &mut Output<Self>) {
            out.copy_from_slice(self.ctx.sign().as_ref());
        }
    }

    impl<D: ModuleHash> Reset for Hmac<D> {
        fn reset(&mut self) {
            self.ctx = aws_lc_rs::hmac::Context::with_key(&self.key);
        }
    }

    impl<D: ModuleHash> FixedOutputReset for Hmac<D> {
        fn finalize_into_reset(&mut self, out: &mut Output<Self>) {
            let ctx = std::mem::replace(&mut self.ctx, aws_lc_rs::hmac::Context::with_key(&self.key));
            out.copy_from_slice(ctx.sign().as_ref());
        }
    }

    impl<D: ModuleHash> MacMarker for Hmac<D> {}
}
