//! The Hostnames table (docs/cloud/README.md): what a TLS server name or `Host` header names.
//!
//! Names customers connect to directly carry the region (`<id>.pg.us-east-1.roll.sh`,
//! `s3.us-east-1.roll.site`), and a node routes only its own region's. Global and
//! Cloudflare-proxied names don't (`roll.sh`, `api.roll.sh`, `git.roll.sh`, `chg-<id>.roll.site`).

/// The zones and region every hostname is built from (`ROLL_EDGE_DOMAIN`,
/// `ROLL_EDGE_SITE_DOMAIN`, `ROLL_EDGE_REGION`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hostnames {
    /// `roll.sh`: the product.
    pub domain: String,
    /// `roll.site`: user content only (S3, public buckets, previews).
    pub site_domain: String,
    /// `us-east-1`
    pub region: String,
    /// Customers' own domains come through Cloudflare ([`Self::with_custom`]).
    custom: bool,
}

/// What a hostname names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Host {
    /// `roll.sh`, `www.roll.sh`: the site and dashboard (and git under `.git` paths).
    Dashboard,
    /// `api.roll.sh`
    Api,
    /// `git.roll.sh`
    Git,
    /// `gateway.roll.sh` (`roll connect`'s lookup) and `<slug>.gateway.roll.sh`: an owner's model
    /// gateway from any computer (docs/code/gateway.md, "The public address"). Global and
    /// DNS-only: streams and big bodies skip Cloudflare, and the API router decides by `Host`.
    Gateway(Option<String>),
    /// `<id>.pg.<region>.roll.sh`
    Pg(String),
    /// `<id>.redis.<region>.roll.sh`
    Redis(String),
    /// `<id>.kafka.<region>.roll.sh`
    Kafka(String),
    /// `<id>.nosql.<region>.roll.sh`
    Nosql(String),
    /// `<id>.sqlite.<region>.roll.sh`: a roll sqlite database, over HTTPS.
    Sqlite(String),
    /// `<id>.mysql.<region>.roll.sh`: a roll mysql database, on 3306.
    Mysql(String),
    /// `<id>.mq.<region>.roll.sh`
    Mq(String),
    /// `<cluster>.search.<region>.roll.sh`: a search cluster's Elasticsearch REST API.
    Search(String),
    /// `tasks.<region>.roll.sh`
    Tasks,
    /// `oci.<region>.roll.sh`: roll packages' data host (`ROLL_PACKAGES_DATA_URL`), DNS-only so big
    /// uploads and blob reads skip Cloudflare's body limits. It serves `/v2/…` only.
    Oci,
    /// `origin.<region>.roll.sh`: the region's NLB itself.
    Origin,
    /// `s3.<region>.roll.site` (path style), `<bucket>.s3.<region>.roll.site` (virtual host).
    S3 { bucket: Option<String> },
    /// `chg-<id>.roll.site`: a code preview; `sbx-<machine>-<port>.roll.site`: a sandbox's port (the
    /// whole label).
    Preview(String),
    /// `<bucket>.roll.site`: a public bucket or site (served by the CDN Worker).
    Site(String),
    /// `<slug>.up.roll.site`: a roll apps service's environment (docs/apps/README.md). DNS only:
    /// Cloudflare's certificate for the zone covers one label, and the edge has the wildcard's.
    App(String),
    /// A customer's own domain, where those come through Cloudflare ([`Hostnames::with_custom`]).
    Custom,
    Unknown,
}

/// The tenant products, by the label in their hostnames.
pub const TENANT_PRODUCTS: &[&str] = &["pg", "redis", "kafka", "nosql", "mq", "search"];

impl Host {
    /// Whether Cloudflare proxies this hostname (so `CF-Connecting-IP` from a Cloudflare address
    /// is the client).
    pub fn proxied(&self) -> bool {
        matches!(self, Host::Dashboard | Host::Api | Host::Preview(_) | Host::Site(_) | Host::Custom)
    }

    /// The tenant a tenant hostname names.
    pub fn tenant(&self) -> Option<&str> {
        match self {
            Host::Pg(t) | Host::Redis(t) | Host::Kafka(t) | Host::Nosql(t) | Host::Mq(t) | Host::Search(t) | Host::Sqlite(t) | Host::Mysql(t) => Some(t),
            _ => None,
        }
    }
}

