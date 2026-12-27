//! A client for GitHub Actions *runner scale sets*: a workflow job with `runs-on: roll` waits in
//! GitHub's queue until whoever holds the scale set named `roll` starts a runner for it.
//!
//! Ported from GitHub's Go client, <https://github.com/actions/scaleset> (MIT), and, where it
//! leaves the behaviour to its caller, from actions-runner-controller's listener,
//! <https://github.com/actions/actions-runner-controller> (Apache-2.0). Each module names its Go
//! file.
//!
//! - [`Client`]: one organisation or repository ([`ConfigUrl`]): its scale sets, runners and
//!   just-in-time runner configs.
//! - [`Session`]: a scale set's message queue. GitHub allows one session per scale set.
//! - [`Listener`]: holds a scale set's session and tells a [`Handler`] how many runners it needs.
//! - [`RegistrationBucket`]: keeps below GitHub's limit on runner registrations.
//!
//! This crate starts no machine: the caller hands [`JitConfig::encoded`] to the runner
//! (`run.sh --jitconfig`, or `ACTIONS_RUNNER_INPUT_JITCONFIG`) on a machine of its own.
//!
//! Response bodies are read up to [`MAX_BODY`] whatever their length says, every request has a
//! timeout, and tokens and runner configs ([`Secret`]) never show in a `Debug`, an error or a log.

mod bucket;
mod client;
mod config;
mod error;
mod listener;
mod session;
mod transport;
mod types;

pub use bucket::RegistrationBucket;
pub use client::{Client, DEFAULT_RUNNER_GROUP, InstallationTokens};
pub use config::ConfigUrl;
pub use error::{ApiErrorKind, BoxError, Error, Result};
pub use listener::{Handler, Listener};
pub use session::Session;
pub use transport::{MAX_BODY, Timing, Transport};
pub use types::{
    JitConfig, Job, JobCompleted, JobStarted, Label, Message, Runner, RunnerGroup, ScaleSet,
    ScaleSetSpec, Secret, Statistics,
};
