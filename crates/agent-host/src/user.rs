//! Two users on roll's sandboxes (docs/code/agents.md, "Two users"; docs/code/bots.md §7.3).
//!
//! roll's sandbox image runs the daemon as `roll` and everything an agent can make run as a
//! second user, `agent`: providers and what they start (shells, MCP servers), terminals, git and
//! package installs. The daemon's data directory (`agent.db`, `config.toml`, the seal key and the
//! endpoint keys sealed to it) is `roll`'s, 0700, so nothing a provider runs (an `auto_edit`
//! edit, an injected command) can read or change it. What an agent works in (worktrees, clones,
//! its own home with its provider logins) is `agent`'s.
//!
//! The image sets `ROLL_AGENT_RUN_AS=agent` and starts `roll agent up` as root; [`enter`], first
//! thing, drops it to `roll` keeping only CAP_SETUID and CAP_SETGID (to start children as
//! `agent`) and CAP_KILL (to stop them), and moves the provider logins an older image left in
//! `roll`'s home to the agent's, once. Where it can't switch users (the container took the
//! capabilities away), the daemon runs as before, one user, says so once, and its `hello` doesn't
//! name [`agent_proto::feature::ISOLATED`]: availability never depends on the capabilities. Every child the daemon starts for an agent goes through
//! [`confine`]: the agent's uid and gid, no supplementary groups, no capabilities, no new
//! privileges, and the daemon's environment without roll's own variables (`ROLL_*`: the machine
//! token among them). A file the daemon itself makes or removes where an agent works goes
//! through [`as_agent`], with the agent's file system identity, so a symlink an agent planted
//! can't lead the daemon's write into its own data.
//!
//! Without `ROLL_AGENT_RUN_AS` (a person's own `roll agent up`) nothing here does anything: one
//! user, as before.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The variable roll's sandbox image sets to the agent user's name.
pub const RUN_AS: &str = "ROLL_AGENT_RUN_AS";
/// The daemon's own user (`roll` when unset), which [`enter`] drops to from root.
pub const DAEMON_USER: &str = "ROLL_AGENT_DAEMON_USER";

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

/// The agent user, when this daemon runs agents as one.
pub fn agent() -> Option<&'static Agent> {
    AGENT.get()
}

