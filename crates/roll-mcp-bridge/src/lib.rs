//! The bridge's source, as a stdio upstream's image builds it (`rustc` on [`SOURCE`], std only:
//! no crate is fetched, so nothing unpinned stands between roll's gateway and the server's
//! credential). The program is `bridge.rs`; its tests run with `cargo test -p roll-mcp-bridge`.

/// `bridge.rs`, whole: what the gateway puts in a stdio upstream's tree beside its Dockerfile.
pub const SOURCE: &str = include_str!("bridge.rs");

/// Its name in that tree (`apps_build::mcp_stdio` copies it from there).
pub const FILE: &str = "roll-mcp-bridge.rs";

/// The variable the bridge reads its caller's bearer from (`$ROLL_BRIDGE_TOKEN`, at least
/// [`TOKEN_MIN`] bytes): the gateway sets it on the service, sealed, and sends it on every request.
/// The server's own process never gets it.
pub const TOKEN_VAR: &str = "ROLL_BRIDGE_TOKEN";
pub const TOKEN_MIN: usize = 32;

/// Where a package's build writes what it installed (`apps_build::mcp_stdio::PACKAGES_FILE`),
/// which the bridge reads once, before the server starts, and answers on [`PACKAGES_PATH`].
pub const PACKAGES_FILE: &str = "/opt/roll/packages.json";
pub const PACKAGES_PATH: &str = "/roll/packages";

#[cfg(test)]
mod tests {
    /// `bridge.rs` is built alone in the image, so it spells the token's name and length again.
    #[test]
    fn the_bridge_reads_the_token_the_gateway_sets() {
        assert!(super::SOURCE.contains(&format!("const TOKEN_VAR: &str = \"{}\";", super::TOKEN_VAR)));
        assert!(super::SOURCE.contains(&format!("const TOKEN_MIN: usize = {};", super::TOKEN_MIN)));
        assert!(super::SOURCE.contains(&format!("const PACKAGES_FILE: &str = \"{}\";", super::PACKAGES_FILE)));
        assert!(super::SOURCE.contains(&format!("const PACKAGES_PATH: &str = \"{}\";", super::PACKAGES_PATH)));
    }
}
