//! Commands run on a sandbox from outside it (docs/code/agents.md, "Running commands"): what the
//! daemon's own service takes and answers. The relay carries it as HTTP over a stream
//! ([`crate::TunnelTarget::Runs`]) and passes the answers on as they are, so these are also the
//! bodies of `/v1/code/agents/{owner}/sandboxes/{id}/runs`.

use crate::Millis;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod run_limits {
    /// The only `Host` the daemon's service answers. A page open in a browser on the sandbox can
    /// send a request to a port of its own machine, but never one that says this.
    pub const HOST: &str = "runs.roll.internal";
    /// How long a run may take unless it says, and at most.
    pub const TIMEOUT_S: u32 = 3600;
    pub const MAX_TIMEOUT_S: u32 = 24 * 3600;
    /// The longest command, and the most variables it's given and bytes in them.
    pub const COMMAND: usize = 64 << 10;
    pub const ENV: usize = 64;
    pub const ENV_BYTES: usize = 64 << 10;
    /// Runs going on at once on one sandbox.
    pub const LIVE: usize = 16;
    /// Finished runs kept to be read, newest first.
    pub const KEPT: usize = 20;
    /// Output kept of a run while it goes on, and once it finished: the newest bytes.
    pub const OUTPUT: usize = 2 << 20;
    pub const OUTPUT_DONE: usize = 512 << 10;
    /// One answer's output, unless it asks for less.
    pub const READ: usize = 512 << 10;
    /// The longest a read waits for something new.
    pub const WAIT_S: u32 = 45;
    /// What a run that was killed at its time limit exits with (as `timeout` does), and one that
    /// was stopped (as a shell says for SIGTERM).
    pub const TIMED_OUT: i32 = 124;
    pub const STOPPED: i32 = 143;
}

/// `POST …/runs`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunAsk {
    /// Run through the shell (`sh -lc`).
    pub command: String,
    /// Its folder: absolute, or in the home. Unset: the home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_s: Option<u32>,
    /// The caller's own id for it (`srn_…`): asking again with the same one answers the same run
    /// instead of a second one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Its variables by name only: their values may be secrets.
impl std::fmt::Debug for RunAsk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunAsk").field("cwd", &self.cwd).field("env", &self.env.keys().collect::<Vec<_>>()).field("timeout_s", &self.timeout_s).field("id", &self.id).finish_non_exhaustive()
    }
}

impl RunAsk {
    /// Why it can't run, if it can't.
    pub fn check(&self) -> Result<(), String> {
        if self.command.trim().is_empty() {
            return Err("command is required".into());
        }
        if self.command.len() > run_limits::COMMAND || self.command.contains('\0') {
            return Err(format!("command is at most {} KiB of text", run_limits::COMMAND >> 10));
        }
        if self.cwd.as_ref().is_some_and(|c| c.is_empty() || c.len() > 4096 || c.contains('\0')) {
            return Err("cwd is a folder's path".into());
        }
        if self.env.len() > run_limits::ENV || self.env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() > run_limits::ENV_BYTES {
            return Err(format!("env is at most {} variables and {} KiB", run_limits::ENV, run_limits::ENV_BYTES >> 10));
        }
        for (k, v) in &self.env {
            let named = k.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !named || k.starts_with("ROLL_AGENT_") {
                return Err(format!("env name {k:?} isn't allowed: letters, digits and _, not starting with a digit or ROLL_AGENT_"));
            }
            if v.contains('\0') {
                return Err(format!("env {k} isn't text"));
            }
        }
        if self.timeout_s.is_some_and(|t| t == 0 || t > run_limits::MAX_TIMEOUT_S) {
            return Err(format!("timeout_s is 1 to {}", run_limits::MAX_TIMEOUT_S));
        }
        if self.id.as_ref().is_some_and(|i| !run_id(i)) {
            return Err("id is srn_ and 16 to 40 letters and digits".into());
        }
        Ok(())
    }
}

/// Whether `id` is a run's.
pub fn run_id(id: &str) -> bool {
    id.strip_prefix("srn_").is_some_and(|r| (16..=40).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxRunStatus {
    Running,
    /// It ended by itself: `exit_code` says how.
    Exited,
    /// Killed at its time limit.
    TimedOut,
    /// Someone stopped it.
    Stopped,
}

/// A command run on a sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRun {
    pub id: String,
    pub command: String,
    pub cwd: String,
    pub status: SandboxRunStatus,
    /// Once it ended: its own (128 and the signal when one ended it), 124 at its time limit, 143
    /// when it was stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timeout_s: u32,
    pub started_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<Millis>,
}

/// `GET …/runs/{run}`: the run, and its output from `from` up to `next`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRead {
    pub run: SandboxRun,
    /// In the order it was written.
    pub output: Vec<RunOutput>,
    /// Where the next read goes on (`after`).
    pub next: u64,
    /// Bytes before `output` that aren't in it: older than what's kept, or left out by `tail`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: u64,
    /// There's more to read already.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// A piece of a run's output: `text`, or `data` (base64) when the read asked for bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunOutput {
    pub stream: RunStream,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStream {
    Stdout,
    Stderr,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_asked_for_within_bounds_and_never_prints_its_variables() {
        let ask = |v: serde_json::Value| serde_json::from_value::<RunAsk>(v).unwrap();
        let good = ask(serde_json::json!({ "command": "npm test", "env": { "API_KEY": "hunter2" }, "timeout_s": 60, "id": "srn_0123456789abcdef" }));
        assert_eq!(good.check(), Ok(()));
        assert!(!format!("{good:?}").contains("hunter2"));
        for bad in [
            serde_json::json!({ "command": " " }),
            serde_json::json!({ "command": "x", "timeout_s": 0 }),
            serde_json::json!({ "command": "x", "timeout_s": 90_000 }),
            serde_json::json!({ "command": "x", "env": { "1A": "" } }),
            serde_json::json!({ "command": "x", "env": { "ROLL_AGENT_TOKEN": "" } }),
            serde_json::json!({ "command": "x", "id": "../etc" }),
        ] {
            assert!(ask(bad.clone()).check().is_err(), "{bad}");
        }
    }
}
