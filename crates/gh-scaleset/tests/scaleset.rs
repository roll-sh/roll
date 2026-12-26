//! The client and the listener against a mock GitHub (`mock/`). Nothing here calls the real one.

mod mock;

use async_trait::async_trait;
use gh_scaleset::{
    ApiErrorKind, Client, DEFAULT_RUNNER_GROUP, Error, Handler, JitConfig, JobCompleted,
    JobStarted, Listener, MAX_BODY, RegistrationBucket, Result, ScaleSetSpec, Secret, Session,
    Statistics,
};
use mock::{Mock, SCALE_SET};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Registers a runner for every job that has none, and notes what it's told.
struct Runners {
    client: Arc<Client>,
    configs: Mutex<Vec<JitConfig>>,
    told: Mutex<Vec<String>>,
}

#[async_trait]
impl Handler for Runners {
    async fn desired(&self, assigned: u32, statistics: &Statistics) -> u32 {
        assert_eq!(assigned, statistics.total_assigned_jobs);
        self.told
            .lock()
            .unwrap()
            .push(format!("desired {assigned}"));
        let have = self.configs.lock().unwrap().len();
        for n in have..assigned as usize {
            let config = self
                .client
                .jit_config(SCALE_SET, &format!("roll-{n}"), "_work")
                .await
                .unwrap();
            self.configs.lock().unwrap().push(config);
        }
        assigned
    }
    async fn started(&self, job: &JobStarted) {
        self.told
            .lock()
            .unwrap()
            .push(format!("started {} on {}", job.job.job_id, job.runner_name));
    }
    async fn completed(&self, job: &JobCompleted) {
        self.told
            .lock()
            .unwrap()
            .push(format!("completed {} {}", job.job.job_id, job.result));
    }
}

impl Runners {
    /// What it was told, without the repeats of how many runners are wanted.
    fn told(&self) -> Vec<String> {
        let mut told = self.told.lock().unwrap().clone();
        told.dedup_by(|a, b| a == b && a.starts_with("desired"));
        told
    }
}

struct Listening {
    runners: Arc<Runners>,
    stop: CancellationToken,
    run: JoinHandle<Result<()>>,
}

impl Listening {
    async fn stopped(self) -> Arc<Runners> {
        self.stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), self.run)
            .await
            .expect("stops at once")
            .unwrap()
            .unwrap();
        self.runners
    }
}

fn listen(client: Arc<Client>) -> Listening {
    let runners = Arc::new(Runners {
        client: client.clone(),
        configs: Mutex::default(),
        told: Mutex::default(),
    });
    let stop = CancellationToken::new();
    let listener = Listener::new(client, SCALE_SET, "node-1", 25);
    let run = tokio::spawn({
        let (runners, stop) = (runners.clone(), stop.clone());
        async move { listener.run(&*runners, &stop).await }
    });
    Listening { runners, stop, run }
}

fn job(kind: &str, more: Value) -> Value {
    let mut job = json!({
        "messageType": kind, "runnerRequestId": 501, "jobId": "job-a", "ownerName": "acme", "repositoryName": "app",
        "jobWorkflowRef": "acme/app/.github/workflows/ci.yml@refs/heads/main", "jobDisplayName": "test", "workflowRunId": 9000,
        "eventName": "push", "requestLabels": ["roll"], "queueTime": "2026-12-26T10:00:00.1234567Z", "finishTime": "0001-01-01T00:00:00",
        "runnerAssignTime": null,
    });
    job.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    job
}

fn started() -> Value {
    json!([job(
        "JobStarted",
        json!({ "runnerId": 40, "runnerName": "roll-0" })
    )])
}