/// A certificate's worth of names, issued and stored together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CertSet {
    /// The stored object's name (`system/certs/<name>.sealed`).
    pub name: String,
    pub names: Vec<String>,
}

fn label(s: &str) -> Option<String> {
    let ok = !s.is_empty() && s.len() <= 63 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    ok.then(|| s.to_string())
}

/// `host` without a port or trailing dot, lowercase.
pub fn normalize(host: &str) -> String {
    let host = host.rsplit_once(':').filter(|(h, p)| (h.ends_with(']') || !h.contains(':')) && p.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(h, _)| h);
    host.trim_end_matches('.').to_ascii_lowercase()
}

impl Hostnames {
    pub fn new(domain: &str, site_domain: &str, region: &str) -> Self {
        let clean = |s: &str| s.trim().trim_matches('.').to_ascii_lowercase();
        Self { domain: clean(domain), site_domain: clean(site_domain), region: clean(region), custom: false }
    }

    /// Customers' own domains are Cloudflare for SaaS custom hostnames ([`crate::saas`]): a name
    /// outside roll's zones is a [`Host::Custom`], served only through Cloudflare, whose
    /// `CF-Connecting-IP` is then the visitor.
    pub fn with_custom(mut self) -> Self {
        self.custom = true;
        self
    }

    /// `<sub>.<region>.<domain>`: `product_domain("pg")` is `pg.us-east-1.roll.sh`.
    pub fn product_domain(&self, sub: &str) -> String {
        format!("{sub}.{}.{}", self.region, self.domain)
    }

    /// The S3 API's domain: `s3.us-east-1.roll.site`.
    pub fn s3_domain(&self) -> String {
        format!("s3.{}.{}", self.region, self.site_domain)
    }

    /// A tenant's hostname: `tenant("pg", "ep1")` is `ep1.pg.us-east-1.roll.sh`.
    pub fn tenant(&self, product: &str, id: &str) -> String {
        format!("{id}.{}", self.product_domain(product))
    }

    /// What `host` names. Accepts a `Host` header's form: any case, a port, a trailing dot.
    pub fn classify(&self, host: &str) -> Host {
        let host = normalize(host);
        if host == self.domain {
            return Host::Dashboard;
        }
        let region = |sub: &str| sub.strip_suffix(self.region.as_str()).and_then(|s| s.strip_suffix('.')).map(str::to_string);
        if let Some(sub) = host.strip_suffix(&self.domain).and_then(|s| s.strip_suffix('.')) {
            match sub {
                "www" => return Host::Dashboard,
                "api" => return Host::Api,
                "git" => return Host::Git,
                "gateway" => return Host::Gateway(None),
                _ => {}
            }
            if let Some(slug) = sub.strip_suffix(".gateway") {
                return label(slug).filter(|l| !l.contains('_')).map_or(Host::Unknown, |l| Host::Gateway(Some(l)));
            }
            let Some(sub) = region(sub) else { return Host::Unknown };
            return match sub.as_str() {
                "tasks" => Host::Tasks,
                "oci" => Host::Oci,
                "origin" => Host::Origin,
                sub => match sub.split_once('.') {
                    Some((id, product)) => match (label(id), product) {
                        (Some(id), "pg") => Host::Pg(id),
                        (Some(id), "redis") => Host::Redis(id),
                        (Some(id), "kafka") => Host::Kafka(id),
                        (Some(id), "nosql") => Host::Nosql(id),
                        (Some(id), "mq") => Host::Mq(id),
                        (Some(id), "search") => Host::Search(id),
                        (Some(id), "sqlite") => Host::Sqlite(id),
                        (Some(id), "mysql") => Host::Mysql(id),
                        _ => Host::Unknown,
                    },
                    None => Host::Unknown,
                },
            };
        }
        if let Some(sub) = host.strip_suffix(&self.site_domain).and_then(|s| s.strip_suffix('.')) {
            if let Some(sub) = region(sub) {
                if sub == "s3" {
                    return Host::S3 { bucket: None };
                }
                // Bucket names may hold dots: everything before `.s3`.
                return match sub.strip_suffix(".s3").filter(|b| !b.is_empty()) {
                    Some(bucket) => Host::S3 { bucket: Some(bucket.to_string()) },
                    None => Host::Unknown,
                };
            }
            if let Some(slug) = sub.strip_suffix(".up") {
                return label(slug).map_or(Host::Unknown, Host::App);
            }
            return match label(sub) {
                Some(l) if l.starts_with("chg-") || l.starts_with("sbx-") => Host::Preview(l),
                Some(l) => Host::Site(l),
                None => Host::Unknown,
            };
        }
        if self.custom && host != self.site_domain && host.contains('.') && host.parse::<std::net::IpAddr>().is_err() {
            return Host::Custom;
        }
        Host::Unknown
    }

