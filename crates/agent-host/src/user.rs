//! Two users on roll's sandboxes (docs/code/agents.md, "Two users"; docs/code/bots.md §7.3).
//!
//! roll's sandbox image runs the daemon as `roll` and everything an agent can make run as a
//! second user, `agent`: providers and what they start (shells, MCP servers), terminals and git.
//! The daemon's data directory (`agent.db`, `config.toml`, the seal key and the endpoint keys
//! sealed to it) is `roll`'s, 0700, so nothing a provider runs (an `auto_edit` edit, an injected
//! command) can read or change it. What an agent works in (worktrees, clones, its own home with
//! its provider logins) is `agent`'s.
//!
//! Only a fresh home gets two users: one whose data directory the daemon makes itself, marking it
//! with a layout file ([`LAYOUT_FILE`]). A home an older image laid out for one user stays as it
//! is (nothing in it moves or changes owner) and runs as `roll` alone; its `hello` doesn't name
//! [`agent_proto::feature::ISOLATED`], so a bot's turn never gets full access there.
//!
//! The image sets `ROLL_AGENT_RUN_AS=agent` and starts `roll agent up` as root; [`enter`], first
//! thing, drops it to `roll`. With two users it keeps only CAP_SETUID and CAP_SETGID (to start
//! children as `agent`) and CAP_KILL (to stop them); with one, nothing. Whatever goes wrong on
//! the way ends as `roll` with every capability cleared and no new privileges, or not at all:
//! never root. The container's env is the tenant's (the owner's provider keys, copied secrets):
//! the root step hands it over in a memfd and starts the daemon again with a fixed env of its own
//! and roll's `ROLL_*` variables; the tenant's goes only to what agents run ([`confine`]).
//!
//! Every child the daemon starts for an agent goes through [`confine`]: the agent's uid and gid,
//! no supplementary groups, no capabilities, no new privileges, the tenant's env and none of
//! roll's own variables. A file the daemon itself makes or opens where an agent works goes
//! through [`as_agent`], with the agent's file system identity, so a symlink an agent planted
//! can't lead the daemon into its own data.
//!
//! Without `ROLL_AGENT_RUN_AS` (a person's own `roll agent up`) nothing here does anything: one
//! user, as before.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_variables))] // Switching users is Linux's.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The variable roll's sandbox image sets to the agent user's name.
pub const RUN_AS: &str = "ROLL_AGENT_RUN_AS";
/// The daemon's own user (`roll` when unset), which [`enter`] drops to from root.
pub const DAEMON_USER: &str = "ROLL_AGENT_DAEMON_USER";
/// Set by the root step when the daemon it starts runs as one user.
const ONE_USER: &str = "ROLL_AGENT_ONE_USER";
/// The memfd that carries the tenant's env from the root step to the daemon.
pub const TENANT_FD: &str = "ROLL_AGENT_TENANT_FD";
/// The file in the daemon's data directory that says the home was laid out for two users.
pub const LAYOUT_FILE: &str = "layout";
/// Set (`two-users`) by roll's control plane alone, on a sandbox it makes with a disk of its own:
/// only such a home is laid out for two users, never one an older image ran agents in as `roll`,
/// whatever files that one holds.
pub const LAYOUT_ENV: &str = "ROLL_AGENT_LAYOUT";
const LAYOUT: &str = "two-users 1\n";
/// The daemon's own `PATH` on the image.
const DAEMON_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Who and where a process is: set by the daemon for itself and its children, never the tenant's.
const IDENTITY: &[&str] = &["HOME", "USER", "LOGNAME", "SHELL", "MAIL", "PWD", "OLDPWD", "SHLVL", "_"];

/// The user agents run as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    /// Its home: provider logins and the daemon's work directory for it live here.
    pub home: PathBuf,
    pub shell: PathBuf,
}

static AGENT: OnceLock<Agent> = OnceLock::new();
/// The tenant's env, once [`enter`] took it from the container's (image only).
static TENANT: OnceLock<Vec<(OsString, OsString)>> = OnceLock::new();
/// The memfd it came in, kept (close-on-exec) for the daemon's own start again.
static TENANT_MEMFD: OnceLock<i32> = OnceLock::new();

/// A variable of the tenant's env (on the image), else of this process's.
pub fn env_var_os(name: &str) -> Option<OsString> {
    if let Some(t) = TENANT.get()
        && let Some((_, v)) = t.iter().rev().find(|(k, _)| k == name)
    {
        return Some(v.clone());
    }
    std::env::var_os(name)
}

/// [`env_var_os`] as UTF-8.
pub fn env_var(name: &str) -> Option<String> {
    env_var_os(name).and_then(|v| v.into_string().ok())
}

/// Gives a child the daemon runs for itself (1Password's `op`, a registry install) the tenant's
/// env, under what the caller set. A no-op off the image.
pub fn tenant_env(cmd: &mut std::process::Command) {
    if let Some(t) = TENANT.get() {
        let set: Vec<OsString> = cmd.get_envs().map(|(k, _)| k.to_os_string()).collect();
        for (k, v) in t {
            if !set.contains(k) {
                cmd.env(k, v);
            }
        }
    }
}

/// The tenant's env from the container's: everything but roll's own variables, who and where
/// the process is, and names that make programs load code (said by name, never value).
fn tenant_of(vars: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    vars.filter(|(k, _)| {
        let name = k.to_string_lossy();
        if agent_proto::sandbox_env_injects(&name) {
            eprintln!("roll agent: {name} is left out of what agents run: it makes programs load code");
            return false;
        }
        !name.starts_with("ROLL_") && !IDENTITY.contains(&name.as_ref())
    })
    .collect()
}

/// The agent user, when this daemon runs agents as one.
pub fn agent() -> Option<&'static Agent> {
    AGENT.get()
}

