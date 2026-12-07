//! roll CI runners' wire (docs/code/ci-runners.md, "The protocol"): what a runner on its owner's
//! own machine (`roll ci runner up`, `crates/ci-runner`) and roll (`code-control`'s
//! `ci_runners`) say to each other.
//!
//! - The link (`GET /v1/code/ci/connect`, a WebSocket only the runner's token opens) carries
//!   [`RunnerFrame`]s up and [`LinkFrame`]s down: `hello`, offers, pings. Nothing else.
//! - A job's own calls go to `/v1/code/ci/jobs/{job}/{attempt}/…` (claim, renew, output, ended,
//!   and the tree with the attempt's grant), one request each, so on a cluster they run on the
//!   repo's owner, where the run's log and its masker are.
//!
//! Everything a runner sends is untrusted: roll checks every claim against its own records.

use serde::{Deserialize, Serialize};

/// The version of this protocol a runner and roll speak.
pub const CI_PROTOCOL: u32 = 1;

/// What a runner says first: who it is, and what it can take.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerHello {
    pub protocol: u32,
    /// The `roll` that runs it.
    pub version: String,
    pub os: String,
    pub arch: String,
    /// Jobs it runs at once.
    pub slots: u32,
    /// What its Docker reports: the machine's CPUs and memory.
    pub cpus: f64,
    pub memory_mb: u64,
    /// Docker's server version; `None` with why in `docker_error`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docker_error: Option<String>,
}

/// `POST …/claim`'s body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Claim {
    /// The public half (X25519, base64url) of the key the claiming process made when it started,
    /// in memory only: this attempt's secret values come sealed to it ([`Start::sealed_env`]).
    pub seal_key: String,
}

/// Runner → roll on the link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerFrame {
    Hello(RunnerHello),
    Pong,
    /// How many more jobs it takes now: offers stop at zero and resume when it says so.
    Room { free: u32 },
}

/// roll → runner on the link.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LinkFrame {
    /// The token's runner, as roll knows it.
    Welcome { runner: String, name: String, owner: String, lease_ms: u64 },
    Offer(Offer),
    Ping,
    /// Something its operator should read (in its log).
    Notice { message: String },
}

/// A job a runner may claim: what it needs, never what it holds (no tree, no values).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub job: String,
    /// The attempt a claim would take: its fencing token.
    pub attempt: u32,
    /// `owner/name`.
    pub repo: String,
    pub check: String,
    pub image: String,
    pub cpus: f64,
    pub memory_mb: u32,
}

/// `POST …/claim`'s answer when the runner got the attempt: everything to run it. Its values go
/// to this attempt only; `Debug` never prints them.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Start {
    pub job: String,
    pub attempt: u32,
    pub repo: String,
    pub check: String,
    /// Renew at least every `lease_ms / 3`; a lease not renewed is lost.
    pub lease_ms: u64,
    /// Opens `GET …/tree` for this attempt only (`rlg_…`), until it ends.
    pub grant: String,
    pub image: String,
    /// Run as `sh -c <run>` in `/workspace`.
    pub run: String,
    /// The job's environment: its `roll.toml` env and roll's `CI`/`ROLL_*`. No secret value.
    pub env: Vec<(String, String)>,
    /// The values of the secrets environment the repo lets this runner receive, as a JSON list of
    /// `[name, value]` pairs sealed to the claim's `seal_key` with [`Start::seal_context`]: only
    /// the process that claimed the attempt opens them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_env: Option<crate::SealedSecret>,
    pub cpus: f64,
    pub memory_mb: u32,
    pub timeout_ms: u64,
}

impl Start {
    /// What an attempt's sealed values are sealed for: a box made for one attempt never opens as
    /// another's.
    pub fn seal_context(job: &str, attempt: u32) -> String {
        format!("roll-ci-job:{job}:{attempt}")
    }
}

impl std::fmt::Debug for Start {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Start")
            .field("job", &self.job)
            .field("attempt", &self.attempt)
            .field("repo", &self.repo)
            .field("check", &self.check)
            .field("image", &self.image)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// `POST …/renew` and `…/output`'s answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Renewed {
    /// Stop the job, tear it down, then say `ended`.
    pub cancel: bool,
    pub lease_ms: u64,
}

/// Whose a job that couldn't run is, as the runner saw it ([`End::Couldnt`]): roll decides
/// whose it is in the end (`ci::blame`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whose {
    /// The machine's: Docker erroring or unreachable, the tree's download, its disk.
    Runner,
    /// What the check's table asks for: its image doesn't exist, its size is more than the
    /// machine has.
    Spec,
}

/// The part of the check's table a [`Whose::Spec`] failure is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum About {
    Image,
    Size,
}

/// How a job ended, as Docker (never the job) told the runner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum End {
    Exited { code: i32 },
    OutOfMemory,
    TimedOut,
    /// Its process never started.
    Couldnt {
        whose: Whose,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        about: Option<About>,
        why: String,
    },
}

/// `POST …/ended`'s body. It comes after every piece of the job's output the runner could send.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ended {
    pub end: End,
    /// Why the output the runner sent stops short of what the job printed, when it does (the job's
    /// output couldn't be read to its end, or couldn't all be sent): roll's log says so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    /// Preparing: the tree's download, the image, the container.
    pub prepare_ms: u64,
    /// The job itself.
    pub run_ms: u64,
}

/// `GET /v1/code/ci/connect` without an upgrade: which runner a token is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunnerLogin {
    pub runner: String,
    pub name: String,
    pub owner: String,
}

/// `POST /v1/code/ci/runners/login/poll` (`roll ci runner login`): `pending` until a person who
/// manages an owner confirms the code, then the runner's token, once.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum RunnerLoginPoll {
    Pending,
    Approved { token: String, runner: String, name: String, owner: String },
    /// Confirmed, but the runner couldn't be registered (its name was taken meanwhile, the owner
    /// has as many runners as it may): why.
    Refused { error: String },
    Denied,
    Expired,
}

/// Never the token.
impl std::fmt::Debug for RunnerLoginPoll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunnerLoginPoll::Approved { runner, name, owner, .. } => write!(f, "Approved {{ runner: {runner:?}, name: {name:?}, owner: {owner:?} }}"),
            RunnerLoginPoll::Pending => f.write_str("Pending"),
            RunnerLoginPoll::Refused { error } => write!(f, "Refused {{ error: {error:?} }}"),
            RunnerLoginPoll::Denied => f.write_str("Denied"),
            RunnerLoginPoll::Expired => f.write_str("Expired"),
        }
    }
}