    /// `gateway.roll.sh`: model gateways' public addresses are `<slug>.<this>`.
    pub fn gateway_domain(&self) -> String {
        format!("gateway.{}", self.domain)
    }

    /// The certificates the edge serves: one for the product's zone, one for the user-content
    /// zone (so the two never share a certificate), one for model gateways' addresses and one for
    /// roll sqlite's and roll mysql's databases (wildcards of their own, so their renewal never holds the product's up). They cover every name in the Hostnames table
    /// except bucket names with dots in them (as on S3, those use path style over HTTPS).
    ///
    /// `databases`: roll sqlite or roll mysql is on. A set that is here is ordered, which public logs show
    /// for good, and looked for by every node from then on.
    pub fn cert_sets(&self, databases: bool) -> Vec<CertSet> {
        let d = &self.domain;
        let mut product = vec![d.clone(), format!("api.{d}"), format!("git.{d}"), self.product_domain("tasks"), self.product_domain("oci")];
        product.extend(TENANT_PRODUCTS.iter().map(|p| format!("*.{}", self.product_domain(p))));
        let s3 = self.s3_domain();
        let site = vec![format!("*.{}", self.site_domain), s3.clone(), format!("*.{s3}"), format!("*.up.{}", self.site_domain)];
        let gateway = self.gateway_domain();
        let mut sets = vec![
            CertSet { name: "product".into(), names: product },
            CertSet { name: "site".into(), names: site },
            CertSet { name: "gateway".into(), names: vec![gateway.clone(), format!("*.{gateway}")] },
        ];
        if databases {
            sets.push(CertSet { name: "databases".into(), names: ["sqlite", "mysql"].map(|p| format!("*.{}", self.product_domain(p))).to_vec() });
        }
        sets
    }

    /// Every name in [`Hostnames::cert_sets`].
    pub fn all_cert_names(&self, databases: bool) -> Vec<String> {
        self.cert_sets(databases).into_iter().flat_map(|s| s.names).collect()
    }
}

/// Whether a path on the dashboard's host is git smart HTTP (`/<owner>/<repo>.git[/…]`).
pub fn is_git_path(path: &str) -> bool {
    let mut parts = path.trim_start_matches('/').splitn(3, '/');
    let (Some(owner), Some(repo)) = (parts.next(), parts.next()) else { return false };
    !owner.is_empty() && repo.len() > 4 && repo.to_ascii_lowercase().ends_with(".git")
}

