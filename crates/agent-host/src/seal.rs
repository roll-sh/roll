//! Sealed commands (docs/code/bots.md, "Sealed commands"): a bot's session below `full_access` on
//! its own sandbox runs its commands without asking, because bubblewrap takes away what a command
//! an outsider's words slipped in would need: the network (every address, this machine's own
//! too), other processes, writing outside its checkout, and the logins in the agent's home.
//!
//! The providers do the sealing (Claude Code's sandbox, Codex's `workspaceWrite`), with the
//! image's `bwrap` and `socat`. This says whether it works here at all, tried once: a daemon where
//! it doesn't goes on asking before each command.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::sync::OnceCell;

static WORKS: OnceCell<bool> = OnceCell::const_new();

/// What a sealed command can't read in the agent's home: what signs it in somewhere.
const LOGINS: &[&str] = &[".claude/.credentials.json", ".codex/auth.json", ".config/gh", ".git-credentials", ".netrc", ".npmrc", ".ssh", ".aws", ".docker/config.json"];

/// [`LOGINS`] under the home agents see.
pub(crate) fn logins() -> Vec<PathBuf> {
    crate::user::home().map(|h| LOGINS.iter().map(|l| h.join(l)).collect()).unwrap_or_default()
}

/// Whether commands can be sealed here: only where agents run as a user of their own (the image),
/// and only once a command ran in bubblewrap as that user, in its home, with no network.
pub async fn works() -> bool {
    *WORKS
        .get_or_init(|| async {
            let Some(agent) = crate::user::agent() else { return false };
            let mut cmd = tokio::process::Command::new("bwrap");
            cmd.args(["--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc", "--unshare-net", "--unshare-pid", "--die-with-parent", "--bind"]);
            cmd.arg(&agent.home).arg(&agent.home).args(["--", "socat", "-V"]);
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
            crate::user::confine_tokio(&mut cmd);
            let why = match tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
                Ok(Ok(out)) if out.status.success() => return true,
                Ok(Ok(out)) => String::from_utf8_lossy(&out.stderr).trim().to_string(),
                Ok(Err(e)) => e.to_string(),
                Err(_) => "it didn't finish in 10 s".into(),
            };
            tracing::warn!("commands can't be sealed here, so bots ask before them: {why}");
            false
        })
        .await
}