#[tokio::test]
async fn a_job_from_the_scale_set_to_its_end() {
    let github = Mock::start().await;
    let client = github.client();
    assert_eq!(
        client
            .scale_set(DEFAULT_RUNNER_GROUP, "roll")
            .await
            .unwrap(),
        None
    );
    let spec = ScaleSetSpec {
        name: "roll".into(),
        runner_group_id: Some(DEFAULT_RUNNER_GROUP),
        disable_update: true,
        ..Default::default()
    };
    let set = client.create_scale_set(&spec).await.unwrap();
    assert_eq!(
        client
            .scale_set(DEFAULT_RUNNER_GROUP, "roll")
            .await
            .unwrap(),
        Some(set.clone())
    );
    assert_eq!(
        github.lock().scale_sets[0],
        json!({ "id": SCALE_SET, "name": "roll", "runnerGroupId": 1, "labels": [{ "type": "System", "name": "roll" }], "RunnerSetting": { "disableUpdate": true } })
    );

    let listening = listen(client);
    github.lock().queue(0, json!([job("JobAvailable", json!({ "acquireJobUrl": "https://unused.example" })), { "messageType": "JobInvented" }]));
    github
        .until("the job is acquired", |g| {
            g.acquired == [501] && g.messages.is_empty()
        })
        .await;
    github
        .lock()
        .queue(1, json!([job("JobAssigned", json!({}))]));
    github
        .until("a runner is registered", |g| {
            g.runners.len() == 1 && g.messages.is_empty()
        })
        .await;
    github.lock().queue(1, started());
    github
        .until("the start is acknowledged", |g| g.messages.is_empty())
        .await;
    github.lock().queue(
        0,
        json!([job(
            "JobCompleted",
            json!({ "runnerId": 40, "runnerName": "roll-0", "result": "succeeded" })
        )]),
    );
    github
        .until("the end is acknowledged", |g| g.messages.is_empty())
        .await;

    let runners = listening.stopped().await;
    assert_eq!(
        runners.told(),
        [
            "desired 0",
            "desired 1",
            "started job-a on roll-0",
            "desired 1",
            "completed job-a succeeded",
            "desired 0"
        ]
    );
    assert_eq!(
        runners.configs.lock().unwrap()[0].encoded.expose(),
        "jit-config"
    );
    let github = github.lock();
    assert!(!github.session_open);
    assert_eq!(github.logins, 1);
    assert_eq!(github.polls[0], (None, 25));
    assert_eq!(
        github.polls.last(),
        Some(&(Some(4), 25)),
        "a poll asks for what follows the last message"
    );
}

