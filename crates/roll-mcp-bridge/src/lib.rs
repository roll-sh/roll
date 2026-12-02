//! The bridge's source, as a stdio upstream's image builds it (`rustc` on [`SOURCE`], std only:
//! no crate is fetched, so nothing unpinned stands between roll's gateway and the server's
//! credential). The program is `bridge.rs`; its tests run with `cargo test -p roll-mcp-bridge`.

/// `bridge.rs`, whole: what the gateway puts in a stdio upstream's tree beside its Dockerfile.
pub const SOURCE: &str = include_str!("bridge.rs");

/// Its name in that tree (`apps_build::mcp_stdio` copies it from there).
pub const FILE: &str = "roll-mcp-bridge.rs";
