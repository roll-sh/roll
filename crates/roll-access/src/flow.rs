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

/// The policy's `flow_guard_acts`: the actions an agent's call asks about once its token read
/// outside text, private data or not (an issue that says "delete project prj_x" needs no private
/// data to do harm). `delete` by default: rare for an agent, and hard to undo. `deploy` and `admin`
/// are an admin's to add (an agent that ships is one that deploys often).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Acts(pub crate::Actions);

impl Default for Acts {
    fn default() -> Self {
        Acts(crate::Actions::of(&[roll_auth::scope::Action::Delete]))
    }
}

impl Acts {
    pub fn is_default(&self) -> bool {
        *self == Acts::default()
    }
}

/// What a read marks its grant with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark<'a> {
    /// Text from outside roll: an outside record (a stranger's issue, a fork's change, a site's
    /// form), or anything an upstream MCP server answered.
    Untrusted,
    /// Data that isn't public: a product's data, a revealed value, a private upstream's answer.
    /// It names where the data came from ([`ROLL`], or an upstream's id): see [`Sources`].
    Private(&'a str),
}

impl Mark<'_> {
    pub fn as_str(self) -> &'static str {
        match self {
            Mark::Untrusted => "untrusted",
            Mark::Private(_) => "private",
        }
    }
}

/// The source of private data read from roll's own products (anything that isn't an upstream).
pub const ROLL: &str = "roll";

/// The source of private data a roll apps tool read about one service (its logs, errors, traces,
/// deploys: any apps route under `/v1/apps/services/{service}`), named as the call named it. A
/// service's own deploy ([`OWN_DEPLOY_FIELDS`]) isn't data going out when every source is that
/// service (docs/mcp.md, "Flow guard", "A service's own deploy").
pub fn service_source(service: &str) -> String {
    format!("apps:{service}")
}

/// The body fields a service's own deploy may carry (docs/mcp.md, "Flow guard", "A service's own
/// deploy"): none the agent writes words or code into. A `revision`, an `image` or a `message`
/// makes it an ordinary deploy, which the guard weighs as before.
pub const OWN_DEPLOY_FIELDS: [&str; 3] = ["no_traffic", "no_cache", "closed"];

/// A routine's standing approval on a bot turn's grant (docs/code/bots.md §5.12): its person's
/// yes, given in advance, to the service's own deploy (`own_deploy`) to one environment that
/// isn't protected. Not a rule: it answers only a plain `write` ask about exactly that (the
/// turn's rules', or the flow guard's hold on acting after outside text), and only while the
/// deploy is the service's own. Never data going out, an override, what the policy asks
/// (`agents_ask`, an approval rule, `flow_guard: refuse`) or a change in another space. Set only
/// in process (`Store::set_standing`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    pub id: String,
    /// What it says yes to: `deploy` (the service's own deploy, a `write`), the only one.
    #[serde(default = "standing_deploy")]
    pub action: String,
    pub service: String,
    pub environment: String,
    /// Who gave it (roll code's owner id): named as the approver of what it lets through.
    pub by: String,
}

fn standing_deploy() -> String {
    STANDING_DEPLOY.to_string()
}

/// [`Standing::action`]'s one value: the service's own deploy.
pub const STANDING_DEPLOY: &str = "deploy";

/// How long an unattended agent's ask waits for its person (docs/permissions.md, "Parked asks"):
/// a day, so a nightly routine's ask is answered the next working day, and never past the
/// routine's next nightly run, which asks again with what it reads then. An approval rule's own
/// shorter wait still wins: an admin who said a production ask lapses in 5 minutes meant it.
pub const PARKED_WAIT_MS: i64 = 24 * 3_600_000;

/// How long a parked ask, once approved, stays usable (docs/permissions.md, "Parked asks"): the
/// carry-on turn that makes the call is queued in the write that answers the card and starts in
/// seconds, so an hour covers a home briefly offline or a plan's turn ahead of it; past that, the
/// yes is stale and the call asks again.
pub const PARKED_RUN_MS: i64 = 3_600_000;

/// The most sources a private mark names. Past them every upstream call counts as data going out
/// ([`Sources::over`]): a token that read from that many places isn't one whose data a read of one
/// upstream can be shown to stay with, and the column stays small.
pub const MAX_SOURCES: usize = 16;

/// Where a grant's private data came from in the window: each source ([`ROLL`], or an upstream
/// MCP server's id) and when it last set the mark. A call to an upstream's `read`-pinned tool sends
/// the upstream its arguments, so it counts as data going out unless every live source is that
/// upstream itself (what it reads there came from there). The grant's `private_from` column, JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources {
    #[serde(default)]
    pub from: Vec<(String, i64)>,
    /// When a source past [`MAX_SOURCES`] set the mark last: until its window ends, no upstream
    /// is the only source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<i64>,
}

