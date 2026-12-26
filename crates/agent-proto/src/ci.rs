//! roll CI runners' wire (docs/code/ci-runners.md, "The protocol"): what a runner on its owner's
//! own machine (`roll ci runner up`, `crates/ci-runner`) and roll (`code-control`'s
//! `ci_runners`) say to each other.
//!
//! - The link (`GET /v1/code/ci/connect`, a WebSocket only the runner's token opens) carries
//!   [`RunnerFrame`]s up and [`LinkFrame`]s down: `hello`, offers, pings. Nothing else.
//! - A job's own calls go to `/v1/code/ci/jobs/{job}/{attempt}/…` (claim, renew, output, used,
//!   ended, and the tree with the attempt's grant), one request each, so on a cluster they run on the
//!   repo's owner, where the run's log and its masker are.
//!
//! Everything a runner sends is untrusted: roll checks every claim against its own records.
//!
//! roll's own machines (`code-control`'s `ci_runners::hosted`) speak it differently: their link
//! (`GET /v1/code/ci/machines/{machine}/connect`) ends on the repo's owner, which hands each job
//! to one machine itself ([`LinkFrame::Start`]), so there's nothing to offer or claim. What the
//! jobs send back goes up the same link as [`Piece`]s, numbered per job and kept until roll took
//! them ([`LinkFrame::Took`]): a link that drops and comes back loses and repeats nothing. The
//! link is every job's lease.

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
    /// One of roll's own machines: the public key its jobs' values are sealed to
    /// ([`Claim::seal_key`]), and the jobs it still holds from an earlier link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal_key: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jobs: Vec<String>,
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
    /// To roll's own machines: run this job.
    Start(Box<Start>),
    /// Stop a job. What it printed up to then, and its end, still count.
    Stop { job: String },
    /// roll has every piece of the job up to `seq`.
    Took { job: String, seq: u64 },
    /// roll gave the job up, or never heard of it: tear it down and send nothing more of it.
    Forget { job: String },
    /// Nothing runs here for now: the machine is about to sleep. It lets go of the link and
    /// tries again until roll takes it, which is when it was woken.
    Rest,
}

/// What a job on one of roll's machines sends, in the order it happened: one binary frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub job: String,
    /// From 1, with no gaps.
    pub seq: u64,
    pub kind: PieceKind,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PieceKind {
    /// Output, as the job printed it.
    Output = 1,
    /// What a pass used (the watcher's report, gzip, [`MAX_USED`] at most).
    Used = 2,
    /// Its end ([`Ended`] as JSON): its last piece.
    Ended = 3,
}

impl Piece {
    /// `kind`, `seq` (8 bytes, big-endian), the job id's length and bytes, then the data.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(10 + self.job.len() + self.data.len());
        b.push(self.kind as u8);
        b.extend_from_slice(&self.seq.to_be_bytes());
        b.push(self.job.len().min(255) as u8);
        b.extend_from_slice(&self.job.as_bytes()[..self.job.len().min(255)]);
        b.extend_from_slice(&self.data);
        b
    }

    pub fn decode(b: &[u8]) -> Option<Piece> {
        let (&kind, b) = b.split_first()?;
        let kind = match kind {
            1 => PieceKind::Output,
            2 => PieceKind::Used,
            3 => PieceKind::Ended,
            _ => return None,
        };
        let (seq, b) = b.split_first_chunk::<8>()?;
        let (&n, b) = b.split_first()?;
        let (job, data) = b.split_at_checked(usize::from(n))?;
        Some(Piece { job: std::str::from_utf8(job).ok()?.to_string(), seq: u64::from_be_bytes(*seq), kind, data: data.to_vec() })
    }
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
    /// Opens `GET …/tree` for this attempt only (`rlg_…`), until it ends. Empty on roll's own
    /// machines, whose token opens the trees of the jobs they were given.
    pub grant: String,
    /// The tree it runs on: jobs of one push name the same one, so a runner fetches it once. A
    /// runner that holds another of the repo's says so (`GET …/tree?have=…`) and may get just
    /// the difference (the answer's [`DELTA`] header).
    pub changeset: String,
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
    /// Run this under roll's watcher in place of `run` (the same commands), and send what a pass
    /// used (`POST …/used`) before its end. A runner that can't, or an older one, runs `run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watch: Option<Watch>,
}

/// A job's commands as roll's watcher takes them: the setup apart from the check itself, since
/// only the check may not reach the network if its pass is to stand for another run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,
    pub run: String,
}

/// The header a tree's answer carries when it's the difference from the tree the runner named.
pub const DELTA: &str = "x-roll-tree-delta";

/// The most a watched job's report may be on the wire (`POST …/used`, gzip).
pub const MAX_USED: usize = 4 << 20;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_piece_reads_back_and_a_cut_one_is_none() {
        let p = Piece { job: "cij_1".into(), seq: 7, kind: PieceKind::Output, data: b"\xffhello".to_vec() };
        let b = p.encode();
        assert_eq!(Piece::decode(&b), Some(p));
        // Cut anywhere before its data, or of a kind nobody sends: nothing, never a panic.
        assert!((0..15).all(|n| Piece::decode(&b[..n]).is_none()));
        assert_eq!(Piece::decode(&[&[9u8][..], &b[1..]].concat()), None);
    }
}

/// Where a job's machine serves the cache's uploads and downloads itself (`http://10.0.0.5:7071`),
/// said with each of its calls: the URLs it's answered start with it.
pub const CACHE_AT: &str = "x-roll-cache-at";

/// What a machine asks of roll about one upload or download URL it was answered, so that an
/// archive's bytes go straight between it and the object store (docs/code/ci-actions.md, "The cache").
/// The URL's own signature is what allows it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheOpen {
    /// `PUT` for an upload URL, `GET` for a download URL.
    pub method: String,
    /// What the URL names, when it expires and its signature.
    pub name: String,
    pub se: i64,
    pub sig: String,
    /// Objects to write, by new names of the machine's (an upload).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub put: Vec<String>,
    /// Objects of the entry to read (a download).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub get: Vec<String>,
    /// The upload is complete: this object is the archive, or lists its parts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<CacheDone>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheDone {
    pub object: String,
    /// The archive's bytes.
    pub size: u64,
}

/// A URL for each object asked for, in order: one PUT with a length, or GETs with any range.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheOpened {
    #[serde(default)]
    pub put: Vec<String>,
    #[serde(default)]
    pub get: Vec<String>,
}

impl std::fmt::Debug for CacheOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CacheOpened").field("put", &self.put.len()).field("get", &self.get.len()).finish()
    }
}

/// Objects asked for in one [`CacheOpen`] at most.
pub const CACHE_OBJECTS: usize = 64;
/// The name of an object that lists an archive's parts (`[["<object>", <bytes>], …]`) starts with
/// this.
pub const CACHE_LIST: &str = "list-";
