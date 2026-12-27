//! Check containers on a machine's Docker, hardened as roll's own nodes harden them (docs/code/ci.md,
//! "Hardening"): the one definition of what a check's container gets, used by roll's nodes
//! (code-preview) and by runners on customers' machines (`roll ci runner up`) alike.
//!
//! Values never go on a command line: a job's variables reach the `docker` CLI's own environment
//! and the container by name. The CLI never sees the runner's own token (`TOKEN_ENV`).

use anyhow::{Context, bail};
use std::process::Stdio;
use tokio::process::Command;
use tracing::debug;

/// The variable a runner's token may come in: never passed on to `docker` or a job.
pub const TOKEN_ENV: &str = "ROLL_CI_RUNNER_TOKEN";

/// Every container roll code starts carries this label (`check` or `preview`), so leftovers
/// from a crash can be found and removed.
pub const LABEL: &str = "sh.roll.code";

pub async fn docker(args: &[&str]) -> anyhow::Result<String> {
    docker_with_env(args, &[]).await
}

/// `docker <args>` with `env` in the docker CLI's own environment, for `--env NAME` (no value)
/// to pass on: values never go on a command line (any user sees those in `ps`) or in logs.
pub async fn docker_with_env(args: &[&str], env: &[(String, String)]) -> anyhow::Result<String> {
    debug!(?args, "docker");
    let mut cmd = Command::new("docker");
    cmd.args(args).stdin(Stdio::null()).env_remove(TOKEN_ENV);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.output().await.context("running docker")?;
    if !out.status.success() {
        bail!("docker {}: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Where roll's watcher and its report go in a watched check's container.
pub const WATCHER: &str = "/.roll/watch";
pub const WATCHED: &str = "/.roll/used";

/// `/.roll` with the watcher in it, writable to whoever the image runs as (the report goes
/// there): a tar for the container's `/`.
pub fn watcher_tar(watcher: &[u8]) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    for (path, kind, mode, data) in [(".roll/", tar::EntryType::Directory, 0o777, &[][..]), (".roll/watch", tar::EntryType::Regular, 0o755, watcher)] {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(kind);
        h.set_mode(mode);
        h.set_size(data.len() as u64);
        b.append_data(&mut h, path, data).expect("a tar in memory");
    }
    b.into_inner().expect("a tar in memory")
}

/// The watcher's arguments for a check in `/workspace`.
pub fn watched_args(setup: Option<&str>, run: &str) -> Vec<String> {
    vec![WATCHED.into(), "/workspace".into(), setup.unwrap_or("").into(), run.into()]
}

/// Variables the docker CLI reads itself: a job's must not reach its environment.
pub fn docker_reads(k: &str) -> bool {
    let u = k.to_ascii_uppercase();
    ["DOCKER_", "XDG_", "LD_", "SSL_"].iter().any(|p| u.starts_with(p)) || ["PATH", "HOME", "HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY", "TMPDIR"].contains(&u.as_str())
}

/// An env file only this user reads, removed when dropped. Env files hold one line per value.
pub fn private_env_file(env: &[(String, String)]) -> anyhow::Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut f = tempfile::Builder::new().prefix("roll-env-").tempfile()?;
    for (k, v) in env {
        if v.contains('\n') {
            bail!("{k} has several lines, which docker can't pass for this name");
        }
        writeln!(f, "{k}={v}")?;
    }
    f.flush()?;
    Ok(f)
}

/// How check containers (single-use ones and runners) are hardened: an init, no new privileges, a
/// process limit, gVisor's `runsc` when Docker has it, a bridge network of their own with traffic
/// between its containers off, and only the capabilities a check needs (package managers
/// running as root: `apt-get` switches user, `chown`s and writes as root), not what CI never
/// does (raw sockets, device nodes, `chroot`, file capabilities, low ports, audit).
#[derive(Clone, Debug)]
pub struct Hardening {
    /// `None`: `runsc` when Docker has it, else Docker's default. `Some("")`: Docker's default.
    pub runtime: Option<String>,
    /// The capabilities kept; every other is dropped.
    pub caps: Vec<String>,
    pub network: String,
}

/// What check containers keep by default ([`Hardening::caps`]).
pub const CHECK_CAPS: [&str; 7] = ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "SETUID", "SETGID", "KILL"];

impl Default for Hardening {
    fn default() -> Hardening {
        Hardening { runtime: None, caps: CHECK_CAPS.map(String::from).to_vec(), network: CHECKS_NETWORK.into() }
    }
}

