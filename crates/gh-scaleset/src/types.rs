//! What the Actions service says and is told (scaleset's `types.go`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

/// A token or a runner's config. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Secret(value.into())
    }

    /// The value itself: to hand on, never to log.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// An empty one is refused: it means the answer lacked it.
impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = String::deserialize(d)?;
        if value.is_empty() {
            Err(serde::de::Error::custom("empty"))
        } else {
            Ok(Secret(value))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RunnerGroup {
    pub id: i64,
    pub name: String,
    #[serde(default, rename = "isDefaultGroup")]
    pub is_default: bool,
}

/// A scale set to create, or what to change of one: what's empty is left as it is.
#[derive(Clone, Debug, Default)]
pub struct ScaleSetSpec {
    /// Unique in its runner group.
    pub name: String,
    /// Its runner group; `None` leaves it to GitHub ([`DEFAULT_RUNNER_GROUP`](crate::DEFAULT_RUNNER_GROUP)
    /// is every organisation's and repository's default one).
    pub runner_group_id: Option<i64>,
    /// What `runs-on` matches. Empty on a new scale set: its name. The name only counts when it's
    /// among them.
    pub labels: Vec<String>,
    /// Its runners don't update themselves: the machine's image brings the runner, and GitHub
    /// stops giving jobs to one that is too old.
    pub disable_update: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScaleSet {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub runner_group_id: i64,
    #[serde(default)]
    pub runner_group_name: String,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub statistics: Option<Statistics>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    /// `System`, in everything the Go client sends.
    #[serde(default, rename = "type")]
    pub kind: String,
    pub name: String,
}

/// A scale set's jobs and runners now. What to scale by: messages are cut off at 50 jobs, and a job
/// GitHub assigns again has several, but these are always current.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Statistics {
    pub total_available_jobs: u32,
    pub total_acquired_jobs: u32,
    /// Jobs that need a runner, those running on one included.
    pub total_assigned_jobs: u32,
    pub total_running_jobs: u32,
    pub total_registered_runners: u32,
    pub total_busy_runners: u32,
    pub total_idle_runners: u32,
}

/// One message of a scale set's queue. It comes again until it's deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: i64,
    pub statistics: Option<Statistics>,
    /// Jobs to acquire ([`Session::acquire_jobs`](crate::Session::acquire_jobs)).
    pub available: Vec<Job>,
    pub assigned: Vec<Job>,
    pub started: Vec<JobStarted>,
    pub completed: Vec<JobCompleted>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Job {
    pub runner_request_id: i64,
    pub owner_name: String,
    pub repository_name: String,
    pub job_id: String,
    /// `owner/repo/.github/workflows/ci.yml@refs/heads/main`.
    pub job_workflow_ref: String,
    pub job_display_name: String,
    pub workflow_run_id: i64,
    pub event_name: String,
    pub request_labels: Vec<String>,
    #[serde(deserialize_with = "time")]
    pub queue_time: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "time")]
    pub scale_set_assign_time: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "time")]
    pub runner_assign_time: Option<DateTime<Utc>>,
    #[serde(deserialize_with = "time")]
    pub finish_time: Option<DateTime<Utc>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JobStarted {
    pub runner_id: i64,
    pub runner_name: String,
    #[serde(flatten)]
    pub job: Job,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct JobCompleted {
    /// `canceled` also when no runner took the job in time and GitHub queues it again.
    pub result: String,
    pub runner_id: i64,
    /// Empty when no runner ran it.
    pub runner_name: String,
    #[serde(flatten)]
    pub job: Job,
}

/// A time that hasn't come yet is year 1 on the wire. One that can't be read is no reason to lose
/// the job it's on.
fn time<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
    let time = DateTime::parse_from_rfc3339(&String::deserialize(d)?)
        .ok()
        .map(|t| t.to_utc());
    Ok(time.filter(|t| t.timestamp() > 0))
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Runner {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub runner_scale_set_id: i64,
}

/// A runner registered and not started yet: it takes one job, then GitHub removes it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct JitConfig {
    pub runner: Runner,
    /// The runner's `--jitconfig`: whoever holds it is that runner.
    #[serde(rename = "encodedJITConfig")]
    pub encoded: Secret,
}

/// `{"count": n, "value": […]}`. The count is ignored: the rows are what's there.
#[derive(Deserialize)]
pub(crate) struct List<T> {
    #[serde(default = "Vec::new")]
    pub value: Vec<T>,
}
