//! Where roll's Docker networks take their addresses: blocks of ranges of roll's own, one per
//! product, never Docker's default pools.
//!
//! Docker's default pools are shared by every network on the host and hold about 30, a /16 or a
//! /20 each. A network per project or environment took one each, so on 2026-12-01 and 12-02
//! ai-server ran out, and every network Docker made after that, roll's or anyone's, failed with
//! "all predefined address pools have been fully subnetted". Each product now takes blocks of
//! its own range ([`RANGES`]); this module picks them and does no I/O but the one retry loop
//! ([`NetworkPool::create`]). Each product reads the host's networks' subnets itself (its own
//! `docker network inspect`) and passes them in as `used`.

use anyhow::bail;
use std::future::Future;
use std::net::Ipv4Addr;

/// A Postgres project's network, and the default block: 62 addresses.
pub const NETWORK_PREFIX: u8 = 26;

/// Each product's range: its setting and its default. They never overlap, and a product refuses
/// to start when its range overlaps another's ([`clash`]).
pub const RANGES: [(&str, &str); 3] = [("ROLL_PG_COMPUTE_NETWORKS", "10.251.0.0/16"), ("ROLL_APPS_NETWORKS", "10.252.0.0/16"), ("ROLL_PREVIEWS_NETWORKS", "10.253.0.0/16")];

/// An IPv4 range networks take blocks of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetworkPool {
    base: u32,
    prefix: u8,
}

impl std::fmt::Display for NetworkPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.base), self.prefix)
    }
}

impl std::str::FromStr for NetworkPool {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> anyhow::Result<Self> {
        let Some((start, len)) = parse(s.trim()) else { bail!("{s:?} isn't an IPv4 range such as 10.251.0.0/16") };
        if !(8..=NETWORK_PREFIX).contains(&len) {
            bail!("{s}: a range from /8 to /{NETWORK_PREFIX} (each network takes a /{NETWORK_PREFIX} or more)");
        }
        if start & !mask(len) != 0 {
            bail!("{s} doesn't start its range ({}/{len} does)", Ipv4Addr::from(start & mask(len)));
        }
        Ok(Self { base: start, prefix: len })
    }
}

impl NetworkPool {
    /// The range's length (`16` for a /16).
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// The first free /[`NETWORK_PREFIX`] for `key`, avoiding `used` (every network's subnet on
    /// the host). The search starts where `key` hashes to, so two daemons making one key's
    /// network try the same subnet, and Docker lets only one of them have it.
    pub fn free_for(&self, key: &str, used: &[(u32, u8)]) -> Option<String> {
        self.free(NETWORK_PREFIX, Some(key), used)
    }

    /// A free block of `/size` avoiding `used`: from where `key` hashes to, or with no key the
    /// lowest one (networks of mixed sizes then pack from the range's start instead of small ones
    /// scattered over the blocks big ones need).
    pub fn free(&self, size: u8, key: Option<&str>, used: &[(u32, u8)]) -> Option<String> {
        if size < self.prefix || size > 30 {
            return None;
        }
        let slots = 1u32 << (size - self.prefix);
        let first = key.map_or(0, |k| k.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)) % slots);
        (0..slots).map(|i| self.base + (((first + i) % slots) << (32 - size))).find(|&start| !used.iter().any(|&u| overlap((start, size), u))).map(|start| format!("{}/{size}", Ipv4Addr::from(start)))
    }

    /// Whether `subnet` shares an address with the range.
    pub fn overlaps(&self, subnet: (u32, u8)) -> bool {
        overlap((self.base, self.prefix), subnet)
    }

    /// Whether `subnet` (`a.b.c.d/len`) is wholly inside the range.
    pub fn holds(&self, subnet: &str) -> bool {
        cidr(subnet).is_some_and(|(s, len)| len >= self.prefix && s & mask(self.prefix) == self.base)
    }

    /// Make a network on a free `/size` (see [`NetworkPool::free`] for `key`): `used` reads every
    /// network's subnet on the host, `create` runs `docker network create` with the subnet it's
    /// given. One pick at a time in this process (every product's); another process (a second
    /// rolld on the host) can take the subnet between the look and the create, which Docker
    /// refuses ("Pool overlaps"), so it looks again. Any other error is the caller's (an
    /// "already exists" among them).
    pub async fn create<U, UFut, F, Fut, T>(&self, size: u8, key: Option<&str>, mut used: U, mut create: F) -> anyhow::Result<T>
    where
        U: FnMut() -> UFut,
        UFut: Future<Output = anyhow::Result<Vec<(u32, u8)>>>,
        F: FnMut(String) -> Fut,
        Fut: Future<Output = anyhow::Result<T>>,
    {
        static PICKING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _one = PICKING.lock().await;
        for _ in 0..8 {
            let Some(subnet) = self.free(size, key, &used().await?) else { bail!("no /{size} left in {self}: remove networks nothing uses, or give it a wider range") };
            match create(subnet).await {
                Err(e) if e.to_string().contains("overlaps") => continue,
                r => return r,
            }
        }
        bail!("no free /{size} in {self} after 8 tries: other networks kept taking them")
    }
}

