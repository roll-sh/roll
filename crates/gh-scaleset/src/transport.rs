//! Sending a request: timeouts, retries, bounded bodies and GitHub's error answers (scaleset's
//! `common_client.go`, `http_client.go` and `errors.go`).

use crate::types::Secret;
use crate::{ApiErrorKind, Error, Result};
use chrono::{DateTime, Utc};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::time::Duration;
use tracing::debug;
use url::Url;

/// The most of one response body that is read. A message holds at most 50 jobs.
pub const MAX_BODY: usize = 4 << 20;

/// Retries after the first attempt (`DefaultRetryMax`).
const RETRIES: u32 = 4;
/// The longest a rate limit is waited out inside a call; a longer one is [`Error::RateLimited`],
/// the caller's to plan around.
const LONGEST_RETRY_AFTER: Duration = Duration::from_secs(60);
/// The most of GitHub's error message that is kept.
const MESSAGE: usize = 300;

/// How long things take. The defaults are the Go client's, except `request` (five minutes there).
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// One attempt at a request.
    pub request: Duration,
    /// One long poll. GitHub holds an empty one for about 50 seconds.
    pub poll: Duration,
    /// The first wait between attempts; it doubles, with jitter, up to `retry_max`.
    pub retry_min: Duration,
    pub retry_max: Duration,
    /// Between attempts at a session while another holds the scale set's.
    pub session_conflict: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            request: Duration::from_secs(60),
            poll: Duration::from_secs(120),
            retry_min: Duration::from_secs(1),
            retry_max: Duration::from_secs(30),
            session_conflict: Duration::from_secs(30),
        }
    }
}

impl Timing {
    /// The wait after `failures` earlier failures (`DefaultBackoff`): up to half again as jitter,
    /// so listeners that failed together don't come back together.
    pub(crate) fn backoff(&self, failures: u32) -> Duration {
        let wait = self.retry_min.saturating_mul(1 << failures.min(16));
        wait.mul_f64(1.0 + rand::random::<f64>() / 2.0)
            .min(self.retry_max)
    }
}

/// The connections to GitHub. Clones share them: one is enough for every [`Client`](crate::Client).
#[derive(Clone, Debug)]
pub struct Transport {
    http: reqwest::Client,
    pub(crate) timing: Timing,
}

pub(crate) struct Request<'a> {
    /// In words, for errors and logs.
    pub what: &'static str,
    pub method: Method,
    pub url: Url,
    pub auth: Auth<'a>,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

