//! `roll agent service …`: `roll agent up` as a service of this user, so the machine stays
//! connected without a terminal open: started at login (and at boot on Linux, with lingering),
//! restarted after a crash. No root: a launchd LaunchAgent in `~/Library/LaunchAgents` on macOS,
//! a systemd user unit in `~/.config/systemd/user` on Linux.
//!
//! The unit runs this binary's absolute path as `agent up` with nothing secret in its arguments or
//! environment: the daemon reads its token from the login file (`agent.json`, 0600). The
//! environment carries only where things are ([`CARRIED`]: `PATH`, so the daemon finds `claude`
//! and `codex` as this shell does, and roll's own path overrides) and [`ENV_SERVICE`], which tells
//! `up` it runs under the service: a machine removed from roll, or replaced by another `up`, then
//! stops cleanly instead of failing, so the service doesn't restart it over and over.
//!
//! `launchctl`, `systemctl` and `loginctl` are run by name, from `PATH`.

use anyhow::{Context, bail};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The LaunchAgent's label (and its file's name).
pub const LABEL: &str = "sh.roll.agent";
/// The systemd user unit.
pub const UNIT: &str = "roll-agent.service";
/// Set in the service's environment: `up` runs under it.
pub const ENV_SERVICE: &str = "ROLL_AGENT_SERVICE";
/// What the service's environment takes from the shell that installed it: paths, never a
/// credential. Relative paths are made absolute (the service starts in the home directory).
const CARRIED: [&str; 3] = ["PATH", "ROLL_AGENT_CONFIG", "ROLL_AGENT_HOME"];

enum Kind {
    Launchd,
    Systemd,
}

fn kind() -> anyhow::Result<Kind> {
    if cfg!(target_os = "macos") {
        Ok(Kind::Launchd)
    } else if cfg!(target_os = "linux") {
        Ok(Kind::Systemd)
    } else {
        bail!("roll agent service knows launchd (macOS) and systemd (Linux): run `roll agent up` under this system's own supervisor")
    }
}

fn home() -> anyhow::Result<PathBuf> {
    crate::sys::home().context("HOME isn't set")
}

/// Where the unit file goes.
pub fn unit_path() -> anyhow::Result<PathBuf> {
    Ok(match kind()? {
        Kind::Launchd => home()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")),
        Kind::Systemd => crate::sys::config_base()?.join("systemd/user").join(UNIT),
    })
}

/// Where the service's output goes, as a person would look for it.
fn logs() -> anyhow::Result<String> {
    Ok(match kind()? {
        Kind::Launchd => log_file()?.display().to_string(),
        Kind::Systemd => format!("journalctl --user -u {UNIT}"),
    })
}

fn log_file() -> anyhow::Result<PathBuf> {
    Ok(home()?.join("Library/Logs/roll/agent.log"))
}

pub fn installed() -> bool {
    unit_path().is_ok_and(|p| p.exists())
}

/// What a unit runs: the program, and its environment.
pub struct Spec {
    pub exe: PathBuf,
    pub env: Vec<(String, String)>,
    pub home: PathBuf,
    pub log: PathBuf,
}

