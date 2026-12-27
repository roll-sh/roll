//! The access checkup (docs/permissions.md, "Checkup"): which live tokens need a person's
//! attention and why, as Google's security checkup and GitHub's security overview point at what to
//! fix. Each finding names its fix; the dashboard puts it one click away.

use crate::store::{Grant, ROAMING};
use roll_auth::scope::{Action, Effect, Resources, Scope};
use serde::Serialize;

/// How long without a request makes a token unused.
pub const UNUSED_DAYS: i64 = 30;

/// Tokens each hourly scan checks for a narrower tighten proposal at most (an audit query each):
/// never-checked ones first, then the longest since checked, so every recently used token is
/// checked within ceil(N / 200) hours (`Config::checkup_batch`).
pub const SCAN_BATCH: usize = 200;

/// One thing to look at, most serious first by kind.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Finding {
    /// `suspended`, `pending`, `unapproved`, `review_due`, `everything`, `matches_nothing`, `refused_identity`,
    /// `never_expires`, `secret_client`, `unused`, `narrower`, `roams`, `over_cap` or `no_sponsor`.
    pub kind: &'static str,
    /// In words, for the person.
    pub why: String,
    /// What fixes it: `tighten`, `expire`, `revoke`, `limit_addresses`, `limit_rate`, `rotate_client` (to a key
    /// or CI's own identity), `rotate_identity` (to a CI identity that names one project or
    /// repository), `approve` (an admin's decision on a person's pending token), `resume`,
    /// `edit` (its rules), `confirm` (its sponsor's review) or `sponsor` (an admin names who answers for it).
    pub fix: &'static str,
}

/// What's known about a grant beyond its record: the networks it's been used from, and whether
/// its tighten proposal ([`crate::tighten`]) is narrower than its rules.
pub struct Seen {
    pub networks: i64,
    pub narrower: bool,
    /// For a machine client's grant: how it signs in and when it last did.
    pub machine: Option<Machine>,
    /// Its access review is due (the policy's `reviews`; docs/permissions.md, "Access reviews").
    pub review_due: bool,
    /// Past the policy's caps per person (docs/permissions.md, "Caps per person"), which hold only
    /// grants made or changed after them: nothing is refused, the checkup names it.
    pub over: Over,
}

/// How a grant is past the policy's caps per person ([`Seen::over`]).
#[derive(Default)]
pub struct Over {
    /// The policy's `max_rate_per_minute`, when it has no rate limit or a higher one.
    pub rate: Option<u32>,
    /// The policy's `max_tokens_per_person` and how many its person holds, when they hold more and
    /// it's one of those they used least lately (as many as they're over by).
    pub count: Option<(u32, i64)>,
}

/// The findings that are their own news: roll alerts them itself when they happen (`suspended`,
/// `review_due`), or they'd be news about every old token at once (`no_sponsor`, `matches_nothing`,
/// and `over_cap` when an admin sets a cap), so the hourly
/// look at the checkup (`Access::checkup_alerts`) leaves them out.
pub const NOT_NEWS: [&str; 5] = ["suspended", "review_due", "no_sponsor", "over_cap", "matches_nothing"];

/// A machine client, as the checkup sees it.
pub struct Machine {
    /// It signs in with a secret (not a key, not CI's own identity).
    pub secret: bool,
    /// Why the CI identity it trusts is refused at sign-in now (`roll_oidc::check_identity`: an
    /// issuer that became shared, CircleCI's or Bitbucket's, with a subject naming no one tenant).
    pub refused: Option<String>,
    pub last_sign_in: Option<i64>,
}