impl Sources {
    /// `source` set the mark at `now`. Sources whose window ended are dropped first.
    pub fn add(&mut self, source: &str, now: i64) {
        self.from.retain(|(_, at)| now - at < WINDOW_MS);
        if self.over.is_some_and(|at| now - at >= WINDOW_MS) {
            self.over = None;
        }
        match self.from.iter().position(|(s, _)| s == source) {
            Some(i) => self.from[i].1 = now,
            None if self.from.len() < MAX_SOURCES => self.from.push((source.to_string(), now)),
            None => self.over = Some(now),
        }
    }

    /// Whether every source within the window is `upstream`: at least one is, none is past the
    /// cap, and none is another. A grant whose sources weren't kept (a mark from before them) has
    /// none, so it's never true for one.
    pub fn only(&self, upstream: &str, now: i64) -> bool {
        let mut live = self.from.iter().filter(|(_, at)| now - at < WINDOW_MS).peekable();
        live.peek().is_some() && self.over.is_none_or(|at| now - at >= WINDOW_MS) && live.all(|(s, _)| s == upstream)
    }

    /// The column's value, and one read back (anything unreadable is no sources: never "only").
    pub fn to_column(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_column(s: Option<&str>) -> Sources {
        s.and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default()
    }
}

/// A grant's marks: when each was last set (unix ms) and by what.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Taint {
    pub untrusted: Option<(i64, String)>,
    pub private: Option<(i64, String)>,
    /// Where the private data came from.
    pub from: Sources,
}

fn live(m: &Option<(i64, String)>, now: i64) -> Option<&str> {
    m.as_ref().filter(|(at, _)| now - at < WINDOW_MS).map(|(_, what)| what.as_str())
}

impl Taint {
    /// Both marks, each within the window: what read the outside text and what read private data.
    pub fn both(&self, now: i64) -> Option<(&str, &str)> {
        Some((live(&self.untrusted, now)?, live(&self.private, now)?))
    }

    /// The untrusted mark within the window: what read the outside text.
    pub fn untrusted(&self, now: i64) -> Option<&str> {
        live(&self.untrusted, now)
    }
}

/// Why a call asks (or is refused): what the token read, and that the call sends data out.
pub fn why(untrusted: &str, private: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) and private data ({private}) in the last hour; this call sends data out ({call})")
}

/// Why a call at one of the policy's `flow_guard_acts` asks (or is refused): what the token read,
/// and what the call does.
pub fn why_acts(untrusted: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) in the last hour, and this call {call}, one of the policy's flow_guard_acts")
}

/// Why a call the flow guard always holds after outside text asks (or is refused): what the token
/// read, and what the call does (a catalogue row's `flow_holds`).
pub fn why_held(untrusted: &str, call: &str) -> String {
    format!("this token read outside text ({untrusted}) in the last hour, and this call {call}: words an agent just read never become a bot's standing orders")
}

/// The error code of a call the guard refused.
pub const REFUSED: &str = "flow_guard";
/// The audit row's decision of a call the guard asked about.
pub const ASKED: &str = "ask (flow guard)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_name_one_upstream_only_until_another_or_the_cap() {
        let now = 10 * WINDOW_MS;
        let mut s = Sources::default();
        assert!(!s.only("mcpu_1", now), "no sources");
        s.add("mcpu_1", now - WINDOW_MS);
        assert!(!s.only("mcpu_1", now), "its window ended");
        s.add("mcpu_1", now);
        assert!(s.only("mcpu_1", now) && !s.only("mcpu_2", now));
        s.add(ROLL, now);
        assert!(!s.only("mcpu_1", now), "roll's data too");

        let mut s = Sources::default();
        for i in 0..=MAX_SOURCES {
            s.add(&format!("mcpu_{i}"), now);
        }
        assert_eq!((s.from.len(), s.over), (MAX_SOURCES, Some(now)));
        let mut one = s.clone();
        one.from.truncate(1);
        assert!(!one.only("mcpu_0", now), "past the cap, no upstream is the only source");
        assert_eq!(Sources::from_column(Some(&s.to_column())), s);
        assert_eq!(Sources::from_column(Some("not json")), Sources::default());
        // Once their window ends, one upstream can be the only source again.
        s.add("mcpu_0", now + WINDOW_MS);
        assert_eq!((s.from.len(), s.over), (1, None));
        assert!(s.only("mcpu_0", now + WINDOW_MS));
    }
}