pub(crate) enum Auth<'a> {
    Bearer(&'a Secret),
    /// A runner registration token. A fresh one isn't always usable at once, so a refusal is retried.
    Registration(&'a Secret),
}

pub(crate) struct Answer {
    what: &'static str,
    pub status: StatusCode,
    body: Vec<u8>,
}

/// Why an attempt failed, and whether another may work.
struct Failed {
    error: Error,
    retry: bool,
    after: Option<Duration>,
}

impl Transport {
    /// Its TLS provider is the process's (`roll_tls::install` or `require_fips` set it), as every
    /// reqwest client's is.
    pub fn new(timing: Timing) -> Result<Self> {
        let http = reqwest::Client::builder()
            // Every listener holds a poll open. Over HTTP/2 they'd share one connection, and those
            // past its stream limit would wait for a stream until they time out.
            .http1_only()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("roll-gh-scaleset/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| transport("setting up HTTP", e))?;
        Ok(Transport { http, timing })
    }

    /// Send, retrying what may pass (connections, timeouts, 5xx, rate limits). `Ok` is a 2xx.
    pub(crate) async fn send(&self, req: Request<'_>) -> Result<Answer> {
        let mut failures = 0;
        loop {
            let Failed {
                error,
                retry,
                after,
            } = match self.attempt(&req).await {
                Ok(answer) => return Ok(answer),
                Err(failed) => failed,
            };
            let wait = after.unwrap_or_else(|| self.timing.backoff(failures));
            if !retry || failures >= RETRIES || after.is_some_and(|a| a > LONGEST_RETRY_AFTER) {
                return Err(error);
            }
            failures += 1;
            debug!(%error, failures, wait_ms = wait.as_millis() as u64, "retrying");
            tokio::time::sleep(wait).await;
        }
    }

    async fn attempt(&self, req: &Request<'_>) -> std::result::Result<Answer, Failed> {
        let what = req.what;
        let (scheme, secret) = match req.auth {
            Auth::Bearer(t) => ("Bearer", t),
            Auth::Registration(t) => ("RemoteAuth", t),
        };
        let mut auth =
            HeaderValue::from_str(&format!("{scheme} {}", secret.expose())).map_err(|_| {
                Failed {
                    error: Error::Decode {
                        what,
                        reason: "a token that can't go in a header".into(),
                    },
                    retry: false,
                    after: None,
                }
            })?;
        auth.set_sensitive(true);
        let mut builder = self
            .http
            .request(req.method.clone(), req.url.clone())
            .timeout(req.timeout)
            .headers(req.headers.clone())
            .header(AUTHORIZATION, auth);
        if let Some(body) = &req.body {
            builder = builder.body(body.clone());
        }
        let mut res = builder.send().await.map_err(|e| Failed {
            error: transport(what, e),
            retry: true,
            after: None,
        })?;
        let status = res.status();
        let headers = std::mem::take(res.headers_mut());
        let body = read(what, res).await;
        if status.is_success() {
            // Only a read is repeated once GitHub has answered: it did what was asked.
            return match body {
                Ok(body) => Ok(Answer { what, status, body }),
                Err(error) => {
                    let retry =
                        req.method == Method::GET && matches!(error, Error::Transport { .. });
                    Err(Failed {
                        error,
                        retry,
                        after: None,
                    })
                }
            };
        }
        Err(refused(
            req,
            status,
            &headers,
            &body.unwrap_or_default(),
            secret,
        ))
    }
}

/// The body, up to [`MAX_BODY`]: the buffer grows with the bytes that came.
async fn read(what: &'static str, mut res: reqwest::Response) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| transport(what, e))? {
        if out.len() + chunk.len() > MAX_BODY {
            return Err(Error::TooLarge { what });
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// `newRequestResponseError`: which error a refusal is.
fn refused(
    req: &Request<'_>,
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    secret: &Secret,
) -> Failed {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Exception {
        #[serde(rename = "typeName")]
        type_name: String,
        message: String,
    }
    let what = req.what;
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let exception: Exception = parse(body).unwrap_or_default();
    let message = if exception.message.is_empty()
        && header(CONTENT_TYPE.as_str()).is_some_and(|t| t.contains("text/plain"))
    {
        String::from_utf8_lossy(body).into_owned()
    } else {
        exception.message
    };

    let spent = header("x-ratelimit-remaining") == Some("0");
    let asked = header(RETRY_AFTER.as_str());
    let limited = status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (spent || asked.is_some() || message.to_lowercase().contains("secondary rate")));
    let denied = matches!(req.auth, Auth::Registration(_))
        && matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN);
    if limited {
        let after = asked.and_then(retry_after).or_else(|| {
            if spent {
                until(header("x-ratelimit-reset")?.parse().ok()?)
            } else {
                None
            }
        });
        let retry = status == StatusCode::TOO_MANY_REQUESTS || denied;
        return Failed {
            error: Error::RateLimited {
                what,
                retry_after: after,
            },
            retry,
            after,
        };
    }

    let kind = match exception.type_name {
        t if t.contains("AgentExistsException") => ApiErrorKind::RunnerExists,
        t if t.contains("AgentNotFoundException") => ApiErrorKind::RunnerNotFound,
        t if t.contains("JobStillRunningException") => ApiErrorKind::JobStillRunning,
        _ => ApiErrorKind::Other,
    };
    // The message is GitHub's text: it could repeat the token it refuses.
    let message = message
        .replace(secret.expose(), "<redacted>")
        .chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE)
        .collect();
    let activity_id = header("activityid")
        .or(header("x-github-request-id"))
        .map(|id| id.chars().take(100).collect());
    Failed {
        error: Error::Api {
            what,
            status,
            kind,
            message,
            activity_id,
        },
        retry: denied || (status.is_server_error() && status != StatusCode::NOT_IMPLEMENTED),
        after: if status == StatusCode::SERVICE_UNAVAILABLE {
            asked.and_then(retry_after)
        } else {
            None
        },
    }
}

/// `Retry-After`: seconds, or a date.
fn retry_after(value: &str) -> Option<Duration> {
    match value.parse() {
        Ok(seconds) => Some(Duration::from_secs(seconds)),
        Err(_) => until(DateTime::parse_from_rfc2822(value).ok()?.timestamp()),
    }
}

fn until(unix: i64) -> Option<Duration> {
    u64::try_from(unix - Utc::now().timestamp())
        .ok()
        .map(Duration::from_secs)
}

/// The whole chain ("error sending request" alone says nothing), without the URL.
fn transport(what: &'static str, e: reqwest::Error) -> Error {
    let e = e.without_url();
    let mut reason = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        reason = format!("{reason}: {s}");
        source = s.source();
    }
    Error::Transport { what, reason }
}

impl Answer {
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        parse(&self.body).map_err(|e| self.unusable(shape(&e)))
    }

    pub fn unusable(&self, reason: impl Into<String>) -> Error {
        Error::Decode {
            what: self.what,
            reason: reason.into(),
        }
    }
}

/// What's wrong with some JSON. serde's own message quotes the value it can't read, which may be a
/// token, except when it's about a field that's missing.
pub(crate) fn shape(e: &serde_json::Error) -> String {
    let message = e.to_string();
    if message.starts_with("missing field") {
        message
    } else {
        format!("{:?} error in its JSON", e.classify())
    }
}

/// Read JSON the way Go does, which the service's answers are written for: a byte order mark is
/// skipped, and a field that's null is one that's absent.
pub(crate) fn parse<T: DeserializeOwned>(body: &[u8]) -> serde_json::Result<T> {
    fn without_nulls(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                fields.retain(|_, v| !v.is_null());
                fields.values_mut().for_each(without_nulls);
            }
            Value::Array(items) => items.iter_mut().for_each(without_nulls),
            _ => {}
        }
    }
    let mut value: Value =
        serde_json::from_slice(body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body))?;
    without_nulls(&mut value);
    serde_json::from_value(value)
}
