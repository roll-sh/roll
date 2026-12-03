//! Which rule decided a request (docs/permissions.md, "Which rule decided"): what an audit row and
//! `POST /v1/access/check` name for an allow or an ask, as the evaluator found it while deciding
//! (`Scope::decide`), never by deciding again. A denial names no rule (no rule refuses), but a
//! guardrail's refusal names its entry, and a call whose arguments missed a rule's constraint set
//! names the set and the constraint ([`Decided::Unmet`]).

use roll_auth::scope::{Action, Args, Outcome, Rule, Scope, Target, Unmet};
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
        /// An entry `outside` a constraint set: the set's constraint the call's arguments missed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unmet: Option<Unmet>,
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
    /// A call of an upstream's tool whose arguments didn't meet the constraint sets of rules
    /// that would have decided it otherwise (docs/mcp.md, "Argument constraints"): each set's
    /// first failed constraint, by argument and constraint, never the value, and what decided
    /// instead (an `ask` rule, "ask for anything else"; none for a denial).
    Unmet {
        unmet: Vec<Unmet>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rule: Option<Box<Decided>>,
    },
    /// The operator's hook on an upstream's calls (docs/mcp.md, "Hooks"): refused the call
    /// (`denied`), failed so the call was refused (`failed`), or redacted its answer (`redacted`,
    /// with how many replacements). `phase` is `before` or `after` the call was sent. The gate
    /// had allowed the call; this row is the hook's, beside the gate's.
    Hook {
        phase: String,
        outcome: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced: Option<usize>,
    },
}

/// The constraint sets the call's arguments didn't meet, of the rules `within` one that would
/// otherwise have decided `action` more permissively than `outcome` did: what kept them from
/// deciding. Each set once. Empty for anything but a call of a tool.
pub fn unmet(scope: &Scope, target: &Target, action: Action, outcome: Outcome) -> Vec<Unmet> {
    let Target::One(r) = target else { return Vec::new() };
    let Args::Checked(met) = &r.args else { return Vec::new() };
    let tool = r.index.as_deref().map_or("", |ix| ix.split(roll_auth::scope::VALUE_SEPARATOR).next().unwrap_or(ix));
    let mut out: Vec<Unmet> = Vec::new();
    for rule in &scope.0 {
        let (Some(set), Some(effect)) = (&rule.within, rule.actions.get(&action)) else { continue };
        if Outcome::from(*effect) > outcome && !met.holds(set) && !out.iter().any(|u| u.set == *set) && rule.matches_but_for_args(target) {
            out.push(met.why(tool, set));
        }
    }
    out
}

/// What decided, with the constraint sets that kept stronger rules from deciding ([`unmet`]).
pub fn with_unmet(decided: Option<Decided>, unmet: &[Unmet]) -> Option<Decided> {
    if unmet.is_empty() {
        return decided;
    }
    Some(Decided::Unmet { unmet: unmet.to_vec(), rule: decided.map(Box::new) })
}

/// A short hash of a grant's rules (the first 12 hex digits of the SHA-256 of their JSON, as
/// they're stored), so a row names which version of them decided.
pub fn rules_hash(rules: &Scope) -> String {
    use sha2::Digest;
    let mut h = hex::encode(sha2::Sha256::digest(serde_json::to_vec(rules).unwrap_or_default()));
    h.truncate(12);
    h
}
