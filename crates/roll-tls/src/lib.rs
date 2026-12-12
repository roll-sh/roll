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
        // Everything outside TLS (roll-crypto) is on the module too, jsonwebtoken included.
        roll_crypto::require_fips()?;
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

    /// The AWS SDK makes its own TLS config: rustls' aws-lc provider, cut to its own list of
    /// cipher suites. In a FIPS build that provider is rustls' FIPS one (its suites and key
    /// exchanges are only the module's approved ones), so the SDK's subset is FIPS too.
    #[cfg(feature = "fips")]
    #[test]
    fn the_aws_sdks_provider_is_fips_in_a_fips_build() {
        require_fips().unwrap();
        let p = rustls::crypto::aws_lc_rs::default_provider();
        assert!(p.fips());
        assert!(p.cipher_suites.iter().all(|s| s.fips()) && p.kx_groups.iter().all(|k| k.fips()));
    }

    /// A TLS config whose provider is made right there (`ring::default_provider()`) would stay on
    /// ring in a FIPS build: every one outside tests passes its choice to [`provider`] instead.
    #[test]
    fn every_tls_config_takes_its_provider_from_roll_tls() {
        // A test runner, linked into neither rolld nor roll.
        const NOT_SHIPPED: &[&str] = &["search-yaml"];
        let crates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut found = Vec::new();
        let mut walk = vec![crates.to_path_buf()];
        while let Some(dir) = walk.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                let rel = path.strip_prefix(crates).unwrap().to_string_lossy().to_string();
                if path.is_dir() {
                    let top = rel.split('/').next().unwrap_or_default();
                    if !NOT_SHIPPED.contains(&top) && !rel.ends_with("/tests") && !rel.ends_with("/target") && rel != "roll-tls" {
                        walk.push(path);
                    }
                } else if rel.contains("/src/") && rel.ends_with(".rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    // Everything from the first test module on is tests.
                    let code = text.split("#[cfg(test)]").next().unwrap_or_default();
                    for (n, line) in code.lines().enumerate() {
                        if ["ring::default_provider()", "aws_lc_rs::default_provider()", "ring::sign::any_supported_type"].iter().any(|p| line.contains(p)) {
                            found.push(format!("{rel}:{}", n + 1));
                        }
                    }
                }
            }
        }
        assert!(found.is_empty(), "TLS providers made outside roll_tls::provider (FIPS builds would keep them): {found:?}");
    }
}