/// A grant's findings, most serious first; none for one that isn't live.
pub fn findings(g: &Grant, seen: &Seen, now: i64) -> Vec<Finding> {
    if !g.live(now) {
        return Vec::new();
    }
    let mut out = Vec::new();
    // First: it's stopped, waiting for someone to resume it.
    if let Some(s) = &g.suspended {
        let why = match s.why.as_str() {
            crate::store::SUSPENDED_REVIEW => "it's suspended: its access review was missed (its sponsor confirms it, or an admin resumes it)",
            crate::store::SUSPENDED_OFFBOARDED => "it's suspended: its sponsor was offboarded (an admin names a new sponsor, or resumes it)",
            _ => "it's suspended: it's refused until someone resumes it",
        };
        out.push(Finding { kind: "suspended", why: why.into(), fix: if s.why == crate::store::SUSPENDED_OFFBOARDED { "sponsor" } else { "resume" } });
    }
    // A person waits on it (GitHub's pending requests).
    if g.pending {
        out.push(Finding { kind: "pending", why: "it waits for an admin's approval: it doesn't work until one approves or denies it".into(), fix: "approve" });
    }
    if seen.review_due && g.suspended.is_none() {
        out.push(Finding { kind: "review_due", why: "its sponsor's access review is due: confirm it still needs what it has, or revoke it".into(), fix: "confirm" });
    }
    let day = 86_400_000;
    let strong = [Action::Admin, Action::Reveal, Action::Delete];
    let everything = |s: &Scope| {
        s.0.iter().any(|r| r.product == "*" && r.resources == Resources::All && r.environments.is_none() && strong.iter().any(|a| r.actions.get(a) == Some(&Effect::Allow)))
    };
    if everything(&g.rules) {
        out.push(Finding { kind: "everything", why: "it may delete, reveal or administer every product's resources without asking".into(), fix: "tighten" });
    }
    // What it says it's limited to isn't there: someone counts on a rule that does nothing.
    if let Some((i, why)) = crate::never_match::first(&g.rules) {
        out.push(Finding { kind: "matches_nothing", why: format!("its rule {} doesn't do what it says: {why}", i + 1), fix: "edit" });
    }
    // A CI identity the shared-issuer rule refuses now: its next sign-in fails, so say so before
    // what only might go wrong.
    if let Some(why) = seen.machine.as_ref().and_then(|m| m.refused.as_ref()) {
        out.push(Finding { kind: "refused_identity", why: format!("the CI identity it trusts is refused at sign-in: {why}; rotate it to one that names a single project or repository"), fix: "rotate_identity" });
    }
    if g.expires_at.is_none() {
        out.push(Finding { kind: "never_expires", why: "it never expires".into(), fix: "expire" });
    }
    // A machine client that keeps nothing secret in CI is the goal (GitHub nudges secrets toward
    // OIDC the same way).
    if seen.machine.as_ref().is_some_and(|m| m.secret) {
        out.push(Finding { kind: "secret_client", why: "it's a machine client that signs in with a secret: a key it signs with, or CI's own identity, keeps nothing secret in CI".into(), fix: "rotate_client" });
    }
    // A machine client's sign-ins are use too (its token may only be held, for later steps).
    let signed_in = seen.machine.as_ref().and_then(|m| m.last_sign_in);
    let last = g.last_used_at.max(signed_in).unwrap_or(g.created_at);
    if now - last > UNUSED_DAYS * day {
        let since = if g.last_used_at.is_some() { "made no request" } else { "never made a request" };
        out.push(Finding { kind: "unused", why: format!("it {since} in {} days", (now - last) / day), fix: "revoke" });
    } else if seen.narrower {
        out.push(Finding { kind: "narrower", why: format!("its requests in the last {UNUSED_DAYS} days needed less than its rules allow"), fix: "tighten" });
    }
    if seen.networks >= ROAMING && g.ip_allow.is_empty() {
        out.push(Finding { kind: "roams", why: format!("it's been used from {} networks, with no address limit", seen.networks), fix: "limit_addresses" });
    }
    // Past a cap the policy set after it was made: a rate to lower, or one of its person's least
    // used tokens to revoke.
    let rate = seen.over.rate.map(|cap| match g.rate_per_minute {
        Some(r) => format!("it may make {r} requests a minute, more than roll's policy now allows a token ({cap})"),
        None => format!("it has no rate limit, and roll's policy now limits a token to {cap} requests a minute"),
    });
    let count = seen.over.count.map(|(cap, n)| format!("its person holds {n} tokens and connections, more than roll's policy now allows ({cap}), and it's one of those they used least lately"));
    if rate.is_some() || count.is_some() {
        let fix = if count.is_some() { "revoke" } else { "limit_rate" };
        out.push(Finding { kind: "over_cap", why: rate.into_iter().chain(count).collect::<Vec<_>>().join("; "), fix });
    }
    // No person owns it and nobody answers for it (docs/permissions.md, "Sponsors").
    if g.sponsorable() && g.sponsor.is_none() {
        out.push(Finding { kind: "no_sponsor", why: "no person owns it, and it has no sponsor to answer for it".into(), fix: "sponsor" });
    }
    out
}