/// The network checks join (unless a preview's own network is theirs).
pub const CHECKS_NETWORK: &str = "roll-code-checks";

static HARDENING: std::sync::OnceLock<Hardening> = std::sync::OnceLock::new();
static RUNTIME: tokio::sync::OnceCell<Option<String>> = tokio::sync::OnceCell::const_new();
static NETWORK: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

impl Hardening {
    /// `ROLL_CODE_RUNNER_RUNTIME` (`auto`, `default` or a runtime's name) and
    /// `ROLL_CODE_RUNNER_CAPS` (the capabilities kept, comma-separated, or `none`).
    pub fn from_env(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Hardening> {
        let runtime = match get("ROLL_CODE_RUNNER_RUNTIME").map(|v| v.trim().to_string()).as_deref() {
            None | Some("") | Some("auto") => None,
            Some("default") | Some("runc") => Some(String::new()),
            Some(r) if r.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) => Some(r.to_string()),
            Some(r) => bail!("ROLL_CODE_RUNNER_RUNTIME is auto, default or a runtime's name, not {r:?}"),
        };
        let caps = match get("ROLL_CODE_RUNNER_CAPS").map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            None => CHECK_CAPS.map(String::from).to_vec(),
            Some(v) if v.eq_ignore_ascii_case("none") => Vec::new(),
            Some(v) => {
                let mut caps = Vec::new();
                for c in v.split(',').map(str::trim).filter(|c| !c.is_empty()) {
                    let c = c.to_ascii_uppercase();
                    let c = c.strip_prefix("CAP_").unwrap_or(&c).to_string();
                    if c == "ALL" || !c.bytes().all(|b| b.is_ascii_uppercase() || b == b'_') {
                        bail!("ROLL_CODE_RUNNER_CAPS names capabilities (CHOWN,SETUID…) or is none, not {c:?}");
                    }
                    // With either, a job could make what roll reads as overlayfs' own in its
                    // writable layer (a whiteout device, a `trusted.overlay.*` attribute), and a
                    // promotion would carry it into the repo's blessed state.
                    if c == "MKNOD" || c == "SYS_ADMIN" {
                        bail!("ROLL_CODE_RUNNER_CAPS can't keep {c}: with it a check could forge overlayfs' whiteouts or attributes in what roll CI keeps (docs/code/ci.md, \"Hardening\")");
                    }
                    caps.push(c);
                }
                caps
            }
        };
        Ok(Hardening { runtime, caps, ..Hardening::default() })
    }

    /// Use this for every check container this process makes (once, at startup).
    pub fn install(self) {
        let _ = HARDENING.set(self);
    }

    pub fn current() -> &'static Hardening {
        HARDENING.get_or_init(Hardening::default)
    }

    /// The `docker create`/`run` arguments, the checks' network made if it isn't there.
    /// `network`: false when the container joins a network of its own.
    pub async fn args(&self, network: bool) -> anyhow::Result<Vec<String>> {
        let mut a: Vec<String> = ["--init", "--security-opt", "no-new-privileges", "--cap-drop", "ALL"].map(String::from).to_vec();
        for c in &self.caps {
            a.extend(["--cap-add".into(), c.clone()]);
        }
        let runtime = match &self.runtime {
            Some(r) if r.is_empty() => None,
            Some(r) => Some(r.clone()),
            None => RUNTIME
                .get_or_init(|| async {
                    let runtimes = docker(&["info", "--format", "{{json .Runtimes}}"]).await.unwrap_or_default();
                    runtimes.contains("\"runsc\"").then(|| "runsc".to_string())
                })
                .await
                .clone(),
        };
        if let Some(r) = runtime {
            a.extend(["--runtime".into(), r]);
        }
        if network {
            let n = self.network.clone();
            NETWORK
                .get_or_try_init(|| async move {
                    if docker(&["network", "inspect", "-f", "{{.Name}}", &n]).await.is_ok() {
                        return Ok(());
                    }
                    let mut args = vec!["network".to_string(), "create".into(), "--driver".into(), "bridge".into(), "--opt".into(), "com.docker.network.bridge.enable_icc=false".into(), "--label".into(), format!("{LABEL}=network")];
                    args.push(n.clone());
                    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
                    match docker(&argv).await {
                        Ok(_) => Ok(()),
                        Err(e) if e.to_string().contains("already exists") => Ok(()),
                        Err(e) => Err(e),
                    }
                })
                .await?;
            a.extend(["--network".into(), self.network.clone()]);
        }
        Ok(a)
    }
}

