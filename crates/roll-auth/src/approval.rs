//! A 403 that waits on another person's approval (roll secrets' approved reveals, docs/secrets.md
//! "Approved reveals"), as any product answers it: its `code` (`lasting_approval_required`,
//! `reveal_approval_required`) and what the person asks with (`lasting`, `project`) beside the
//! message, so the dashboard and the CLI offer to ask from whichever product refused.

use serde_json::{Map, Value};

/// One such refusal. Names and places only, never a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub code: &'static str,
    pub why: String,
    /// The answer's other fields: a lasting one's `lasting` and `project`.
    pub fields: Map<String, Value>,
}

impl Approval {
    /// This refusal with `what` it was about in front of its message.
    pub fn about(mut self, what: &str) -> Approval {
        self.why = format!("{what}: {}", self.why);
        self
    }

    /// The 403's body: `error`, `code` and the fields.
    pub fn body(&self) -> Value {
        let mut body = self.fields.clone();
        body.insert("error".into(), Value::String(self.why.clone()));
        body.insert("code".into(), Value::String(self.code.into()));
        Value::Object(body)
    }
}

impl std::fmt::Display for Approval {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.why)
    }
}
