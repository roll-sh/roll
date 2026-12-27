//! GitHub's side in one process: the registration token, the Actions service and a scale set's
//! message queue, as strict about paths, tokens and versions as the Go client's requests are exact.

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use gh_scaleset::{Client, ConfigUrl, RegistrationBucket, Secret, Timing, Transport};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const INSTALLATION: &str = "ghs_installation";
pub const SCALE_SET: i64 = 7;
pub const SESSION: &str = "11111111-1111-1111-1111-111111111111";

#[derive(Default)]
pub struct Github {
    base: String,
    /// `METHOD path` of every request, in order.
    pub seen: Vec<String>,
    /// Answers given instead of the usual one, each once, to the next request whose line contains
    /// the text.
    pub instead: VecDeque<(&'static str, u16, Value)>,

    /// Seconds each admin token lives, and how many were given out.
    pub admin_life: Vec<i64>,
    pub logins: usize,
    admin: String,

    pub scale_sets: Vec<Value>,
    pub runners: Vec<Value>,

    pub session_open: bool,
    pub refreshes: usize,
    pub statistics: Value,
    pub messages: Vec<Value>,
    queued: i64,
    /// Send what was asked to be skipped (`lastMessageId`) anyway.
    pub ignore_last: bool,
    pub polls: Vec<(Option<i64>, u32)>,
    pub acquired: Vec<i64>,
}

impl Github {
    pub fn queue(&mut self, assigned: u32, jobs: Value) {
        self.statistics = json!({ "totalAssignedJobs": assigned });
        self.queued += 1;
        self.messages.push(json!({
            "messageId": self.queued, "messageType": "RunnerScaleSetJobMessages", "body": jobs.to_string(), "statistics": self.statistics,
        }));
    }

    pub fn count(&self, line: &str) -> usize {
        self.seen.iter().filter(|s| s.contains(line)).count()
    }

    fn queue_token(&self) -> String {
        format!("queue-token-{}", self.refreshes)
    }

    fn session(&self) -> Value {
        json!({
            "sessionId": SESSION, "ownerName": "node-1", "runnerScaleSet": null,
            "messageQueueUrl": format!("{}/queue/{SCALE_SET}?sessionId={SESSION}", self.base),
            "messageQueueAccessToken": self.queue_token(), "statistics": self.statistics,
        })
    }

