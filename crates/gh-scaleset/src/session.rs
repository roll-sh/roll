//! A scale set's message session: its queue, and a token to it that expires (scaleset's
//! `session_client.go`; messages are read as in `client.go`'s `parseRunnerScaleSetMessageResponse`).

use crate::transport::{Answer, Auth, Request, parse, shape};
use crate::types::{Job, JobCompleted, JobStarted, List, Message, Secret, Statistics};
use crate::{Client, Result};
use reqwest::header::{ACCEPT, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{debug, warn};
use url::Url;
use uuid::Uuid;

/// How many runners the scale set could have: GitHub assigns no more jobs than that.
const MAX_CAPACITY: HeaderName = HeaderName::from_static("x-scalesetmaxcapacity");

/// An open session. GitHub keeps it, and refuses another for the same scale set, until
/// [`delete`](Session::delete) or until it notices nobody polls: dropping this doesn't end it.
pub struct Session {
    client: Arc<Client>,
    scale_set_id: i64,
    /// Held while refreshing, so one refresh serves everyone waiting for it.
    state: Mutex<Arc<State>>,
}

/// What the queue's token is good for.
#[derive(Clone, Copy)]
enum Ask<'a> {
    Next { last: Option<i64>, capacity: u32 },
    Delete(i64),
    Acquire(&'a [i64]),
}

struct State {
    id: Uuid,
    queue: Url,
    token: Secret,
    statistics: Option<Statistics>,
}

impl Session {
    /// Open one. `owner` names the holder to GitHub. A 409 means another session is open.
    pub async fn create(client: Arc<Client>, scale_set_id: i64, owner: &str) -> Result<Self> {
        let body = json!({ "ownerName": owner });
        let answer = client
            .service(
                "opening a session",
                Method::POST,
                &sessions(scale_set_id),
                &[],
                Some(body),
            )
            .await?;
        let state = State::read(&client, &answer)?;
        if state.statistics.is_none() {
            return Err(answer.unusable("a session without statistics"));
        }
        Ok(Session {
            client,
            scale_set_id,
            state: Mutex::new(Arc::new(state)),
        })
    }

    /// The scale set's statistics when the session was opened or last refreshed.
    pub async fn statistics(&self) -> Statistics {
        self.state.lock().await.statistics.unwrap_or_default()
    }

    /// The next message after `last`, waiting for one as long as GitHub does (about 50 seconds);
    /// `None` when none came. `capacity` is how many runners the scale set could have.
    pub async fn next_message(&self, last: Option<i64>, capacity: u32) -> Result<Option<Message>> {
        let answer = self.ask(Ask::Next { last, capacity }).await?;
        if answer.status == StatusCode::ACCEPTED {
            return Ok(None);
        }
        read_message(&answer).map(Some)
    }

    /// Acknowledge a message, so it doesn't come again. `false`: it was gone already.
    pub async fn delete_message(&self, id: i64) -> Result<bool> {
        match self.ask(Ask::Delete(id)).await {
            Ok(_) => Ok(true),
            Err(e) if e.is_not_found() => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Take available jobs by their [`Job::runner_request_id`]; answers those it got. Taking one
    /// twice is harmless.
    pub async fn acquire_jobs(&self, request_ids: &[i64]) -> Result<Vec<i64>> {
        Ok(self
            .ask(Ask::Acquire(request_ids))
            .await?
            .json::<List<i64>>()?
            .value)
    }

    /// Get a new token to the queue. The calls above do it themselves when theirs has expired.
    pub async fn refresh(&self) -> Result<()> {
        let current = self.state.lock().await.clone();
        self.refreshed(&current).await.map(drop)
    }

    /// End it: another session can be opened at once. Harmless on one that's gone.
    pub async fn delete(&self) -> Result<()> {
        let id = self.state.lock().await.id;
        let path = format!("{}/{id}", sessions(self.scale_set_id));
        match self
            .client
            .service("ending the session", Method::DELETE, &path, &[], None)
            .await
        {
            Err(e) if !e.is_not_found() => Err(e),
            _ => Ok(()),
        }
    }

    /// Ask with the queue's token, and once more with a new one if it has expired (a 401).
    async fn ask(&self, ask: Ask<'_>) -> Result<Answer> {
        let state = self.state.lock().await.clone();
        match self.ask_once(ask, &state).await {
            Err(e) if e.status() == Some(StatusCode::UNAUTHORIZED) => {
                let state = self.refreshed(&state).await?;
                self.ask_once(ask, &state).await
            }
            answer => answer,
        }
    }

    async fn ask_once(&self, ask: Ask<'_>, state: &State) -> Result<Answer> {
        let mut url = state.queue.clone();
        let timing = &self.client.transport.timing;
        let (what, method, headers, timeout) = match ask {
            Ask::Next { last, capacity } => {
                if let Some(last) = last.filter(|&id| id > 0) {
                    url.query_pairs_mut()
                        .append_pair("lastMessageId", &last.to_string());
                }
                let headers = HeaderMap::from_iter([
                    (
                        ACCEPT,
                        HeaderValue::from_static("application/json; api-version=6.0-preview"),
                    ),
                    (MAX_CAPACITY, HeaderValue::from(capacity)),
                ]);
                ("waiting for a message", Method::GET, headers, timing.poll)
            }
            Ask::Delete(id) => {
                url.set_path(&format!(
                    "{}/{id}",
                    state.queue.path().trim_end_matches('/')
                ));
                let headers = HeaderMap::from_iter([(
                    CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )]);
                (
                    "deleting a message",
                    Method::DELETE,
                    headers,
                    timing.request,
                )
            }
            // The Actions service's own, not the queue's, but with the queue's token.
            Ask::Acquire(ids) => {
                let path = format!("{}/acquirejobs", scale_set(self.scale_set_id));
                return self
                    .client
                    .service_as(
                        &state.token,
                        "acquiring jobs",
                        Method::POST,
                        &path,
                        &json!(ids),
                    )
                    .await;
            }
        };
        self.client
            .transport
            .send(Request {
                what,
                method,
                url,
                auth: Auth::Bearer(&state.token),
                headers,
                body: None,
                timeout,
            })
            .await
    }

    /// The state after `expired`: a refresh, unless somebody else has refreshed it since.
    async fn refreshed(&self, expired: &Arc<State>) -> Result<Arc<State>> {
        let mut current = self.state.lock().await;
        if Arc::ptr_eq(&current, expired) {
            debug!(
                scale_set = self.scale_set_id,
                "refreshing the message queue's token"
            );
            let path = format!("{}/{}", sessions(self.scale_set_id), current.id);
            let answer = self
                .client
                .service("refreshing the session", Method::PATCH, &path, &[], None)
                .await?;
            let mut fresh = State::read(&self.client, &answer)?;
            fresh.statistics = fresh.statistics.or(current.statistics);
            *current = Arc::new(fresh);
        }
        Ok(current.clone())
    }
}

impl State {
    fn read(client: &Client, answer: &Answer) -> Result<Self> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            session_id: String,
            message_queue_url: String,
            message_queue_access_token: Secret,
            #[serde(default)]
            statistics: Option<Statistics>,
        }
        let wire: Wire = answer.json()?;
        Ok(State {
            id: Uuid::parse_str(&wire.session_id)
                .map_err(|_| answer.unusable("a session id that isn't a UUID"))?,
            queue: client.github_url("opening a session", &wire.message_queue_url)?,
            token: wire.message_queue_access_token,
            statistics: wire.statistics,
        })
    }
}

fn scale_set(id: i64) -> String {
    format!("_apis/runtime/runnerscalesets/{id}")
}

fn sessions(scale_set_id: i64) -> String {
    format!("{}/sessions", scale_set(scale_set_id))
}

fn read_message(answer: &Answer) -> Result<Message> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Wire {
        message_id: i64,
        message_type: String,
        /// JSON in a string: a list of jobs.
        #[serde(default)]
        body: String,
        #[serde(default)]
        statistics: Option<Statistics>,
    }
    let wire: Wire = answer.json()?;
    if wire.message_type != "RunnerScaleSetJobMessages" {
        return Err(answer.unusable("a message of another type than RunnerScaleSetJobMessages"));
    }
    let jobs: Vec<Value> = match wire.body.as_str() {
        "" => vec![],
        body => parse(body.as_bytes()).map_err(|e| answer.unusable(shape(&e)))?,
    };
    let mut message = Message {
        id: wire.message_id,
        statistics: wire.statistics,
        available: vec![],
        assigned: vec![],
        started: vec![],
        completed: vec![],
    };
    for job in jobs {
        let kind = job["messageType"].as_str().unwrap_or_default().to_owned();
        let read = match kind.as_str() {
            "JobAvailable" => serde_json::from_value::<Job>(job).map(|j| message.available.push(j)),
            "JobAssigned" => serde_json::from_value::<Job>(job).map(|j| message.assigned.push(j)),
            "JobStarted" => {
                serde_json::from_value::<JobStarted>(job).map(|j| message.started.push(j))
            }
            "JobCompleted" => {
                serde_json::from_value::<JobCompleted>(job).map(|j| message.completed.push(j))
            }
            _ => {
                debug!(message = message.id, "a job message of an unknown type");
                Ok(())
            }
        };
        // Failing the whole message would have it come back, and fail, for ever.
        if let Err(e) = read {
            warn!(
                message = message.id,
                kind,
                error = shape(&e),
                "left out a job that can't be read"
            );
        }
    }
    Ok(message)
}