#[tokio::test]
async fn scale_sets_and_runners_change_and_go() {
    let github = Mock::start().await;
    let client = github.client();
    assert_eq!(client.runner_group("fast").await.unwrap().unwrap().id, 3);
    client
        .create_scale_set(&ScaleSetSpec {
            name: "roll".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let labels = ScaleSetSpec {
        labels: vec!["roll".into(), "roll-arm64".into()],
        ..Default::default()
    };
    let set = client.update_scale_set(SCALE_SET, &labels).await.unwrap();
    assert_eq!(
        (set.name.as_str(), set.labels.len()),
        ("roll", 2),
        "what isn't given is left as it is"
    );
    assert!(client.delete_scale_set(SCALE_SET).await.unwrap());
    assert!(!client.delete_scale_set(SCALE_SET).await.unwrap());

    let runner = client
        .jit_config(SCALE_SET, "roll-0", "_work")
        .await
        .unwrap()
        .runner;
    assert_eq!(
        client.runner(runner.id).await.unwrap(),
        Some(runner.clone())
    );
    assert_eq!(
        client
            .jit_config(SCALE_SET, "roll-0", "_work")
            .await
            .unwrap_err()
            .kind(),
        Some(ApiErrorKind::RunnerExists)
    );
    assert!(client.remove_runner_by_name("roll-0").await.unwrap());
    assert!(!client.remove_runner_by_name("roll-0").await.unwrap());
    assert_eq!(client.runner(runner.id).await.unwrap(), None);
}

#[tokio::test]
async fn an_admin_token_is_replaced_before_it_expires_and_once_for_everyone() {
    let github = Mock::start().await;
    // The first is within its last minute from the start.
    github.lock().admin_life = vec![30, 3600];
    let client = github.client();
    client.runner(1).await.unwrap();
    assert_eq!(github.lock().logins, 1);
    let calls: Vec<_> = (0..20)
        .map(|_| {
            tokio::spawn({
                let client = client.clone();
                async move { client.runner(1).await }
            })
        })
        .collect();
    for call in calls {
        call.await.unwrap().unwrap();
    }
    assert_eq!(github.lock().logins, 2);
    // One GitHub refuses early is replaced too.
    github
        .lock()
        .instead
        .push_back(("/agents/1", 401, json!({})));
    client.runner(1).await.unwrap();
    assert_eq!(github.lock().logins, 3);
}

#[tokio::test]
async fn a_session_another_holds_is_waited_for() {
    let github = Mock::start().await;
    github.lock().session_open = true;
    let listening = listen(github.client());
    github
        .until("it asks again", |g| {
            g.count("POST /tenant/123/_apis/runtime/runnerscalesets/7/sessions") >= 3
        })
        .await;
    github.lock().session_open = false;
    github.until("it polls", |g| !g.polls.is_empty()).await;
    listening.stopped().await;

    // One that never lets go is the caller's to know about.
    github.lock().session_open = true;
    let error = listen(github.client()).run.await.unwrap().unwrap_err();
    assert_eq!(error.status().unwrap(), 409);
}

#[tokio::test]
async fn an_expired_queue_token_is_refreshed() {
    let github = Mock::start().await;
    // While waiting for a message, and again when acknowledging it.
    github.lock().instead.extend([
        ("GET /queue", 401, json!({})),
        ("DELETE /queue", 401, json!({})),
    ]);
    github.lock().queue(1, started());
    let listening = listen(github.client());
    github
        .until("the message is acknowledged", |g| g.messages.is_empty())
        .await;
    let runners = listening.stopped().await;
    assert_eq!(
        runners.told(),
        ["desired 1", "started job-a on roll-0", "desired 1"]
    );
    let github = github.lock();
    assert_eq!(
        (
            github.refreshes,
            github.count("POST /tenant/123/_apis/runtime/runnerscalesets/7/sessions")
        ),
        (2, 1)
    );
}

#[tokio::test]
async fn a_message_that_comes_twice_is_handled_once() {
    let github = Mock::start().await;
    github.lock().queue(1, started());
    github.lock().ignore_last = true;
    // Its acknowledgement fails through every retry, then the session is lost: GitHub sends it again
    // in the next one.
    github
        .lock()
        .instead
        .extend(vec![("DELETE /queue", 500, json!({})); 5]);
    github.lock().instead.push_back((
        "DELETE /queue",
        400,
        json!({ "message": "no such session" }),
    ));
    // (A poll that worked, so that the lost session is replaced.)
    github
        .lock()
        .instead
        .push_back(("GET /queue", 202, Value::Null));
    let listening = listen(github.client());
    github
        .until("the message is acknowledged", |g| g.messages.is_empty())
        .await;
    assert_eq!(
        github
            .lock()
            .count("POST /tenant/123/_apis/runtime/runnerscalesets/7/sessions"),
        2
    );
    let runners = listening.stopped().await;
    assert_eq!(
        runners.told(),
        ["desired 1", "started job-a on roll-0", "desired 1"]
    );
}

#[tokio::test]
async fn trouble_passes_and_what_wont_pass_is_an_error() {
    let github = Mock::start().await;
    // Past the retries within a call: the listener's own. Then an answer that isn't JSON's shape.
    github
        .lock()
        .instead
        .extend(vec![("GET /queue", 502, json!({})); 7]);
    github
        .lock()
        .instead
        .push_back(("GET /queue", 200, json!({ "message": "hello" })));
    github.lock().queue(1, started());
    let listening = listen(github.client());
    github
        .until("the message is acknowledged", |g| g.messages.is_empty())
        .await;
    assert_eq!(
        github
            .lock()
            .count("POST /tenant/123/_apis/runtime/runnerscalesets/7/sessions"),
        1,
        "the session is kept"
    );
    listening.stopped().await;

    github
        .lock()
        .instead
        .push_back(("/sessions", 404, json!({ "message": "no such scale set" })));
    let error = listen(github.client()).run.await.unwrap().unwrap_err();
    assert_eq!(
        error.to_string(),
        "opening a session: GitHub answered 404 Not Found: no such scale set"
    );
}

#[tokio::test]
async fn a_stop_ends_the_poll_and_the_session() {
    let github = Mock::start().await;
    let listening = listen(github.client());
    github.until("it polls", |g| !g.polls.is_empty()).await;
    assert!(github.lock().session_open);
    listening.stopped().await;
    let github = github.lock();
    assert!(!github.session_open);
    assert!(
        github
            .seen
            .last()
            .unwrap()
            .starts_with("DELETE /tenant/123/_apis/runtime/runnerscalesets/7/sessions/")
    );
}

#[tokio::test(start_paused = true)]
async fn no_window_ever_sees_more_registrations_than_the_limit() {
    const WINDOW: Duration = Duration::from_secs(300);
    let bucket = RegistrationBucket::new(10, WINDOW);
    let start = tokio::time::Instant::now();
    let mut taken = vec![];
    for n in 0..35 {
        bucket.take().await;
        taken.push(start.elapsed());
        // A burst, a trickle, then as fast as it goes.
        if (5..15).contains(&n) {
            tokio::time::sleep(Duration::from_secs(20)).await;
        }
    }
    assert_eq!(taken[5], Duration::ZERO, "a burst doesn't wait");
    assert!(
        taken.windows(11).all(|w| w[10] - w[0] >= WINDOW),
        "{taken:?}"
    );
    // Somebody who gives up waiting takes nothing.
    assert!(
        tokio::time::timeout(Duration::from_secs(1), bucket.take())
            .await
            .is_err()
    );
    let waited = tokio::time::Instant::now();
    bucket.take().await;
    assert!(waited.elapsed() <= WINDOW);
}

#[tokio::test]
async fn secrets_stay_out_of_errors_and_bodies_are_bounded() {
    let github = Mock::start().await;
    let client = github.client();
    // GitHub's message repeats the token it refuses.
    let session = Session::create(client.clone(), SCALE_SET, "node-1")
        .await
        .unwrap();
    github.lock().refreshes += 5;
    github.lock().instead.push_back(("PATCH", 200, json!({
        "sessionId": mock::SESSION, "messageQueueUrl": "http://127.0.0.1:1/", "messageQueueAccessToken": "stale-secret",
    })));
    let refused = session.acquire_jobs(&[1]).await.unwrap_err();
    assert!(
        refused
            .to_string()
            .ends_with("Bearer <redacted> is not welcome"),
        "{refused}"
    );

    // An answer of the wrong shape is not quoted.
    github.lock().instead.push_back((
        "generatejitconfig",
        200,
        json!({ "runner": "jit-secret", "encodedJITConfig": "jit-secret" }),
    ));
    let unusable = client
        .jit_config(SCALE_SET, "roll-0", "_work")
        .await
        .unwrap_err();
    assert!(matches!(unusable, Error::Decode { .. }));
    let config = client
        .jit_config(SCALE_SET, "roll-1", "_work")
        .await
        .unwrap();
    let shown = format!(
        "{refused:?} {unusable} {unusable:?} {config:?} {client:?} {:?}",
        Secret::new("a-secret")
    );
    for secret in [
        "stale-secret",
        "jit-secret",
        "jit-config",
        "a-secret",
        mock::INSTALLATION,
    ] {
        assert!(!shown.contains(secret), "{secret} in {shown}");
    }

    github
        .lock()
        .instead
        .push_back(("runnergroups", 200, json!("x".repeat(MAX_BODY))));
    assert!(matches!(
        client.runner_group("fast").await,
        Err(Error::TooLarge { .. })
    ));
}

/// AGENTS.md: a credential never goes in a derived `Debug`.
#[test]
fn no_derived_debug_holds_a_credential() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    roll_debug_scan::check(&src, "(this crate keeps no list)", "", "");
}