    fn answer(
        &mut self,
        method: &Method,
        uri: &Uri,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Option<(u16, Value)> {
        let line = format!("{method} {}", uri.path());
        self.seen.push(line.clone());
        if let Some(i) = self
            .instead
            .iter()
            .position(|(text, ..)| line.contains(text))
        {
            let (_, status, answer) = self.instead.remove(i).unwrap();
            return Some((status, answer));
        }
        let auth = headers["authorization"].to_str().unwrap();
        let body: Value = serde_json::from_slice(body).unwrap_or_default();
        let query = |name: &str| {
            let url = url::Url::parse(&format!("http://x{uri}")).unwrap();
            url.query_pairs()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.into_owned())
        };

        // The REST API.
        if let Some(path) = uri.path().strip_prefix("/api") {
            return Some(match path {
                "/repos/acme/app/actions/runners/registration-token" => {
                    assert_eq!(auth, format!("Bearer {INSTALLATION}"));
                    (
                        201,
                        json!({ "token": "registration-token", "expires_at": "2099-01-01T00:00:00Z" }),
                    )
                }
                "/actions/runner-registration" => {
                    assert_eq!(auth, "RemoteAuth registration-token");
                    assert_eq!(
                        body,
                        json!({ "url": format!("{}/acme/app", self.base), "runner_event": "register" })
                    );
                    let life = self.admin_life.get(self.logins).copied().unwrap_or(3600);
                    self.logins += 1;
                    let claims =
                        json!({ "exp": chrono::Utc::now().timestamp() + life, "n": self.logins })
                            .to_string();
                    self.admin = format!("e30.{}.c2ln", BASE64_URL_SAFE_NO_PAD.encode(claims));
                    (
                        200,
                        json!({ "url": format!("{}/tenant/123/", self.base), "token": self.admin }),
                    )
                }
                _ => panic!("no such route: {line}"),
            });
        }

        // The message queue.
        if let Some(message) = uri.path().strip_prefix("/queue/7") {
            assert_eq!(
                query("sessionId").as_deref(),
                Some(SESSION),
                "the queue URL's own query is kept"
            );
            if auth != format!("Bearer {}", self.queue_token()) {
                return Some((401, json!({ "message": "expired" })));
            }
            if *method == Method::DELETE {
                let id: i64 = message[1..].parse().unwrap();
                self.messages.retain(|m| m["messageId"] != id);
                return Some((204, Value::Null));
            }
            assert_eq!(
                headers["accept"],
                "application/json; api-version=6.0-preview"
            );
            let last = query("lastMessageId").map(|id| id.parse().unwrap());
            self.polls.push((
                last,
                headers["x-scalesetmaxcapacity"]
                    .to_str()
                    .unwrap()
                    .parse()
                    .unwrap(),
            ));
            let skip = if self.ignore_last { None } else { last };
            return self
                .messages
                .iter()
                .find(|m| skip.is_none_or(|l| m["messageId"].as_i64().unwrap() > l))
                .map(|m| (200, m.clone()));
        }

        // The Actions service.
        let path = uri
            .path()
            .strip_prefix("/tenant/123/_apis/")
            .unwrap_or_else(|| panic!("no such route: {line}"));
        assert_eq!(
            query("api-version").as_deref(),
            Some("6.0-preview"),
            "{line}"
        );
        let acquire = path.ends_with("/acquirejobs");
        let token = if acquire {
            self.queue_token()
        } else {
            self.admin.clone()
        };
        if auth != format!("Bearer {token}") {
            return Some((401, json!({ "message": format!("{auth} is not welcome") })));
        }
        let list = |rows: Vec<Value>| (200, json!({ "count": rows.len(), "value": rows }));
        let id = |path: &str| path.rsplit('/').next().unwrap().parse::<i64>().unwrap();
        Some(match (method.as_str(), path) {
            ("GET", "runtime/runnergroups/") => list(vec![
                json!({ "id": 3, "name": query("groupName"), "size": 0, "isDefaultGroup": false }),
            ]),
            ("GET", "runtime/runnerscalesets") => {
                assert_eq!(query("runnerGroupId").as_deref(), Some("1"));
                let name = json!(query("name"));
                list(
                    self.scale_sets
                        .iter()
                        .filter(|s| s["name"] == name)
                        .cloned()
                        .collect(),
                )
            }
            ("POST", "runtime/runnerscalesets") => {
                let mut set = body;
                set["id"] = json!(SCALE_SET);
                self.scale_sets.push(set.clone());
                (200, set)
            }
            ("PATCH", "runtime/runnerscalesets/7") => {
                self.scale_sets[0]
                    .as_object_mut()
                    .unwrap()
                    .extend(body.as_object().unwrap().clone());
                (200, self.scale_sets[0].clone())
            }
            ("DELETE", "runtime/runnerscalesets/7") => match self.scale_sets.pop() {
                Some(_) => (204, Value::Null),
                None => (404, json!({ "message": "no such scale set" })),
            },
            ("POST", "runtime/runnerscalesets/7/sessions") => {
                assert_eq!(body, json!({ "ownerName": "node-1" }));
                if self.session_open {
                    return Some((
                        409,
                        json!({ "typeName": "RunnerScaleSetSessionConflictException", "message": "already has an active session" }),
                    ));
                }
                self.session_open = true;
                (200, self.session())
            }
            (
                "PATCH",
                "runtime/runnerscalesets/7/sessions/11111111-1111-1111-1111-111111111111",
            ) => {
                self.refreshes += 1;
                (200, self.session())
            }
            (
                "DELETE",
                "runtime/runnerscalesets/7/sessions/11111111-1111-1111-1111-111111111111",
            ) => {
                self.session_open = false;
                (204, Value::Null)
            }
            ("POST", "runtime/runnerscalesets/7/acquirejobs") => {
                let ids: Vec<i64> = serde_json::from_value(body.clone()).unwrap();
                self.acquired.extend(&ids);
                (200, json!({ "count": ids.len(), "value": ids }))
            }
            ("POST", "runtime/runnerscalesets/7/generatejitconfig") => {
                if self.runners.iter().any(|r| r["name"] == body["name"]) {
                    let name = "GitHub.DistributedTask.WebApi.TaskAgentExistsException, GitHub.DistributedTask.WebApi";
                    return Some((409, json!({ "typeName": name, "message": "exists" })));
                }
                let runner = json!({ "id": 40 + self.runners.len(), "name": body["name"], "runnerScaleSetId": SCALE_SET });
                self.runners.push(runner.clone());
                (
                    200,
                    json!({ "runner": runner, "encodedJITConfig": "jit-config" }),
                )
            }
            ("GET", "distributedtask/pools/0/agents") => {
                let name = json!(query("agentName"));
                list(
                    self.runners
                        .iter()
                        .filter(|r| r["name"] == name)
                        .cloned()
                        .collect(),
                )
            }
            ("GET", p) if p.starts_with("distributedtask/pools/0/agents/") => {
                match self.runners.iter().find(|r| r["id"] == id(p)) {
                    Some(runner) => (200, runner.clone()),
                    None => (
                        404,
                        json!({ "typeName": "TaskAgentNotFoundException", "message": "gone" }),
                    ),
                }
            }
            ("DELETE", p) if p.starts_with("distributedtask/pools/0/agents/") => {
                self.runners.retain(|r| r["id"] != id(p));
                (204, Value::Null)
            }
            _ => panic!("no such route: {line}"),
        })
    }
}

#[derive(Clone)]
pub struct Mock(Arc<Mutex<Github>>);

impl Mock {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let mock = Mock(Arc::new(Mutex::new(Github {
            base,
            statistics: json!({}),
            ..Default::default()
        })));
        let app = Router::new().fallback(serve).with_state(mock.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        mock
    }

