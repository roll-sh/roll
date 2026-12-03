//! The rustls crypto provider every part of roll uses (docs/secrets.md, "A FIPS build").
//!
//! In an ordinary build each caller keeps its own choice (ring, or aws-lc-rs), unchanged. Built
//! with rolld's or roll's `fips` feature, every caller gets rustls' FIPS provider on aws-lc-rs's
//! FIPS 140-3 module instead: Cargo unifies this crate's `fips` feature across the build, so no
//! caller needs a feature of its own, and none can opt out.

use std::sync::Arc;
pub use tokio_rustls::rustls;
use rustls::crypto::CryptoProvider;

/// Whether this is a FIPS build.
pub const FIPS: bool = cfg!(feature = "fips");

/// The provider for a TLS config: `ordinary` (the caller's own) in an ordinary build, the FIPS
/// provider in a FIPS build.
pub fn provider(ordinary: fn() -> CryptoProvider) -> Arc<CryptoProvider> {
    #[cfg(feature = "fips")]
    {
        let _ = ordinary;
        Arc::new(rustls::crypto::default_fips_provider())
    }
    #[cfg(not(feature = "fips"))]
    Arc::new(ordinary())
}

/// Make [`provider`] the process's default, for clients that take theirs from there (reqwest,
/// tungstenite, mysql_async, tiberius, `ClientConfig::builder()`). Harmless when one is installed
/// already: in a FIPS build [`require_fips`] installed the FIPS one first.
pub fn install(ordinary: fn() -> CryptoProvider) {
    let _ = Arc::unwrap_or_clone(provider(ordinary)).install_default();
}

/// In a FIPS build, before anything else runs: install the FIPS provider as the process's default,
/// then check that aws-lc's FIPS module is in FIPS mode (its power-on self-tests passed) and that
/// the process's provider is FIPS end to end. An error means: don't start. An ordinary build does
/// nothing.
pub fn require_fips() -> Result<(), String> {
    #[cfg(feature = "fips")]
    {
        let _ = rustls::crypto::default_fips_provider().install_default();
        aws_lc_rs::try_fips_mode().map_err(|e| format!("this is a FIPS build, but aws-lc's FIPS module isn't in FIPS mode ({e}): not starting"))?;
        match CryptoProvider::get_default() {
            Some(p) if p.fips() => {}
            _ => return Err("this is a FIPS build, but the process's TLS provider isn't FIPS: not starting".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fips_build_gives_every_caller_the_fips_provider() {
        require_fips().unwrap();
        // ring is never FIPS: an ordinary build keeps it, a FIPS build replaces it.
        assert_eq!(provider(rustls::crypto::ring::default_provider).fips(), FIPS);
        if FIPS {
            install(rustls::crypto::ring::default_provider);
            assert!(CryptoProvider::get_default().unwrap().fips());
        }
    }
}
