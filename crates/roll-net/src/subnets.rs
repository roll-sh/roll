//! Addresses for the Docker networks roll makes per resource (a Postgres project's computes, a
//! roll apps environment, a preview's services): a /26 each from a range of the product's own
//! (Postgres `10.251.0.0/16`, apps `10.252.0.0/16`, previews `10.253.0.0/16`). Docker's default
//! pools are shared by every network on the host and hold about 30, each a /16 or /20, so
//! networks taken from them ran out for everyone (2026-12-02). No I/O: each product lists the
//! host's subnets with its own docker runner (`docker network ls -q`, then
//! `docker network inspect -f '{{range .IPAM.Config}}{{.Subnet}} {{end}}' <ids>`) and reads the
//! answer with [`parse`].

use std::net::Ipv4Addr;

/// The size of each network: 62 addresses.
pub const PREFIX: u8 = 26;

/// A range networks take a /[`PREFIX`] each from. It must be one the host doesn't route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pool {
    base: u32,
    prefix: u8,
}

impl Pool {
    /// A product's default range, written in its code (`10.253.0.0/16`). A length outside /8 to
    /// /[`PREFIX`] fails where it's written (a `const` doesn't compile); the product's tests
    /// check that [`Pool::from_str`](std::str::FromStr) agrees with the rest.
    pub const fn of(base: [u8; 4], prefix: u8) -> Pool {
        assert!(prefix >= 8 && prefix <= PREFIX, "a range from /8 to /26");
        Pool { base: u32::from_be_bytes(base), prefix }
    }

    /// How many networks the range holds.
    pub fn slots(&self) -> u32 {
        1 << (PREFIX - self.prefix)
    }

    /// The first free /[`PREFIX`] for `key` (the resource's id), avoiding `used` (every
    /// network's subnet on the host, [`parse`]). The search starts where `key` hashes to, so two
    /// nodes making one resource's network try the same subnet, and Docker lets only one of them
    /// have it. `None`: the range is full.
    pub fn free_for(&self, key: &str, used: &[(u32, u8)]) -> Option<String> {
        let first = key.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ b as u32).wrapping_mul(0x0100_0193)) % self.slots();
        (0..self.slots()).map(|i| self.base + (((first + i) % self.slots()) << (32 - PREFIX))).find_map(|start| {
            let free = used.iter().all(|&(u, len)| {
                let m = mask(len.min(PREFIX));
                start & m != u & m
            });
            free.then(|| format!("{}/{PREFIX}", Ipv4Addr::from(start)))
        })
    }
}

impl std::fmt::Display for Pool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", Ipv4Addr::from(self.base), self.prefix)
    }
}

impl std::str::FromStr for Pool {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        let (start, len) = cidr(s.trim()).ok_or_else(|| format!("{s:?} isn't an IPv4 range such as 10.251.0.0/16"))?;
        if !(8..=PREFIX).contains(&len) {
            return Err(format!("{s}: a range from /8 to /{PREFIX} (each network takes a /{PREFIX})"));
        }
        if start & !mask(len) != 0 {
            return Err(format!("{s} doesn't start its range ({}/{len} does)", Ipv4Addr::from(start & mask(len))));
        }
        Ok(Pool { base: start, prefix: len })
    }
}

/// The subnets in `docker network inspect`'s answer (whitespace-separated `a.b.c.d/len`), IPv4
/// only.
pub fn parse(text: &str) -> Vec<(u32, u8)> {
    text.split_whitespace().filter_map(cidr).collect()
}

/// `a.b.c.d/len` as its first address and length; anything else (IPv6) is `None`.
pub fn cidr(s: &str) -> Option<(u32, u8)> {
    let (ip, len) = s.split_once('/')?;
    let len: u8 = len.parse().ok().filter(|l| *l <= 32)?;
    Some((u32::from(ip.parse::<Ipv4Addr>().ok()?), len))
}

fn mask(len: u8) -> u32 {
    if len == 0 { 0 } else { u32::MAX << (32 - len) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_network_gets_a_free_slash_26_of_its_range() {
        let pool: Pool = "10.251.0.0/16".parse().unwrap();
        assert_eq!(pool, Pool::of([10, 251, 0, 0], 16));
        assert_eq!(pool.to_string(), "10.251.0.0/16");
        assert_eq!(pool.slots(), 1024);
        let first = pool.free_for("prj_a", &[]).unwrap();
        assert!(first.starts_with("10.251.") && first.ends_with("/26"), "{first}");
        assert_eq!(pool.free_for("prj_a", &[]).unwrap(), first, "the same start every time");
        // Taken, by another /26 or by a wider network over it: the next one.
        let taken = cidr(&first).unwrap();
        let next = pool.free_for("prj_a", &[taken]).unwrap();
        assert_ne!(next, first);
        let over = (taken.0 & mask(20), 20);
        let outside = cidr(&pool.free_for("prj_a", &[over]).unwrap()).unwrap();
        assert_ne!(outside.0 & mask(20), over.0, "a wider network over the first choice is avoided too");
        let wide = (u32::from_be_bytes([10, 251, 0, 0]), 16);
        assert_eq!(pool.free_for("prj_a", &[wide]), None, "a network over the whole range leaves none");
        // Docker's own pools never collide with it; inspect's answer is read as it comes.
        assert!(pool.free_for("prj_a", &parse("172.17.0.0/16 192.168.0.0/20 fd00::/64\n")).is_some());
        assert_eq!(parse("172.17.0.0/16 fd00::/64 192.168.0.0/20"), vec![cidr("172.17.0.0/16").unwrap(), cidr("192.168.0.0/20").unwrap()]);
        for bad in ["10.251.0.1/16", "10.251.0.0/27", "10.0.0.0/7", "fd00::/64", "10.251.0.0"] {
            assert!(bad.parse::<Pool>().is_err(), "{bad}");
        }
    }
}