/// Container-side resource limits: memory without swap, CPUs, and a process cap.
pub fn limits(memory_mb: u32, cpus: f64) -> Vec<String> {
    let mem = format!("{memory_mb}m");
    vec![
        "--memory".into(),
        mem.clone(),
        "--memory-swap".into(),
        mem,
        "--cpus".into(),
        format!("{cpus}"),
        "--pids-limit".into(),
        "1024".into(),
    ]
}

/// Whether `docker pull`'s error output is the registry (or Docker) refusing the image itself (it
/// doesn't exist, it's denied, its name isn't one) rather than anything failing on the way. Only
/// Docker's own fixed messages count, and each phrase holds a space, which no image reference can,
/// so a tree can't word its way in; anything else (the daemon or a registry unreachable or
/// erroring) is roll's.
pub fn image_refused(stderr: &str) -> bool {
    stderr.lines().map(|l| l.trim().strip_prefix("Error response from daemon: ").unwrap_or(l.trim())).any(|l| {
        l.starts_with("pull access denied for ")
            || l.starts_with("invalid reference format")
            || (l.starts_with("failed to resolve reference ") && l.ends_with(": not found"))
            || (l.starts_with("manifest for ") && l.ends_with(": manifest unknown"))
            || l == "error from registry: denied"
            || l.starts_with("error from registry: unauthorized")
            || l.ends_with(": denied: requested access to the resource is denied")
    })
}

/// Whether a start Docker refused is the image's, from the container's state after it: 126 and
/// 127 are Docker's codes for a command it can't execute (the image has no usable `sh`); an
/// image whose `USER` (or group) isn't in its `/etc/passwd` gets Docker's default code (128), so
/// its fixed words tell it apart (only the fixed parts are compared: the name between them is the
/// image's). Anything else is the machine's.
pub fn start_refused_by_image(exit_code: i64, error: &str) -> bool {
    let no_such_user = (error.starts_with("unable to find user ") && error.ends_with(": no matching entries in passwd file"))
        || (error.starts_with("unable to find group ") && error.ends_with(": no matching entries in group file"));
    matches!(exit_code, 126 | 127) || no_such_user
}

pub fn random_suffix() -> String {
    const ALPHABET: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut b = [0u8; 10];
    getrandom::fill(&mut b).expect("system randomness");
    b.iter().map(|x| ALPHABET[(*x as usize) % ALPHABET.len()] as char).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn caps_that_could_forge_overlayfs_entries_are_refused() {
        let with = |v: &'static str| super::Hardening::from_env(move |k| (k == "ROLL_CODE_RUNNER_CAPS").then(|| v.to_string()));
        for v in ["CHOWN,MKNOD", "cap_sys_admin", "SYS_ADMIN"] {
            assert!(with(v).unwrap_err().to_string().contains("can't keep"), "{v}");
        }
        assert_eq!(with("chown,cap_kill").unwrap().caps, ["CHOWN", "KILL"]);
    }

    use super::image_refused;

    // Docker 29's own words, as `docker pull` prints them.

    #[test]
    fn a_repository_that_doesnt_exist_is_refused() {
        assert!(image_refused("Error response from daemon: pull access denied for nope, repository does not exist or may require 'docker login'\n"));
    }

    #[test]
    fn a_tag_that_doesnt_exist_is_refused() {
        assert!(image_refused("Error response from daemon: failed to resolve reference \"docker.io/library/alpine:3.99\": docker.io/library/alpine:3.99: not found\n"));
        assert!(image_refused("Error response from daemon: manifest for alpine:3.99 not found: manifest unknown: manifest unknown\n"));
    }

    #[test]
    fn a_registry_denying_it_is_refused() {
        assert!(image_refused("Error response from daemon: error from registry: denied\ndenied\n"));
        assert!(image_refused("Error response from daemon: error from registry: unauthorized: authentication required\n"));
    }

    #[test]
    fn a_name_that_isnt_a_reference_is_refused() {
        assert!(image_refused("invalid reference format: repository name (library/Bad) must be lowercase\n"));
    }

    #[test]
    fn anything_on_the_way_is_not() {
        assert!(!image_refused("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?\n"));
        assert!(!image_refused("Error response from daemon: Get \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io: i/o timeout\n"));
        assert!(!image_refused("Error response from daemon: error from registry: internal server error\n"));
        // An image named for the words still has no space in it.
        assert!(!image_refused("Error response from daemon: Get \"https://r.example/v2/denied/not-found/manifests/x\": EOF\n"));
    }
}