    pub fn lock(&self) -> MutexGuard<'_, Github> {
        self.0.lock().unwrap()
    }

    pub fn client(&self) -> Arc<Client> {
        let timing = Timing {
            retry_min: Duration::from_millis(1),
            retry_max: Duration::from_millis(5),
            session_conflict: Duration::from_millis(20),
            ..Timing::default()
        };
        let base = self.lock().base.clone();
        let config =
            ConfigUrl::with_api(&format!("{base}/acme/app"), &format!("{base}/api")).unwrap();
        let tokens = || async { Ok(Secret::new(INSTALLATION)) };
        Arc::new(Client::new(
            Transport::new(timing).unwrap(),
            config,
            tokens,
            Arc::new(RegistrationBucket::default()),
        ))
    }

    /// Wait for something to become so at GitHub.
    pub async fn until(&self, what: &str, so: impl Fn(&Github) -> bool) {
        for _ in 0..1000 {
            if so(&self.lock()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never happened: {what}; seen {:#?}", self.lock().seen);
    }
}

async fn serve(
    State(mock): State<Mock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut answer = mock.lock().answer(&method, &uri, &headers, &body);
    // A long poll with nothing to say: looks again now and then, for a minute.
    for _ in 0..6000 {
        if answer.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut github = mock.lock();
        if !github.messages.is_empty() {
            github.seen.pop();
            github.polls.pop();
            answer = github.answer(&method, &uri, &headers, &body);
        }
    }
    let (status, body) = answer.unwrap_or((202, Value::Null));
    let status = StatusCode::from_u16(status).unwrap();
    if body.is_null() {
        status.into_response()
    } else {
        (status, format!("\u{feff}{body}")).into_response()
    }
}