impl Spec {
    /// This binary and the environment [`CARRIED`] over from this process's.
    fn here() -> anyhow::Result<Spec> {
        let exe = std::env::current_exe().context("finding this program")?;
        let exe = exe.canonicalize().unwrap_or(exe);
        let cwd = std::env::current_dir().ok();
        let mut env = Vec::new();
        for k in CARRIED {
            let Some(v) = std::env::var_os(k).filter(|v| !v.is_empty()) else { continue };
            let v = match (k, &cwd) {
                ("PATH", _) => v.to_string_lossy().into_owned(),
                (_, Some(cwd)) => cwd.join(v).display().to_string(),
                (_, None) => v.to_string_lossy().into_owned(),
            };
            env.push((k.to_string(), v));
        }
        env.push((ENV_SERVICE.to_string(), "1".to_string()));
        Ok(Spec { exe, env, home: home()?, log: log_file().unwrap_or_default() })
    }
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

/// The LaunchAgent: started at load (login) and again whenever it exits with a failure.
pub fn launchd_plist(s: &Spec) -> String {
    let env: String = s.env.iter().map(|(k, v)| format!("        <key>{}</key>\n        <string>{}</string>\n", xml(k), xml(v))).collect();
    let log = xml(&s.log.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- roll agent, installed by `roll agent service install`; remove it with `roll agent service uninstall`. -->
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{exe}</string>
        <string>agent</string>
        <string>up</string>
    </array>
    <key>EnvironmentVariables</key>
    <dict>
{env}    </dict>
    <key>WorkingDirectory</key>
    <string>{home}</string>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>StandardOutPath</key>
    <string>{log}</string>
    <key>StandardErrorPath</key>
    <string>{log}</string>
</dict>
</plist>
"#,
        exe = xml(&s.exe.display().to_string()),
        home = xml(&s.home.display().to_string()),
    )
}

/// A systemd quoted word: `\` and `"` escaped, `%` (specifiers) doubled, and in `ExecStart`
/// (`command`) `$` (its variables) too.
fn quoted(s: &str, command: bool) -> String {
    let s = s.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%");
    format!("\"{}\"", if command { s.replace('$', "$$") } else { s })
}

/// The systemd user unit: started with the user's manager (at login, or at boot with lingering),
/// restarted when it fails.
pub fn systemd_unit(s: &Spec) -> String {
    let env: String = s.env.iter().map(|(k, v)| format!("Environment={}\n", quoted(&format!("{k}={v}"), false))).collect();
    format!(
        "# roll agent, installed by `roll agent service install`; remove it with `roll agent service uninstall`.\n\
         [Unit]\n\
         Description=roll agent (keep the code rolling)\n\
         \n\
         [Service]\n\
         ExecStart={} agent up\n\
         WorkingDirectory=%h\n\
         {env}\
         Restart=on-failure\n\
         RestartSec=5\n\
         TimeoutStopSec=15\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        quoted(&s.exe.display().to_string(), true),
    )
}

/// Runs `program args…`, returning its output; a missing program says what that means here.
fn run(program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new(program).args(args).stdin(std::process::Stdio::null()).output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow::anyhow!("{program} isn't here: this system has no {} for this user; run `roll agent up` in a terminal instead", if program == "launchctl" { "launchd session" } else { "systemd session" })
        } else {
            anyhow::Error::new(e).context(format!("running {program}"))
        }
    })
}

/// `run`, failing with what the program said when it fails.
fn must(program: &str, args: &[&str]) -> anyhow::Result<()> {
    let out = run(program, args)?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        let said = if said.trim().is_empty() { String::from_utf8_lossy(&out.stdout) } else { said };
        bail!("{program} {} failed: {}", args.join(" "), said.trim());
    }
    Ok(())
}

fn uid() -> u32 {
    // SAFETY: getuid(2) has no preconditions and can't fail.
    unsafe { libc::getuid() }
}

/// Write `text` to `path` (aside, then renamed into place).
fn write(path: &Path, text: &str) -> anyhow::Result<()> {
    let dir = path.parent().context("the unit's path has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let tmp = dir.join(format!(".{}.{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("unit"), std::process::id()));
    std::fs::write(&tmp, text).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))
}