/// The processes of real user `uid` now, this process and the sessions in `keep` never among them
/// (a person's terminal leads its own session; what's moved out of one with `setsid` isn't kept).
/// `/proc` that can't be read is an error; a process that ended meanwhile is skipped.
pub fn processes_of(uid: u32, keep: &[i32]) -> std::io::Result<Vec<i32>> {
    let me = std::process::id() as i32;
    // Gone meanwhile: nothing left of it to end.
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH);
    let mut found = Vec::new();
    for e in std::fs::read_dir("/proc")? {
        let Some(pid) = e?.file_name().to_str().and_then(|n| n.parse::<i32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        let status = match std::fs::read_to_string(format!("/proc/{pid}/status")) {
            Ok(s) => s,
            Err(e) if gone(&e) => continue,
            Err(e) => return Err(e),
        };
        let real = status.lines().find_map(|l| l.strip_prefix("Uid:")).and_then(|r| r.split_whitespace().next()?.parse::<u32>().ok());
        if real != Some(uid) {
            continue;
        }
        let stat = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(s) => s,
            Err(e) if gone(&e) => continue,
            Err(e) => return Err(e),
        };
        // The fields after the command's `)`: the session is the 4th.
        let session = stat.rsplit_once(") ").and_then(|(_, rest)| rest.split_whitespace().nth(3)?.parse::<i32>().ok());
        let Some(session) = session else { return Err(std::io::Error::other(format!("/proc/{pid}/stat can't be read"))) };
        if !keep.contains(&session) {
            found.push(pid);
        }
    }
    Ok(found)
}

/// Ends every process of the agent user `uid` but the sessions in `keep` ([`processes_of`]): each
/// is stopped first, and the user's processes are read again until no new one appears (a watcher
/// that forks again can't once it's stopped), then all are killed. How many. Any failure but a
/// process that already ended is an error.
pub fn freeze_and_kill(uid: u32, keep: &[i32]) -> std::io::Result<usize> {
    let signal = |pid: i32, sig: libc::c_int| {
        // SAFETY: a signal to a process of the agent user (CAP_KILL).
        if unsafe { libc::kill(pid, sig) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
    };
    freeze_then_kill(|| processes_of(uid, keep), signal)
}

/// How many times [`freeze_then_kill`] reads the processes again before it gives up (a process that
/// keeps new ones coming faster than they're stopped).
const FREEZE_ROUNDS: usize = 200;

/// [`freeze_and_kill`] over `scan` and `signal`.
fn freeze_then_kill(mut scan: impl FnMut() -> std::io::Result<Vec<i32>>, signal: impl Fn(i32, libc::c_int) -> std::io::Result<()>) -> std::io::Result<usize> {
    let send = |pid: i32, sig| match signal(pid, sig) {
        Ok(()) => Ok(true),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => Ok(false),
        Err(e) => Err(std::io::Error::new(e.kind(), format!("signalling process {pid}: {e}"))),
    };
    let mut stopped = std::collections::BTreeSet::new();
    for _ in 0..FREEZE_ROUNDS {
        let new: Vec<i32> = scan()?.into_iter().filter(|p| !stopped.contains(p)).collect();
        if new.is_empty() {
            let mut killed = 0;
            for pid in stopped {
                if send(pid, libc::SIGKILL)? {
                    killed += 1;
                }
            }
            return Ok(killed);
        }
        for pid in new {
            send(pid, libc::SIGSTOP)?;
            stopped.insert(pid);
        }
    }
    // Still new ones: end what's stopped, and say it didn't all end.
    for pid in stopped {
        let _ = send(pid, libc::SIGKILL);
    }
    Err(std::io::Error::other("the agent user's processes kept starting new ones"))
}

/// What this daemon's `hello` names ([`agent_proto::feature`]): every feature of this build,
/// [`agent_proto::feature::DISK`] where it's built (Linux), and [`agent_proto::feature::ISOLATED`] when agents run as their own user.
pub fn features() -> Vec<String> {
    let mut all = agent_proto::feature::all();
    #[cfg(target_os = "linux")]
    all.push(agent_proto::feature::DISK.into());
    if agent().is_some() {
        all.push(agent_proto::feature::ISOLATED.into());
    }
    all
}

/// The home directory agents see: the agent user's, else `$HOME`.
pub fn home() -> Option<PathBuf> {
    match agent() {
        Some(a) => Some(a.home.clone()),
        None => std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from),
    }
}

/// Runs agents as `agent` from now on. Once per process ([`enter`] does it; tests call it
/// directly); the process must be able to switch to it (CAP_SETUID, CAP_SETGID, CAP_KILL).
pub fn install(agent: Agent) -> anyhow::Result<()> {
    anyhow::ensure!(agent.uid != 0 && agent.gid != 0, "agents never run as root");
    let set = AGENT.get_or_init(|| agent.clone());
    anyhow::ensure!(*set == agent, "agents already run as {}", set.name);
    Ok(())
}

/// Makes `cmd` start as the agent user (a no-op without one). Call it on every child the daemon
/// starts for an agent; it keeps what the caller set in the child's environment.
pub fn confine(cmd: &mut std::process::Command) {
    if TENANT.get().is_some() {
        // On the image: none of roll's own variables, and the tenant's env under the caller's.
        let set: Vec<OsString> = cmd.get_envs().map(|(k, _)| k.to_os_string()).collect();
        for (k, _) in std::env::vars_os() {
            if k.to_string_lossy().starts_with("ROLL_") && !set.contains(&k) {
                cmd.env_remove(&k);
            }
        }
        tenant_env(cmd);
    }
    #[cfg(target_os = "linux")]
    if let Some(a) = agent() {
        linux::confine(cmd, a);
    }
}

/// [`confine`] for a tokio command.
pub fn confine_tokio(cmd: &mut tokio::process::Command) {
    confine(cmd.as_std_mut());
}

/// Runs `f` (file system work, synchronous) with the agent's file system identity on this
/// thread: what it makes is the agent's, and it reaches only what the agent can. Without an agent
/// user it just runs `f`.
pub fn as_agent<T>(f: impl FnOnce() -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(target_os = "linux")]
    if let Some(a) = agent() {
        let _as = linux::FsIdentity::switch(a.uid, a.gid)?;
        return f();
    }
    f()
}

/// [`as_agent`] off the async runtime.
pub async fn as_agent_blocking<T: Send + 'static>(f: impl FnOnce() -> std::io::Result<T> + Send + 'static) -> std::io::Result<T> {
    match tokio::task::spawn_blocking(move || as_agent(f)).await {
        Ok(r) => r,
        Err(e) => Err(std::io::Error::other(e)),
    }
}

/// Lets the agent read a file the daemon made for it (an attachment in a private temporary
/// file): its group becomes the agent's and it goes 0640. The daemon keeps it, and removes it.
pub fn share(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(a) = agent() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: fchown on a descriptor we own; -1 keeps the owner. The daemon is in the
        // agent's group, so no capability is needed.
        if unsafe { libc::fchown(file.as_raw_fd(), u32::MAX, a.gid) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o640))?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = file;
    Ok(())
}

/// `create_dir_all` where agents work, as the agent.
pub async fn create_dir_all(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    as_agent_blocking(move || std::fs::create_dir_all(&path)).await
}