/// Why `mine` (one of [`RANGES`]' settings) can't start: its range overlaps another product's.
/// `env` reads settings (unset: the default).
pub fn clash(mine: &str, env: impl Fn(&str) -> Option<String>) -> Result<(), String> {
    let range = |name: &str, default: &str| env(name).filter(|v| !v.trim().is_empty()).unwrap_or_else(|| default.to_string());
    let Some(&(_, default)) = RANGES.iter().find(|(n, _)| *n == mine) else { return Ok(()) };
    let Some(ours) = cidr(&range(mine, default)) else { return Ok(()) };
    for (name, default) in RANGES.iter().filter(|(n, _)| *n != mine) {
        let theirs = range(name, default);
        if cidr(&theirs).is_some_and(|t| overlap(ours, t)) {
            return Err(format!("{mine} ({}) overlaps {name} ({theirs}): give each product a range of its own", range(mine, default)));
        }
    }
    Ok(())
}

/// Routes in `table` (`/proc/net/route`) that reach into `pool`, other than the default route
/// and the subnets in `docker` (Docker networks' own): a container there couldn't reach what the
/// host routes to (a VPN's, a LAN's). As `a.b.c.d/len on <interface>`.
pub fn foreign_routes(table: &str, pool: &NetworkPool, docker: &[(u32, u8)]) -> Vec<String> {
    routes(table).into_iter().filter(|(_, r)| r.1 > 0 && pool.overlaps(*r) && !docker.contains(r)).map(|(dev, (s, len))| format!("{}/{len} on {dev}", Ipv4Addr::from(s))).collect()
}

/// `/proc/net/route`'s routes: (interface, (destination, length)). Its numbers are the kernel's
/// bytes in network order, printed as the host's native integer.
fn routes(table: &str) -> Vec<(String, (u32, u8))> {
    let hex = |s: &str| u32::from_str_radix(s, 16).ok().map(|n| u32::from_be_bytes(n.to_ne_bytes()));
    table
        .lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let (dest, m) = (hex(f.get(1)?)?, hex(f.get(7)?)?);
            Some((f[0].to_string(), (dest & m, m.leading_ones() as u8)))
        })
        .collect()
}

pub fn mask(len: u8) -> u32 {
    if len == 0 { 0 } else { u32::MAX << (32 - len) }
}

fn overlap(a: (u32, u8), b: (u32, u8)) -> bool {
    let m = mask(a.1.min(b.1));
    a.0 & m == b.0 & m
}

fn parse(s: &str) -> Option<(u32, u8)> {
    let (ip, len) = s.split_once('/')?;
    let len: u8 = len.parse().ok().filter(|l| *l <= 32)?;
    Some((u32::from(ip.parse::<Ipv4Addr>().ok()?), len))
}