/// What this daemon's `hello` names ([`agent_proto::feature`]): every feature of this build,
/// and [`agent_proto::feature::ISOLATED`] when agents run as their own user.
pub fn features() -> Vec<String> {
    let mut all = agent_proto::feature::all();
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
    #[cfg(target_os = "linux")]
    if let Some(a) = agent() {
        linux::confine(cmd, a);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = cmd;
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
/// `ROLL_AGENT_RUN_AS` it does nothing. As root it drops to the daemon's user keeping the three
/// capabilities and starts this program again (which comes back here as that user); as that
/// user it keeps those three and no more, installs the agent user, makes its home and moves an
/// older image's logins into it. When it can't (no capabilities, no such user) the daemon runs
/// as one user, as before: it says so on stderr and goes on ([`enter_as`]).
pub fn enter() {
    let Some(name) = std::env::var(RUN_AS).ok().filter(|n| !n.trim().is_empty()) else {
        return;
    };
    let daemon = std::env::var(DAEMON_USER).ok().filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "roll".into());
    if !enter_as(name.trim(), daemon.trim()) {
        // SAFETY: before any other thread exists (`roll`'s main calls this first). A start again
        // (the login's handover) then doesn't try, or say it, a second time.
        unsafe { std::env::remove_var(RUN_AS) };
    }
}

/// [`enter`] for `agent` and `daemon`: whether agents now run as `agent`. `false` leaves the
/// process as it found it (one user, its own `HOME`) and says why on stderr. A container left as
/// root without capabilities can't even read `roll`'s home: it runs in root's.
pub fn enter_as(agent: &str, daemon: &str) -> bool {
    #[cfg(target_os = "linux")]
    let tried = linux::enter(agent, daemon);
    #[cfg(not(target_os = "linux"))]
    let tried: anyhow::Result<()> = Err(anyhow::anyhow!("that needs Linux"));
    match tried {
        Ok(()) => true,
        Err(e) => {
            eprintln!(
                "roll agent: agents run as this daemon's own user, not {agent} ({e:#}). Running them as {agent} needs `roll agent up` started as root with CAP_SETUID, CAP_SETGID and CAP_KILL; until then a bot's turn here never gets full access"
            );
            false
        }
    }
}

/// Before the daemon execs itself again (`roll agent up` handing its login over without
/// `ROLL_AGENT_TOKEN`): keeps the three capabilities across that one exec, on this thread, the
/// one that execs. The new process comes back through [`enter`], which drops them from what it
/// starts again. A no-op without an agent user.
pub fn keep_across_exec() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    if agent().is_some() {
        return linux::keep_across_exec();
    }
    Ok(())
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Agent;
    use anyhow::{Context, bail, ensure};
    use std::ffi::{CStr, CString, OsStr};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};

    const CAP_CHOWN: u32 = 0;
    const CAP_KILL: u32 = 5;
    const CAP_SETGID: u32 = 6;
    const CAP_SETUID: u32 = 7;
    /// What the daemon keeps.
    const KEEP: u64 = (1 << CAP_KILL) | (1 << CAP_SETGID) | (1 << CAP_SETUID);
    /// Kept only until an older image's logins are the agent's ([`move_logins`]), when the
    /// container has it.
    const CHOWN: u64 = 1 << CAP_CHOWN;

    /// What providers keep in the home (their logins, settings and sessions), and git's identity.
    /// An older image ran agents as `roll`, so they're in `roll`'s home.
    const LOGINS: &[&str] = &[
        ".claude",
        ".claude.json",
        ".codex",
        ".config/opencode",
        ".local/share/opencode",
        ".local/state/opencode",
        ".pi",
        ".muse",
        ".config/muse",
        ".gemini",
        ".cursor",
        ".agents",
        ".gitconfig",
        ".config/git",
    ];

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
    fn capget() -> std::io::Result<(u64, u64, u64)> {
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

    fn prctl(option: libc::c_int, arg: libc::c_ulong) -> std::io::Result<()> {
        // SAFETY: prctl with integer arguments.
        cvt(unsafe { libc::prctl(option, arg, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }.into())?;
        Ok(())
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

    pub(super) fn enter(name: &str, daemon_name: &str) -> anyhow::Result<()> {
        let agent = lookup(name)?;
        let daemon = lookup(daemon_name)?;
        ensure!(agent.uid != 0 && daemon.uid != 0, "neither the daemon nor agents run as root");
        ensure!(agent.uid != daemon.uid, "{} and {} are the same user: agents would reach the daemon's data", agent.name, daemon.name);
        // SAFETY: plain getters.
        let (euid, uid) = unsafe { (libc::geteuid(), libc::getuid()) };
        // Everything is checked before anything changes: a refusal leaves the process as it was.
        let (_, permitted, _) = capget()?;
        ensure!(permitted & KEEP == KEEP, "this process lacks CAP_SETUID, CAP_SETGID or CAP_KILL");
        if euid == 0 || uid == 0 {
            become_daemon(&daemon, &agent, permitted & CHOWN)?;
        }
        ensure!(euid == daemon.uid && uid == daemon.uid, "it runs as neither root nor {}", daemon.name);
        // The daemon reads what agents make (file browsing, logos) through the agent's group.
        // SAFETY: getgroups into a buffer of its length.
        let mut groups = vec![0 as libc::gid_t; 256];
        let n = cvt(unsafe { libc::getgroups(groups.len() as libc::c_int, groups.as_mut_ptr()) }.into())? as usize;
        if !groups[..n].contains(&agent.gid) {
            let set = [agent.gid];
            // SAFETY: one gid; nothing but this thread exists yet.
            cvt(unsafe { libc::setgroups(1, set.as_ptr()) }.into())?;
        }
        make_home(&daemon, &agent)?;
        let (effective, _, _) = capget()?;
        move_logins(&daemon, &agent, effective & CHOWN != 0);
        // Keep the three, not across exec: nothing the daemon starts inherits them.
        prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong)?;
        capset(KEEP, KEEP, 0)?;
        super::install(agent)
    }

    /// From root to the daemon's user, keeping the three capabilities (and `chown`, when the
    /// container has it, for [`move_logins`]) across one exec of this program (ambient), which
    /// then lands in [`enter`] again.
    fn become_daemon(daemon: &Agent, agent: &Agent, chown: u64) -> anyhow::Result<()> {
        let set = [agent.gid];
        // SAFETY: syscalls on this, the only, thread (`enter` runs before the runtime starts);
        // glibc applies the id changes to every thread anyway.
        unsafe {
            prctl(libc::PR_SET_KEEPCAPS, 1)?;
            cvt(libc::setgroups(1, set.as_ptr()).into()).context("setgroups")?;
            cvt(libc::setresgid(daemon.gid, daemon.gid, daemon.gid).into()).context("setresgid")?;
            cvt(libc::setresuid(daemon.uid, daemon.uid, daemon.uid).into()).context("setresuid")?;
        }
        keep(KEEP | chown)?;
        let mut cmd = std::process::Command::new("/proc/self/exe");
        cmd.args(std::env::args_os().skip(1))
            .env("HOME", &daemon.home)
            .env("USER", &daemon.name)
            .env("LOGNAME", &daemon.name)
            .env("SHELL", &daemon.shell);
        if let Some(arg0) = std::env::args_os().next() {
            cmd.arg0(arg0);
        }
        Err(cmd.exec()).context("starting roll again as the daemon's user")
    }

    /// The three in this thread's inheritable and ambient sets, so they survive its exec.
    pub(super) fn keep_across_exec() -> anyhow::Result<()> {
        keep(KEEP)
    }

    fn keep(caps: u64) -> anyhow::Result<()> {
        capset(caps, caps, caps)?;
        for cap in (0..64).filter(|c| caps & (1 << c) != 0) {
            // SAFETY: prctl with integer arguments.
            cvt(unsafe { libc::prctl(libc::PR_CAP_AMBIENT, libc::PR_CAP_AMBIENT_RAISE as libc::c_ulong, cap as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) }.into())
                .context("raising the ambient capabilities")?;
        }
        Ok(())
    }

    /// An older image's provider logins ([`LOGINS`]), from `roll`'s home into the agent's, once:
    /// an entry the agent already has stays where it is, and one moved is gone from `roll`'s
    /// home. Each goes through a staging name in the agent's home (`roll`'s, group agent), is
    /// handed to the agent (chowned, or, without CAP_CHOWN, its group's and group-writable),
    /// and the agent renames it into place; a start that stopped half-way carries on from the
    /// staging name. Nothing in the daemon's data directory moves, and a file with another hard
    /// link (which could be the daemon's) is never handed over. A failure is said, not fatal.
    fn move_logins(daemon: &Agent, agent: &Agent, chown: bool) {
        let data = crate::config::default_home().ok();
        for rel in LOGINS {
            let from = daemon.home.join(rel);
            let to = agent.home.join(rel);
            let staged = agent.home.join(format!(".roll-moving{}", rel.replace('/', "_")));
            if data.as_ref().is_some_and(|d| from.starts_with(d) || d.starts_with(&from)) || from.starts_with(&agent.home) {
                continue;
            }
            let moved = (|| -> anyhow::Result<bool> {
                if std::fs::symlink_metadata(&staged).is_err() {
                    match std::fs::symlink_metadata(&from) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
                        Err(e) => return Err(e.into()),
                        Ok(_) if std::fs::symlink_metadata(&to).is_ok() => return Ok(false),
                        Ok(_) => std::fs::rename(&from, &staged)?,
                    }
                }
                hand_over(&staged, agent, chown)?;
                let _as = FsIdentity::switch(agent.uid, agent.gid)?;
                if let Some(parent) = to.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::rename(&staged, &to)?;
                Ok(true)
            })();
            match moved {
                Ok(true) => eprintln!("roll agent: moved {} to {}", from.display(), to.display()),
                Ok(false) => {}
                Err(e) => eprintln!("roll agent: couldn't move {} to {}: {e:#}", from.display(), to.display()),
            }
        }
    }

    /// `path` and everything under it (never through a symlink) to the agent, children first so
    /// the daemon can still walk a folder it hands over.
    fn hand_over(path: &Path, agent: &Agent, chown: bool) -> anyhow::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                hand_over(&entry?.path(), agent, chown)?;
            }
        } else if meta.is_file() && meta.nlink() > 1 {
            eprintln!("roll agent: {} has another hard link: left as it is", path.display());
            return Ok(());
        }
        let c = CString::new(path.as_os_str().as_bytes())?;
        if chown {
            // SAFETY: a NUL-terminated path; lchown never follows a symlink.
            cvt(unsafe { libc::lchown(c.as_ptr(), agent.uid, agent.gid) }.into()).with_context(|| format!("chown {}", path.display()))?;
        } else {
            // SAFETY: as above; -1 keeps the owner. The daemon is in the agent's group.
            cvt(unsafe { libc::lchown(c.as_ptr(), u32::MAX, agent.gid) }.into()).with_context(|| format!("chgrp {}", path.display()))?;
            if !meta.is_symlink() {
                let mode = meta.mode() & 0o7777;
                let group = (mode & 0o700) >> 3;
                let setgid = if meta.is_dir() { 0o2000 } else { 0 };
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | group | setgid))?;
            }
        }
        Ok(())
    }

    /// The agent user's home: `roll`'s, in the agent's group, setgid, 2770, so it can be made on
    /// a disk only the daemon's user owns (no CAP_CHOWN) and the agent writes everything in it.
    /// The daemon's own home goes 0711: an agent passes through it to its home but can't list it.
    fn make_home(daemon: &Agent, agent: &Agent) -> anyhow::Result<()> {
        if daemon.home.parent().is_some() && agent.home.starts_with(&daemon.home) && owned_by(&daemon.home, daemon.uid) {
            std::fs::set_permissions(&daemon.home, std::fs::Permissions::from_mode(0o711)).with_context(|| format!("closing {}", daemon.home.display()))?;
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

    /// This thread's file system uid and gid switched to the agent's until dropped.
    pub(super) struct FsIdentity {
        uid: u32,
        gid: u32,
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
            let old_gid = setfsgid(gid);
            let old_uid = setfsuid(uid);
            let back = FsIdentity { uid: old_uid, gid: old_gid };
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
        }
    }

    #[cfg(test)]
    mod tests {
        /// Where the daemon can't switch users (not root, no capabilities) it starts as one user,
        /// as before, and doesn't say it's isolated.
        #[test]
        fn without_capabilities_the_daemon_runs_as_one_user() {
            // SAFETY: a plain getter.
            let me = unsafe { libc::geteuid() };
            if me == 0 {
                return;
            }
            // SAFETY: getpwuid's answer is read before anything else calls it.
            let name = unsafe { std::ffi::CStr::from_ptr((*libc::getpwuid(me)).pw_name) }.to_string_lossy().into_owned();
            assert!(!super::super::enter_as("nobody", &name));
            assert!(super::super::agent().is_none());
            assert!(!super::super::features().iter().any(|f| f == agent_proto::feature::ISOLATED));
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
    /// Every child the daemon starts is confined to the agent user, or is listed here with why
    /// it runs as the daemon. A new `Command::new` fails this until it's one or the other.
    #[test]
    fn every_child_is_confined_or_named() {
        const DAEMONS: &[(&str, &str)] = &[
            // 1Password's CLI reads the daemon's endpoint keys for it (docs/code/agents.md, "Endpoints").
            ("endpoints.rs", "the daemon's own 1Password reads"),
            // The org's pool proxy holds the pool's sign-ins, which agents must not reach.
            ("orchestrator/pool.rs", "the pool's proxy"),
            // ACP agents the owner installs from the registry, into the daemon's directory that agents
            // can run but not change (`Config::acp_dir`).
            ("registry/packages.rs", "the owner's registry installs"),
            // `roll code`'s GitHub fallback runs in the CLI, never in the daemon.
            ("github.rs", "the CLI's GitHub fallback"),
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
