//! The flow guard (docs/mcp.md, "Flow guard"): an agent whose token read text from outside roll
//! and data that isn't public, and then calls something that sends data out, is the "lethal
//! trifecta" (Simon Willison): the outside text can tell it to send the private data. roll sees
//! its own tools and the gateway's upstream tools in one place, so it keeps two marks per grant and
//! asks a person (or refuses, by the policy) before such a call.
//!
//! The marks are the grant's, never an MCP connection's (a client names its own `conn_` id): every
//! connection and session of one token shares them. They're columns of the grant's row, so the
//! gate reads them in the lookup it already does.

use serde::{Deserialize, Serialize};

/// How long a mark lasts after the read that set it. An hour: an agent works on one task for
/// minutes, and what it read stays in its context while it does; a mark that outlived the task
/// would ask about the next one (a long-lived token in CI), and one shorter than a task would let
/// a slow agent wait it out. It's also how long a person's "yes" to one destination lasts, as the
/// approvals page's shortest "remember" is.
pub const WINDOW_MS: i64 = 3_600_000;

/// The policy's `flow_guard`: what an agent's call does once its token has both marks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FlowGuard {
    /// A person is asked (the default for MCP calls).
    #[default]
    Ask,
    /// Refused (`flow_guard`), with what was read.
    Refuse,
    /// No guard.
    Off,
}

impl FlowGuard {
    pub fn is_ask(&self) -> bool {
        *self == FlowGuard::Ask
    }
}

/// What a read marks its grant with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// Text from outside roll: an outside record (a stranger's issue, a fork's change, a site's
    /// form), or anything an upstream MCP server answered.
    Untrusted,
    /// Data that isn't public: a product's data, a revealed value, a private upstream's read.
    Private,
}

impl Mark {
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::Untrusted => "untrusted",
            Mark::Private => "private",
        }
    }
}

/// A grant's marks: when each was last set (unix ms) and by what.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taint {
    pub untrusted: Option<(i64, String)>,
    pub private: Option<(i64, String)>,
}

impl Taint {
    /// Both marks, each within the window: what read the outside text and what read private data.
    pub fn both(&self, now: i64) -> Option<(&str, &str)> {
        fn live(m: &Option<(i64, String)>, now: i64) -> Option<&str> {
            m.as_ref().filter(|(at, _)| now - at < WINDOW_MS).map(|(_, what)| what.as_str())
        }
        Some((live(&self.untrusted, now)?, live(&self.private, now)?))
    }
}

/// Why a call asks (or is refused): what the token read, and that the call sends data out.
pub fn why(untrusted: &str, private: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) and private data ({private}) in the last hour; this call sends data out ({call})")
}

/// The error code of a call the guard refused.
pub const REFUSED: &str = "flow_guard";
/// The audit row's decision of a call the guard asked about.
pub const ASKED: &str = "ask (flow guard)";
