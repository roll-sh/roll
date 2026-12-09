//! Slack's agent surface (docs.slack.dev/ai/developing-ai-apps): an app with `agent_view` has a
//! conversation container (the top bar's entry point and the split view), which is its DM's
//! Messages tab. Each conversation there is a session: a thread of that DM, named by `channel`
//! and `thread_ts`.
//!
//! - A session's status ([`SessionStatus`]) is the app's to set: `processing` shows Slack's
//!   loading state (and the stop button, for an app subscribed to `agent_session_stopped`) until
//!   the app sets `active` or `suspended`, or for at most an hour. Posting a message doesn't clear
//!   it.
//! - An answer streams into one message: [`Client::start_stream`], [`Client::append_stream`],
//!   [`Client::stop_stream`]. A stream holds at most 12,000 characters in all and lives ten
//!   minutes from its start (appends don't extend it); after that Slack finalizes it.
//! - Suggested prompts sit at the top of the Messages tab ([`Client::set_suggested_prompts`]):
//!   at most four, and only when the manifest sets none of its own.

use super::Client;
use crate::Error;
use serde::Serialize;
use serde_json::{Value, json};

/// The most characters one stream holds, all its chunks together.
pub const STREAM_MAX_CHARS: usize = 12_000;
/// How long a stream lives from `chat.startStream`, in milliseconds.
pub const STREAM_LIFETIME_MS: i64 = 10 * 60_000;
/// How long `processing` shows before Slack drops it, in milliseconds.
pub const PROCESSING_LIFETIME_MS: i64 = 60 * 60_000;
/// The most suggested prompts Slack shows.
pub const MAX_PROMPTS: usize = 4;
/// The longest session title.
pub const MAX_TITLE_CHARS: usize = 200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    /// Working: Slack shows its loading state and the stop button.
    Processing,
    /// Ready for the next message.
    Active,
    /// Waiting on the person (an approval, an answer).
    Suspended,
}

impl SessionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionStatus::Processing => "processing",
            SessionStatus::Active => "active",
            SessionStatus::Suspended => "suspended",
        }
    }
}

/// A task's state in a stream's timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Complete,
    Error,
}

/// A piece of a streamed message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Chunk {
    /// Text, in Slack's markdown (callers escape what isn't theirs).
    MarkdownText { text: String },
    /// A step in the timeline, by its `id`: sent again with a new status as it goes.
    TaskUpdate {
        id: String,
        title: String,
        status: TaskStatus,
    },
}

impl Chunk {
    /// The characters it counts toward [`STREAM_MAX_CHARS`].
    pub fn chars(&self) -> usize {
        match self {
            Chunk::MarkdownText { text } => text.chars().count(),
            Chunk::TaskUpdate { title, .. } => title.chars().count(),
        }
    }
}

/// One of the Messages tab's suggested prompts: `title` is shown, `message` is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Prompt {
    pub title: String,
    pub message: String,
}

/// Where a stream goes: a thread of a DM or channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamTo<'a> {
    pub channel: &'a str,
    pub thread_ts: &'a str,
}

impl Client {
    /// `agents.sessions.setStatus`. `title` names a session Slack makes now (it's ignored for
    /// one that exists: [`Client::rename_session`] renames).
    pub async fn set_session_status(
        &self,
        token: &str,
        channel: &str,
        thread_ts: &str,
        status: SessionStatus,
        title: Option<&str>,
    ) -> Result<(), Error> {
        let mut body = json!({ "channel_id": channel, "thread_ts": thread_ts, "status": status });
        if let Some(t) = title.filter(|t| !t.trim().is_empty()) {
            body["title"] = json!(crate::truncate(t, MAX_TITLE_CHARS));
        }
        self.call::<Value>(token, "agents.sessions.setStatus", &body)
            .await?;
        Ok(())
    }

    /// `agents.sessions.rename`.
    pub async fn rename_session(
        &self,
        token: &str,
        channel: &str,
        thread_ts: &str,
        title: &str,
    ) -> Result<(), Error> {
        let body = json!({ "channel_id": channel, "thread_ts": thread_ts, "title": crate::truncate(title, MAX_TITLE_CHARS) });
        self.call::<Value>(token, "agents.sessions.rename", &body)
            .await?;
        Ok(())
    }

