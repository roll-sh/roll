//! The one check for fetching a URL someone else chose (AGENTS.md: webhooks, review apps, owners'
//! provider `base_url`, model gateway upstreams, MCP clients' metadata documents): refuse private
//! addresses, whether written out (an IP literal never reaches the resolver, so
//! [`literal_private_host`] checks it) or resolved ([`PublicOnly`], a `reqwest` resolver). Build
//! clients that use it with no redirects and no proxy (a proxy would resolve the name itself).

#[cfg(feature = "egress")]
pub mod egress;
pub mod both_ways;
pub mod ends;
pub mod isolated;
pub mod said;
pub mod subnets;

use std::net::{IpAddr, SocketAddr};

/// Loopback, private, link-local, CGNAT, benchmarking, the 6to4 relay anycast, multicast,
/// unspecified and documentation ranges (and IPv4 inside IPv6: mapped, compatible, NAT64, 6to4,
/// and Teredo, refused whole).
pub fn private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_multicast()
                || v.is_broadcast()
                || v.is_documentation()
                || o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                // Benchmarking (198.18.0.0/15), routed inside some clouds' networks.
                || (o[0] == 198 && (o[1] & 0xfe) == 18)
                // The 6to4 relay anycast (192.88.99.0/24): whichever relay is nearest.
                || (o[0] == 192 && o[1] == 88 && o[2] == 99)
                || o[0] >= 240
        }
        IpAddr::V6(v) => {
            if let Some(v4) = v.to_ipv4_mapped() {
                return private_ip(IpAddr::V4(v4));
            }
            let s = v.segments();
            // IPv4 carried inside IPv6: NAT64 (64:ff9b::/96, also the local-use 64:ff9b:1::/48)
            // and 6to4 (2002::/16) reach whatever IPv4 address they embed.
            let embedded = |hi: u16, lo: u16| std::net::Ipv4Addr::new((hi >> 8) as u8, hi as u8, (lo >> 8) as u8, lo as u8);
            if (s[0] == 0x64 && s[1] == 0xff9b && (s[2..6] == [0, 0, 0, 0] || s[2] == 1)) && private_ip(IpAddr::V4(embedded(s[6], s[7]))) {
                return true;
            }
            if s[0] == 0x2002 && private_ip(IpAddr::V4(embedded(s[1], s[2]))) {
                return true;
            }
            // IPv4-compatible (::a.b.c.d, deprecated but still parsed): the address it embeds
            // (`::` and `::1` are 0.0.0.0 and 0.0.0.1, refused too).
            if s[..6] == [0, 0, 0, 0, 0, 0] && private_ip(IpAddr::V4(embedded(s[6], s[7]))) {
                return true;
            }
            // Teredo (2001::/32) carries an IPv4 server and an obfuscated client: refused whole.
            if s[0] == 0x2001 && s[1] == 0 {
                return true;
            }
            // Unique local (fc00::/7), link-local (fe80::/10) and the deprecated site-local
            // (fec0::/10), which some networks still route internally.
            v.is_loopback() || v.is_unspecified() || v.is_multicast() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 || s[0] == 0x2001 && s[1] == 0xdb8
        }
    }
}

/// Resolves names, refusing private addresses.
pub struct PublicOnly;

/// [`PublicOnly`]'s refusal: `host` resolves only to private addresses. A caller tells it from
/// other failures by its type (in the error's source chain), never by its text.
#[derive(Debug)]
pub struct PrivateAddress {
    pub host: String,
}

impl std::fmt::Display for PrivateAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} resolves to a private address", self.host)
    }
}

impl std::error::Error for PrivateAddress {}

impl reqwest::dns::Resolve for PublicOnly {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            let public: Vec<SocketAddr> = addrs.into_iter().filter(|a| !private_ip(a.ip())).collect();
            if public.is_empty() {
                return Err(PrivateAddress { host }.into());
            }
            Ok(Box::new(public.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Is `url`'s host a private address written out (an IP literal, or `localhost`)? IP literals
/// never reach the resolver, so they're checked here.
pub fn literal_private_host(url: &url::Url) -> bool {
    let literal = match url.host() {
        Some(url::Host::Ipv4(v)) => Some(IpAddr::V4(v)),
        Some(url::Host::Ipv6(v)) => Some(IpAddr::V6(v)),
        Some(url::Host::Domain(d)) => d.parse::<IpAddr>().ok(),
        None => None,
    };
    // A trailing dot is the same name (`localhost.`, `app.localhost.`).
    let named = url.host_str().map(|h| h.trim_end_matches('.').to_ascii_lowercase());
    literal.is_some_and(private_ip) || named.is_some_and(|h| h == "localhost" || h.ends_with(".localhost"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The refusal is a [`PrivateAddress`] a caller can find in reqwest's error by its type.
    #[tokio::test]
    async fn a_refusal_is_a_private_address() {
        let client = reqwest::Client::builder().dns_resolver(PublicOnly).no_proxy().build().unwrap();
        let e = client.get("http://localhost:9/").send().await.unwrap_err();
        let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
        let mut found = false;
        while let Some(c) = src {
            found |= c.downcast_ref::<PrivateAddress>().is_some();
            src = c.source();
        }
        assert!(found, "{e:?}");
    }
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn private_ranges() {
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        for ip in [v4(127, 0, 0, 1), v4(10, 1, 2, 3), v4(172, 16, 0, 1), v4(192, 168, 1, 1), v4(169, 254, 169, 254), v4(100, 64, 0, 1), v4(0, 0, 0, 0), v4(198, 18, 0, 1), v4(198, 19, 255, 254), v4(192, 88, 99, 1)] {
            assert!(private_ip(ip), "{ip}");
        }
        for s in ["::1", "fc00::1", "fe80::1", "fec0::1", "feff::1", "64:ff9b::a9fe:a9fe", "2002:7f00:1::", "::7f00:1", "::a9fe:a9fe", "2001:0:4136:e378:8000:63bf:3fff:fdd2"] {
            assert!(private_ip(s.parse().unwrap()), "{s}");
        }
        assert!(private_ip(IpAddr::V6(Ipv4Addr::new(10, 0, 0, 1).to_ipv6_mapped())));
        // Neighbours of the new ranges stay public: 198.20.0.1, 192.88.98.1, 2001:4860::8888.
        for ip in [v4(1, 1, 1, 1), v4(8, 8, 8, 8), v4(198, 20, 0, 1), v4(192, 88, 98, 1), IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111)), IpAddr::V6(Ipv6Addr::new(0x2001, 0x4860, 0, 0, 0, 0, 0, 0x8888))] {
            assert!(!private_ip(ip), "{ip}");
        }
        let u = |s: &str| url::Url::parse(s).unwrap();
        assert!(literal_private_host(&u(&format!("http://{}:8080/x", Ipv4Addr::LOCALHOST))));
        assert!(literal_private_host(&u("https://[::1]/x")));
        assert!(literal_private_host(&u("http://LOCALHOST/x")));
        assert!(literal_private_host(&u("http://localhost./x")) && literal_private_host(&u("http://app.localhost./x")));
        assert!(!literal_private_host(&u("https://api.openai.com/v1")));
    }
}
