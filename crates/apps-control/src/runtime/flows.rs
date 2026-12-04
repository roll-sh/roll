//! Traffic between services (docs/apps/README.md, "Traffic between services"): what the
//! project's other services send a web instance and get back, counted by the kernel in the
//! instance's own network namespace (its sandbox's) for each peer address.
//!
//! rolld never sees that traffic (it goes container to container) and can't read a namespace's
//! netfilter state itself (that takes `CAP_NET_ADMIN` there). So each sandbox gets a helper,
//! `<instance>-flows`, in its namespace with `NET_ADMIN` and nothing else: it loads [`ruleset`]
//! once, then every [`EVERY_S`] seconds writes the counters as `nft -j` JSON to a file in a
//! directory bind-mounted from rolld's home, which [`parse`] reads. No packet leaves the kernel:
//! the rules only bump a per-address counter in a set, and they accept everything.
//!
//! Only traffic to the instance's own ports (its `port` and `ports`) counts, without connection
//! tracking: a packet in to one of them is the caller's (`bytes_in`, a SYN a connection), a packet
//! out from one is the answer (`bytes_out`), and a reset either way (a refusal: the port closed)
//! is one of `resets`. What the instance itself calls goes out from other ports and is counted
//! where it lands, so a call between two services is counted once, at the one called. Bytes are
//! the IP packets' (headers too).

use std::net::IpAddr;

/// The image with `nft` (nftables 1.1) roll already pins for a private network's peer.
pub const IMAGE: &str = super::peering_image::WIREGUARD;
/// Where the helper writes, in its container.
pub const MOUNT: &str = "/out";
/// The file it writes there (replaced whole each time: written aside, then renamed).
pub const FILE: &str = "flows.json";
/// How often it writes.
pub const EVERY_S: u64 = 10;
/// The most addresses each set keeps (more than a network's instances): past it, a new peer
/// isn't counted, and its packets still pass.
const SET_SIZE: u32 = 4096;
/// The most a written file is read (eight full sets are some 3 MB).
pub const MAX_FILE: u64 = 4 << 20;

/// What one peer address sent an instance's ports and got back, since its helper started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerFlow {
    pub peer: IpAddr,
    /// Connections it opened (TCP SYNs in).
    pub conns: u64,
    /// Bytes it sent.
    pub bytes_in: u64,
    /// Bytes it got back.
    pub bytes_out: u64,
    /// Resets either way: a refused connection, or one either end broke off.
    pub resets: u64,
}

impl PeerFlow {
    /// Nothing counted yet.
    pub fn new(peer: IpAddr) -> PeerFlow {
        PeerFlow { peer, conns: 0, bytes_in: 0, bytes_out: 0, resets: 0 }
    }
}

/// The helper's table: per address, its SYNs and resets (packets) and its bytes each way, for
/// traffic to and from `ports`. Replaced whole if it's there (a restarted helper counts from 0).
pub fn ruleset(ports: &[u16]) -> String {
    let mut ps: Vec<u16> = ports.to_vec();
    ps.sort_unstable();
    ps.dedup();
    let ports = ps.iter().map(u16::to_string).collect::<Vec<_>>().join(", ");
    let mut sets = String::new();
    for name in ["conns", "in", "out", "rst"] {
        for (v, ty) in [("4", "ipv4_addr"), ("6", "ipv6_addr")] {
            sets.push_str(&format!("\tset {name}{v} {{ type {ty}; size {SET_SIZE}; flags dynamic; counter; }}\n"));
        }
    }
    format!(
        "add table inet roll_flows\ndelete table inet roll_flows\ntable inet roll_flows {{\n{sets}\
\tchain input {{\n\t\ttype filter hook input priority 0; policy accept;\n\t\tiif lo accept\n\t\tmeta l4proto != {{ tcp, udp }} accept\n\t\tth dport != {{ {ports} }} accept\n\
\t\ttcp flags & (syn | ack) == syn update @conns4 {{ ip saddr }}\n\t\ttcp flags & (syn | ack) == syn update @conns6 {{ ip6 saddr }}\n\
\t\ttcp flags rst update @rst4 {{ ip saddr }}\n\t\ttcp flags rst update @rst6 {{ ip6 saddr }}\n\
\t\tupdate @in4 {{ ip saddr }}\n\t\tupdate @in6 {{ ip6 saddr }}\n\t}}\n\
\tchain output {{\n\t\ttype filter hook output priority 0; policy accept;\n\t\toif lo accept\n\t\tmeta l4proto != {{ tcp, udp }} accept\n\t\tth sport != {{ {ports} }} accept\n\
\t\ttcp flags rst update @rst4 {{ ip daddr }}\n\t\ttcp flags rst update @rst6 {{ ip6 daddr }}\n\
\t\tupdate @out4 {{ ip daddr }}\n\t\tupdate @out6 {{ ip6 daddr }}\n\t}}\n}}\n"
    )
}

