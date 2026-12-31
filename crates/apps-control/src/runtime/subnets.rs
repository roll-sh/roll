//! roll apps' Docker networks' addresses: blocks of `ROLL_APPS_NETWORKS` (by default
//! [`NETWORKS`], `10.252.0.0/16`), picked by [`roll_net::subnets`], never Docker's default pools
//! (which hold about 30 networks a host, so a node topped out at about 30 environments).
//!
//! Sizes, by what a network can hold (each running container on it takes an address; sidecars,
//! wakers and an instance in its sandbox share one):
//! - an environment's network ([`ENVIRONMENT`], a /24, 254 addresses): one service at
//!   `max_instances`' cap (100) twice over while a deploy overlaps, plus its jobs, sandboxes,
//!   runs, relays and peer;
//! - a project's builder's ([`BUILDER`], a /28, 14): its builder and its rolld's build proxy and
//!   layer cache relays, one network a project that built here (a /16 holds 4,096 of them, less
//!   the environments' /24s);
//! - every other ([`SMALL`], a /27, 30): a closed build's, a sandbox's own, a peer's way out and
//!   the metadata probe's hold one or two containers and their link relays.
//!
//! Blocks are taken lowest first (no key), so the small ones pack together instead of breaking
//! up the /24s environments need.

use std::future::Future;

pub use roll_net::subnets::{Pool as NetworkPool, gateway};

pub const ENVIRONMENT: u8 = 24;
pub const BUILDER: u8 = 28;
pub const SMALL: u8 = 27;

/// The setting naming apps' range.
pub const SETTING: &str = "ROLL_APPS_NETWORKS";

/// The default range, `10.252.0.0/16`: 256 environments' networks on a node.
pub const NETWORKS: NetworkPool = NetworkPool::of([10, 252, 0, 0], 16);

/// The other products' ranges, their settings and defaults (Postgres' `compute::NETWORKS`,
/// previews' `runtime::NETWORKS`): apps' must overlap neither.
const OTHERS: [(&str, &str); 2] = [("ROLL_PG_COMPUTE_NETWORKS", "10.251.0.0/16"), ("ROLL_PREVIEWS_NETWORKS", "10.253.0.0/16")];

/// The narrowest range apps takes: four environments' networks, or builders' and sandboxes'.
const NARROWEST: u8 = 22;

/// `ROLL_APPS_NETWORKS`: a range of at least a /22 ([`NARROWEST`]).
pub fn parse(s: &str) -> Result<NetworkPool, String> {
    let pool: NetworkPool = s.parse()?;
    if pool.free(NARROWEST, None, &[]).is_none() {
        return Err(format!("{s}: roll apps needs a /{NARROWEST} or wider (an environment's network takes a /{ENVIRONMENT}, and builders and sandboxes take more)"));
    }
    Ok(pool)
}

/// Every IPv4 subnet a Docker network on this host holds, whoever made it. A network removed
/// between the list and the inspect (another process's) is one fewer, not a failed read: Docker
/// still prints the others and says "not found" for it. Any other error fails the read.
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
    Ok(roll_net::subnets::parse(&String::from_utf8_lossy(&out.stdout)))
}

/// Make a network on a free `/size` of `pool` (the lowest): `used` reads every network's subnet
/// on the host, `create` runs `docker network create` with the subnet it's given. One pick at a
/// time in this process; another process (a second rolld, another product) can take the subnet
/// between the look and the create, which Docker refuses ("Pool overlaps"), so it looks again.
/// Any other error is the caller's (an "already exists" among them).
pub async fn create<U, UFut, F, Fut, T>(pool: &NetworkPool, size: u8, mut used: U, mut create: F) -> anyhow::Result<T>
where
    U: FnMut() -> UFut,
    UFut: Future<Output = anyhow::Result<Vec<(u32, u8)>>>,
    F: FnMut(String) -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    static PICKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = PICKING.lock().await;
    for _ in 0..8 {
        let Some(subnet) = pool.free(size, None, &used().await?) else { anyhow::bail!("no /{size} left in {pool} ({SETTING}): remove networks nothing uses, or give it a wider range") };
        match create(subnet).await {
            Err(e) if e.to_string().contains("overlaps") => continue,
            r => return r,
        }
    }
    anyhow::bail!("no free /{size} in {pool} after 8 tries: other networks kept taking them")
}

/// Why the node can't run apps on `pool`: it overlaps Postgres' or previews' range, or a route of
/// the host's (a VPN's, a LAN's) other than Docker networks' own.
pub async fn check(pool: &NetworkPool) -> anyhow::Result<()> {
    clash(pool, |k| std::env::var(k).ok()).map_err(anyhow::Error::msg)?;
    if let Ok(table) = std::fs::read_to_string("/proc/net/route") {
        // Docker down: no network of its has a route either.
        let routes = foreign_routes(&table, pool, &used().await.unwrap_or_default());
        anyhow::ensure!(routes.is_empty(), "{SETTING} ({pool}) overlaps this host's route to {}: pick a range the host doesn't route", routes.join(", "));
    }
    Ok(())
}

