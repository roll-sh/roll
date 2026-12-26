//! Leaked secrets (docs/secrets.md, "Leaked secrets don't land"): which of a project's stored
//! values appear among some text's candidate tokens, found by fingerprint, so nothing is
//! decrypted and no value leaves this module.
//!
//! A leak's response ("When a value leaks"): `secret.leaked` in the project holding the value,
//! and, where the project's `leaks.rotate` is `managed`, each leaked managed credential (or live
//! link's resource) rotated once through [`Secrets::rotate_leaked`] (the rotate path, with no
//! grace for the leaked credential), or a change request for its rotation where the environment
//! needs approvals. A
//! credential is claimed in `leak_rotations` before anything is issued, so one leak rotates it
//! once, whichever node and however often the same text is checked. A live link's resource is
//! queued there instead (`queued`), and the sweeper rotates it ([`Secrets::rotate_queued_leaks`]):
//! its product may take minutes (roll apps redeploys), and whatever found the leak (a change's
//! read, the merge queue, a land) never waits for it. A key rotates for a leak at
//! most once an hour, whatever found it, and a caller's report (`leaked: true`) rotates only what
//! the caller could rotate itself through `…/rotate` (`admin` for a live link's resource), checked
//! again, as the reporter is then, when the sweeper takes the rotation: reading a value is never
//! the power to cut it. A claimed rotation whose node stopped goes back to the queue
//! ([`Secrets::requeue_lapsed_leaks`]), and a queued one whose key's resource was rotated meanwhile
//! rotates nothing; one whose key links another resource now fails, kept on the key for health:
//! nothing rotated the leaked one.

use crate::access::{Action, Caller, Scope};
use crate::events::{Event, Kind};
use crate::{Error, Result, Secrets, envs};
use code_sql::{Conn, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS leak_rotations (
    project_id TEXT NOT NULL,
    env_id TEXT NOT NULL,
    credential TEXT NOT NULL,
    state TEXT NOT NULL,
    request_id TEXT,
    at INTEGER NOT NULL,
    PRIMARY KEY (env_id, credential)
) WITHOUT ROWID;
";

/// How many times a queued leak rotation is claimed before it's failed for good (each claim whose
/// node stopped midway goes back to the queue).
const LEAK_ATTEMPTS: i64 = 3;
/// Why a report rotated nothing it otherwise would have (the event's `reason`).
const NOT_THEIRS: &str = "the reporter may not rotate it";
/// A queued leak rotation whose key moved off the leaked credential before it ran (`outcome`).
const SUPERSEDED: &str = "already rotated (on another credential since the leak): nothing rotated";
/// A queued leak rotation whose key links another resource now: the leaked resource's credential
/// still works (`outcome`, and the key's failing rotation on health).
const RELINKED: &str = "the key links another resource now, or none: the leaked resource's credential wasn't rotated (rotate it there)";
/// A queued leak rotation whose reporter may no longer rotate it when it ran (`outcome`, and the
/// key's failing rotation on health).
const REPORTER_GONE: &str = "the reporter may no longer rotate it (admin at its folder, as …/rotate asks): rotate it yourself";
/// A claimed leak rotation whose node stopped midway every time it was claimed.
const ATTEMPTS_SPENT: &str = "its rotation was claimed 3 times and never finished (each node stopped midway): rotate it yourself";

/// How long a leak rotation that failed, or whose node stopped mid-way, waits before the same
/// leak found again claims it anew.
const RETRY_MS: i64 = 3_600_000;
/// A key rotated for a leak isn't rotated for another within this long, whoever reports it.
const CAP_MS: i64 = 3_600_000;
/// Why a leak didn't rotate a key it otherwise would have (the event's `reason`).
const CAPPED: &str = "rotated within the hour";
/// Why a leak didn't rotate a public certificate's key: its registration was renewed for a leak
/// this week, and the renewal cap holds another (the event's `reason`).
const ALREADY_ROTATED: &str = "already rotated";
/// Who rotates a leaked managed key (the project's `leaks.rotate`, an admin's choice).
pub(crate) const LEAKS: &str = "roll:leaks";

/// What a project does when one of its managed keys leaks (`leaks.rotate`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LeakRotate {
    /// Rotated at once, with no grace for the leaked credential.
    Managed,
    /// Only the event (`rotatable: true`), and a Rotate button for a person.
    Off,
}

impl LeakRotate {
    pub fn parse(s: &str) -> Option<LeakRotate> {
        match s {
            "managed" => Some(LeakRotate::Managed),
            "off" => Some(LeakRotate::Off),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LeakRotate::Managed => "managed",
            LeakRotate::Off => "off",
        }
    }
}

/// Where a leak was found: what its `secret.leaked` row says, and its once-a-day mark.
enum Whence {
    /// In a roll code repository (a change's added lines or a scan), of the project `project`.
    Code { repo: String, project: String },
    /// Reported by a caller who holds the value (`POST …/leaks` with `leaked: true`): it rotates
    /// only where the caller may rotate (`write`) itself.
    Report { by: Caller },
    /// In a push a pre-receive hook (`by`, its token) let through with break glass, into
    /// `project`'s git server: the value is in the server's history and every clone now. It
    /// rotates only where `by` may write, as a report does: the pusher is the hook's word.
    Breakglass { by: Caller, project: String, pusher: Option<String>, refs: Vec<String> },
}

/// Candidates shorter than this (in characters) are never matched: `true` and `8080` are values
/// too.
pub const MIN_LEN: usize = 8;

/// A stored secret whose value is one of the candidates. Never the value itself.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Leak {
    pub key: String,
    /// The environment's slug.
    pub environment: String,
    pub path: String,
}

/// A candidate that is a stored value, and where the value is: its project (another's, for a
/// folder shared with this one) and that project's environment.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Match {
    index: usize,
    leak: Leak,
    project: String,
    env: String,
    /// A shared managed link's credential (what one rotation replaces, for every key that shares
    /// it), or a shared live link's resource's: roll can rotate it. Never a personal value, a
    /// plain value or a dynamic link.
    credential: Option<String>,
    /// A shared value's mark, which its leak alert keeps (leak_alerts.rs): its fingerprint, or a
    /// live link's credential. None for a personal value: only its owner sees it.
    mark: Option<String>,
    /// A shared live link's field that opens its resource (a password, a URL with one in it; not a
    /// host): whoever has the resource now is told ([`crate::leak_alerts::record_resource`]). Its
    /// branch, empty for the main one's or a resource with none.
    opens: Option<String>,
}

/// The most candidates one scan takes (`POST …/leaks`, `POST …/scan`).
pub const SCAN_MAX: usize = 20_000;

/// The shortest candidate a scanner's check (`POST …/scan`) tries.
pub const SCAN_MIN_LEN: usize = 16;
/// A scanner's budget per token, across every pusher its hook names: calls a minute, and
/// candidates it tries a minute and an hour. A hook serving a whole organization's git server has
/// one token, and the pushers it names are its word, so naming more of them buys nothing past this.
pub const TOKEN_SCANS_PER_MINUTE: i64 = 600;
pub const TOKEN_SCAN_CANDIDATES_PER_MINUTE: i64 = 400_000;
pub const TOKEN_SCAN_CANDIDATES_PER_HOUR: i64 = 2_000_000;
/// One pusher's calls a minute (calls naming none share one). Its candidates are half its
/// token's, so one pusher, or one push, can't spend everyone else's; the project's, across every
/// token, are five times a token's (`Of::caps`).
pub const SCANS_PER_MINUTE: i64 = 60;
/// The most refs, and the longest pusher and ref, a hook's call names.
const PUSH_REFS_MAX: usize = 100;
const PUSHER_MAX: usize = 100;
const REF_MAX: usize = 256;
/// The most entries in a project's `breakglass` list.
const BREAKGLASS_MAX: usize = 100;
/// The most pushers roll keeps per token as named by its hook ([`learn_pusher`]), and how long
/// one it hasn't named again is kept.
const PUSHERS_MAX: i64 = 10_000;
const PUSHER_KEPT_MS: i64 = 90 * 24 * 3600 * 1000;

/// Whether a scanner's check tries `c`: `c` and each part of it that someone who knows its shape
/// wouldn't know ([`unknown_parts`]: a URL's password, the right side of `user:…`) are
/// [`strong`] on their own. A match is a candidate equal to a whole value, so this is the value's
/// own floor: `postgres://app:<guess>@db:5432/x` is never tried for a guess at a weak password,
/// however long the known text around it.
pub fn scannable(c: &str) -> bool {
    strong(c) && unknown_parts(c).into_iter().all(strong)
}

/// The parts of `c` someone who knows its shape wouldn't know: a URL's password (or its user,
/// with no password); with no user, its query's secret-named values (`key`, `token`, `sig`…; all
/// of them when none is) or else its path's last segment; the values of a `k=v;k=v` or `k=v&k=v`
/// list (its secret-named ones when there are any); the right side of `name:value` or
/// `name=value` (`user:pass@host` its password); and each word of text with spaces. Anything else
/// is itself.
fn unknown_parts(c: &str) -> Vec<&str> {
    /// The values of `pairs` whose names say they're secret, or all of them when none does.
    fn named<'a>(pairs: Vec<(&'a str, &'a str)>) -> Vec<&'a str> {
        let secret_named = |k: &str| {
            let k = k.to_ascii_lowercase();
            ["pass", "pwd", "secret", "token", "key", "sig", "auth", "cred", "code"].iter().any(|w| k.contains(w))
        };
        let secret: Vec<&str> = pairs.iter().filter(|(k, _)| secret_named(k)).map(|(_, v)| *v).collect();
        if secret.is_empty() { pairs.into_iter().map(|(_, v)| v).collect() } else { secret }
    }
    if c.contains(char::is_whitespace) {
        return c.split_whitespace().flat_map(unknown_parts).collect();
    }
    if let Some((scheme, rest)) = c.split_once("://")
        && !scheme.is_empty()
        && scheme.chars().all(|x| x.is_ascii_alphanumeric() || "+-.".contains(x))
    {
        let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            return vec![userinfo.split_once(':').map_or(userinfo, |(_, p)| p)];
        }
        let tail = tail.split('#').next().unwrap_or("");
        let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
        if !query.is_empty() {
            return named(query.split('&').map(|kv| kv.split_once('=').unwrap_or(("", kv))).collect());
        }
        return vec![path.split('/').rfind(|s| !s.is_empty()).unwrap_or(c)];
    }
    // base64's padding isn't a `name=value`.
    let bare = c.trim_end_matches('=');
    if bare.contains([';', '&']) && bare.contains('=') {
        return named(bare.split([';', '&']).filter(|f| !f.is_empty()).map(|f| f.split_once('=').unwrap_or(("", f))).collect()).into_iter().flat_map(unknown_parts).collect();
    }
    if let Some(i) = bare.find([':', '=']) {
        let name = &bare[..i];
        if !name.is_empty() && name.len() <= 64 && name.chars().all(|x| x.is_ascii_alphanumeric() || "_-.".contains(x)) {
            let value = &c[i + 1..];
            return unknown_parts(value.rsplit_once('@').map_or(value, |(v, _)| v));
        }
    }
    vec![c]
}

