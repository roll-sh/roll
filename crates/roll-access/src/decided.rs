//! Which rule decided a request (docs/permissions.md, "Which rule decided"): what an audit row and
//! `POST /v1/access/check` name for an allow or an ask, as the evaluator found it while deciding
//! (`Scope::decide`), never by deciding again. A denial names none (no rule refuses), but a
//! guardrail's refusal names its entry.

use roll_auth::scope::{Rule, Scope};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Decided {
    /// One of the grant's own rules: its index in them, a short hash of all of them as they were
    /// ([`rules_hash`]: the rules changed since when it differs from theirs now), and the rule.
    Rule { index: usize, hash: String, text: Rule },
    /// A rule allowed for a while (a remembered approval, an access request): the approval that
    /// allowed it.
    Temporary {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval: Option<String>,
        text: Rule,
    },
    /// A person's session: the rule their role in a project gives them (`text` names the project),
    /// or the one for what they own.
    Session { text: Rule },
    /// A person's time-boxed elevation (docs/members-v1-1.md): the approval that started it, and
    /// the rule its role gives.
    Elevation {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approval: Option<String>,
        text: Rule,
    },
    /// No rule: the grant asks a person for anything its rules don't allow.
    AskOtherwise,
    /// Refused by a guardrail (the policy's `never`, docs/permissions.md "Guardrails"): its index
    /// there and the entry, and what of the grant's had allowed or asked, when anything had.
    Never {
        index: usize,
        text: crate::guardrails::Never,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        allowed_by: Option<Box<Decided>>,
    },
    /// Asked because the rule that allowed it had used its daily quota for the action
    /// (docs/permissions.md, "Quotas"): the quota, the day's use, and the rule. `grant` names the
    /// token it was made from when the quota is that one's (a child's request counts there too).
    OverQuota {
        action: roll_auth::scope::Action,
        quota: u32,
        used: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        grant: Option<String>,
        rule: Box<Decided>,
    },
}

/// A short hash of a grant's rules (the first 12 hex digits of the SHA-256 of their JSON, as
/// they're stored), so a row names which version of them decided.
pub fn rules_hash(rules: &Scope) -> String {
    use sha2::Digest;
    let mut h = hex::encode(sha2::Sha256::digest(serde_json::to_vec(rules).unwrap_or_default()));
    h.truncate(12);
    h
}