fn range(pool: &NetworkPool) -> (u32, u8) {
    roll_net::subnets::cidr(&pool.to_string()).expect("a pool prints as a range")
}

fn overlap(a: (u32, u8), b: (u32, u8)) -> bool {
    let len = a.1.min(b.1);
    let m = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    a.0 & m == b.0 & m
}

/// Why `pool` can't be apps' range: it overlaps another product's, as `env` sets it (unset: the
/// default).
fn clash(pool: &NetworkPool, env: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    for (name, default) in OTHERS {
        let theirs = env(name).filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string());
        if roll_net::subnets::cidr(theirs.trim()).is_some_and(|t| overlap(range(pool), t)) {
            return Err(format!("{SETTING} ({pool}) overlaps {name} ({theirs}): give each product a range of its own"));
        }
    }
    Ok(())
}

/// Routes in `table` (`/proc/net/route`) that reach into `pool`, other than the default route
/// and the subnets in `docker` (Docker networks' own): a container there couldn't reach what the
/// host routes to. As `a.b.c.d/len on <interface>`. Its numbers are the kernel's bytes in network
/// order, printed as the host's native integer.
fn foreign_routes(table: &str, pool: &NetworkPool, docker: &[(u32, u8)]) -> Vec<String> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok().map(|n| u32::from_be_bytes(n.to_ne_bytes()));
    let routes = table.lines().skip(1).filter_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        let (dest, m) = (hex(f.get(1)?)?, hex(f.get(7)?)?);
        Some((f[0], (dest & m, m.leading_ones() as u8)))
    });
    routes.filter(|(_, r)| r.1 > 0 && overlap(range(pool), *r) && !docker.contains(r)).map(|(dev, (s, len))| format!("{}/{len} on {dev}", std::net::Ipv4Addr::from(s))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use roll_net::subnets::cidr;
    use std::sync::Mutex;

    #[test]
    fn apps_range_holds_its_build_network_and_clears_the_others() {
        assert_eq!(parse("10.252.0.0/16"), Ok(NETWORKS));
        assert!(parse("10.252.0.0/22").is_ok());
        assert!(parse("10.252.0.0/23").is_err(), "narrower than a /22");
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        assert_eq!(clash(&NETWORKS, env(&[])), Ok(()), "the defaults don't overlap");
        let e = clash(&parse("10.250.0.0/15").unwrap(), env(&[])).unwrap_err();
        assert!(e.contains("ROLL_PG_COMPUTE_NETWORKS"), "{e}");
        assert!(clash(&NETWORKS, env(&[("ROLL_PREVIEWS_NETWORKS", "10.0.0.0/8")])).is_err());
        let n = |ip: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(ip));
        let row = |dev: &str, dest: [u8; 4], m: [u8; 4]| format!("{dev}\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n", n(dest), n(m));
        let table = format!("Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n{}{}{}{}", row("eth0", [0, 0, 0, 0], [0, 0, 0, 0]), row("wg0", [10, 252, 8, 0], [255, 255, 248, 0]), row("br-1", [10, 252, 0, 0], [255, 255, 255, 0]), row("eth1", [192, 168, 1, 0], [255, 255, 255, 0]));
        assert_eq!(foreign_routes(&table, &NETWORKS, &[cidr("10.252.0.0/24").unwrap()]), ["10.252.8.0/21 on wg0"], "the default route and Docker's own networks don't count");
    }

    #[tokio::test]
    async fn a_subnet_taken_meanwhile_is_tried_again() {
        // Another process makes 10.252.0.0/24 between our look and our create.
        let host = Mutex::new(Vec::<(u32, u8)>::new());
        let tried = Mutex::new(Vec::new());
        let made = create(
            &NETWORKS,
            ENVIRONMENT,
            || async { Ok(host.lock().unwrap().clone()) },
            |subnet| {
                tried.lock().unwrap().push(subnet.clone());
                let first = tried.lock().unwrap().len() == 1;
                if first {
                    host.lock().unwrap().push(cidr(&subnet).unwrap());
                }
                async move { if first { anyhow::bail!("invalid pool request: Pool overlaps with other one on this address space") } else { Ok(subnet) } }
            },
        )
        .await
        .unwrap();
        assert_eq!(made, "10.252.1.0/24");
        assert_eq!(*tried.lock().unwrap(), ["10.252.0.0/24", "10.252.1.0/24"]);
        let e = create(&NETWORKS, SMALL, || async { Ok(Vec::new()) }, |_| async { anyhow::Result::<()>::Err(anyhow::anyhow!("network with name x already exists")) }).await.unwrap_err();
        assert!(e.to_string().contains("already exists"), "any other error is the caller's");
        let e = create(&NETWORKS, SMALL, || async { Ok(vec![cidr("10.252.0.0/16").unwrap()]) }, |s| async { Ok(s) }).await.unwrap_err();
        assert!(e.to_string().contains("10.252.0.0/16"), "a full range says so: {e}");
    }
}