/// `remove_dir_all` where agents work, as the agent.
pub async fn remove_dir_all(path: &Path) -> std::io::Result<()> {
    let path = path.to_path_buf();
    as_agent_blocking(move || std::fs::remove_dir_all(&path)).await
}

/// `rename` where agents work, as the agent.
pub async fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let (from, to) = (from.to_path_buf(), to.to_path_buf());
    as_agent_blocking(move || std::fs::rename(&from, &to)).await
}

/// At the start of `roll agent up`, before any other thread exists. Without
/// `ROLL_AGENT_RUN_AS` it does nothing. As root it drops to the daemon's user and starts this
/// program again with a fixed env (the tenant's in a memfd), which comes back here as that user:
/// on a fresh home it keeps the three capabilities, installs the agent user and makes its home;
/// anywhere else it runs as one user with nothing. An error only when the process couldn't end
/// as the daemon's user with no capability: it mustn't start then.
pub fn enter() -> anyhow::Result<()> {
    take_tenant();
    #[cfg(target_os = "linux")]
    if std::env::var_os(ONE_USER).is_some() {
        // SAFETY: before any other thread exists (`roll`'s main calls this first).
        unsafe { std::env::remove_var(ONE_USER) };
        linux::refuse_if_two_users()?;
    }
    let Some(name) = std::env::var(RUN_AS).ok().filter(|n| !n.trim().is_empty()) else {
        return Ok(());
    };
    let daemon = std::env::var(DAEMON_USER).ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "roll".into());
    #[cfg(target_os = "linux")]
    {
        linux::enter(name.trim(), daemon.trim())
    }
    #[cfg(not(target_os = "linux"))]
    {
        eprintln!("roll agent: {RUN_AS}={name} needs Linux: agents run as this daemon's own user");
        Ok(())
    }
}

/// The tenant's env from the root step's memfd ([`TENANT_FD`]), when there is one: read whole,
/// then kept close-on-exec so nothing the daemon starts inherits it.
fn take_tenant() {
    #[cfg(target_os = "linux")]
    if let Some(fd) = std::env::var(TENANT_FD).ok().and_then(|v| v.parse::<i32>().ok()).filter(|fd| *fd > 2) {
        match linux::read_memfd(fd) {
            Ok(vars) => {
                let _ = TENANT.set(vars);
                let _ = TENANT_MEMFD.set(fd);
            }
            Err(e) => {
                eprintln!("roll agent: the container's env didn't come through ({e}): agents run without it");
                // SAFETY: the descriptor the root step named for this process alone.
                unsafe { libc::close(fd) };
            }
        }
    }
}

