//! What listens on a sandbox and may be a page to open (docs/code/agents.md, "Previews"): the
//! ports its card shows ([`Watch`], with every [`agent_proto::MachineUsage`]), and whether a
//! stream of the relay's may go to one ([`check`]). Read from the kernel's own table of sockets;
//! nothing is connected to or probed. Only on roll's sandboxes: on a person's own computer the
//! relay can't open a port, and none is named.

/// Whether this is one of roll's sandboxes.
pub(crate) fn sandbox() -> bool {
    crate::user::env_var("IS_SANDBOX").as_deref() == Some("1")
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{Watch, check};

#[cfg(not(target_os = "linux"))]
#[derive(Default)]
pub(crate) struct Watch;

#[cfg(not(target_os = "linux"))]
impl Watch {
    pub(crate) fn look(&mut self) -> Vec<agent_proto::ListeningPort> {
        Vec::new()
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn check(_port: u16, _proxy: Option<u16>) -> Result<(), String> {
    Err("a page can be opened from a sandbox only".into())
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
/// Programs that run other programs' files: those files say more.
const RUNTIMES: [&str; 6] = ["node", "bun", "deno", "python", "ruby", "php"];

/// File names that say nothing about what runs.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const PLAIN: [&str; 9] = ["index", "main", "server", "cli", "app", "start", "dev", "run", "manage"];

/// What to call a process, from its program's file and its command line: `vite` for
/// `node …/node_modules/.bin/vite`, `http.server` for `python3 -m http.server`, `node` for
/// `node server.js`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn called(exe: Option<&str>, args: &[&str]) -> String {
    let base = |p: &str| p.rsplit('/').next().unwrap_or(p).to_string();
    let first = args.first().and_then(|a| a.split_whitespace().next()).map(base).unwrap_or_default();
    let program = exe.map(base).unwrap_or_else(|| first.clone());
    let runtime = |name: &str| {
        let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
        RUNTIMES.into_iter().find(|r| *r == name)
    };
    let Some(runtime_name) = runtime(&program) else { return program };
    // It named itself (`next-server (v15.1.0)`).
    if !first.is_empty() && runtime(&first).is_none() {
        return first;
    }
    let mut rest = args.iter().skip(1);
    while let Some(a) = rest.next() {
        match *a {
            "-m" => return rest.next().map_or_else(|| runtime_name.into(), |m| m.to_string()),
            "-e" | "-c" | "-p" | "-r" | "--eval" => return runtime_name.into(),
            a if a.starts_with('-') => {}
            a => {
                let file = base(a);
                let stem = file.split('.').next().unwrap_or_default();
                return if stem.is_empty() || PLAIN.contains(&stem) { runtime_name.into() } else { stem.into() };
            }
        }
    }
    runtime_name.into()
}

#[cfg(target_os = "linux")]
mod linux {
    use agent_proto::{ListeningPort, MAX_PORTS};
    use std::collections::{BTreeMap, HashMap};
    use std::net::IpAddr;

    /// Ports of things that aren't pages: ssh, DNS, databases, brokers, Node's inspector.
    const NOT_PAGES: [u16; 16] = [22, 25, 53, 111, 2181, 3306, 4222, 5432, 5672, 6379, 9042, 9092, 9229, 11211, 27017, 33060];
    /// From here up the kernel hands ports out by itself: tools talking to their own parts.
    const HANDED_OUT: u16 = 32768;

    /// A listening socket: its port, its owner's uid and its inode.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) struct Listener {
        pub port: u16,
        pub uid: u32,
        pub inode: u64,
    }

    /// The listening rows (`0A`) of one table's text that loopback reaches.
    pub(super) fn listeners(table: &str) -> Vec<Listener> {
        table
            .lines()
            .skip(1)
            .filter_map(|line| {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if *cols.get(3)? != "0A" {
                    return None;
                }
                let at = crate::pool::sockets::parse(cols.get(1)?)?;
                let ip = match at.ip() {
                    IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
                    v4 => v4,
                };
                (ip.is_unspecified() || ip.is_loopback()).then_some(())?;
                Some(Listener { port: at.port(), uid: cols.get(7)?.parse().ok()?, inode: cols.get(9)?.parse().ok()? })
            })
            .collect()
    }

    /// Everything that listens and isn't roll's own: the daemon's, and with one user for both the
    /// org's pool's proxy on `proxy`.
    fn theirs(proxy: Option<u16>) -> Vec<Listener> {
        // SAFETY: a plain getter.
        let me = unsafe { libc::geteuid() };
        let apart = crate::user::agent().is_some();
        let own = crate::pool::sockets::of_process(std::process::id());
        ["/proc/net/tcp", "/proc/net/tcp6"]
            .into_iter()
            .filter_map(|f| std::fs::read_to_string(f).ok())
            .flat_map(|t| listeners(&t))
            .filter(|l| !own.contains(&l.inode) && !(apart && l.uid == me) && Some(l.port) != proxy)
            .collect()
    }

    /// Whether a stream may go to `port`: something of the sandbox's own listens there.
    pub(crate) fn check(port: u16, proxy: Option<u16>) -> Result<(), String> {
        if !super::sandbox() {
            return Err("a page can be opened from a sandbox only".into());
        }
        if theirs(proxy).iter().any(|l| l.port == port) { Ok(()) } else { Err(format!("nothing is running on port {port}")) }
    }

    /// The ports to show, and the names found so far: every process is looked through only when
    /// something new listens.
    #[derive(Default)]
    pub(crate) struct Watch {
        names: HashMap<u64, String>,
    }

    impl Watch {
        pub(crate) fn look(&mut self) -> Vec<ListeningPort> {
            if !super::sandbox() {
                return Vec::new();
            }
            let mut shown: BTreeMap<u16, u64> = BTreeMap::new();
            for l in theirs(None) {
                if l.port < HANDED_OUT && !NOT_PAGES.contains(&l.port) {
                    shown.entry(l.port).or_insert(l.inode);
                }
            }
            if shown.values().any(|i| !self.names.contains_key(i)) {
                let mut found = names(&shown.values().copied().collect::<Vec<_>>());
                // Looked for once: a process this user can't look into stays without a name.
                self.names = shown.values().map(|i| (*i, found.remove(i).unwrap_or_default())).collect();
            }
            shown.into_iter().take(MAX_PORTS).map(|(port, inode)| ListeningPort { port, name: self.names.get(&inode).cloned().unwrap_or_default() }).collect()
        }
    }

    /// What the processes that hold `inodes` are called.
    fn names(inodes: &[u64]) -> HashMap<u64, String> {
        crate::user::as_agent(|| {
            let mut found = HashMap::new();
            for p in std::fs::read_dir("/proc")?.flatten() {
                let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
                let held = crate::pool::sockets::of_process(pid);
                let mut theirs = inodes.iter().filter(|i| held.contains(i)).peekable();
                if theirs.peek().is_none() {
                    continue;
                }
                let exe = std::fs::read_link(p.path().join("exe")).ok().map(|e| e.to_string_lossy().trim_end_matches(" (deleted)").to_string());
                let line = std::fs::read(p.path().join("cmdline")).unwrap_or_default();
                let line = String::from_utf8_lossy(&line);
                let args: Vec<&str> = line.split('\0').filter(|a| !a.is_empty()).collect();
                let name = super::called(exe.as_deref(), &args);
                for i in theirs {
                    // The first is the one that opened it; the rest took it over (a server's workers).
                    found.entry(*i).or_insert_with(|| name.clone());
                }
            }
            Ok(found)
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_is_called_what_a_person_calls_it() {
        for (exe, args, want) in [
            (Some("/usr/bin/node"), &["node", "/w/node_modules/.bin/vite", "--host"][..], "vite"),
            (Some("/usr/bin/node"), &["node", "--enable-source-maps", "/w/node_modules/astro/astro.js", "dev"], "astro"),
            (Some("/usr/bin/node"), &["next-server (v15.1.0)"], "next-server"),
            (Some("/usr/bin/node"), &["node", "server.js"], "node"),
            (Some("/usr/bin/node"), &["node", "-e", "require('http')"], "node"),
            (Some("/usr/bin/python3.12"), &["python3", "-m", "http.server", "8000"], "http.server"),
            (Some("/usr/bin/python3.12"), &["python3", "manage.py", "runserver"], "python"),
            (Some("/w/target/debug/shop"), &["target/debug/shop"], "shop"),
            (None, &["/usr/sbin/nginx"], "nginx"),
            (None, &[], ""),
        ] {
            assert_eq!(called(exe, args), want, "{args:?}");
        }
    }

    #[cfg(all(target_os = "linux", target_endian = "little"))]
    #[test]
    fn listeners_loopback_reaches_are_read_from_the_kernels_table() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:0BB8 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 11 1 0 20 4 30 10 -1
   1: 0100007F:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 12 1 0 20 4 30 10 -1
   2: 010011AC:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1001        0 13 1 0 20 4 30 10 -1
   3: 0100007F:1435 0100007F:D431 01 00000000:00000000 00:00000000 00000000  1001        0 14 1 0 20 4 30 10 -1
";
        let l = |port, inode| linux::Listener { port, uid: 1001, inode };
        assert_eq!(linux::listeners(tcp), [l(3000, 11), l(5173, 12)]);
        let tcp6 = "  sl  local_address                         remote_address                        st
   0: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1001 0 7
   1: 00000000000000000000000001000000:1435 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1001 0 8
";
        assert_eq!(linux::listeners(tcp6), [l(3000, 7), l(5173, 8)]);
    }
}
