//! SHA-2: RustCrypto's `sha2` in an ordinary build; in a FIPS build the same names (`Sha256`,
//! `Digest`, `digest`…) on the module's SHA-2, with every `digest` trait RustCrypto's types have,
//! so `Sha256::digest(x)`, `new()`/`update`/`finalize()`, `Output` and `io::Write` read the same.

pub use ::sha2::digest;
pub use ::sha2::digest::Digest;

/// SHA-512/224 (a masking function of roll nosql's): RustCrypto's in every build, since aws-lc-rs
/// has no SHA-512/224 (docs/secrets.md, "A FIPS build": left).
pub use ::sha2::Sha512_224;

#[cfg(not(feature = "fips"))]
pub use ::sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_256};

#[cfg(feature = "fips")]
pub use fips::{Sha224, Sha256, Sha384, Sha512, Sha512_256};

/// What [`crate::hmac::Hmac`] needs of a hash in a FIPS build: the module's HMAC for it.
#[cfg(feature = "fips")]
pub trait ModuleHash: digest::OutputSizeUser + digest::core_api::BlockSizeUser + Clone + 'static {
    const HMAC: aws_lc_rs::hmac::Algorithm;
}

#[cfg(feature = "fips")]
mod fips {
    use super::digest::{self, FixedOutput, FixedOutputReset, HashMarker, Output, OutputSizeUser, Reset, Update, consts};
    use aws_lc_rs::digest::{Context, SHA224, SHA256, SHA384, SHA512, SHA512_256};

    macro_rules! hash {
        ($name:ident, $alg:ident, $hmac:expr, $out:ty, $block:ty) => {
            hash!($name, $alg, $out, $block);
            impl super::ModuleHash for $name {
                const HMAC: aws_lc_rs::hmac::Algorithm = $hmac;
            }
        };
        ($name:ident, $alg:ident, $out:ty, $block:ty) => {
            #[derive(Clone)]
            pub struct $name(Context);

            impl Default for $name {
                fn default() -> Self {
                    $name(Context::new(&$alg))
                }
            }
            impl std::fmt::Debug for $name {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str(concat!(stringify!($name), " { .. }"))
                }
            }
            impl HashMarker for $name {}
            impl OutputSizeUser for $name {
                type OutputSize = $out;
            }
            impl digest::core_api::BlockSizeUser for $name {
                type BlockSize = $block;
            }
            impl Update for $name {
                fn update(&mut self, data: &[u8]) {
                    self.0.update(data);
                }
            }
            impl FixedOutput for $name {
                fn finalize_into(self, out: &mut Output<Self>) {
                    out.copy_from_slice(self.0.finish().as_ref());
                }
            }
            impl Reset for $name {
                fn reset(&mut self) {
                    *self = $name::default();
                }
            }
            impl FixedOutputReset for $name {
                fn finalize_into_reset(&mut self, out: &mut Output<Self>) {
                    std::mem::take(self).finalize_into(out);
                }
            }
            impl std::io::Write for $name {
                fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                    self.0.update(buf);
                    Ok(buf.len())
                }
                fn flush(&mut self) -> std::io::Result<()> {
                    Ok(())
                }
            }
        };
    }

    hash!(Sha224, SHA224, aws_lc_rs::hmac::HMAC_SHA224, consts::U28, consts::U64);
    hash!(Sha256, SHA256, aws_lc_rs::hmac::HMAC_SHA256, consts::U32, consts::U64);
    hash!(Sha384, SHA384, aws_lc_rs::hmac::HMAC_SHA384, consts::U48, consts::U128);
    hash!(Sha512, SHA512, aws_lc_rs::hmac::HMAC_SHA512, consts::U64, consts::U128);
    // No HMAC: the module has no HMAC-SHA-512/256, and nothing in roll asks for one.
    hash!(Sha512_256, SHA512_256, consts::U32, consts::U128);
}
