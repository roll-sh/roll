//! Linked roll databases from containers on one node (docs/apps/README.md, "Links on one
//! node"). A link's URL names this host's loopback (`127.0.0.1:55432`, rolld's Postgres proxy),
//! which a container can't reach: its `host.docker.internal` is the bridge's gateway, a
//! loopback listener doesn't answer there, and a host firewall may drop every packet from a
//! container to the host anyway. So the port is served on a unix socket instead
//! (`<home>/apps/links/<port>/s.sock`, forwarded to the loopback port it stands for), and a
//! relay on the project's network (`socat`, pinned by digest) answers TCP on that port under the
//! alias `roll-link-<port>`, connecting each caller to the socket through a bind mount, which no
//! firewall sees. A container reaches only the ports its project's links name, never the rest of
//! the host: only ports roll's own products listen on are ever served ([`Links::allowing`], rolld's
//! listeners), and a relay is made only for a port that is served, so a variable a tenant wrote
//! (`http://127.0.0.1:22/`, `roll-link-22:22`) reaches nothing.

use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// The relay: `socat` on Alpine, pinned (it runs on every node that hosts apps).
pub const IMAGE: &str = "alpine/socat:1.8.0.3@sha256:beb4a68d9e4fe6b0f21ea774a0fde6c31f580dde6368939ed70100c5385b015e";
/// A relay's alias on its network: `roll-link-55432`.
const ALIAS: &str = "roll-link-";
/// A relay container's name: the network's with `link` for `net`, and the port.
pub const NAME_PREFIX: &str = "roll-apps-link-";

pub struct Links {
    dir: PathBuf,
    /// Ports served on a socket, and the loopback host each stands for.
    serving: Mutex<HashMap<u16, String>>,
    /// The loopback ports roll's own products listen on: the only ones [`Links::reach`] serves.
    allowed: BTreeSet<u16>,
}

impl Links {
    /// Sockets under `dir`. A previous process's directories stay: a relay still running mounts
    /// one (a bind mount holds the directory itself, so one made again would be another the
    /// relay never sees), and [`Links::reach`] binds the socket in it again.
    /// None of the host's ports are served until [`Links::allowing`] names roll's own.
    pub fn new(dir: PathBuf) -> Links {
        Links { dir, serving: Mutex::new(HashMap::new()), allowed: BTreeSet::new() }
    }

    /// Served only on `ports`: the loopback ports roll's own products listen on (rolld's
    /// listeners). Anything else a URL names is rewritten all the same but never served.
    pub fn allowing(mut self, ports: impl IntoIterator<Item = u16>) -> Links {
        self.allowed = ports.into_iter().collect();
        self
    }

    /// Whether `port` is served now: the only ports a relay is made for.
    pub fn serves(&self, port: u16) -> bool {
        self.serving.lock().contains_key(&port)
    }

    /// The port's socket directory (a relay mounts it).
    pub fn socket_dir(&self, port: u16) -> PathBuf {
        self.dir.join(port.to_string())
    }

    /// `url` with each loopback `host:port` as its relay's (`roll-link-<port>:<port>`), each such
    /// port served from now on. Anything else stays as it is.
    pub fn reach(&self, url: &str) -> String {
        let (out, found) = rewrite(url);
        for (host, port) in found {
            self.serve(&host, port);
        }
        out
    }

    fn serve(&self, host: &str, port: u16) {
        if self.serving.lock().contains_key(&port) {
            return;
        }
        if !self.allowed.contains(&port) {
            // The port only, never the URL it was in (it can hold a credential).
            tracing::warn!(port, "apps: a link named a loopback port no roll product listens on; it isn't served");
            return;
        }
        let dir = self.socket_dir(port);
        let path = dir.join("s.sock");
        let made = (|| -> std::io::Result<std::os::unix::net::UnixListener> {
            std::fs::create_dir_all(&dir)?;
            let _ = std::fs::remove_file(&path);
            let l = std::os::unix::net::UnixListener::bind(&path)?;
            // The relay's process may not be this user (rootless Docker, user namespaces); the
            // socket only reaches a port anyone on the host reaches already.
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
            l.set_nonblocking(true)?;
            Ok(l)
        })();
        let listener = match made.and_then(tokio::net::UnixListener::from_std) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(port, error = %e, "apps: a link's socket couldn't be made; containers won't reach it");
                return;
            }
        };
        self.serving.lock().insert(port, host.to_string());
        let target = format!("{host}:{port}");
        tokio::spawn(async move {
            loop {
                let Ok((mut caller, _)) = listener.accept().await else { continue };
                let target = target.clone();
                tokio::spawn(async move {
                    if let Ok(mut up) = tokio::net::TcpStream::connect(&target).await {
                        let _ = roll_net::both_ways::both_ways(&mut caller, &mut up).await;
                    }
                });
            }
        });
    }
}

/// A relay's host name on its network.
pub fn relay_host(port: u16) -> String {
    format!("{ALIAS}{port}")
}