/// At least [`SCAN_MIN_LEN`] characters, two kinds of character, and 3 bits of entropy a
/// character (`aaaaaaaaaaaaaaaa1` and a word repeated aren't).
fn strong(c: &str) -> bool {
    let n = c.chars().count();
    if !(SCAN_MIN_LEN..=4096).contains(&n) {
        return false;
    }
    let kinds = [c.chars().any(|x| x.is_ascii_lowercase()), c.chars().any(|x| x.is_ascii_uppercase()), c.chars().any(|x| x.is_ascii_digit()), c.chars().any(|x| !x.is_ascii_alphanumeric())];
    if kinds.iter().filter(|k| **k).count() < 2 {
        return false;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    for x in c.chars() {
        *counts.entry(x).or_default() += 1;
    }
    let bits: f64 = counts
        .values()
        .map(|&k| {
            let p = k as f64 / n as f64;
            -p * p.log2()
        })
        .sum();
    bits >= 3.0
}

/// One more call by `who` in `minute`, of `n` candidates: (calls, candidates) in that minute so far.
/// The one counter `/scan` (by principal) and a backup verify (`backup.verify:<principal>`) share;
/// inside a write, as each caller's read-then-write is one.
fn bump(c: &code_sql::Conn<'_>, who: &str, minute: i64, n: i64) -> Result<(i64, i64)> {
    Ok(c.query_row(
        "INSERT INTO scan_counts (principal, minute, calls, candidates) VALUES (?, ?, 1, ?) ON CONFLICT (principal, minute) DO UPDATE SET calls = scan_counts.calls + 1, candidates = scan_counts.candidates + excluded.candidates RETURNING calls, candidates",
        params![who, minute, n],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

/// Whose budget a scan would overspend ([`spend`]): its pusher's share, its token's (across every
/// pusher its hook names), or the project's (across every token).
#[derive(Clone, Copy)]
enum Of {
    Pusher,
    Token,
    Project,
}

/// Which of a budget's limits: calls a minute, candidates tried a minute, or an hour.
#[derive(Clone, Copy)]
enum Limit {
    Calls,
    Minute,
    Hour,
}

/// What a token's scanner may try (`Secrets::set_scan_candidates`; the constants above unless a
/// test lowers them): candidates a minute and an hour. A pusher gets half, the project five times.
#[derive(Clone, Copy)]
pub(crate) struct Candidates {
    pub minute: i64,
    pub hour: i64,
}

impl Of {
    /// Calls a minute (none for the project), candidates a minute, candidates an hour.
    fn caps(self, t: Candidates) -> (Option<i64>, i64, i64) {
        match self {
            Of::Pusher => (Some(SCANS_PER_MINUTE), t.minute / 2, t.hour / 2),
            Of::Token => (Some(TOKEN_SCANS_PER_MINUTE), t.minute, t.hour),
            Of::Project => (None, t.minute * 5, t.hour * 5),
        }
    }

    /// `at most …`, for the 429 and the audit row.
    fn said(self, t: Candidates, limit: Limit, principal: &str, pusher: Option<&str>) -> String {
        let (calls, minute, hour) = self.caps(t);
        let whose = match (self, pusher) {
            (Of::Pusher, Some(p)) => format!("{principal}'s budget for pusher {p}"),
            (Of::Pusher, None) => format!("{principal}'s budget for pushes naming no pusher"),
            (Of::Token, _) => format!("{principal}'s budget, across every pusher its hook names"),
            (Of::Project, _) => "the project's budget, across every token".to_string(),
        };
        match limit {
            Limit::Calls => format!("{} scans a minute ({whose})", calls.unwrap_or_default()),
            Limit::Minute => format!("{minute} candidates tried a minute ({whose})"),
            Limit::Hour => format!("{hour} candidates tried an hour ({whose})"),
        }
    }
}

/// `scan_counts`' key for a pusher's share of its token's budget (the token's own key when the
/// hook names no pusher).
fn budget_key(principal: &str, pusher: Option<&str>) -> String {
    match pusher {
        // A pusher has no control characters (`Push::check`).
        Some(p) => format!("{principal}\u{1f}{p}"),
        None => principal.to_string(),
    }
}

/// `scan_counts`' key for a token's whole budget: a pusher is never empty (`Push::check`).
fn token_key(principal: &str) -> String {
    format!("{principal}\u{1f}")
}

/// A scan of `n` tried candidates by `principal`'s hook in `project`, naming `pusher`, counted only
/// when it fits every budget, in one write: the budget it would overspend and when that has room
/// again (ms) otherwise, so a refused push spends nothing and its retry isn't refused longer. With
/// `learn`, a pusher it names is kept as one this token's hook names ([`learn_pusher`]).
#[allow(clippy::too_many_arguments)]
fn spend(c: &Conn<'_>, t: Candidates, project: &str, principal: &str, pusher: Option<&str>, learn: bool, now: i64, n: i64) -> Result<Option<(Of, Limit, i64)>> {
    let minute = now / 60_000;
    let next = (minute + 1) * 60_000;
    let (share, whole) = (budget_key(principal, pusher), token_key(principal));
    for of in [Of::Pusher, Of::Token, Of::Project] {
        // (minute, calls, candidates), oldest first.
        let rows: Vec<(i64, i64, i64)> = match of {
            Of::Pusher | Of::Token => c.query(
                "SELECT minute, calls, candidates FROM scan_counts WHERE principal = ? AND minute > ? ORDER BY minute",
                params![if matches!(of, Of::Pusher) { &share } else { &whole }, minute - 60],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?,
            Of::Project => c.query("SELECT minute, 0, candidates FROM scan_project_counts WHERE project_id = ? AND minute > ? ORDER BY minute", params![project, minute - 60], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?,
        };
        let (calls_cap, minute_cap, hour_cap) = of.caps(t);
        let (calls, tried) = rows.iter().find(|r| r.0 == minute).map_or((0, 0), |r| (r.1, r.2));
        let hour: Vec<(i64, i64)> = rows.iter().map(|r| (r.0, r.2)).collect();
        let over = if calls_cap.is_some_and(|cap| calls >= cap) {
            Some((Limit::Calls, next))
        } else if tried + n > minute_cap {
            Some((Limit::Minute, next))
        } else {
            room(&hour, n, hour_cap).map(|at| (Limit::Hour, at))
        };
        if let Some((limit, at)) = over {
            return Ok(Some((of, limit, at)));
        }
    }
    bump(c, &share, minute, n)?;
    bump(c, &whole, minute, n)?;
    c.execute(
        "INSERT INTO scan_project_counts (project_id, minute, candidates) VALUES (?, ?, ?) ON CONFLICT (project_id, minute) DO UPDATE SET candidates = scan_project_counts.candidates + excluded.candidates",
        params![project, minute, n],
    )?;
    if learn && let Some(p) = pusher {
        learn_pusher(c, project, principal, p, now)?;
    }
    Ok(None)
}

/// Keep `pusher` as one `principal`'s hook named in an ordinary scan of `project` (inside the
/// scan's write): who named whom, nothing about the token. Whether its word binds a bare login is
/// asked of the token as it is now ([`Secrets::set_breakglass`], `allows_breakglass`): its rules
/// can change after it scans. At most [`PUSHERS_MAX`] a token: more are counted, not kept.
fn learn_pusher(c: &Conn<'_>, project: &str, principal: &str, pusher: &str, now: i64) -> Result<()> {
    if c.execute("UPDATE scan_pushers SET last_ms = ? WHERE project_id = ? AND principal = ? AND pusher = ?", params![now, project, principal, pusher])? > 0 {
        return Ok(());
    }
    let kept: i64 = c.query_row("SELECT COUNT(*) FROM scan_pushers WHERE project_id = ? AND principal = ?", params![project, principal], |r| r.get(0))?;
    if kept < PUSHERS_MAX {
        c.execute("INSERT INTO scan_pushers (project_id, principal, pusher, last_ms) VALUES (?, ?, ?, ?) ON CONFLICT (project_id, principal, pusher) DO NOTHING", params![project, principal, pusher, now])?;
    }
    Ok(())
}

/// When an hour of counts (per minute, oldest first) has room for `n` more under `cap` (ms, as
/// its oldest minutes leave the hour); `None`: it has now.
fn room(by_minute: &[(i64, i64)], n: i64, cap: i64) -> Option<i64> {
    let mut total: i64 = by_minute.iter().map(|r| r.1).sum();
    if total + n <= cap {
        return None;
    }
    for &(m, k) in by_minute {
        total -= k;
        if total + n <= cap {
            return Some((m + 60) * 60_000);
        }
    }
    Some((by_minute.last().map_or(0, |r| r.0) + 60) * 60_000)
}

/// `in 40 s`, `in 12 min`: how long until `at` (ms).
fn wait(at: i64, now: i64) -> String {
    let secs = ((at - now).max(0) + 999) / 1000;
    if secs >= 120 { format!("in {} min", (secs + 59) / 60) } else { format!("in {secs} s") }
}

/// A scanner's calls, per budget key and minute, for an hour (`POST …/scan`'s budgets), and a
/// backup verify's (`backup.verify:<principal>`); and the pushers each token's hook names
/// ([`learn_pusher`]).
pub(crate) const SCAN_COUNTS_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS scan_counts (
    principal TEXT NOT NULL,
    minute INTEGER NOT NULL,
    calls INTEGER NOT NULL,
    candidates INTEGER NOT NULL,
    PRIMARY KEY (principal, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scan_project_counts (
    project_id TEXT NOT NULL,
    minute INTEGER NOT NULL,
    candidates INTEGER NOT NULL,
    PRIMARY KEY (project_id, minute)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS scan_pushers (
    project_id TEXT NOT NULL,
    principal TEXT NOT NULL,
    pusher TEXT NOT NULL,
    last_ms INTEGER NOT NULL,
    PRIMARY KEY (project_id, principal, pusher)
) WITHOUT ROWID;
";

/// A scanner of one project and nothing else: roll code's GitHub App for a push to a repo on the
/// project's canvas ([`Secrets::scan_pushed`]).
#[derive(Debug)]
struct ScanOnly(String);

impl crate::access::Grants for ScanOnly {
    fn allows(&self, action: Action, at: &Scope<'_>) -> bool {
        action == Action::Scan && at.project == self.0
    }
    fn project(&self) -> Option<&str> {
        Some(&self.0)
    }
    fn projects(&self) -> Option<std::collections::BTreeSet<String>> {
        Some([self.0.clone()].into())
    }
    fn sees(&self, project: &str) -> bool {
        project == self.0
    }
    fn limits_keys(&self) -> bool {
        false
    }
}

/// What a pre-receive hook says about the push it checks (`POST …/scan`): who pushed (as the git
/// server tells the hook: `GITHUB_USER_LOGIN`, `GL_USERNAME`…) and to which refs. Text for the
/// audit log, always as the hook's word; the pusher counts for nothing but its share of the
/// token's scan budget and the project's `breakglass` list, where a login is bound to the token
/// whose hook names it.
#[derive(Clone, Debug, Default)]
pub struct Push {
    /// The push goes through anyway (`git push -o breakglass`), if the project allows it.
    pub breakglass: bool,
    pub pusher: Option<String>,
    pub refs: Vec<String>,
}

impl Push {
    fn check(&self) -> Result<()> {
        let plain = |s: &str, max: usize| !s.is_empty() && s.chars().count() <= max && !s.chars().any(char::is_control);
        if self.pusher.as_deref().is_some_and(|p| !plain(p, PUSHER_MAX)) {
            return Err(Error::BadRequest(format!("pusher is 1 to {PUSHER_MAX} printable characters")));
        }
        if self.refs.len() > PUSH_REFS_MAX || self.refs.iter().any(|r| !plain(r, REF_MAX)) {
            return Err(Error::BadRequest(format!("at most {PUSH_REFS_MAX} refs, each 1 to {REF_MAX} printable characters")));
        }
        Ok(())
    }

    /// ` by alice (as token:… says) to refs/heads/main, refs/heads/x`, for a summary: the pusher
    /// is what `hook` (the caller) says.
    fn said(&self, hook: &str) -> String {
        let by = self.pusher.as_deref().map(|p| format!(" by {p} (as {hook} says)")).unwrap_or_default();
        let to = if self.refs.is_empty() { String::new() } else { format!(" to {}", self.refs.join(", ")) };
        format!("{by}{to}")
    }
}

/// A scanner's answer (`POST …/scan`): which candidate, and the environment of the value it is;
/// the key and folder only where the caller may also `read` (a scan-only token names no key).
#[derive(Clone, Debug, Serialize)]
pub struct ScanFound {
    pub index: usize,
    pub environment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// A candidate of a scan that is a stored value: its index, and where the value is.
#[derive(Clone, Debug, Serialize)]
pub struct Found {
    pub index: usize,
    #[serde(flatten)]
    pub leak: Leak,
    /// A report's (`leaked: true`) key that `leaks.rotate = managed` would rotate but the reporter
    /// may not: why (`…/rotate`'s right there), so it's left to someone who may.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_rotated: Option<String>,
}

impl Secrets {
    /// A caller's scan of text of its own (`roll secrets scan`, a pre-commit hook): which of
    /// `candidates` are values of this project's it may reveal. Only those: anything else would
    /// make the scan an oracle for guessing values it can't read.
    pub fn scan(&self, project: &str, candidates: &[String], caller: &Caller) -> Result<Vec<Found>> {
        self.scan_as(project, candidates, caller, false, false)
    }

    /// [`Secrets::scan`], from a credential guard (roll MCP's, checking what a tool call would write:
    /// `X-Roll-Guard: 1`): the same match, audited as `secrets.guard` so those rows can be told apart.
    /// With `leaked`, the text was published (a paste, a public repo, a scanner's report): what it
    /// matched is a leak, answered as one found in code is ("When a value leaks"), except that it
    /// rotates a key only where the caller itself may write it.
    pub fn scan_as(&self, project: &str, candidates: &[String], caller: &Caller, guard: bool, leaked: bool) -> Result<Vec<Found>> {
        caller.need(Action::Read, &Scope::project(project))?;
        if candidates.len() > SCAN_MAX {
            return Err(Error::BadRequest(format!("at most {SCAN_MAX} candidates a scan")));
        }
        if guard && leaked {
            return Err(Error::BadRequest("a guard's check is of text not written yet: it reports no leak".into()));
        }
        self.project(project)?;
        if leaked {
            self.revoke_rolls(candidates, &format!("text {} reported published (roll secrets project {project})", caller.principal));
        }
        // Shared values and the caller's own personal ones: never someone else's personal value,
        // which no other caller ever sees.
        let matched: Vec<Match> = self
            .matches(project, candidates, Some(caller.owner().unwrap_or_default()), caller.runtime)?
            .into_iter()
            .filter(|m| !m.leak.environment.contains('/') && caller.allows(Action::Reveal, &Scope::at(project, &m.leak.environment, &m.leak.path)))
            .collect();
        let mut found: Vec<Found> = matched.iter().map(|m| Found { index: m.index, leak: m.leak.clone(), not_rotated: None }).collect();
        let action = if guard { "secrets.guard" } else { "secrets.scan" };
        let summary = format!("scanned {} {}: {} matched", candidates.len(), if candidates.len() == 1 { "candidate" } else { "candidates" }, found.len());
        if found.is_empty() {
            self.audit_now(project, caller, action, None, None, &[], &summary);
            return Ok(found);
        }
        // A row per folder it matched in, each the feed's `scan.finding`: a reader of the feed
        // sees only the environments it may read.
        let mut at: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
        for f in &found {
            at.entry((f.leak.environment.as_str(), f.leak.path.as_str())).or_default().insert(f.leak.key.clone());
        }
        for ((env, path), keys) in at {
            let keys: Vec<String> = keys.into_iter().collect();
            let event = Event::new(Kind::ScanFinding, json!({ "candidates": candidates.len(), "matched": found.len(), "guard": guard }));
            self.audit_now_event(project, caller, action, Some(env), Some(path), &keys, &summary, Some(event));
        }
        if leaked {
            // What the reporter may not rotate is reported all the same, and the answer says why.
            let (_, refused) = self.respond(&matched, &Whence::Report { by: caller.clone() });
            for f in &mut found {
                f.not_rotated = refused.get(&(project.to_string(), f.leak.environment.clone(), f.leak.path.clone(), f.leak.key.clone())).cloned();
            }
        }
        Ok(found)
    }

    /// A scanner's check (`POST …/scan`, the `scan` right: a pre-receive hook): which whole
    /// `candidates` are values of this project, in the environments and folders the caller may
    /// `scan`, without `read` or `reveal`. Only [`scannable`] candidates are tried, so it can't
    /// confirm a guess at a short or simple value, nor at a weak password inside text a guesser
    /// knows; sensitive values and personal ones never match; a budget per token across every
    /// pusher its hook names, each pusher's share of it, and the project's ([`spend`]: 429 naming
    /// the budget and when it has room). A match names its key and folder only where the caller may
    /// `read`. Every call is audited (`secrets.scan`, with the pusher and refs the hook names and
    /// the keys found), never a candidate. A `breakglass` push goes through anyway, audited as
    /// `secrets.scan.breakglass`, and only when the project's `breakglass` list allows the hook's
    /// token, or the pusher through it ([`Secrets::breakglass`]): 403 otherwise. What it lets through is a
    /// leak ([`Secrets::respond`]: `secret.leaked`, and `leaks.rotate`).
    pub fn scan_only(&self, project: &str, candidates: &[String], caller: &Caller, push: &Push) -> Result<Vec<ScanFound>> {
        let found = self.scanned(project, candidates, caller, push)?;
        // What break glass lets through is in the server's history now: a leak, answered as one.
        if push.breakglass {
            self.revoke_rolls(candidates, &format!("a push let through with break glass{} (roll secrets project {project})", push.said(&caller.principal)));
            self.respond(&found, &Whence::Breakglass { by: caller.clone(), project: project.to_string(), pusher: push.pusher.clone(), refs: push.refs.clone() });
        }
        Ok(found
            .into_iter()
            .map(|m| {
                let named = caller.allows(Action::Read, &Scope::at(project, &m.leak.environment, &m.leak.path));
                ScanFound { index: m.index, key: named.then(|| m.leak.key.clone()), path: named.then(|| m.leak.path.clone()), environment: m.leak.environment }
            })
            .collect())
    }

    /// A push to GitHub repository `repo` (roll code's repo `owner/name`, on `project`'s canvas,
    /// which roll secrets trusts for it), checked by roll code's GitHub App (docs/secrets.md, "On
    /// GitHub.com: roll code's GitHub App"): the App's installation is a scanner of `project`
    /// (`principal`, `github:<installation>:<repo>`), with the `scan` right and nothing else, so
    /// it's [`Secrets::scan_only`]'s check (whole candidates, its floor, its limits, its audit),
    /// never a sensitive or a personal value. What it finds already left: a leak in code, as a
    /// change's is ([`Secrets::leaks_in_code`]), with its `secret.leaked` and `leaks.rotate`. Each
    /// match names its key, as a `secret_leak` blocker does: the pusher holds the value.
    pub fn scan_pushed(&self, project: &str, repo: &str, principal: &str, candidates: &[String], push: &Push) -> Result<Vec<(usize, Leak, bool)>> {
        let caller = Caller::acting(principal.to_string(), std::sync::Arc::new(ScanOnly(project.to_string())));
        let found = self.scanned(project, candidates, &caller, push);
        // The push is on GitHub already, whatever the scan's budget says.
        if push.check().is_ok() {
            self.revoke_rolls(&candidates[..candidates.len().min(SCAN_MAX)], &format!("GitHub repository {repo}{}", push.said(principal)));
        }
        let found = found?;
        let (settings, _) = self.respond(&found, &Whence::Code { repo: repo.to_string(), project: project.to_string() });
        Ok(found
            .into_iter()
            .map(|m| {
                let offer = m.credential.is_some() && settings.get(&m.project) == Some(&LeakRotate::Off);
                (m.index, m.leak, offer)
            })
            .collect())
    }

    /// roll's own tokens in `text`, which has left (a report, break glass, a push to GitHub):
    /// revoked as leaks by roll-access ([`crate::Workloads::revoke_leaked`]), outside any write.
    fn revoke_rolls(&self, text: &[String], found_at: &str) {
        if let Some(w) = &self.workloads {
            let n = w.revoke_leaked(text, found_at);
            if n > 0 {
                tracing::warn!(revoked = n, "roll tokens in leaked text were revoked");
            }
        }
    }

    /// [`Secrets::scan_only`]'s check, audited: the candidates that are values the caller may
    /// `scan`, with where they are.
    fn scanned(&self, project: &str, candidates: &[String], caller: &Caller, push: &Push) -> Result<Vec<Match>> {
        caller.need(Action::Scan, &Scope::project(project))?;
        if candidates.len() > SCAN_MAX {
            return Err(Error::BadRequest(format!("at most {SCAN_MAX} candidates a scan")));
        }
        push.check()?;
        self.project(project)?;
        let action = if push.breakglass { "secrets.scan.breakglass" } else { "secrets.scan" };
        let said = push.said(&caller.principal);
        // Only what's worth a scanner's question: a short or simple candidate, or one whose
        // unknown part is, is never tried.
        let tried: Vec<String> = candidates.iter().map(|c| if scannable(c) { c.clone() } else { String::new() }).collect();
        let n = tried.iter().filter(|c| !c.is_empty()).count() as i64;
        if caller.principal != "operator" {
            let now = self.db.now_ms()?;
            // Break glass teaches roll no pusher: only an ordinary scan's pusher binds a login.
            let t = self.scan_candidates();
            if let Some((of, limit, at)) = self.db.write(|c| spend(c, t, project, &caller.principal, push.pusher.as_deref(), !push.breakglass, now, n))? {
                let limit = of.said(t, limit, &caller.principal, push.pusher.as_deref());
                self.audit_now(project, caller, action, None, None, &[], &format!("refused a scan of {} candidates ({n} tried){said}: over {limit}", candidates.len()));
                return Err(Error::TooMany(format!("scan budget spent: at most {limit}, and this call would try {n} more; it has room again {}", wait(at, now))));
            }
        }
        if push.breakglass
            && let Err(e) = self.floors()?.breakglass()
        {
            self.audit_now(project, caller, action, None, None, &[], &format!("refused break glass{said}: roll secrets' policy allows none"));
            return Err(e);
        }
        if push.breakglass && !self.allows_breakglass(project, caller, push)? {
            self.audit_now(project, caller, action, None, None, &[], &format!("refused break glass{said}: the project's breakglass list doesn't name this token, or this pusher through it"));
            return Err(Error::Forbidden(format!("break glass isn't allowed{said} in this project: an admin names who may with `roll secrets breakglass` (a login through one hook's token: alice@token:<id>)")));
        }
        let found: Vec<Match> = self
            .matches(project, &tried, Some(caller.owner().unwrap_or_default()), false)?
            .into_iter()
            .filter(|m| !m.leak.environment.contains('/') && caller.allows(Action::Scan, &Scope::at(project, &m.leak.environment, &m.leak.path)))
            .collect();
        let summary = format!("scanned {} candidates ({n} tried){said}: {} matched{}", candidates.len(), found.len(), if push.breakglass { ", let through with breakglass" } else { "" });
        if found.is_empty() {
            self.audit_now(project, caller, action, None, None, &[], &summary);
        }
        let mut at: BTreeMap<(&str, &str), BTreeSet<String>> = BTreeMap::new();
        for f in &found {
            at.entry((f.leak.environment.as_str(), f.leak.path.as_str())).or_default().insert(f.leak.key.clone());
        }
        for ((env, path), keys) in at {
            let keys: Vec<String> = keys.into_iter().collect();
            let event = Event::new(Kind::ScanFinding, json!({ "candidates": candidates.len(), "matched": found.len(), "guard": false, "breakglass": push.breakglass, "pusher": push.pusher }));
            self.audit_now_event(project, caller, action, Some(env), Some(path), &keys, &summary, Some(event));
        }
        Ok(found)
    }

    /// Who may push past `project`'s pre-receive hooks (`git push -o breakglass`): a pusher's
    /// login bound to the hook's token that names it (`alice@token:<id>`), `token:<id>` for every
    /// push through one hook's token, `*` for anyone. A bare login is from a list set before
    /// logins were bound ([`Entry::Unbound`]). Empty (the default): no one.
    pub fn breakglass(&self, project: &str) -> Result<Vec<String>> {
        let v: Option<String> = self.db.read(|c| c.query_row("SELECT breakglass FROM projects WHERE project_id = ?", [project], |r| r.get::<_, Option<String>>(0)).optional())?.flatten();
        Ok(v.map(|v| crate::from_json(&v)).unwrap_or_default())
    }

    /// Whether `project`'s `breakglass` list lets `push`, through `caller`'s hook, past it.
    fn allows_breakglass(&self, project: &str, caller: &Caller, push: &Push) -> Result<bool> {
        let list = self.breakglass(project)?;
        let pusher = push.pusher.as_deref();
        let mut unbound = false;
        for e in list.iter().filter_map(|w| Entry::parse(w)) {
            match e {
                Entry::Anyone => return Ok(true),
                Entry::Token(t) | Entry::Pusher { token: t, .. } if t != caller.principal => {}
                Entry::Token(_) => return Ok(true),
                Entry::Pusher { login, .. } if Some(login) == pusher => return Ok(true),
                Entry::Unbound(login) if Some(login) == pusher => unbound = true,
                Entry::Pusher { .. } | Entry::Unbound(_) => {}
            }
        }
        // An unbound login: only through a scan-only token (a hook's, as its grant is now, not as it
        // was when it scanned) that named it in an ordinary scan before, as `set_breakglass` would
        // bind it. A token that may do more vouches for no one.
        Ok(unbound && caller.grants.hook().is_some() && self.db.read(|c| c.query_row("SELECT 1 FROM scan_pushers WHERE project_id = ? AND principal = ? AND pusher = ?", params![project, caller.principal, pusher], |r| r.get::<_, i64>(0)).optional())?.is_some())
    }

    /// Set [`Secrets::breakglass`] (an admin's; audited as `scan.breakglass`). A login is bound
    /// to a hook's token: `alice@token:<id>` only once that token's hook has named a pusher, and a
    /// bare `alice` becomes `alice@token:<id>` for the one scan-only token (a hook's) that has named
    /// alice: 400 when none has, or when several have (name one). A token that may do more than
    /// scan (a person's, an admin's) could name anyone, so its word binds no bare login. Whether a
    /// token is a hook's is asked of roll-access now, once per token (its rules and name can change
    /// after it scans). Setting an old list again binds it. What's stored comes back, with the
    /// hooks' names by token.
    /// A token's scanner budget in candidates a minute and an hour (a test's lower caps; the
    /// constants are the defaults). A pusher gets half, the project five times.
    pub fn set_scan_candidates(&self, minute: i64, hour: i64) {
        *self.scan_candidates.lock().unwrap_or_else(|e| e.into_inner()) = Candidates { minute, hour };
    }

    fn scan_candidates(&self) -> Candidates {
        *self.scan_candidates.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_breakglass(&self, project: &str, who: Vec<String>, caller: &Caller) -> Result<(Vec<String>, BTreeMap<String, String>)> {
        caller.need(Action::Admin, &Scope::project(project))?;
        // Who may push past the hook, for as long as the list stands: a standing admin's call. An
        // empty list only takes that away, as a cut-off does: any admin of the project's.
        if !who.is_empty() {
            self.decides_for_others(caller, &Scope::project(project), &format!("/dashboard/projects/{project}/secrets"), "changing who may push past the leak hook (breakglass)")?;
        }
        if !breakglass_ok(&who) {
            return Err(Error::BadRequest(format!("breakglass is at most {BREAKGLASS_MAX} of: a pusher's login through one hook's token (alice@token:<id>, or alice for each token whose hook named alice), token:<id>, or *")));
        }
        self.project(project)?;
        // Every token the list could bind, and its name if it's a hook's now: asked before the
        // write (a write closure only touches the database), one lookup per token.
        let mut tokens: std::collections::BTreeSet<String> = who.iter().filter_map(|w| match Entry::parse(w) {
            Some(Entry::Token(t) | Entry::Pusher { token: t, .. }) => Some(t.to_string()),
            _ => None,
        }).collect();
        for login in who.iter().filter_map(|w| match Entry::parse(w) {
            Some(Entry::Unbound(login)) => Some(login),
            _ => None,
        }) {
            tokens.extend(self.db.read(|c| c.query::<String>("SELECT principal FROM scan_pushers WHERE project_id = ? AND pusher = ? AND principal LIKE 'token:%'", params![project, login], |r| r.get(0)))?);
        }
        let mut hook_now: BTreeMap<String, String> = BTreeMap::new();
        for t in tokens {
            if let Some(name) = self.hook_now(&t)? {
                hook_now.insert(t, name);
            }
        }
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            if !who.is_empty() {
                crate::guardrails::read(c)?.breakglass()?;
            }
            let mut bound: Vec<String> = vec![];
            for w in &who {
                match Entry::parse(w) {
                    Some(Entry::Anyone | Entry::Token(_)) => bound.push(w.clone()),
                    Some(Entry::Pusher { token, .. }) => {
                        let named = c.query_row("SELECT 1 FROM scan_pushers WHERE project_id = ? AND principal = ? LIMIT 1", params![project, token], |r| r.get::<_, i64>(0)).optional()?;
                        if named.is_none() {
                            return Err(Error::BadRequest(format!("{token}'s hook has named no pusher in this project yet, so {w} would let no one through: push once through that hook, then name it")));
                        }
                        bound.push(w.clone());
                    }
                    Some(Entry::Unbound(login)) => {
                        // A token that named them since the lookup above vouches for no one yet.
                        let named: Vec<String> = c.query("SELECT principal FROM scan_pushers WHERE project_id = ? AND pusher = ? AND principal LIKE 'token:%' ORDER BY principal", params![project, login], |r| r.get(0))?;
                        let hooks: Vec<(String, String)> = named.iter().filter_map(|t| Some((t.clone(), hook_now.get(t)?.clone()))).collect();
                        match hooks.as_slice() {
                            [(t, _)] => bound.push(format!("{login}@{t}")),
                            [] if named.is_empty() => return Err(Error::BadRequest(format!("no hook's token has named pusher {login} in this project yet: a login is bound to the token whose hook names it ({login}@token:<id>), so push once as {login} through that hook first"))),
                            [] => return Err(Error::BadRequest(format!("only tokens that may do more than scan have named pusher {login}, and they could name anyone: push once as {login} through the hook (its token may only scan), or name its token ({login}@token:<id>)"))),
                            many => {
                                let which: Vec<String> = many.iter().map(|(t, h)| format!("{login}@{t} ({h})")).collect();
                                return Err(Error::BadRequest(format!("{} hooks' tokens have named pusher {login}: name the one whose hook vouches for them, one of {}", many.len(), which.join(", "))));
                            }
                        }
                    }
                    None => return Err(Error::BadRequest(format!("not a breakglass entry: {w}"))),
                }
            }
            bound.sort();
            bound.dedup();
            if bound.len() > BREAKGLASS_MAX {
                return Err(Error::BadRequest(format!("breakglass is at most {BREAKGLASS_MAX} entries, and {} binds to {}", who.join(" "), bound.len())));
            }
            c.execute("UPDATE projects SET breakglass = ? WHERE project_id = ?", params![(!bound.is_empty()).then(|| json!(bound).to_string()), project])?;
            let summary = if bound.is_empty() { "no one may push past a pre-receive hook".to_string() } else { format!("may push past a pre-receive hook: {}", bound.join(", ")) };
            crate::audit::record(c, self.keys()?, project, caller, "scan.breakglass", None, None, &[], &summary, now)?;
            // Each bound hook token's name as roll-access has it now, so an extra one stands out.
            let hooks: BTreeMap<String, String> = bound
                .iter()
                .filter_map(|w| match Entry::parse(w) {
                    Some(Entry::Token(t) | Entry::Pusher { token: t, .. }) => Some((t.to_string(), hook_now.get(t)?.clone())),
                    _ => None,
                })
                .collect();
            Ok((bound, hooks))
        })
    }

    /// `principal`'s name if it's a hook's token now (every rule `scan`, as
    /// [`crate::access::Grants::hook`] has it): its grant looked up in roll-access, never cached.
    /// Gone, revoked, or no roll-access here: not a hook.
    fn hook_now(&self, principal: &str) -> Result<Option<String>> {
        let Some(id) = principal.strip_prefix("token:") else { return Ok(None) };
        let Some(g) = self.grant_now(id)? else { return Ok(None) };
        Ok(self.grant_grants(&g)?.hook().map(String::from))
    }

    /// One more call by `who` this minute, outside a scan (a backup verify counts as
    /// `backup.verify:<principal>`): (calls, candidates) so far this minute, in `scan_counts` as
    /// [`bump`] keeps it for `/scan`.
    pub(crate) fn count_calls(&self, who: &str, n: i64) -> Result<(i64, i64)> {
        let minute = self.db.now_ms()? / 60_000;
        self.db.write(|c| bump(c, who, minute, n))
    }

    /// Minutes of scan counts that have passed (the sweeper): the last hour's are kept. And pushers
    /// a token's hook hasn't named for [`PUSHER_KEPT_MS`].
    pub(crate) fn forget_scan_counts(&self) -> Result<()> {
        let minute = self.db.now_ms()? / 60_000;
        self.db.write(|c| {
            c.execute("DELETE FROM scan_counts WHERE minute <= ?", [minute - 60])?;
            c.execute("DELETE FROM scan_project_counts WHERE minute <= ?", [minute - 60])?;
            c.execute("DELETE FROM scan_pushers WHERE last_ms < ?", [minute * 60_000 - PUSHER_KEPT_MS])
        })?;
        Ok(())
    }

    /// The secrets of `project`, in any environment, whose value equals one of `candidates`.
    /// Rows that hold a value count (plain values and managed links), and live links by the
    /// fingerprint a digest last read from their product; dynamic links store nothing to match. A
    /// project that never had secrets has none to leak (and isn't set up by asking).
    pub fn leaks(&self, project: &str, candidates: &[String]) -> Result<Vec<Leak>> {
        let found: BTreeSet<Leak> = self.leak_matches(project, candidates)?.into_iter().map(|(_, l)| l).collect();
        Ok(found.into_iter().collect())
    }

    /// [`leaks`](Self::leaks) with which candidate (its index) each one was: a scan says where.
    /// Personal values count too: one pushed into code leaked as much as a shared one.
    pub fn leak_matches(&self, project: &str, candidates: &[String]) -> Result<Vec<(usize, Leak)>> {
        // roll code's scans: a sensitive value pushed into code leaked like any other.
        Ok(self.matches(project, candidates, None, true)?.into_iter().map(|m| (m.index, m.leak)).collect())
    }

    /// [`leak_matches`](Self::leak_matches) for roll code's checks of `repo` (a change, or a scan
    /// of the repo), answered as a leak ([`Secrets::respond`]): a `secrets.leaked` row (the
    /// feed's `secret.leaked`) per folder in the project that holds the value, once a day for the
    /// same keys and repo (the same change is checked again whenever it's read anew), and with
    /// `leaks.rotate = managed` its managed keys rotated. Each match says whether a person may
    /// rotate it from the leak's notice: a managed key of a project that doesn't rotate on its own.
    pub fn leaks_in_code(&self, project: &str, candidates: &[String], repo: &str) -> Result<Vec<(usize, Leak, bool)>> {
        let found = self.matches(project, candidates, None, true)?;
        let (settings, _) = self.respond(&found, &Whence::Code { repo: repo.to_string(), project: project.to_string() });
        Ok(found
            .into_iter()
            .map(|m| {
                let offer = m.credential.is_some() && settings.get(&m.project) == Some(&LeakRotate::Off);
                (m.index, m.leak, offer)
            })
            .collect())
    }

    /// What `project` does when a managed key leaks.
    pub fn leak_rotate(&self, project: &str) -> Result<LeakRotate> {
        let v: Option<String> = self.db.read(|c| c.query_row("SELECT leak_rotate FROM projects WHERE project_id = ?", [project], |r| r.get::<_, Option<String>>(0)).optional())?.flatten();
        Ok(v.as_deref().and_then(LeakRotate::parse).unwrap_or(LeakRotate::Off))
    }

    /// Set `leaks.rotate` (an admin's; audited as `leaks.rotate`).
    pub fn set_leak_rotate(&self, project: &str, rotate: LeakRotate, caller: &Caller) -> Result<LeakRotate> {
        caller.need(Action::Admin, &Scope::project(project))?;
        self.project(project)?;
        let now = self.db.now_ms()?;
        self.db.write(|c| {
            crate::guardrails::read(c)?.leaks(rotate)?;
            c.execute("UPDATE projects SET leak_rotate = ? WHERE project_id = ?", params![rotate.as_str(), project])?;
            let summary = match rotate {
                LeakRotate::Managed => "leaked managed keys rotate at once, with no grace for the leaked credential",
                LeakRotate::Off => "leaked managed keys are reported, not rotated",
            };
            crate::audit::record(c, self.keys()?, project, caller, "leaks.rotate", None, None, &[], summary, now)
        })?;
        Ok(rotate)
    }

    /// A leak's response, best effort (the check that found it answers either way): per folder
    /// of the project holding the values, its `secret.leaked` row (once a day for the same keys
    /// and place) saying whether roll can rotate them, and, under `leaks.rotate = managed`, each
    /// leaked credential claimed in the same write, then rotated outside it, or, where the
    /// environment or folder needs approvals, a change request for its rotation opened instead.
    /// A caller's report claims only what it may rotate itself through `…/rotate` (`write` there, and
    /// `admin` for a live link's resource), and keeps who reported it for the sweeper to ask again;
    /// the rest is refused, each with why (the second map, by project, environment, folder and
    /// key). No key whose credential
    /// rotated for a leak within the hour is claimed again, nor a public certificate's key whose
    /// renewal the cap holds (`already rotated`: nothing revoked; the event says so instead).
    /// The holding projects' settings, as read.
    fn respond(&self, found: &[Match], whence: &Whence) -> (HashMap<String, LeakRotate>, Refused) {
        let mut settings: HashMap<String, LeakRotate> = HashMap::new();
        let mut refused = Refused::new();
        if found.is_empty() {
            return (settings, refused);
        }
        let (mac, now) = match (self.keys(), self.db.now_ms()) {
            (Ok(k), Ok(n)) => (k, n),
            (Err(e), _) => return warn_unrecorded(e),
            (_, Err(e)) => return warn_unrecorded(e.into()),
        };
        // Per folder: its keys, and its credentials (one rotation each, whichever key it was found by).
        let mut at: BTreeMap<(&str, &str, &str), Leaked<'_>> = BTreeMap::new();
        for m in found {
            let e = at.entry((m.project.as_str(), m.env.as_str(), m.leak.path.as_str())).or_default();
            e.0.insert(m.leak.key.clone());
            if let Some(cred) = &m.credential {
                e.1.entry(cred).or_insert(&m.leak.key);
            }
        }
        let (by, place, mark_place) = match whence {
            Whence::Code { repo, .. } => (Caller::consumer("roll:code"), format!("roll code repo {repo}"), repo.clone()),
            Whence::Report { by } => (by.clone(), format!("text {} reported published", by.principal), "report".to_string()),
            Whence::Breakglass { by, pusher, refs, .. } => {
                let said = Push { breakglass: true, pusher: pusher.clone(), refs: refs.clone() }.said(&by.principal);
                (by.clone(), format!("a push let through with break glass{said}"), format!("breakglass:{}", pusher.as_deref().unwrap_or_default()))
            }
        };
        let leaks = Caller::consumer(LEAKS);
        // Who the sweeper asks again before it rotates a live link's resource: the reporter as
        // `Caller::made_by` names them (the person behind a person's token or an admin's session,
        // never a token secret); none for roll code's own finds.
        let reporter: Option<&str> = match whence {
            Whence::Code { .. } => None,
            Whence::Report { by } | Whence::Breakglass { by, .. } => Some(by.made_by()),
        };
        // Per folder: each shared value's alert on Health (leak_alerts.rs), its mark and whether roll can rotate it.
        /// (project, environment, folder) → each key's (key, mark, rotatable).
        type Alerts<'a> = HashMap<(&'a str, &'a str, &'a str), BTreeSet<(&'a str, &'a str, bool)>>;
        let mut alerts: Alerts<'_> = HashMap::new();
        for m in found {
            if let Some(mark) = &m.mark {
                alerts.entry((m.project.as_str(), m.env.as_str(), m.leak.path.as_str())).or_default().insert((m.leak.key.as_str(), mark.as_str(), m.credential.is_some()));
            }
        }
        // A live link's leaked value opens its resource wherever that is now: kept for whoever has
        // it, whatever this project does about it.
        let opened: BTreeSet<(&str, &str)> = found.iter().filter_map(|m| m.mark.as_deref().zip(m.opens.as_deref())).collect();
        // Whether anyone may read it there. What someone reports was published; a repository only
        // when roll code knows it is; a push to a git server elsewhere nobody can tell.
        let public = match whence {
            Whence::Code { repo, .. } => self.code_refs.get().is_some_and(|code| code.public(repo).is_some()),
            Whence::Report { .. } => true,
            Whence::Breakglass { .. } => false,
        };
        if !opened.is_empty()
            && let Err(e) = self.db.write(|c| opened.iter().try_for_each(|(mark, branch)| crate::leak_alerts::record_resource(c, mark, branch, public)))
        {
            tracing::warn!("keeping a resource's leaked password for whoever has it failed: {e}");
        }
        // (project, environment, its id, folder, key, credential), each claimed.
        let mut rotate: Vec<(String, String, String, String, String, String)> = vec![];
        for ((holder, env, path), (keys, creds)) in at {
            let setting = match settings.get(holder) {
                Some(s) => *s,
                None => {
                    let s = self.leak_rotate(holder).unwrap_or(LeakRotate::Off);
                    settings.insert(holder.to_string(), s);
                    s
                }
            };
            let keys: Vec<String> = keys.into_iter().collect();
            let mark = format!("leak:{mark_place}:{env}:{path}:{}", keys.join(","));
            let mut data = match whence {
                Whence::Code { repo, project } if project != holder => json!({ "repo": repo, "project": project }),
                Whence::Code { repo, .. } => json!({ "repo": repo }),
                Whence::Report { .. } => json!({ "reported": true }),
                Whence::Breakglass { by, project, pusher, refs } => {
                    // The pusher and refs are what the hook (`hook`, its token) says.
                    let mut d = json!({ "via": "breakglass", "pusher": pusher, "hook": by.principal, "refs": refs });
                    if project != holder {
                        d["project"] = json!(project);
                    }
                    d
                }
            };
            data["rotatable"] = json!(!creds.is_empty());
            // A report is the reporter's say-so, and so is break glass (its pusher and the push
            // itself are what the hook's call says): each rotates only what the caller could rotate
            // through `…/rotate`: `write` there, and `admin` for a live link's resource, which every
            // environment linking it shares. Otherwise that key is answered as `off` would be, and
            // the leak waits on Health for someone who may. Only roll code's own landings rotate on
            // their own.
            let (may_write, may_admin) = match whence {
                Whence::Code { .. } => (true, true),
                Whence::Report { by } | Whence::Breakglass { by, .. } => (by.allows(Action::Write, &Scope::at(holder, env, path)), by.allows(Action::Admin, &Scope::at(holder, env, path))),
            };
            let may_rotate = |cred: &str| if cred.starts_with("live:") { may_admin } else { may_write };
            // Who a rotation request mails, looked up outside the write.
            let st = self.standing(holder, env, None);
            let res = self.db.write(|c| {
                // Claims first, so the event says what happens next.
                let mut now_rotating: Vec<(String, String, String)> = vec![];
                let mut requested: Vec<String> = vec![];
                let mut capped: Vec<String> = vec![];
                let mut held: Vec<String> = vec![];
                let mut not_theirs: Vec<(String, &str)> = vec![];
                if setting == LeakRotate::Managed && !creds.is_empty() {
                    let e = envs::by_slug(c, holder, env)?;
                    let approvals = e.needs_request() || !crate::folder_policy::covering(c, &e.id, &[path])?.is_empty();
                    for (&cred, &key) in &creds {
                        if !may_rotate(cred) {
                            not_theirs.push((key.to_string(), if cred.starts_with("live:") { "admin" } else { "write" }));
                            continue;
                        }
                        if rotated_lately(c, &e.id, cred, path, key, now)? {
                            capped.push(key.to_string());
                            continue;
                        }
                        if let Some((name, next)) = crate::public_certs::leak_renewal_held(c, &e.id, path, key, now)? {
                            held.push(format!("{key}: {}", crate::public_certs::leak_held_why(&name, next)));
                            continue;
                        }
                        if !claim(c, holder, &e.id, cred, path, key, reporter, now)? {
                            continue;
                        }
                        if approvals {
                            let id = self.open_rotate_request(c, holder, &e, path, key, cred, &leaks, &st, now)?;
                            c.execute("UPDATE leak_rotations SET state = 'requested', request_id = ? WHERE env_id = ? AND credential = ?", params![id, e.id, cred])?;
                            requested.push(id);
                        } else {
                            if cred.starts_with("live:") {
                                c.wake("roll_secrets_leaks");
                                c.execute("UPDATE leak_rotations SET state = 'queued' WHERE env_id = ? AND credential = ?", params![e.id, cred])?;
                            }
                            now_rotating.push((e.id.clone(), cred.to_string(), key.to_string()));
                        }
                    }
                }
                let mut data = data.clone();
                let mut summary = format!("{} found in {place}: rotate and remove it", keys.join(", "));
                if !now_rotating.is_empty() {
                    data["rotating"] = json!(now_rotating.iter().map(|(_, _, k)| k).collect::<Vec<_>>());
                    summary = format!("{} found in {place}: roll rotates it now (leaks.rotate is managed); remove it", keys.join(", "));
                    // A public certificate's key: its certificate is revoked at the CA first.
                    let mut revoking = vec![];
                    for (env_id, _, key) in &now_rotating {
                        let row: Option<(Option<String>, Option<String>)> = c.query_row("SELECT link, link_state FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [env_id.as_str(), path, key.as_str()], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                        if let Some((_, serial)) = row.and_then(|(l, s)| crate::public_certs::held_serial(l.as_deref(), s.as_deref())) {
                            revoking.push(serial);
                        }
                    }
                    if !revoking.is_empty() {
                        summary = format!("{summary}; its certificate {} is revoked at the CA first (keyCompromise)", revoking.join(", "));
                        data["revoking"] = json!(revoking);
                    }
                }
                if !requested.is_empty() {
                    data["requests"] = json!(requested);
                    summary = format!("{summary}; {env} needs approvals, so its rotation waits in {}", requested.join(", "));
                }
                if !capped.is_empty() {
                    if now_rotating.is_empty() {
                        data["rotating"] = json!(false);
                    }
                    data["reason"] = json!(CAPPED);
                    summary = format!("{summary}; {} {CAPPED}, so roll doesn't rotate it again yet", capped.join(", "));
                }
                if !held.is_empty() {
                    if now_rotating.is_empty() {
                        data["rotating"] = json!(false);
                    }
                    if capped.is_empty() {
                        data["reason"] = json!(ALREADY_ROTATED);
                    }
                    summary = format!("{summary}; {ALREADY_ROTATED}: {}", held.join("; "));
                }
                if !not_theirs.is_empty() {
                    if now_rotating.is_empty() {
                        data["rotating"] = json!(false);
                    }
                    if capped.is_empty() && held.is_empty() {
                        data["reason"] = json!(NOT_THEIRS);
                    }
                    let named: Vec<String> = not_theirs.iter().map(|(k, needs)| format!("{k} (needs {needs})")).collect();
                    summary = format!("{summary}; {} {NOT_THEIRS}: {}, as …/rotate asks", by.principal, named.join(", "));
                }
                if let Some(these) = alerts.get(&(holder, env, path)) {
                    let env_id = envs::by_slug(c, holder, env)?.id;
                    for (key, mark, rotatable) in these {
                        crate::leak_alerts::record(c, holder, &env_id, path, key, mark, &place, *rotatable, now)?;
                    }
                }
                // The event once a day; a claim (above) whenever there's a credential to rotate,
                // and a held one each time (whoever keeps reporting it hears why).
                if crate::events::fresh(c, holder, &mark, now)? || !now_rotating.is_empty() || !requested.is_empty() || !capped.is_empty() || !held.is_empty() {
                    crate::audit::record_event(c, mac, holder, &by, "secrets.leaked", Some(env), Some(path), &keys, &summary, now, Event::new(Kind::SecretLeaked, data))?;
                }
                Ok::<_, Error>((now_rotating, not_theirs))
            });
            match res {
                // A live link's resource is the sweeper's (queued above).
                Ok((claimed, not_theirs)) => {
                    for (key, needs) in not_theirs {
                        let why = format!("{NOT_THEIRS}: rotating it needs `{needs}` in {env}:{path}, as …/rotate asks, so it's reported and left for someone who may");
                        refused.insert((holder.to_string(), env.to_string(), path.to_string(), key), why);
                    }
                    rotate.extend(claimed.into_iter().filter(|(_, cred, _)| !cred.starts_with("live:")).map(|(env_id, cred, key)| (holder.to_string(), env.to_string(), env_id, path.to_string(), key, cred)))
                }
                Err(e) => tracing::warn!(project = holder, "recording a leak failed: {e}"),
            }
        }
        // Issuing and revoking: outside any write, each claimed above.
        for (holder, env, env_id, path, key, cred) in rotate {
            // What other environments hold too (a public certificate) is taken back at its source
            // only for a reporter who may reveal it in each of them; roll code's own finds always.
            let revoke = match whence {
                Whence::Code { .. } => true,
                Whence::Report { by } | Whence::Breakglass { by, .. } => self.may_revoke_for(&holder, &env, &path, &key, by).unwrap_or(false),
            };
            let outcome = self.rotate_leaked(&holder, &env, &path, &key, &leaks, revoke).map(|_| ());
            let state = if outcome.is_ok() { "rotated" } else { "failed" };
            if let Err(e) = self.db.write(|c| c.execute("UPDATE leak_rotations SET state = ?, at = ? WHERE env_id = ? AND credential = ?", params![state, now, env_id, cred])) {
                tracing::warn!(project = %holder, env = %env, %key, "keeping a leak rotation's outcome failed: {e}");
            }
            // A failure is already on the key for health, and on the feed (`rotation.failed`).
            if let Err(e) = outcome {
                tracing::warn!(project = %holder, env = %env, %key, "rotating a leaked key failed: {e}");
            }
        }
        (settings, refused)
    }

    /// Leaked live links' resources queued by [`Secrets::respond`], rotated (the sweeper's), oldest
    /// first, until none is left that can start: how many rotated, and failed. rolld runs a few
    /// of these side by side on the lease holder, and a project has at most one in flight across the
    /// fleet, so one project's slow product (roll apps' redeploys) holds up no other's.
    pub(crate) fn rotate_queued_leaks(&self) -> Result<(usize, usize)> {
        let (mut rotated, mut failed) = (0, 0);
        for _ in 0..20 {
            match self.rotate_next_leak()? {
                Next::Empty => break,
                Next::Rotated => rotated += 1,
                Next::Failed => failed += 1,
                Next::Superseded | Next::Lost => {}
            }
        }
        Ok((rotated, failed))
    }

    /// The oldest queued leak rotation of a project with none in flight: claimed in a write first,
    /// so one node rotates it, once however many environments link it, and every claim told how it
    /// went. Before the claim, each reporter is asked again as they are now (`admin` at the
    /// folder, as `…/rotate` asks; roll code's own finds need nobody's say-so). In the claim, the
    /// key must still hold the leaked credential: one whose resource rotated since rotates nothing,
    /// and one relinked to another resource fails (nothing rotated the leaked one).
    fn rotate_next_leak(&self) -> Result<Next> {
        // The queued rows of a credential in one project: project, environment's slug, folder,
        // key, environment id, reporter. A resource linked from two projects is claimed in each
        // apart; the second then finds it rotated.
        type Queued = (String, Option<String>, Option<String>, Option<String>, String, Option<String>);
        const ROWS: &str = "SELECT l.project_id, e.slug, l.path, l.key, l.env_id, l.by FROM leak_rotations l LEFT JOIN environments e ON e.id = l.env_id AND e.forgotten_at IS NULL WHERE l.credential = ? AND l.project_id = ? AND l.state = 'queued'";
        // In flight: a live rotation claimed and not yet told how it went (one whose node stopped
        // goes back to the queue, `requeue_lapsed_leaks`), in the project or of the credential.
        const BUSY: &str = "SELECT 1 FROM leak_rotations b WHERE (b.project_id = ? OR b.credential = ?) AND b.state = 'claimed' AND b.credential LIKE 'live:%' LIMIT 1";
        const NEXT: &str = "SELECT l.credential, l.project_id FROM leak_rotations l WHERE l.state = 'queued'
             AND NOT EXISTS (SELECT 1 FROM leak_rotations b WHERE (b.project_id = l.project_id OR b.credential = l.credential) AND b.state = 'claimed' AND b.credential LIKE 'live:%')
             ORDER BY l.at LIMIT 1";
        let row = |r: &code_sql::Row<'_>| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?));
        let Some((cred, project)) = self.db.read(|c| c.query_row(NEXT, (), |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).optional())? else { return Ok(Next::Empty) };
        let rows: Vec<Queued> = self.db.read(|c| c.query(ROWS, [&cred, &project], row))?;
        // Asked outside the write (it looks grants up): the environments whose reporter still may.
        let mut may: BTreeSet<String> = BTreeSet::new();
        for (project, slug, path, _, env_id, by) in &rows {
            let ok = match (by, slug, path) {
                (None, ..) => true,
                (Some(by), Some(slug), Some(path)) => self.maker_reaches(by, &[(Action::Admin, Scope::at(project, slug, path))])?,
                _ => false,
            };
            if ok {
                may.insert(env_id.clone());
            }
        }
        let now = self.db.now_ms()?;
        let (claimed, rows, outcome) = self.db.write(|c| {
            let rows: Vec<Queued> = c.query(ROWS, [&cred, &project], row)?;
            if rows.is_empty() || c.query_row(BUSY, [&project, &cred], |r| r.get::<_, i64>(0)).optional()?.is_some() {
                return Ok((None, vec![], None));
            }
            // The place to rotate from: one whose reporter may, whose key still holds the leaked
            // credential. `moved`: a key links the leaked resource at a later generation (it was
            // rotated); `relinked`: one links another resource now (nothing rotated this one).
            let mut place: Option<(String, String, String, String)> = None;
            let (mut moved, mut relinked) = (false, false);
            let resource = cred.rsplit_once(':').map(|(r, _)| r);
            for (project, slug, path, key, env_id, _) in rows.iter().filter(|r| may.contains(&r.4)) {
                let (Some(slug), Some(path), Some(key)) = (slug, path, key) else { continue };
                let now_row: Option<(Option<String>, Option<String>)> = c.query_row("SELECT link, link_state FROM secrets WHERE env_id = ? AND path = ? AND key = ? AND owner = ''", [env_id, path, key], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
                let Some((link, state)) = now_row else { continue };
                let now_cred = credential_of("", link.as_deref(), state.as_deref(), path, key, |l| crate::read::generation(c, l))?;
                if now_cred.as_deref() == Some(cred.as_str()) {
                    place = Some((project.clone(), slug.clone(), path.clone(), key.clone()));
                    break;
                }
                if now_cred.as_deref().and_then(|n| n.rsplit_once(':')).map(|(r, _)| r) == resource {
                    moved = true;
                } else {
                    relinked = true;
                }
            }
            let (state, outcome) = match &place {
                Some(_) => ("claimed", None),
                None if moved => ("rotated", Some(SUPERSEDED)),
                None if relinked => ("failed", Some(RELINKED)),
                None if may.is_empty() => ("failed", Some(REPORTER_GONE)),
                None => ("failed", Some("the leaked key is gone, or doesn't link it any more")),
            };
            let mut mine = vec![];
            for r in rows {
                if c.execute("UPDATE leak_rotations SET state = ?, outcome = ?, at = ? WHERE env_id = ? AND credential = ? AND state = 'queued'", params![state, outcome, now, r.4, cred])? == 1 {
                    mine.push(r);
                }
            }
            Ok::<_, Error>((place, mine, outcome))
        })?;
        if rows.is_empty() {
            return Ok(Next::Lost);
        }
        let Some((project, slug, path, key)) = claimed else {
            return Ok(match outcome {
                Some(SUPERSEDED) => Next::Superseded,
                why => {
                    // Kept on each key for health (`rotation_failing`) and the feed, as a failed
                    // leak rotation is, until someone rotates it.
                    for (project, slug, path, key, ..) in &rows {
                        if let (Some(slug), Some(path), Some(key)) = (slug, path, key) {
                            self.note_rotation(project, slug, path, key, why, true);
                        }
                    }
                    Next::Failed
                }
            });
        };
        // A live link's resource: nothing another environment holds is revoked at a source.
        let outcome = self.rotate_leaked(&project, &slug, &path, &key, &Caller::consumer(LEAKS), true).map(|_| ());
        if let Err(e) = &outcome {
            tracing::warn!(%project, "rotating a leaked live link's resource failed: {e}");
        }
        let state = if outcome.is_ok() { "rotated" } else { "failed" };
        let done = self.db.now_ms()?;
        let kept = self.db.write(|c| {
            for (.., env_id, _) in &rows {
                c.execute("UPDATE leak_rotations SET state = ?, at = ? WHERE env_id = ? AND credential = ? AND state = 'claimed' AND at = ?", params![state, done, env_id, cred, now])?;
            }
            Ok::<_, Error>(())
        });
        if let Err(e) = kept {
            tracing::warn!(%project, "keeping a leak rotation's outcome failed: {e}");
        }
        Ok(if outcome.is_ok() { Next::Rotated } else { Next::Failed })
    }

    /// Leak rotations claimed longer ago than a live rotation's claim holds, with no live rotation
    /// of their resource still running: their node stopped midway. Each goes back to the queue,
    /// where the claim asks again whether the key still holds the leaked credential (one that
    /// rotated, or may have, before the node stopped moved it on: nothing rotates twice); after
    /// [`LEAK_ATTEMPTS`] claims it's failed, kept on the key for health. How many.
    pub(crate) fn requeue_lapsed_leaks(&self) -> Result<usize> {
        let now = self.db.now_ms()?;
        let lapsed = now - crate::sweep::LIVE_ROTATION_HELD_MS;
        // Where a failed one is kept: project, environment's slug, folder, key.
        type Place = (String, Option<String>, Option<String>, Option<String>);
        // A lapsed claim: environment id, credential, claimed at, attempts, then its place.
        type Lapsed = (String, String, i64, i64, String, Option<String>, Option<String>, Option<String>);
        let (n, spent): (usize, Vec<Place>) = self.db.write(|c| {
            let rows: Vec<Lapsed> = c.query(
                "SELECT l.env_id, l.credential, l.at, COALESCE(l.attempts, 0), l.project_id, e.slug, l.path, l.key FROM leak_rotations l LEFT JOIN environments e ON e.id = l.env_id AND e.forgotten_at IS NULL
                 WHERE l.state = 'claimed' AND l.credential LIKE 'live:%' AND l.at <= ? LIMIT 100",
                [lapsed],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
            )?;
            let (mut n, mut spent) = (0, vec![]);
            for (env_id, cred, at, attempts, project, slug, path, key) in rows {
                // Its resource's rotation is still claimed (running, or lapsed and not recorded
                // yet): that one settles first, and moves the generation if it may have rotated.
                let resource = cred.strip_prefix("live:").and_then(|r| r.rsplit_once(':')).and_then(|(r, _)| r.split_once(':'));
                if let Some((kind, r#ref)) = resource
                    && c.query_row("SELECT 1 FROM live_rotations WHERE kind = ? AND ref = ?", [kind, r#ref], |r| r.get::<_, i64>(0)).optional()?.is_some()
                {
                    continue;
                }
                let (state, outcome, attempts) = if attempts + 1 >= LEAK_ATTEMPTS { ("failed", Some(ATTEMPTS_SPENT), attempts) } else { ("queued", None, attempts + 1) };
                if c.execute("UPDATE leak_rotations SET state = ?, outcome = ?, attempts = ?, at = ? WHERE env_id = ? AND credential = ? AND state = 'claimed' AND at = ?", params![state, outcome, attempts, now, env_id, cred, at])? == 1 {
                    n += 1;
                    if state == "failed" {
                        spent.push((project, slug, path, key));
                    }
                }
            }
            if n > 0 { c.wake("roll_secrets_leaks"); }
            Ok::<_, Error>((n, spent))
        })?;
        for (project, slug, path, key) in &spent {
            if let (Some(slug), Some(path), Some(key)) = (slug, path, key) {
                self.note_rotation(project, slug, path, key, Some(ATTEMPTS_SPENT), true);
            }
        }
        Ok(n)
    }

    /// The matches, among personal values only `owner`'s when one is given (a person,
    /// [`Caller::owner`]; `""`: shared values only); sensitive values only with `sensitive` (never
    /// a test of a person's guess against one).
    fn matches(&self, project: &str, candidates: &[String], owner: Option<&str>, sensitive: bool) -> Result<Vec<Match>> {
        if !candidates.iter().any(|c| c.chars().count() >= MIN_LEN) {
            return Ok(Vec::new());
        }
        let known = self.db.read(|c| c.query_row("SELECT 1 FROM projects WHERE project_id = ?", [project], |r| r.get::<_, i64>(0)).optional())?;
        if known.is_none() {
            return Ok(Vec::new());
        }
        // Its own values (personal ones too), and the shared values other projects share with it,
        // each fingerprinted with its own project's key: candidates are fingerprinted once per
        // project that has rows to match. A live link stores no value: its value's fingerprint as
        // a digest last read it from the product stands in (`live_fingerprints`, only at the
        // resource's generation now), kept under the project whose digest read it, so a shared
        // folder's is looked for under this project's key too. Nothing asks a product here.
        /// A row that can match: its leak, stored fingerprint (empty for a live link), project,
        /// owner, link and link state as stored, and its live link.
        type Row = (Leak, String, String, String, Option<String>, Option<String>, Option<crate::Link>);
        type Live = HashMap<(String, String, String, String), (i64, String)>;
        let (rows, live) = self.db.read(|c| {
            let rows = c.query(
                "SELECT s.key, e.slug, s.path, CASE WHEN s.value IS NULL THEN '' ELSE s.fp END, s.project_id, s.tags, s.owner, s.link, s.link_state FROM secrets s JOIN environments e ON e.id = s.env_id AND e.forgotten_at IS NULL
                 WHERE (s.value IS NOT NULL OR s.link IS NOT NULL) AND (CAST(? AS TEXT) IS NULL OR s.owner = '' OR s.owner = ?)
                   AND (s.project_id = ? OR (s.owner = '' AND EXISTS (SELECT 1 FROM exports x WHERE x.env_id = s.env_id AND x.path = s.path AND x.to_project = ?)))",
                code_sql::params![owner, owner, project, project],
                |r| {
                    let leak = Leak { key: r.get(0)?, environment: r.get(1)?, path: r.get(2)? };
                    Ok((leak, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?, r.get::<_, Option<String>>(7)?, r.get::<_, Option<String>>(8)?))
                },
            )?;
            let mut out: Vec<Row> = vec![];
            for (l, fp, p, tags, owner, link, state) in rows {
                let tags = crate::from_json::<Vec<String>>(&tags);
                if !sensitive && crate::names::sensitive(&tags) {
                    continue;
                }
                // Configuration, not a secret (`PORT`, an app's name): it's meant to be in code.
                if crate::names::plain(&tags) {
                    continue;
                }
                // A dynamic link stores no value either, and each read issues another.
                let live = link.as_deref().and_then(|l| serde_json::from_str::<crate::Link>(l).ok()).filter(|l| l.mode == crate::Mode::Live);
                if live.is_none() && fp.is_empty() {
                    continue;
                }
                out.push((l, fp, p, owner, link, state, live));
            }
            let mut live: HashMap<String, Live> = HashMap::new();
            let holders: BTreeSet<&str> = out.iter().filter(|r| r.6.is_some()).flat_map(|r| [r.2.as_str(), project]).collect();
            for q in holders {
                let fps = c.query(
                    "SELECT f.kind, f.ref, f.field, f.options, f.generation, f.fp FROM live_fingerprints f WHERE f.project_id = ?
                       AND f.generation = COALESCE((SELECT g.generation FROM source_generations g WHERE g.kind = f.kind AND g.ref = f.ref), 0)",
                    [q],
                    |r| Ok(((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?), (r.get(4)?, r.get(5)?))),
                )?;
                live.insert(q.to_string(), fps.into_iter().collect());
            }
            Ok::<_, Error>((out, live))
        })?;
        let mut fps: HashMap<String, HashMap<String, Vec<usize>>> = HashMap::new();
        let keyed: BTreeSet<String> = rows.iter().map(|r| r.2.clone()).chain(live.keys().cloned()).collect();
        for q in keyed {
            let dek = self.project(&q)?;
            let mut by: HashMap<String, Vec<usize>> = HashMap::new();
            for (i, c) in candidates.iter().enumerate().filter(|(_, c)| c.chars().count() >= MIN_LEN) {
                by.entry(dek.fingerprint(c)).or_default().push(i);
            }
            fps.insert(q, by);
        }
        let hit = |q: &str, fp: &str| fps.get(q).and_then(|by| by.get(fp)).into_iter().flatten().copied();
        let mut out: Vec<Match> = vec![];
        for (mut l, fp, p, owner, link, state, live_link) in rows {
            // A live link's: the generation its fingerprints were read at (the resource's now).
            let (hits, generation): (Vec<usize>, i64) = match &live_link {
                None => (hit(&p, &fp).collect(), 0),
                Some(link) => {
                    let id = (link.kind.clone(), link.r#ref.clone(), link.field.clone(), crate::json(&link.options));
                    let kept: Vec<(&str, &(i64, String))> = [p.as_str(), project].into_iter().filter_map(|q| Some((q, live.get(q)?.get(&id)?))).collect();
                    (kept.iter().flat_map(|(q, (_, fp))| hit(q, fp)).collect(), kept.first().map_or(0, |(_, (g, _))| *g))
                }
            };
            if hits.is_empty() {
                continue;
            }
            let credential = credential_of(&owner, link.as_deref(), state.as_deref(), &l.path, &l.key, |_| Ok(generation))?;
            let mark = owner.is_empty().then(|| if fp.is_empty() { credential.clone() } else { Some(fp.clone()) }).flatten();
            let opens = live_link.as_ref().filter(|&l| owner.is_empty() && self.secret_field(Some(l)).is_some()).map(|l| l.branch().unwrap_or_default().to_string());
            let env = l.environment.clone();
            if p != project {
                let name = self.workspace.get(roll_workspace::Scope::All, &p).map(|x| x.name).unwrap_or_else(|_| p.clone());
                l.environment = format!("{name}/{}", l.environment);
            }
            out.extend(hits.iter().map(|i| Match { index: *i, leak: l.clone(), project: p.clone(), env: env.clone(), credential: credential.clone(), mark: mark.clone(), opens: opens.clone() }));
        }
        out.sort();
        out.dedup();
        Ok(out)
    }
}

/// An entry of a project's `breakglass` list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Entry<'a> {
    /// `*`: anyone.
    Anyone,
    /// `token:<id>`: every push through that hook's token.
    Token(&'a str),
    /// `alice@token:<id>`: pusher alice, as that hook's token names her.
    Pusher { login: &'a str, token: &'a str },
    /// `alice`, on a list set before logins were bound: alice through a token whose hook named
    /// alice in an ordinary scan before. Setting the list again binds it.
    Unbound(&'a str),
}

impl<'a> Entry<'a> {
    fn parse(w: &'a str) -> Option<Entry<'a>> {
        // A login is a git server's: no `:`, so `@token:` can't be part of one.
        let login = |w: &str| (1..=PUSHER_MAX).contains(&w.len()) && w.chars().all(|x| x.is_ascii_alphanumeric() || "._-@+".contains(x));
        let token = |t: &'a str| t.strip_prefix("token:").is_some_and(|id| login(id) && !id.contains('@')).then_some(t);
        if w == "*" {
            return Some(Entry::Anyone);
        }
        if w.starts_with("token:") {
            return token(w).map(Entry::Token);
        }
        if let Some(i) = w.find("@token:") {
            let (l, t) = (&w[..i], &w[i + 1..]);
            return (login(l) && token(t).is_some()).then_some(Entry::Pusher { login: l, token: t });
        }
        login(w).then_some(Entry::Unbound(w))
    }
}

/// Whether `who` is a `breakglass` list roll takes: at most [`BREAKGLASS_MAX`] [`Entry`]s (a
/// backup's list may hold unbound logins).
pub(crate) fn breakglass_ok(who: &[String]) -> bool {
    who.len() <= BREAKGLASS_MAX && who.iter().all(|w| Entry::parse(w).is_some())
}

/// Claim a leaked credential's rotation (in the leak's write), found by `path`/`key` and reported
/// by `by` (none: roll code's own find): new, or one that failed or whose node stopped more than
/// [`RETRY_MS`] ago. A rotation waiting in a change request is never claimed again: whoever
/// reviews it decides.
#[allow(clippy::too_many_arguments)]
fn claim(c: &Conn<'_>, project: &str, env_id: &str, credential: &str, path: &str, key: &str, by: Option<&str>, now: i64) -> Result<bool> {
    Ok(c.execute(
        "INSERT INTO leak_rotations (project_id, env_id, credential, state, request_id, at, path, key, by, attempts, outcome) VALUES (?, ?, ?, 'claimed', NULL, ?, ?, ?, ?, 0, NULL)
         ON CONFLICT (env_id, credential) DO UPDATE SET state = 'claimed', at = excluded.at, path = excluded.path, key = excluded.key, by = excluded.by, attempts = 0, outcome = NULL
         WHERE leak_rotations.state IN ('claimed', 'failed') AND leak_rotations.at < ?",
        params![project, env_id, credential, now, path, key, by, now - RETRY_MS],
    )? == 1)
}

/// Whether a key on `credential` (`path`/`key`, or another key sharing it) rotated for a leak of
/// an earlier credential within [`CAP_MS`], or is rotating now: at most one leak rotation per key
/// an hour, so revealing each new value and reporting it again can't churn the key.
fn rotated_lately(c: &Conn<'_>, env_id: &str, credential: &str, path: &str, key: &str, now: i64) -> Result<bool> {
    let mut on: Vec<(String, String)> = match credential.strip_prefix("cred:") {
        Some(id) => c.query("SELECT path, key FROM secrets WHERE env_id = ? AND owner = '' AND link_state LIKE ?", [env_id, &format!("%\"credential\":\"{id}\"%")], |r| Ok((r.get(0)?, r.get(1)?)))?,
        None => vec![],
    };
    on.push((path.to_string(), key.to_string()));
    for (p, k) in on {
        let hit: Option<i64> = c
            .query_row(
                "SELECT 1 FROM leak_rotations WHERE env_id = ? AND path = ? AND key = ? AND credential <> ? AND state IN ('queued', 'claimed', 'rotated') AND at > ? LIMIT 1",
                params![env_id, p, k, credential, now - CAP_MS],
                |r| r.get(0),
            )
            .optional()?;
        if hit.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A folder's leaked keys, and its leaked credentials, each with a key it was found by.
type Leaked<'a> = (BTreeSet<String>, BTreeMap<&'a str, &'a str>);

/// What one claim of a queued leak rotation did.
enum Next {
    /// Nothing queued that can start now.
    Empty,
    Rotated,
    Failed,
    /// The key moved off the leaked credential first: nothing to rotate.
    Superseded,
    /// Another claimant (a sweeper beside this one, another node's) took it, or its project's
    /// other rotation, first: try the next.
    Lost,
}

/// Keys a report found but may not rotate, by project, environment, folder and key: why.
type Refused = HashMap<(String, String, String, String), String>;

fn warn_unrecorded(e: Error) -> (HashMap<String, LeakRotate>, Refused) {
    tracing::warn!("recording a leak failed: {e}");
    (HashMap::new(), Refused::new())
}

/// A shared managed link's credential, from its row (`owner`, `link`, `link_state`): what a leak
/// of it rotates, and what a rotation request names as leaked. One without a credential id (from
/// before they had one) is named by its folder and key. A shared live link's is its resource's
/// credential at the generation it's on now (`live:<kind>:<ref>:<generation>`): rotating it moves
/// the generation, so a request for an earlier one finds it already rotated.
/// `generation`: the live link's resource's now.
pub(crate) fn credential_of(owner: &str, link: Option<&str>, state: Option<&str>, path: &str, key: &str, generation: impl FnOnce(&crate::Link) -> Result<i64>) -> Result<Option<String>> {
    if !owner.is_empty() {
        return Ok(None);
    }
    let Some(link) = link.and_then(|l| serde_json::from_str::<crate::Link>(l).ok()) else { return Ok(None) };
    Ok(match link.mode {
        crate::Mode::Managed => {
            let Some(state) = state.and_then(|s| serde_json::from_str::<Json>(s).ok()) else { return Ok(None) };
            Some(state.get("credential").and_then(Json::as_str).map_or_else(|| format!("key:{path}:{key}"), |c| format!("cred:{c}")))
        }
        crate::Mode::Live => Some(format!("live:{}:{}:{}", link.kind, link.r#ref, generation(&link)?)),
        crate::Mode::Dynamic => None,
    })
}