    /// `assistant.threads.setSuggestedPrompts` for the Messages tab of the DM `channel` (an
    /// agent's prompts take no `thread_ts`: Slack ignores the call with one). At most
    /// [`MAX_PROMPTS`] are sent.
    pub async fn set_suggested_prompts(
        &self,
        token: &str,
        channel: &str,
        title: &str,
        prompts: &[Prompt],
    ) -> Result<(), Error> {
        let prompts = &prompts[..prompts.len().min(MAX_PROMPTS)];
        let body = json!({ "channel_id": channel, "title": title, "prompts": prompts });
        self.call::<Value>(token, "assistant.threads.setSuggestedPrompts", &body)
            .await?;
        Ok(())
    }

    /// `chat.startStream` in a thread, with its first chunks: the stream's message `ts`.
    pub async fn start_stream(
        &self,
        token: &str,
        to: &StreamTo<'_>,
        chunks: &[Chunk],
    ) -> Result<String, Error> {
        #[derive(serde::Deserialize)]
        struct Answer {
            ts: String,
        }
        let body = json!({ "channel": to.channel, "thread_ts": to.thread_ts, "task_display_mode": "timeline", "chunks": chunks });
        let a: Answer = self.call(token, "chat.startStream", &body).await?;
        Ok(a.ts)
    }

    /// `chat.appendStream`.
    pub async fn append_stream(
        &self,
        token: &str,
        channel: &str,
        ts: &str,
        chunks: &[Chunk],
    ) -> Result<(), Error> {
        let body = json!({ "channel": channel, "ts": ts, "chunks": chunks });
        self.call::<Value>(token, "chat.appendStream", &body).await?;
        Ok(())
    }

    /// `chat.stopStream`: the message is final, with `chunks` last, and the session is left at
    /// `status`.
    pub async fn stop_stream(
        &self,
        token: &str,
        channel: &str,
        ts: &str,
        chunks: &[Chunk],
        status: SessionStatus,
    ) -> Result<(), Error> {
        let mut body = json!({ "channel": channel, "ts": ts, "session_status": status });
        if !chunks.is_empty() {
            body["chunks"] = json!(chunks);
        }
        self.call::<Value>(token, "chat.stopStream", &body).await?;
        Ok(())
    }
}

/// Whether a stream call failed because the stream is over (finalized after ten minutes, stopped
/// by the person, or gone): the rest goes in a new message.
pub fn stream_over(e: &Error) -> bool {
    matches!(e, Error::Api(code) if matches!(code.as_str(), "message_not_in_streaming_state" | "stopped_by_user" | "message_not_found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_are_slacks_shapes() {
        let chunks = [
            Chunk::MarkdownText { text: "Looking at *the* login page".into() },
            Chunk::TaskUpdate { id: "nod_1".into(), title: "npm test".into(), status: TaskStatus::InProgress },
        ];
        assert_eq!(
            serde_json::to_value(&chunks).unwrap(),
            json!([
                { "type": "markdown_text", "text": "Looking at *the* login page" },
                { "type": "task_update", "id": "nod_1", "title": "npm test", "status": "in_progress" }
            ])
        );
        assert_eq!(chunks[0].chars(), 27);
        assert_eq!(serde_json::to_value(SessionStatus::Suspended).unwrap(), json!("suspended"));
        assert_eq!(
            serde_json::to_value(Prompt { title: "Ask @rev".into(), message: "@rev hi".into() }).unwrap(),
            json!({ "title": "Ask @rev", "message": "@rev hi" })
        );
    }

    #[test]
    fn a_stream_is_over_when_slack_says_so() {
        assert!(stream_over(&Error::Api("message_not_in_streaming_state".into())));
        assert!(stream_over(&Error::Api("stopped_by_user".into())));
        assert!(!stream_over(&Error::Api("channel_not_found".into())));
        assert!(!stream_over(&Error::RateLimited { retry_after_s: 1 }));
    }
}