/// Whether a path is roll packages' registry (`/v2`, `/v2/…`): on the dashboard's host it goes to
/// rolld's router unprefixed, as git's paths do.
pub fn is_registry_path(path: &str) -> bool {
    path == "/v2" || path.starts_with("/v2/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_the_table() {
        let h = Hostnames::new("roll.sh", "roll.site", "us-east-1");
        let cases = [
            ("roll.sh", Host::Dashboard),
            ("ROLL.sh.:443", Host::Dashboard),
            ("www.roll.sh", Host::Dashboard),
            ("api.roll.sh", Host::Api),
            ("git.roll.sh", Host::Git),
            ("gateway.roll.sh", Host::Gateway(None)),
            ("Acme-kqvz.gateway.roll.sh:443", Host::Gateway(Some("acme-kqvz".into()))),
            ("a.b.gateway.roll.sh", Host::Unknown),
            ("a_b.gateway.roll.sh", Host::Unknown),
            ("ep_1.pg.us-east-1.roll.sh", Host::Pg("ep_1".into())),
            ("db1.redis.us-east-1.roll.sh:6379", Host::Redis("db1".into())),
            ("k1.kafka.us-east-1.roll.sh", Host::Kafka("k1".into())),
            ("n1.nosql.us-east-1.roll.sh", Host::Nosql("n1".into())),
            ("q1.mq.us-east-1.roll.sh", Host::Mq("q1".into())),
            ("shop.search.us-east-1.roll.sh", Host::Search("shop".into())),
            ("sq-1.sqlite.us-east-1.roll.sh", Host::Sqlite("sq-1".into())),
            ("my-1.mysql.us-east-1.roll.sh:3306", Host::Mysql("my-1".into())),
            ("tasks.us-east-1.roll.sh", Host::Tasks),
            ("oci.us-east-1.roll.sh", Host::Oci),
            ("oci.roll.sh", Host::Unknown),
            ("origin.us-east-1.roll.sh", Host::Origin),
            ("s3.us-east-1.roll.site", Host::S3 { bucket: None }),
            ("my.bucket.s3.us-east-1.roll.site", Host::S3 { bucket: Some("my.bucket".into()) }),
            ("chg-abc.roll.site", Host::Preview("chg-abc".into())),
            ("sbx-7f3k-3000.roll.site", Host::Preview("sbx-7f3k-3000".into())),
            ("photos.roll.site", Host::Site("photos".into())),
            ("web-acme.up.roll.site", Host::App("web-acme".into())),
            ("a.b.up.roll.site", Host::Unknown),
            // Region-less endpoints, other regions, and names that aren't in the table.
            ("ep1.pg.roll.sh", Host::Unknown),
            ("tasks.roll.sh", Host::Unknown),
            ("x.s3.roll.site", Host::Unknown),
            ("ep1.pg.eu-west-1.roll.sh", Host::Unknown),
            ("a.b.pg.us-east-1.roll.sh", Host::Unknown),
            ("ep1.nope.us-east-1.roll.sh", Host::Unknown),
            ("us-east-1.roll.sh", Host::Unknown),
            ("evilroll.sh", Host::Unknown),
            ("example.com", Host::Unknown),
        ];
        // Customers' own domains through Cloudflare: names outside roll's zones, and only those.
        let custom = h.clone().with_custom();
        for (host, want) in cases {
            assert_eq!(h.classify(host), want, "{host}");
            let want = if ["evilroll.sh", "example.com"].contains(&host) { Host::Custom } else { want };
            assert_eq!(custom.classify(host), want, "{host}");
        }
        for host in ["roll.site", "203.0.113.7:443", "localhost", ""] {
            assert_eq!(custom.classify(host), Host::Unknown, "{host}");
        }
        // An app's address is DNS only: no client certificate of Cloudflare's is asked of a visitor.
        assert!(!h.classify("web-acme.up.roll.site").proxied() && h.classify("chg-abc.roll.site").proxied());
        // Nothing names a product that is off.
        let off = h.cert_sets(false);
        assert_eq!(off, h.cert_sets(true)[..off.len()]);
        assert!(!h.all_cert_names(false).iter().any(|n| n.contains("sqlite") || n.contains("mysql")));
        let names = h.all_cert_names(true);
        for n in ["roll.sh", "api.roll.sh", "git.roll.sh", "tasks.us-east-1.roll.sh", "oci.us-east-1.roll.sh", "*.pg.us-east-1.roll.sh", "*.nosql.us-east-1.roll.sh", "*.mq.us-east-1.roll.sh", "*.search.us-east-1.roll.sh", "*.sqlite.us-east-1.roll.sh", "*.mysql.us-east-1.roll.sh", "*.roll.site", "s3.us-east-1.roll.site", "*.s3.us-east-1.roll.site", "gateway.roll.sh", "*.gateway.roll.sh"] {
            assert!(names.contains(&n.to_string()), "{n}");
        }
        assert_eq!(h.tenant("kafka", "k1"), "k1.kafka.us-east-1.roll.sh");

        assert!(is_git_path("/o/r.git/info/refs") && is_git_path("/o/r.git") && is_git_path("/o/R.GIT/git-upload-pack"));
        assert!(!is_git_path("/o/r") && !is_git_path("/app") && !is_git_path("/o/.git") && !is_git_path("//r.git"));

        assert!(is_registry_path("/v2") && is_registry_path("/v2/") && is_registry_path("/v2/acme/api/manifests/latest") && is_registry_path("/v2/token"));
        assert!(!is_registry_path("/v20") && !is_registry_path("/v2x/a") && !is_registry_path("/acme/v2") && !is_registry_path("/app/v2/"));
    }
}