/// `a.b.c.d/len` as its first address and length (host bits cleared); anything else (IPv6) is
/// `None`.
pub fn cidr(s: &str) -> Option<(u32, u8)> {
    parse(s).map(|(ip, len)| (ip & mask(len), len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn pool(s: &str) -> NetworkPool {
        s.parse().unwrap()
    }

    #[test]
    fn a_key_gets_a_free_slash_26_from_its_hash() {
        let pool = pool("10.251.0.0/16");
        let first = pool.free_for("prj_a", &[]).unwrap();
        assert!(first.starts_with("10.251.") && first.ends_with("/26"), "{first}");
        assert_eq!(pool.free_for("prj_a", &[]).unwrap(), first, "the same start every time");
        // Taken, by another /26 or by a wider network over it: the next one.
        let taken = cidr(&first).unwrap();
        assert_ne!(pool.free_for("prj_a", &[taken]).unwrap(), first);
        let over = (taken.0 & mask(20), 20);
        let outside = cidr(&pool.free_for("prj_a", &[over]).unwrap()).unwrap();
        assert_ne!(outside.0 & mask(20), over.0, "a wider network over the first choice is avoided too");
        assert_eq!(pool.free_for("prj_a", &[(u32::from_be_bytes([10, 251, 0, 0]), 16)]), None, "a network over the whole range leaves none");
        assert!(pool.free_for("prj_a", &[cidr("172.17.0.0/16").unwrap(), cidr("192.168.0.0/20").unwrap()]).is_some(), "Docker's own pools never collide");
        for bad in ["10.251.0.1/16", "10.251.0.0/27", "10.0.0.0/7", "fd00::/64", "10.251.0.0"] {
            assert!(bad.parse::<NetworkPool>().is_err(), "{bad}");
        }
    }

    #[test]
    fn without_a_key_blocks_of_mixed_sizes_pack_from_the_start() {
        let p = pool("10.252.0.0/16");
        assert_eq!(p.free(24, None, &[]).as_deref(), Some("10.252.0.0/24"));
        let small = cidr(&p.free(27, None, &[]).unwrap()).unwrap();
        assert_eq!(p.free(24, None, &[small]).as_deref(), Some("10.252.1.0/24"));
        assert_eq!(p.free(27, None, &[small]).as_deref(), Some("10.252.0.32/27"));
        assert_eq!(p.free(22, None, &[cidr("10.252.0.0/20").unwrap()]).as_deref(), Some("10.252.16.0/22"));
        // The range's end: its last block, then none.
        let all_but_last: Vec<(u32, u8)> = (0..255).map(|i| (u32::from_be_bytes([10, 252, i, 0]), 24)).collect();
        assert_eq!(p.free(24, None, &all_but_last).as_deref(), Some("10.252.255.0/24"));
        assert_eq!(p.free(27, None, &[cidr("10.252.0.0/16").unwrap()]), None);
        assert_eq!(p.free(8, None, &[]), None, "a block wider than the range");
        assert!(p.holds("10.252.7.0/24") && !p.holds("10.251.7.0/24") && !p.holds("10.0.0.0/8"));
    }

    #[tokio::test]
    async fn a_subnet_taken_meanwhile_is_tried_again() {
        let p = pool("10.252.0.0/16");
        // Another process makes 10.252.0.0/24 between our look and our create.
        let host = Mutex::new(Vec::<(u32, u8)>::new());
        let tried = Mutex::new(Vec::new());
        let made = p
            .create(
                24,
                None,
                || async { Ok(host.lock().unwrap().clone()) },
                |subnet| {
                    tried.lock().unwrap().push(subnet.clone());
                    let first = tried.lock().unwrap().len() == 1;
                    if first {
                        host.lock().unwrap().push(cidr(&subnet).unwrap());
                    }
                    async move { if first { bail!("invalid pool request: Pool overlaps with other one on this address space") } else { Ok(subnet) } }
                },
            )
            .await
            .unwrap();
        assert_eq!(made, "10.252.1.0/24");
        assert_eq!(*tried.lock().unwrap(), ["10.252.0.0/24", "10.252.1.0/24"]);
        let e = p.create(27, None, || async { Ok(Vec::new()) }, |_| async { anyhow::Result::<()>::Err(anyhow::anyhow!("network with name x already exists")) }).await.unwrap_err();
        assert!(e.to_string().contains("already exists"), "any other error is the caller's");
        let e = p.create(27, None, || async { Ok(vec![cidr("10.252.0.0/16").unwrap()]) }, |s| async { Ok(s) }).await.unwrap_err();
        assert!(e.to_string().contains("10.252.0.0/16"), "a full range says so: {e}");
    }

    #[test]
    fn ranges_clash_and_host_routes_are_read() {
        let env = |pairs: &'static [(&'static str, &'static str)]| move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string());
        for (name, _) in RANGES {
            assert_eq!(clash(name, env(&[])), Ok(()), "the defaults don't overlap");
        }
        let e = clash("ROLL_APPS_NETWORKS", env(&[("ROLL_APPS_NETWORKS", "10.250.0.0/15")])).unwrap_err();
        assert!(e.contains("ROLL_PG_COMPUTE_NETWORKS"), "{e}");
        assert!(clash("ROLL_PG_COMPUTE_NETWORKS", env(&[("ROLL_PREVIEWS_NETWORKS", "10.0.0.0/8")])).is_err());
        let n = |ip: [u8; 4]| format!("{:08X}", u32::from_ne_bytes(ip));
        let row = |dev: &str, dest: [u8; 4], m: [u8; 4]| format!("{dev}\t{}\t00000000\t0001\t0\t0\t0\t{}\t0\t0\t0\n", n(dest), n(m));
        let table = format!("Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n{}{}{}{}", row("eth0", [0, 0, 0, 0], [0, 0, 0, 0]), row("wg0", [10, 252, 8, 0], [255, 255, 248, 0]), row("br-1", [10, 252, 0, 0], [255, 255, 255, 0]), row("eth1", [192, 168, 1, 0], [255, 255, 255, 0]));
        let docker = [cidr("10.252.0.0/24").unwrap()];
        assert_eq!(foreign_routes(&table, &pool("10.252.0.0/16"), &docker), ["10.252.8.0/21 on wg0"], "the default route and Docker's own networks don't count");
    }
}
