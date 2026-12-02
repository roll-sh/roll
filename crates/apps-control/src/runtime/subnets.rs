//! roll apps' Docker networks' addresses: blocks of `ROLL_APPS_NETWORKS` (by default
//! `10.252.0.0/16`), picked by [`roll_net::subnets`], never Docker's default pools (which hold
//! about 30 networks a host, so a node topped out at about 30 environments).
//!
//! Sizes, by what a network can hold (each running container on it takes an address; sidecars,
//! wakers and an instance in its sandbox share one):
//! - an environment's network ([`ENVIRONMENT`], a /24, 254 addresses): one service at
//!   `max_instances`' cap (100) twice over while a deploy overlaps, plus its jobs, sandboxes,
//!   runs, relays and peer;
//! - the node's build network ([`BUILDS`], a /22, 1,022): a running builder per project that
//!   built here, and each rolld's build proxy;
//! - every other ([`SMALL`], a /27, 30): a closed build's, a sandbox's own, a peer's way out and
//!   the metadata probe's hold one or two containers and their link relays.
//!
//! Blocks are taken lowest first (no key), so the small ones pack together instead of breaking
//! up the /24s environments need.

pub use roll_net::subnets::NetworkPool;

pub const ENVIRONMENT: u8 = 24;
pub const BUILDS: u8 = 22;
pub const SMALL: u8 = 27;

/// The setting, in [`roll_net::subnets::RANGES`].
pub const SETTING: &str = "ROLL_APPS_NETWORKS";

/// The default range, `10.252.0.0/16`: 256 environments' networks on a node.
pub fn default_pool() -> NetworkPool {
    parse(roll_net::subnets::RANGES.iter().find(|(n, _)| *n == SETTING).map(|(_, d)| *d).expect("apps' range is listed")).expect("the default parses")
}

/// `ROLL_APPS_NETWORKS`: a range that holds the build network's /22.
pub fn parse(s: &str) -> anyhow::Result<NetworkPool> {
    let pool: NetworkPool = s.parse()?;
    anyhow::ensure!(pool.prefix() <= BUILDS, "{s}: roll apps needs a /{BUILDS} or wider (the node's build network takes a /{BUILDS})");
    Ok(pool)
}

/// Every IPv4 subnet a Docker network on this host holds, whoever made it. A network removed
/// between the list and the inspect (another process's) is one fewer, not a failed read: Docker
/// still prints the others and says "not found" for it.
pub async fn used() -> anyhow::Result<Vec<(u32, u8)>> {
    let ids = super::docker::docker(&["network", "ls", "-q"]).await?;
    let ids: Vec<&str> = ids.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let inspect = tokio::process::Command::new("docker").args(["network", "inspect", "-f", "{{range .IPAM.Config}}{{.Subnet}} {{end}}"]).args(&ids).stdin(std::process::Stdio::null()).kill_on_drop(true).output();
    let out = tokio::time::timeout(std::time::Duration::from_secs(60), inspect).await.map_err(|_| anyhow::anyhow!("docker network inspect didn't finish within 60 s"))??;
    let err = String::from_utf8_lossy(&out.stderr);
    anyhow::ensure!(out.status.success() || err.lines().filter(|l| !l.trim().is_empty()).all(|l| l.contains("not found")), "docker network inspect: {}", err.trim());
    Ok(String::from_utf8_lossy(&out.stdout).split_whitespace().filter_map(roll_net::subnets::cidr).collect())
}

/// Why the node can't run apps on `pool`: it overlaps Postgres' or previews' range, or a route of
/// the host's (a VPN's, a LAN's) other than Docker networks' own.
pub async fn check(pool: &NetworkPool) -> anyhow::Result<()> {
    // Its own as given (a flag or the setting), the others' as set.
    roll_net::subnets::clash(SETTING, |k| if k == SETTING { Some(pool.to_string()) } else { std::env::var(k).ok() }).map_err(anyhow::Error::msg)?;
    if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
        // Docker down: no network of its has a route either.
        let routes = roll_net::subnets::foreign_routes(&table, pool, &used().await.unwrap_or_default());
        anyhow::ensure!(routes.is_empty(), "{SETTING} ({pool}) overlaps this host's route to {}: pick a range the host doesn't route", routes.join(", "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn apps_range_holds_its_build_network() {
        assert_eq!(super::default_pool().to_string(), "10.252.0.0/16");
        assert!(super::parse("10.252.0.0/22").is_ok());
        assert!(super::parse("10.252.0.0/23").is_err(), "too small for the build network");
    }
}