/// The relay ports `vars`' values name (`roll-link-<port>:`).
pub fn ports(vars: &[(String, String)]) -> BTreeSet<u16> {
    let mut out = BTreeSet::new();
    for (_, v) in vars {
        let mut rest = v.as_str();
        while let Some(i) = rest.find(ALIAS) {
            rest = &rest[i + ALIAS.len()..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            if let Ok(p) = digits.parse::<u16>()
                && rest[digits.len()..].starts_with(':')
            {
                out.insert(p);
            }
        }
    }
    out
}

/// A relay's container name for `port` on `network` (`roll-apps-net-…`).
pub fn relay_name(network: &str, port: u16) -> String {
    format!("{NAME_PREFIX}{}-{port}", network.strip_prefix(super::PREFIX).unwrap_or(network).trim_start_matches("net-"))
}

/// `docker run` arguments for a relay: on `network` as `roll-link-<port>`, the socket's
/// directory mounted, nothing else (no capabilities but binding a low port, a read-only root,
/// 32 MiB, 64 processes), kept running across a daemon's restart.
pub fn relay_args(network: &str, port: u16, socket_dir: &Path) -> Vec<String> {
    relay_args_as(&relay_name(network, port), network, &format!("{ALIAS}{port}"), port, socket_dir, "link")
}

/// `docker run` arguments for a relay named `name` answering `alias:port` on `network` with
/// the socket in `socket_dir` (a link's, or an egress proxy's: `role`).
pub fn relay_args_as(name: &str, network: &str, alias: &str, port: u16, socket_dir: &Path, role: &str) -> Vec<String> {
    [
        "run", "-d", "--name", name, "--network", network, "--network-alias", alias,
        "--label", &format!("{}=links", super::LABEL), "--label", &format!("{}.role={role}", super::LABEL),
        "--read-only", "--cap-drop", "ALL", "--cap-add", "NET_BIND_SERVICE", "--security-opt", "no-new-privileges",
        "--memory", "32m", "--pids-limit", "64", "--restart", "unless-stopped",
        "-v", &format!("{}:/link", socket_dir.display()),
        IMAGE, &format!("TCP-LISTEN:{port},fork,reuseaddr"), "UNIX-CONNECT:/link/s.sock",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

/// `url` with loopback `host:port`s as relays', and what it found.
fn rewrite(url: &str) -> (String, Vec<(String, u16)>) {
    let mut out = url.to_string();
    let mut found = Vec::new();
    for host in ["127.0.0.1", "localhost", "[::1]"] {
        for sep in ["@", "//"] {
            let needle = format!("{sep}{host}:");
            let mut from = 0;
            while let Some(i) = out[from..].find(&needle).map(|i| i + from) {
                let after = i + needle.len();
                let digits: String = out[after..].chars().take_while(char::is_ascii_digit).collect();
                match digits.parse::<u16>() {
                    Ok(port) => {
                        let with = format!("{sep}{ALIAS}{port}:");
                        out.replace_range(i..after, &with);
                        found.push((host.to_string(), port));
                        from = i + with.len();
                    }
                    Err(_) => from = after,
                }
            }
        }
    }
    (out, found)
}

#[cfg(test)]
mod tests {
    /// Only roll's own ports are served (a socket for the relay), and only a served port is one
    /// a relay is made for.
    #[tokio::test]
    async fn only_roll_ports_are_served() {
        let dir = tempfile::tempdir().unwrap();
        let links = super::Links::new(dir.path().to_path_buf()).allowing([55432]);
        assert_eq!(links.reach("http://127.0.0.1:22/ postgres://a:b@127.0.0.1:55432/main"), "http://roll-link-22:22/ postgres://a:b@roll-link-55432:55432/main");
        assert!(links.serves(55432) && dir.path().join("55432/s.sock").exists());
        assert!(!links.serves(22) && !dir.path().join("22").exists());
    }

    #[test]
    fn loopback_ports_become_relays_and_nothing_else_moves() {
        let (out, found) = super::rewrite("postgres://roll:pw@127.0.0.1:55432/main?options=endpoint%3Dep_1&sslmode=disable");
        assert_eq!(out, "postgres://roll:pw@roll-link-55432:55432/main?options=endpoint%3Dep_1&sslmode=disable");
        assert_eq!(found, [("127.0.0.1".to_string(), 55432)]);
        assert_eq!(super::rewrite("redis://localhost:6379").0, "redis://roll-link-6379:6379");
        assert_eq!(super::rewrite("https://db.roll.sh:5432/x").0, "https://db.roll.sh:5432/x");
        assert_eq!(super::ports(&[("A".into(), out)]).into_iter().collect::<Vec<_>>(), [55432]);
        assert_eq!(super::relay_name("roll-apps-net-cespwc-production", 55432), "roll-apps-link-cespwc-production-55432");
        // A Postgres link's URL is also libpq's variables; another kind's isn't.
        use crate::integrations::pg_parts;
        use crate::model::LinkKind;
        let mut v = vec![("DATABASE_URL".to_string(), "postgres://roll:p%40ss@127.0.0.1:5433/main?options=endpoint%3Dep-1&sslmode=disable".to_string())];
        assert_eq!(pg_parts(LinkKind::Postgres, &mut v).len(), 7);
        let got: std::collections::BTreeMap<_, _> = v.into_iter().collect();
        assert_eq!((got["PGHOST"].as_str(), got["PGPORT"].as_str(), got["PGUSER"].as_str(), got["PGPASSWORD"].as_str()), ("127.0.0.1", "5433", "roll", "p@ss"));
        assert_eq!((got["PGDATABASE"].as_str(), got["PGOPTIONS"].as_str(), got["PGSSLMODE"].as_str()), ("main", "endpoint=ep-1", "disable"));
        let mut redis = vec![("DATABASE_URL".to_string(), "postgres://a@b/c".to_string())];
        assert!(pg_parts(LinkKind::Redis, &mut redis).is_empty());
    }
}