/// The helper's command (`sh -c`): the table loaded, then the counters written every
/// [`EVERY_S`] seconds. A failed write is tried again next time; a failed load ends it.
pub fn script(ports: &[u16]) -> String {
    format!(
        "set -e\nnft -f - <<'EOF'\n{}EOF\nwhile :; do {{ nft -j list table inet roll_flows > {MOUNT}/.{FILE} && mv {MOUNT}/.{FILE} {MOUNT}/{FILE}; }} || :; sleep {EVERY_S}; done\n",
        ruleset(ports)
    )
}

/// The counters in what the helper wrote, by peer address. None: not its JSON (a partial file
/// is never read, as it's renamed into place).
pub fn parse(json: &[u8]) -> Option<Vec<PeerFlow>> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let mut by: std::collections::BTreeMap<IpAddr, PeerFlow> = std::collections::BTreeMap::new();
    for item in v.get("nftables")?.as_array()? {
        let Some(set) = item.get("set") else { continue };
        if set.get("table").and_then(|t| t.as_str()) != Some("roll_flows") {
            continue;
        }
        let Some(name) = set.get("name").and_then(|n| n.as_str()) else { continue };
        let what = name.trim_end_matches(['4', '6']);
        for e in set.get("elem").and_then(|e| e.as_array()).into_iter().flatten() {
            let e = e.get("elem").unwrap_or(e);
            let (Some(peer), Some(c)) = (e.get("val").and_then(|a| a.as_str()).and_then(|a| a.parse::<IpAddr>().ok()), e.get("counter")) else { continue };
            let n = |k: &str| c.get(k).and_then(|x| x.as_u64()).unwrap_or(0);
            let f = by.entry(peer).or_insert_with(|| PeerFlow::new(peer));
            match what {
                "conns" => f.conns = n("packets"),
                "in" => f.bytes_in = n("bytes"),
                "out" => f.bytes_out = n("bytes"),
                "rst" => f.resets = n("packets"),
                _ => {}
            }
        }
    }
    Some(by.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helpers_json_reads_as_each_peers_counters() {
        // What nft 1.1.6 wrote in a sandbox after three calls and a refused one (trimmed).
        let json = br#"{"nftables": [{"metainfo": {"version": "1.1.6"}}, {"table": {"family": "inet", "name": "roll_flows", "handle": 4}},
            {"set": {"family": "inet", "name": "conns4", "table": "roll_flows", "type": "ipv4_addr", "elem": [{"elem": {"val": "172.27.0.3", "counter": {"packets": 4, "bytes": 240}}}]}},
            {"set": {"family": "inet", "name": "in4", "table": "roll_flows", "type": "ipv4_addr", "elem": [{"elem": {"val": "172.27.0.3", "counter": {"packets": 22, "bytes": 1422}}}, {"elem": {"val": "172.27.0.9", "counter": {"packets": 1, "bytes": 60}}}]}},
            {"set": {"family": "inet", "name": "out4", "table": "roll_flows", "type": "ipv4_addr", "elem": [{"elem": {"val": "172.27.0.3", "counter": {"packets": 19, "bytes": 2578}}}]}},
            {"set": {"family": "inet", "name": "rst4", "table": "roll_flows", "type": "ipv4_addr", "elem": [{"elem": {"val": "172.27.0.3", "counter": {"packets": 1, "bytes": 40}}}]}},
            {"set": {"family": "inet", "name": "in6", "table": "roll_flows", "type": "ipv6_addr"}}]}"#;
        let got = parse(json).unwrap();
        let a = PeerFlow { peer: "172.27.0.3".parse().unwrap(), conns: 4, bytes_in: 1422, bytes_out: 2578, resets: 1 };
        let b = PeerFlow { bytes_in: 60, ..PeerFlow::new("172.27.0.9".parse().unwrap()) };
        assert_eq!(got, vec![a, b]);
        assert_eq!(parse(b"{\"nftables\": [{\"metai"), None, "a cut file isn't read");
        let rules = ruleset(&[8080, 80, 8080]);
        assert!(rules.contains("th dport != { 80, 8080 } accept") && rules.contains("th sport != { 80, 8080 } accept"), "{rules}");
        assert!(script(&[80]).starts_with("set -e\nnft -f - <<'EOF'\nadd table inet roll_flows\ndelete table"));
    }
}