/// Write the unit and (re)start it. `logged_in`: the login file exists (the daemon needs it).
pub fn install(json_out: bool, logged_in: bool) -> anyhow::Result<()> {
    if !logged_in {
        bail!("this machine isn't connected to roll yet: run `roll agent login` first");
    }
    let spec = Spec::here()?;
    let path = unit_path()?;
    let mut notes = Vec::new();
    match kind()? {
        Kind::Launchd => {
            if let Some(dir) = spec.log.parent() {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            write(&path, &launchd_plist(&spec))?;
            let plist = path.display().to_string();
            // Loaded already: unload it first, so the new file (and binary) takes effect.
            let mut done = Err(anyhow::anyhow!("launchctl didn't load it"));
            for domain in [format!("gui/{}", uid()), format!("user/{}", uid())] {
                let _ = run("launchctl", &["bootout", &format!("{domain}/{LABEL}")]);
                done = must("launchctl", &["bootstrap", &domain, &plist]);
                if done.is_ok() {
                    break;
                }
            }
            done?;
        }
        Kind::Systemd => {
            write(&path, &systemd_unit(&spec))?;
            must("systemctl", &["--user", "daemon-reload"])?;
            must("systemctl", &["--user", "enable", UNIT])?;
            must("systemctl", &["--user", "restart", UNIT])?;
            // Without lingering the user's manager (and so the agent) only runs while they're
            // logged in; with it, from boot.
            let lingering = run("loginctl", &["show-user", &whoami(), "--property=Linger", "--value"]).is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes");
            if !lingering && run("loginctl", &["enable-linger"]).map(|o| o.status.success()).unwrap_or(false) {
                notes.push("lingering is on: it starts at boot, before you log in".to_string());
            } else if !lingering {
                notes.push(format!("it starts when you log in; to start it at boot too, run  sudo loginctl enable-linger {}", whoami()));
            }
        }
    }
    let logs = logs()?;
    if json_out {
        println!("{}", json!({ "status": "installed", "unit": path, "program": spec.exe, "logs": logs, "notes": notes }));
    } else {
        println!("roll agent runs in the background now ({}): it starts at login and again if it stops.", path.display());
        for n in &notes {
            println!("Note: {n}.");
        }
        println!("Logs: {logs}\nStop it: roll agent service uninstall");
    }
    Ok(())
}

fn whoami() -> String {
    std::env::var("USER").ok().filter(|u| !u.is_empty()).unwrap_or_else(|| uid().to_string())
}

/// Stop and remove the service; false if it wasn't installed.
pub fn remove() -> anyhow::Result<bool> {
    let path = unit_path()?;
    if !path.exists() {
        return Ok(false);
    }
    match kind()? {
        Kind::Launchd => {
            for domain in [format!("gui/{}", uid()), format!("user/{}", uid())] {
                let _ = run("launchctl", &["bootout", &format!("{domain}/{LABEL}")]);
            }
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        Kind::Systemd => {
            // Not running, or no user manager: the file goes all the same.
            let _ = run("systemctl", &["--user", "disable", "--now", UNIT]);
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            let _ = run("systemctl", &["--user", "daemon-reload"]);
        }
    }
    Ok(true)
}

pub fn uninstall(json_out: bool) -> anyhow::Result<()> {
    let removed = remove()?;
    if json_out {
        println!("{}", json!({ "status": if removed { "uninstalled" } else { "not_installed" } }));
    } else if removed {
        println!("Stopped and removed the background service. This machine stays connected: `roll agent up` runs it here, `roll agent logout` removes it from roll.");
    } else {
        println!("The background service isn't installed.");
    }
    Ok(())
}

pub fn status(json_out: bool) -> anyhow::Result<()> {
    let path = unit_path()?;
    let installed = path.exists();
    // Running, and its pid when the system says.
    let (running, pid) = if !installed {
        (false, None)
    } else {
        match kind()? {
            Kind::Launchd => {
                let out = run("launchctl", &["print", &format!("gui/{}/{LABEL}", uid())]).ok().filter(|o| o.status.success());
                let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
                let field = |k: &str| text.lines().map(str::trim).find_map(|l| l.strip_prefix(k).map(|v| v.trim().to_string()));
                (field("state = ").as_deref() == Some("running"), field("pid = ").and_then(|p| p.parse::<u32>().ok()))
            }
            Kind::Systemd => {
                let active = run("systemctl", &["--user", "is-active", UNIT]).is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "active");
                let pid = run("systemctl", &["--user", "show", UNIT, "--property=MainPID", "--value"]).ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<u32>().ok()).filter(|p| *p > 0);
                (active, pid)
            }
        }
    };
    let logs = logs()?;
    if json_out {
        println!("{}", json!({ "installed": installed, "running": running, "pid": pid, "unit": path, "logs": logs }));
    } else if !installed {
        println!("The background service isn't installed: `roll agent service install` keeps roll agent running.");
    } else {
        let state = match (running, pid) {
            (true, Some(p)) => format!("running (pid {p})"),
            (true, None) => "running".to_string(),
            (false, _) => "not running".to_string(),
        };
        println!("service  {state}\nunit     {}\nlogs     {logs}", path.display());
    }
    Ok(())
}