/// Before the daemon execs itself again (`roll agent up` handing its login over without
/// `ROLL_AGENT_TOKEN`): the tenant's memfd stays open across that exec, and with two users the
/// three capabilities too, on this thread, the one that execs. The new process comes back
/// through [`enter`].
pub fn keep_across_exec() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    {
        if let Some(fd) = TENANT_MEMFD.get() {
            // SAFETY: fcntl on the memfd this process holds.
            unsafe { libc::fcntl(*fd, libc::F_SETFD, 0) };
        }
        if agent().is_some() {
            return linux::keep(linux::KEEP);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Agent;
    use anyhow::{Context, bail, ensure};
    use std::ffi::{CStr, CString, OsStr, OsString};
    use std::io::Write;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{DirBuilderExt, FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};

    const CAP_KILL: u32 = 5;
    const CAP_SETGID: u32 = 6;
    const CAP_SETUID: u32 = 7;
    /// What the daemon keeps with two users.
    pub(super) const KEEP: u64 = (1 << CAP_KILL) | (1 << CAP_SETGID) | (1 << CAP_SETUID);

    fn cvt(ret: libc::c_long) -> std::io::Result<libc::c_long> {
        if ret < 0 { Err(std::io::Error::last_os_error()) } else { Ok(ret) }
    }

    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: libc::c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }

    const CAP_V3: u32 = 0x2008_0522;

    /// This thread's capabilities: (effective, permitted, inheritable).
    pub(super) fn capget() -> std::io::Result<(u64, u64, u64)> {
        let mut header = CapHeader { version: CAP_V3, pid: 0 };
        let mut data = [CapData::default(); 2];
        // SAFETY: a v3 header and the two data structs v3 reads into.
        cvt(unsafe { libc::syscall(libc::SYS_capget, &mut header, data.as_mut_ptr()) })?;
        let join = |f: fn(&CapData) -> u32| u64::from(f(&data[0])) | (u64::from(f(&data[1])) << 32);
        Ok((join(|d| d.effective), join(|d| d.permitted), join(|d| d.inheritable)))
    }

    /// Sets this thread's capabilities. Async-signal-safe: a child calls it before exec.
    fn capset(effective: u64, permitted: u64, inheritable: u64) -> std::io::Result<()> {
        let mut header = CapHeader { version: CAP_V3, pid: 0 };
        let data = [
            CapData { effective: effective as u32, permitted: permitted as u32, inheritable: inheritable as u32 },
            CapData { effective: (effective >> 32) as u32, permitted: (permitted >> 32) as u32, inheritable: (inheritable >> 32) as u32 },
        ];
        // SAFETY: a v3 header and the two data structs v3 reads.
        cvt(unsafe { libc::syscall(libc::SYS_capset, &mut header, data.as_ptr()) })?;
        Ok(())
    }

    fn prctl(option: libc::c_int, arg: libc::c_ulong) -> std::io::Result<libc::c_long> {
        // SAFETY: prctl with integer arguments.
        cvt(unsafe { libc::prctl(option, arg, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }.into())
    }

    fn ambient(op: libc::c_int, cap: u32) -> std::io::Result<libc::c_long> {
        // SAFETY: prctl with integer arguments.
        cvt(unsafe { libc::prctl(libc::PR_CAP_AMBIENT, op as libc::c_ulong, cap as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }.into())
    }

    fn root() -> bool {
        // SAFETY: plain getters.
        unsafe { libc::geteuid() == 0 || libc::getuid() == 0 }
    }

    /// A user from the system's user database.
    pub(super) fn lookup(name: &str) -> anyhow::Result<Agent> {
        let c = CString::new(name).context("a user name with a NUL")?;
        // SAFETY: a zeroed passwd is a valid out-parameter; getpwnam_r fills it from `buf`.
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buf = vec![0 as libc::c_char; 1 << 14];
        let mut found = std::ptr::null_mut();
        // SAFETY: valid pointers and the buffer's real length.
        let rc = unsafe { libc::getpwnam_r(c.as_ptr(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut found) };
        if rc != 0 || found.is_null() {
            bail!("no user {name} on this machine");
        }
        // SAFETY: getpwnam_r succeeded: the strings point into `buf`, NUL-terminated.
        let text = |p: *const libc::c_char| PathBuf::from(OsStr::from_bytes(unsafe { CStr::from_ptr(p) }.to_bytes()));
        Ok(Agent { name: name.into(), uid: pwd.pw_uid, gid: pwd.pw_gid, home: text(pwd.pw_dir), shell: text(pwd.pw_shell) })
    }

    fn say(agent: &str, why: &anyhow::Error) {
        eprintln!("roll agent: agents run as this daemon's own user, not {agent}: {why:#}. A bot's turn here never gets full access.");
    }

    pub(super) fn enter(name: &str, daemon_name: &str) -> anyhow::Result<()> {
        if root() {
            // (No reason not to start.)
            if let Err(e) = write_hosts(Path::new("/etc/hosts"), &hostname(), std::net::TcpListener::bind("[::1]:0").is_ok()) {
                eprintln!("roll agent: /etc/hosts can't be written ({e}): localhost may not resolve here");
            }
            let daemon = lookup(daemon_name).with_context(|| format!("`roll agent up` started as root drops to {daemon_name}"))?;
            ensure!(daemon.uid != 0, "{daemon_name} is root");
            let agent = match ready_to_isolate(name, &daemon) {
                Ok(a) => Some(a),
                Err(e) => {
                    say(name, &e);
                    None
                }
            };
            let failed = become_daemon(&daemon, agent.as_ref());
            // It stopped part-way: whatever this process is now, it ends as the daemon's user
            // with nothing, or doesn't start.
            say(name, &failed);
            lockdown(Some(&daemon)).context("dropping to the daemon's user")?;
            return Ok(());
        }
        // After the drop (or started as the daemon's user): the tenant's env came in the memfd,
        // else it's this process's own (no root step to keep it from).
        if super::TENANT.get().is_none() {
            let _ = super::TENANT.set(super::tenant_of(std::env::vars_os()));
        }
        match isolate(name, daemon_name) {
            Ok(()) => Ok(()),
            Err(e) => {
                say(name, &e);
                lockdown(lookup(daemon_name).ok().as_ref()).context("dropping every capability")
            }
        }
    }

    /// The machine's own name, if programs can look it up as one.
    fn hostname() -> String {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default().trim().to_string();
        let ok = !name.is_empty() && name.len() <= 253 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b));
        if ok { name } else { String::new() }
    }

    /// `localhost` and the machine's own name (`host`, when it has one) in `path`, for a machine that comes without that file, as
    /// roll's do: programs would ask a name server for them. One that is there is never touched: Docker mounts its own. `v6`: the
    /// machine has `::1`. Where it hasn't, the file doesn't say so, or programs would go there first.
    fn write_hosts(path: &Path, host: &str, v6: bool) -> std::io::Result<()> {
        let own = if host.is_empty() || host == "localhost" { String::new() } else { format!(" {host}") };
        let mut hosts = format!("127.0.0.1\tlocalhost{own}\n");
        if v6 {
            hosts.push_str(&format!("::1\tlocalhost{own} ip6-localhost ip6-loopback\n"));
        }
        // (`create_new` follows no symlink either.)
        let mut file = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
            Err(e) => return Err(e),
        };
        // Whatever this process's umask is: everybody reads it.
        file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
        file.write_all(hosts.as_bytes())
    }

    /// What the root step can check before it drops: the users, and that it can keep the three.
    fn ready_to_isolate(name: &str, daemon: &Agent) -> anyhow::Result<Agent> {
        let agent = lookup(name)?;
        ensure!(agent.uid != 0 && agent.uid != daemon.uid, "{} can't be both or root", agent.name);
        let (_, permitted, _) = capget()?;
        ensure!(permitted & KEEP == KEEP, "the container doesn't allow CAP_SETUID, CAP_SETGID and CAP_KILL");
        Ok(agent)
    }

    /// From root to the daemon's user (keeping the three across one exec, ambient, when `agent`
    /// is set; nothing otherwise), started again with a fixed env and the tenant's in a memfd.
    /// Returns only when something failed.
    fn become_daemon(daemon: &Agent, agent: Option<&Agent>) -> anyhow::Error {
        // The tenant's env: from the entrypoint's memfd when it came in one (the image's), else
        // this process's own.
        let vars = super::TENANT.get().cloned().unwrap_or_else(|| super::tenant_of(std::env::vars_os()));
        let tenant = match write_memfd(&vars).context("handing the container's env over") {
            Ok(fd) => fd,
            Err(e) => return e,
        };
        let run = || -> anyhow::Result<std::convert::Infallible> {
            let keep = if agent.is_some() { KEEP } else { 0 };
            // The bounding set too, where the container lets this process (CAP_SETPCAP).
            for cap in (0..64).filter(|c| keep & (1 << c) == 0) {
                let _ = prctl(libc::PR_CAPBSET_DROP, cap);
            }
            let groups = [agent.map_or(daemon.gid, |a| a.gid)];
            // SAFETY: syscalls on this, the only, thread (`enter` runs before the runtime starts);
            // glibc applies the id changes to every thread anyway.
            unsafe {
                prctl(libc::PR_SET_KEEPCAPS, u64::from(keep != 0) as libc::c_ulong)?;
                cvt(libc::setgroups(1, groups.as_ptr()).into()).context("setgroups")?;
                cvt(libc::setresgid(daemon.gid, daemon.gid, daemon.gid).into()).context("setresgid")?;
                cvt(libc::setresuid(daemon.uid, daemon.uid, daemon.uid).into()).context("setresuid")?;
            }
            if keep != 0 {
                self::keep(keep)?;
            } else {
                clear()?;
            }
            prctl(libc::PR_SET_NO_NEW_PRIVS, 1)?;
            let mut cmd = std::process::Command::new("/proc/self/exe");
            cmd.args(std::env::args_os().skip(1)).env_clear();
            for (k, v) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("ROLL_")) {
                cmd.env(k, v);
            }
            if agent.is_none() {
                // One user: the start again doesn't try (or say it) a second time, and doesn't
                // start on a home laid out for two users ([`refuse_if_two_users`]).
                cmd.env_remove(super::RUN_AS).env(super::ONE_USER, "1");
            }
            cmd.env("PATH", super::DAEMON_PATH)
                .env("LANG", "C.UTF-8")
                .env("HOME", &daemon.home)
                .env("USER", &daemon.name)
                .env("LOGNAME", &daemon.name)
                .env("SHELL", &daemon.shell)
                .env(super::TENANT_FD, tenant.to_string());
            if let Some(arg0) = std::env::args_os().next() {
                cmd.arg0(arg0);
            }
            Err(anyhow::Error::new(cmd.exec()).context("starting roll again as the daemon's user"))
        };
        match run() {
            Ok(never) => match never {},
            Err(e) => {
                // Not handed over: nothing this process starts from here may inherit it.
                // SAFETY: the memfd made above, which nothing else holds.
                unsafe { libc::close(tenant) };
                e
            }
        }
    }

    /// The tenant's env in a memfd (`NAME=value\0` each), at its start, open across exec.
    fn write_memfd(vars: &[(OsString, OsString)]) -> std::io::Result<i32> {
        let mut blob = Vec::new();
        for (k, v) in vars {
            blob.extend_from_slice(k.as_bytes());
            blob.push(b'=');
            blob.extend_from_slice(v.as_bytes());
            blob.push(0);
        }
        // SAFETY: a NUL-terminated name; sealable, not close-on-exec (the daemon's start again reads it).
        let fd = cvt(unsafe { libc::memfd_create(c"roll-tenant-env".as_ptr(), libc::MFD_ALLOW_SEALING) }.into())? as i32;
        // SAFETY: the memfd we just made and own: closed if it isn't handed over.
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(&blob)?;
        // What the daemon reads is what was written: no write, grow, shrink or new seal.
        // SAFETY: fcntl on that descriptor.
        cvt(unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, libc::F_SEAL_SEAL | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_WRITE) }.into())?;
        Ok(std::os::fd::IntoRawFd::into_raw_fd(f))
    }

    /// The tenant's env from the memfd `fd` (read from its start, at most 4 MiB), which goes
    /// close-on-exec and stays open for [`super::keep_across_exec`].
    pub(super) fn read_memfd(fd: i32) -> std::io::Result<Vec<(OsString, OsString)>> {
        // SAFETY: the memfd the root step made for this process; kept open (ManuallyDrop).
        let f = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) });
        let mut blob = Vec::new();
        let mut at = 0u64;
        let mut chunk = vec![0u8; 64 << 10];
        loop {
            let n = f.read_at(&mut chunk, at)?;
            if n == 0 {
                break;
            }
            at += n as u64;
            if at > 4 << 20 {
                return Err(std::io::Error::other("more than 4 MiB"));
            }
            blob.extend_from_slice(&chunk[..n]);
        }
        // SAFETY: fcntl on that descriptor.
        cvt(unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) }.into())?;
        Ok(blob
            .split(|b| *b == 0)
            .filter_map(|kv| {
                let at = kv.iter().position(|b| *b == b'=')?;
                Some((OsStr::from_bytes(&kv[..at]).to_os_string(), OsStr::from_bytes(&kv[at + 1..]).to_os_string()))
            })
            .filter(|(k, _)| !k.is_empty())
            .collect())
    }

    /// As the daemon's user after the drop: two users on a fresh home ([`layout`]), keeping the
    /// three capabilities; an error leaves the caller to [`lockdown`].
    fn isolate(name: &str, daemon_name: &str) -> anyhow::Result<()> {
        let daemon = lookup(daemon_name)?;
        let agent = lookup(name)?;
        ensure!(agent.uid != 0 && daemon.uid != 0 && agent.uid != daemon.uid, "{} and {} must be two users, neither root", agent.name, daemon.name);
        // SAFETY: plain getters.
        let (euid, uid) = unsafe { (libc::geteuid(), libc::getuid()) };
        ensure!(euid == daemon.uid && uid == daemon.uid, "it runs as neither root nor {}", daemon.name);
        let (_, permitted, _) = capget()?;
        ensure!(permitted & KEEP == KEEP, "this process lacks CAP_SETUID, CAP_SETGID or CAP_KILL");
        ensure!(
            std::env::var(super::LAYOUT_ENV).as_deref() == Ok("two-users"),
            "this sandbox was made before two users (a new one gets them)"
        );
        let data = crate::config::default_home()?;
        let fresh = match layout(&data, agent.uid)? {
            Layout::Fresh => true,
            Layout::TwoUsers => false,
            Layout::OneUser => bail!("{} was laid out for one user by an older image, and stays so (a new sandbox gets two)", data.display()),
        };
        // The daemon reads what agents make (file browsing, logos) through the agent's group.
        let groups = [agent.gid];
        // SAFETY: one gid; nothing but this thread exists yet.
        cvt(unsafe { libc::setgroups(1, groups.as_ptr()) }.into())?;
        make_home(&daemon, &agent)?;
        // It can act as the agent (setfsuid: what it makes where agents work is theirs) before
        // the home is laid out for two users for good.
        {
            let probe = agent.home.join(format!(".roll-probe-{}", std::process::id()));
            let _as = FsIdentity::switch(agent.uid, agent.gid)?;
            let made = std::fs::File::create_new(&probe).and_then(|f| f.metadata()).map(|m| m.uid());
            let _ = std::fs::remove_file(&probe);
            ensure!(made? == agent.uid, "what it makes as {} isn't {}'s", agent.name, agent.name);
        }
        if fresh {
            write_layout(&data, &agent)?;
        }
        // Keep the three, not across exec: nothing the daemon starts inherits them.
        let _ = prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong);
        capset(KEEP, KEEP, 0)?;
        prctl(libc::PR_SET_NO_NEW_PRIVS, 1)?;
        super::install(agent)
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Layout {
        /// No data directory yet: the daemon lays it out, for two users.
        Fresh,
        TwoUsers,
        /// An older image's: one user, left as it is.
        OneUser,
    }

    /// The home's layout from its data directory. Two users only by its marker: a regular file,
    /// one link, owned by the agent user (`agent_uid`) inside the daemon's own 0700 directory.
    /// Nothing that ran as `roll` alone (an older image, a boot that couldn't switch users) can
    /// make a file another user owns, and the agent user can't reach that directory: only a
    /// daemon that could act as the agent laid it out ([`write_layout`]).
    pub(super) fn layout(data: &Path, agent_uid: u32) -> std::io::Result<Layout> {
        match std::fs::symlink_metadata(data) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Layout::Fresh),
            Err(e) => Err(e),
            Ok(m) if !m.is_dir() => Ok(Layout::OneUser),
            Ok(_) => {
                let marker = data.join(super::LAYOUT_FILE);
                let ok = std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.uid() == agent_uid)
                    && std::fs::read_to_string(&marker).is_ok_and(|text| text == super::LAYOUT);
                Ok(if ok { Layout::TwoUsers } else { Layout::OneUser })
            }
        }
    }

    /// The data directory, made with its marker in a sibling and renamed into place, so a stop
    /// half-way never leaves a data directory without one. The marker is made as the agent user
    /// in its home (so it's that user's) and moved in by the daemon.
    fn write_layout(data: &Path, agent: &Agent) -> anyhow::Result<()> {
        let parent = data.parent().context("the data directory has no parent")?;
        std::fs::create_dir_all(parent)?;
        let staged = parent.join(format!(".roll-agent-layout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staged);
        std::fs::DirBuilder::new().mode(0o700).create(&staged)?;
        let made = agent.home.join(format!(".roll-layout-{}", std::process::id()));
        {
            let _as = FsIdentity::switch(agent.uid, agent.gid)?;
            let _ = std::fs::remove_file(&made);
            std::fs::OpenOptions::new().write(true).create_new(true).mode(0o444).open(&made)?.write_all(super::LAYOUT.as_bytes())?;
        }
        std::fs::rename(&made, staged.join(super::LAYOUT_FILE))?;
        std::fs::rename(&staged, data).with_context(|| format!("making {}", data.display()))?;
        ensure!(layout(data, agent.uid)? == Layout::TwoUsers, "{} didn't come out laid out for two users", data.display());
        Ok(())
    }

    /// Ends as the daemon's user (from root: `daemon`) with no capability in any set where it can
    /// (the bounding set needs CAP_SETPCAP), no supplementary group but its own and no new
    /// privileges, checked; an error when that isn't so. Agents then run as that user.
    pub(super) fn lockdown(daemon: Option<&Agent>) -> anyhow::Result<()> {
        // SAFETY: before any other thread exists ([`super::enter`]).
        unsafe { std::env::remove_var(super::RUN_AS) };
        if root() {
            let d = daemon.context("no user to drop to")?;
            for cap in 0..64 {
                let _ = prctl(libc::PR_CAPBSET_DROP, cap);
            }
            let groups = [d.gid];
            // SAFETY: as in `become_daemon`. Without keep-caps a uid change from 0 clears them all.
            unsafe {
                let _ = prctl(libc::PR_SET_KEEPCAPS, 0);
                cvt(libc::setgroups(1, groups.as_ptr()).into()).context("setgroups")?;
                cvt(libc::setresgid(d.gid, d.gid, d.gid).into()).context("setresgid")?;
                cvt(libc::setresuid(d.uid, d.uid, d.uid).into()).context("setresuid")?;
            }
        } else {
            // Only its own group (the agent's went in at the drop); possible while it has CAP_SETGID.
            // SAFETY: a plain getter, and one gid.
            let gid = unsafe { libc::getgid() };
            let _ = cvt(unsafe { libc::setgroups(1, [gid].as_ptr()) }.into());
        }
        clear()?;
        prctl(libc::PR_SET_NO_NEW_PRIVS, 1)?;
        ensure!(!root(), "still root");
        // However far the drop got, the daemon's user runs with its own identity and data
        // directory (`config::default_home`), never the one it started with.
        // SAFETY: plain getters; then before any other thread exists ([`super::enter`]).
        if let Some(d) = daemon.filter(|d| unsafe { libc::getuid() } == d.uid) {
            unsafe {
                std::env::set_var("HOME", &d.home);
                std::env::set_var("USER", &d.name);
                std::env::set_var("LOGNAME", &d.name);
                std::env::set_var("SHELL", &d.shell);
            }
            refuse_if_two_users()?;
        }
        ensure!(capget()? == (0, 0, 0), "capabilities left");
        for cap in 0..64 {
            ensure!(!matches!(ambient(libc::PR_CAP_AMBIENT_IS_SET, cap), Ok(1)), "an ambient capability left");
        }
        ensure!(prctl(libc::PR_GET_NO_NEW_PRIVS, 0)? == 1, "no new privileges isn't set");
        Ok(())
    }

    /// About to run as one user: refused on a home laid out for two users (what agents ran this
    /// time could change the daemon's data, and its logins and worktrees are the agent user's).
    /// It doesn't start; its marker and data stay, and a boot that can switch users goes on as
    /// two. Only a home with no data yet (a fresh one's first boot) or one never laid out for two
    /// runs as one user. A marker another user owns is the sign (no single `roll` can make one).
    pub(super) fn refuse_if_two_users() -> anyhow::Result<()> {
        let data = crate::config::default_home()?;
        let marker = data.join(super::LAYOUT_FILE);
        // SAFETY: a plain getter.
        let me = unsafe { libc::getuid() };
        let marked = std::fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file() && m.nlink() == 1 && m.uid() != me && m.uid() != 0)
            && std::fs::read_to_string(&marker).is_ok_and(|text| text == super::LAYOUT);
        ensure!(!marked, "{} is laid out for two users and this boot can't switch users, so the daemon doesn't start (its data stays; the next boot that can goes on)", data.display());
        Ok(())
    }

    /// Every capability out of this thread's effective, permitted, inheritable and ambient sets.
    fn clear() -> std::io::Result<()> {
        let _ = prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong);
        capset(0, 0, 0)
    }

    /// `caps` in this thread's sets, inheritable and ambient too, so they survive its exec.
    pub(super) fn keep(caps: u64) -> anyhow::Result<()> {
        capset(caps, caps, caps)?;
        for cap in (0..64).filter(|c| caps & (1 << c) != 0) {
            ambient(libc::PR_CAP_AMBIENT_RAISE, cap).context("raising the ambient capabilities")?;
        }
        Ok(())
    }

    /// The agent user's home: `roll`'s, in the agent's group, setgid, 2770, so it can be made on
    /// a disk only the daemon's user owns (no CAP_CHOWN) and the agent writes everything in it.
    /// The daemon's own home goes 0751 in the agent's group: an agent passes through it to its home
    /// and may list it (bubblewrap opens every folder above what it binds: `seal`), no more. What
    /// the daemon keeps there is in folders of its own, 0700.
    fn make_home(daemon: &Agent, agent: &Agent) -> anyhow::Result<()> {
        if daemon.home.parent().is_some() && agent.home.starts_with(&daemon.home) && owned_by(&daemon.home, daemon.uid) {
            let path = CString::new(daemon.home.as_os_str().as_bytes())?;
            // SAFETY: a NUL-terminated path; -1 keeps the owner. The daemon is in the agent's group.
            cvt(unsafe { libc::chown(path.as_ptr(), u32::MAX, agent.gid) }.into()).with_context(|| format!("giving {} to {}'s group", daemon.home.display(), agent.name))?;
            std::fs::set_permissions(&daemon.home, std::fs::Permissions::from_mode(0o751)).with_context(|| format!("closing {}", daemon.home.display()))?;
        }
        match std::fs::symlink_metadata(&agent.home) {
            Ok(m) if m.is_dir() && m.uid() == agent.uid => return Ok(()),
            Ok(m) if m.is_dir() && m.uid() == daemon.uid => {}
            Ok(_) => bail!("{} isn't a directory the agent user can have as its home", agent.home.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(&agent.home).with_context(|| format!("making {}", agent.home.display()))?;
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", agent.home.display())),
        }
        let path = CString::new(agent.home.as_os_str().as_bytes())?;
        // SAFETY: a NUL-terminated path; -1 keeps the owner. The daemon is in the agent's group.
        cvt(unsafe { libc::chown(path.as_ptr(), u32::MAX, agent.gid) }.into()).with_context(|| format!("giving {} to {}", agent.home.display(), agent.name))?;
        std::fs::set_permissions(&agent.home, std::fs::Permissions::from_mode(0o2770))?;
        Ok(())
    }

    fn owned_by(path: &Path, uid: u32) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.uid() == uid)
    }

    pub(super) fn confine(cmd: &mut std::process::Command, a: &Agent) {
        let set: Vec<_> = cmd.get_envs().map(|(k, _)| k.to_os_string()).collect();
        let mine = |k: &OsStr| set.iter().any(|s| s == k);
        for (k, _) in std::env::vars_os() {
            if k.as_bytes().starts_with(b"ROLL_") && !mine(&k) {
                cmd.env_remove(&k);
            }
        }
        for (k, v) in [("HOME", a.home.as_os_str()), ("USER", a.name.as_ref()), ("LOGNAME", a.name.as_ref()), ("SHELL", a.shell.as_os_str())] {
            if !mine(OsStr::new(k)) {
                cmd.env(k, v);
            }
        }
        cmd.env_remove("MAIL");
        // std drops the supplementary groups when it sets the uid of a child (we hold CAP_SETGID).
        cmd.uid(a.uid).gid(a.gid);
        // SAFETY: only async-signal-safe syscalls between fork and exec (after the id switch).
        unsafe {
            cmd.pre_exec(|| {
                prctl(libc::PR_SET_NO_NEW_PRIVS, 1)?;
                capset(0, 0, 0)
            });
        }
    }

    /// This thread's file system uid and gid switched to the agent's, and its supplementary groups
    /// emptied (the daemon's own, such as the agent's group or its own, would otherwise still
    /// open what they own), until dropped.
    pub(super) struct FsIdentity {
        uid: u32,
        gid: u32,
        groups: Vec<libc::gid_t>,
    }

    /// This thread's supplementary groups: `setgroups(2)` as the raw call, which changes only the
    /// calling thread (glibc's changes every thread of the process).
    fn set_thread_groups(groups: &[libc::gid_t]) -> std::io::Result<()> {
        // SAFETY: the pointer and length describe `groups`, which outlives the call.
        if unsafe { libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn thread_groups() -> std::io::Result<Vec<libc::gid_t>> {
        // SAFETY: getgroups(2) with no buffer answers the count; then fills one of that size.
        let n = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        if n < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut groups = vec![0; n as usize];
        // SAFETY: as above, into a buffer of `n` entries.
        let got = unsafe { libc::getgroups(n, groups.as_mut_ptr()) };
        if got < 0 {
            return Err(std::io::Error::last_os_error());
        }
        groups.truncate(got as usize);
        Ok(groups)
    }

    fn setfsuid(uid: u32) -> u32 {
        // SAFETY: setfsuid(2) on this thread; it answers the previous fsuid.
        unsafe { libc::syscall(libc::SYS_setfsuid, uid) as u32 }
    }

    fn setfsgid(gid: u32) -> u32 {
        // SAFETY: setfsgid(2) on this thread; it answers the previous fsgid.
        unsafe { libc::syscall(libc::SYS_setfsgid, gid) as u32 }
    }

    impl FsIdentity {
        pub(super) fn switch(uid: u32, gid: u32) -> std::io::Result<FsIdentity> {
            let groups = thread_groups()?;
            if !groups.is_empty() {
                set_thread_groups(&[]).map_err(|e| std::io::Error::new(e.kind(), format!("can't act as the agent user (dropping groups: {e})")))?;
            }
            let old_gid = setfsgid(gid);
            let old_uid = setfsuid(uid);
            let back = FsIdentity { uid: old_uid, gid: old_gid, groups };
            // setfsuid reports no error: read the ids back (an invalid id changes nothing).
            if setfsgid(u32::MAX) != gid || setfsuid(u32::MAX) != uid {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "can't act as the agent user (no CAP_SETUID)"));
            }
            Ok(back)
        }
    }

    impl Drop for FsIdentity {
        fn drop(&mut self) {
            setfsuid(self.uid);
            setfsgid(self.gid);
            if !self.groups.is_empty()
                && let Err(e) = set_thread_groups(&self.groups)
            {
                // The thread keeps fewer rights, never more.
                tracing::warn!("giving a thread its groups back: {e}");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        /// Two users only by a marker another user owns (only a daemon that can act as the agent
        /// makes one); an older image's home, or a marker its single user wrote, is one user.
        #[test]
        fn a_home_is_fresh_two_users_or_one() {
            use std::os::unix::fs::MetadataExt;
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("share/roll/agent");
            assert_eq!(super::layout(&data, 1).unwrap(), super::Layout::Fresh);
            std::fs::create_dir_all(&data).unwrap();
            std::fs::write(data.join("agent.db"), "").unwrap();
            assert_eq!(super::layout(&data, 1).unwrap(), super::Layout::OneUser);
            std::fs::write(data.join(super::super::LAYOUT_FILE), super::super::LAYOUT).unwrap();
            let me = std::fs::metadata(&data).unwrap().uid();
            // Written by this (the daemon's) user: forged. By the agent's: laid out.
            assert_eq!(super::layout(&data, me.wrapping_add(1)).unwrap(), super::Layout::OneUser);
            assert_eq!(super::layout(&data, me).unwrap(), super::Layout::TwoUsers);
            std::fs::write(data.join(super::super::LAYOUT_FILE), "something else").unwrap();
            assert_eq!(super::layout(&data, me).unwrap(), super::Layout::OneUser);
        }

        /// A machine without the file gets one that everybody can read; whatever is there stays, a dangling symlink too.
        #[test]
        fn hosts_are_written_only_where_there_are_none() {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let read = |name: &str, host: &str, v6: bool| {
                let path = dir.path().join(name);
                super::write_hosts(&path, host, v6).unwrap();
                std::fs::read_to_string(&path).unwrap()
            };
            assert_eq!(read("a", "m_1", false), "127.0.0.1\tlocalhost m_1\n");
            assert_eq!(read("b", "m_1", true), "127.0.0.1\tlocalhost m_1\n::1\tlocalhost m_1 ip6-localhost ip6-loopback\n");
            assert_eq!(read("c", "", false), "127.0.0.1\tlocalhost\n");
            assert_eq!(std::fs::metadata(dir.path().join("a")).unwrap().permissions().mode() & 0o777, 0o644);
            assert_eq!(read("a", "other", true), "127.0.0.1\tlocalhost m_1\n");
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).unwrap();
            super::write_hosts(&link, "m_1", false).unwrap();
            assert!(!dir.path().join("nowhere").exists());
        }

        #[test]
        fn root_is_in_the_user_database() {
            let root = super::lookup("root").unwrap();
            assert_eq!((root.uid, root.gid), (0, 0));
            assert!(super::lookup("no-such-user-roll").is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    /// The image's static entrypoint (deploy/agent/entry.c) leaves out exactly the names roll
    /// refuses, and the same names of who and where a process is.
    #[test]
    fn the_entrypoint_leaves_out_the_same_names() {
        let c = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/agent/entry.c")).unwrap();
        let list = |name: &str| -> Vec<String> {
            let start = c.find(&format!("{name}[] = {{")).unwrap_or_else(|| panic!("no {name} in entry.c"));
            let body = &c[start..start + c[start..].find("};").unwrap()];
            body.split('"').skip(1).step_by(2).map(str::to_string).collect()
        };
        assert_eq!(list("INJECTION"), agent_proto::SANDBOX_ENV_INJECTION);
        assert_eq!(list("IDENTITY"), super::IDENTITY);
    }

    /// Every child the daemon starts is confined to the agent user, or is listed here with why
    /// it runs as the daemon. A new `Command::new` fails this until it's one or the other.
    #[test]
    fn every_child_is_confined_or_named() {
        const DAEMONS: &[(&str, &str)] = &[
            // 1Password's CLI reads the daemon's endpoint keys for it (docs/code/agents.md, "Endpoints").
            ("endpoints.rs", "the daemon's own 1Password reads"),
            // The org's pool proxy holds the pool's sign-ins, which agents must not reach.
            ("orchestrator/pool.rs", "the pool's proxy"),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![src.clone()];
        let mut unconfined = Vec::new();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let rel = path.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
                if path.extension().is_none_or(|x| x != "rs") || rel == "user.rs" || DAEMONS.iter().any(|(f, _)| *f == rel) {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                let code = text.split("#[cfg(test)]").next().unwrap_or_default();
                let spawns = code.matches("Command::new(").count();
                let confined = code.matches("user::confine").count();
                if spawns > confined {
                    unconfined.push(format!("{rel}: {spawns} Command::new, {confined} user::confine"));
                }
            }
        }
        assert!(unconfined.is_empty(), "children not confined to the agent user (crate::user::confine): {unconfined:#?}");
    }
}

// They read /proc.
#[cfg(all(test, target_os = "linux"))]
mod stray_tests {
    use std::os::unix::process::CommandExt;

    /// A watcher that keeps forking (its children in its process group) doesn't outlive the
    /// freeze: every one is stopped before any is killed. Only this test's own group is touched.
    #[test]
    fn a_reforking_watcher_does_not_outlive_the_freeze() {
        let watcher = std::process::Command::new("sh")
            .args(["-c", "while :; do (sleep 30 &); sleep 0.01; done"])
            .process_group(0)
            .spawn()
            .unwrap();
        let group = watcher.id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(200));
        let in_group = || -> std::io::Result<Vec<i32>> {
            let uid = unsafe { libc::getuid() };
            Ok(super::processes_of(uid, &[])?
                .into_iter()
                .filter(|pid| {
                    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
                    stat.rsplit_once(") ").and_then(|(_, r)| r.split_whitespace().nth(2)?.parse::<i32>().ok()) == Some(group)
                })
                .collect())
        };
        assert!(in_group().unwrap().len() > 1, "the watcher forked");
        let signal = |pid: i32, sig| if unsafe { libc::kill(pid, sig) } == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) };
        assert!(super::freeze_then_kill(in_group, signal).unwrap() > 1);
        let mut watcher = watcher;
        let _ = watcher.wait();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let left: Vec<i32> = in_group().unwrap().into_iter().filter(|pid| !std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default().contains(") Z ")).collect();
        assert!(left.is_empty(), "outlived the freeze: {left:?}");
    }

    /// A person's terminal leads its own session: left be.
    #[test]
    fn a_persons_terminal_session_is_left_be() {
        let terminal = std::process::Command::new("setsid").args(["sleep", "30"]).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        let pid = terminal.id() as i32;
        let uid = unsafe { libc::getuid() };
        assert!(super::processes_of(uid, &[]).unwrap().contains(&pid));
        assert!(!super::processes_of(uid, &[pid]).unwrap().contains(&pid), "its session is kept");
        let mut terminal = terminal;
        terminal.kill().unwrap();
        let _ = terminal.wait();
    }

    /// A process that ended meanwhile is no failure; any other failure to stop or end one is, so
    /// the lowering doesn't answer Ok.
    #[test]
    fn a_signal_that_fails_is_an_error() {
        let err = |n| Err(std::io::Error::from_raw_os_error(n));
        let mut scans = vec![vec![], vec![1, 2, 3]];
        assert_eq!(super::freeze_then_kill(|| Ok(scans.pop().unwrap_or_default()), |pid, _| if pid == 2 { err(libc::ESRCH) } else { Ok(()) }).unwrap(), 2);
        let mut scans = vec![vec![], vec![1, 2]];
        assert!(super::freeze_then_kill(|| Ok(scans.pop().unwrap_or_default()), |pid, _| if pid == 2 { err(libc::EPERM) } else { Ok(()) }).is_err());
    }
}
