//! What a repo's `roll.toml` says about landing: the merge queue (`[queue]`) and the default
//! branch (`[main]`). Read from the default branch's head, never from the change being landed,
//! so a change can't loosen the rules it's checked against.
//!
//! ```toml
//! [queue]
//! checks = ["test", "lint"]    # what a batch must pass (default: every check)
//! batch_size = 8               # most changes tested together (1-64)
//! timeout = 3600               # seconds a batch may test for
//! require_change_checks = true # a change's own checks must pass before it's queued
//!
//! [main]
//! auto_revert = true           # revert the change that broke the default branch
//! every = 600                  # at least this many seconds between two runs of its checks while
//!                              # it's green (default 0): landings meanwhile share the next one
//!
//! [secrets]
//! unstored_credentials = "block" # a credential roll secrets doesn't hold blocks (default: "warn")
//! project = "shop"               # the `roll` CLI's suggestion for teammates (roll-cli secrets/repo.rs)
//!
//! [checks.test]                # what roll CI decides with (docs/code/ci-decisions.md)
//! paths = ["crates/**", "/Cargo.lock"] # runs only when one of these changed (default: always)
//! needs = ["build"]            # runs after build, and not at all when build failed
//! reuse = false                # never take a pass from another run (default: true)
//!
//! [ci]
//! select = "auto"              # leave checks history says won't fail to a later stage
//! reuse_hours = 24             # how long a pass may stand for another run (1-168)
//! second_look = "auto"         # look again at risky changes unasked (default: "ask")
//! strict = ["auth/**"]         # a change touching these lands only once every check passed on it
//! ```
//!
//! code-preview validates the whole file (strictly) and calls [`parse`] for these tables. The
//! repo's allow-list for credentials (`.roll/secrets-allow`, [`roll_auth::credentials::Allow`]) is
//! read from the same head and kept here too.

use serde::Deserialize;

pub const FILE: &str = "roll.toml";
const MAX_BYTES: usize = 64 << 10;
pub const DEFAULT_BATCH: usize = 8;
pub const MAX_BATCH: usize = 64;
pub const DEFAULT_TIMEOUT_S: u64 = 3600;
const MAX_TIMEOUT_S: u64 = 6 * 3600;

#[derive(Clone, Debug, PartialEq)]
pub struct QueueSettings {
    /// Checks a batch must pass; `None`: every check `roll.toml` declares.
    pub checks: Option<Vec<String>>,
    pub batch_size: usize,
    pub timeout_s: u64,
    pub require_change_checks: bool,
}

impl Default for QueueSettings {
    fn default() -> Self {
        QueueSettings { checks: None, batch_size: DEFAULT_BATCH, timeout_s: DEFAULT_TIMEOUT_S, require_change_checks: false }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MainSettings {
    pub auto_revert: bool,
    /// Seconds from one post-merge run's start to the next one's, while main is green.
    pub every_s: u64,
}

/// What a credential a change adds that roll secrets doesn't hold does (docs/secrets.md,
/// "Credentials roll doesn't hold"): a `secret_unstored` notice, or a blocker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unstored {
    #[default]
    Warn,
    Block,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SecretsSettings {
    pub unstored_credentials: Unstored,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Settings {
    pub queue: QueueSettings,
    pub main: MainSettings,
    pub secrets: SecretsSettings,
    /// `.roll/secrets-allow` at the same head.
    pub secrets_allow: roll_auth::credentials::Allow,
    /// The roll secrets environment (`development`, `staging:/api`) the first check that has one
    /// names: where "Store in roll" suggests putting a credential a change adds.
    pub secrets_environment: Option<String>,
    /// Names of the `[checks.*]` tables.
    pub declared_checks: Vec<String>,
    /// What roll CI decides with: each check's `paths`, `needs` and `reuse`, and `[ci]`.
    pub ci: CiSettings,
    /// Why `roll.toml` couldn't be read (the defaults apply meanwhile).
    pub error: Option<String>,
}

/// `[ci] select`: whether history may leave a check to a later stage.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Select {
    /// Every affected check runs on every revision.
    #[default]
    All,
    /// A check history says is very unlikely to fail for a change is left to the merge queue's
    /// batch or the post-merge run (docs/code/ci-decisions.md, "Deferring").
    Auto,
}

/// `[ci] second_look`: whether roll looks again at a risky change by itself ([`crate::ci::look`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SecondLook {
    /// Only when someone asks: it costs run time.
    #[default]
    Ask,
    Auto,
}

impl SecondLook {
    pub fn as_str(self) -> &'static str {
        match self {
            SecondLook::Ask => "ask",
            SecondLook::Auto => "auto",
        }
    }
}

/// How roll CI treats one check, from the default branch's `[checks.<name>]`.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckRule {
    /// What it reads (gitignore-style patterns, as `[preview] watch`); empty: everything.
    pub paths: Vec<String>,
    /// Checks that run before it; it's skipped when one of them failed.
    pub needs: Vec<String>,
    /// Whether a pass on the same inputs may stand for a run.
    pub reuse: bool,
}

impl Default for CheckRule {
    fn default() -> Self {
        CheckRule { paths: Vec::new(), needs: Vec::new(), reuse: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CiSettings {
    pub select: Select,
    pub reuse_hours: u32,
    /// Protected paths ([`crate::ci::strict`]).
    pub strict: Vec<String>,
    pub second_look: SecondLook,
    /// Every declared check's rule (the defaults for one with no CI keys).
    pub checks: std::collections::BTreeMap<String, CheckRule>,
}

pub const DEFAULT_REUSE_HOURS: u32 = 24;
pub const MAX_REUSE_HOURS: u32 = 168;
/// The most `[checks.*]` tables (as the runner's parser).
pub const MAX_CHECKS: usize = 32;
/// The most `paths` patterns a check lists (as `[preview] watch`).
pub const MAX_PATHS: usize = 50;

impl Default for CiSettings {
    fn default() -> Self {
        CiSettings { select: Select::All, reuse_hours: DEFAULT_REUSE_HOURS, strict: Vec::new(), second_look: SecondLook::Ask, checks: Default::default() }
    }
}

#[derive(Deserialize, Default)]
struct RawFile {
    #[serde(default)]
    checks: toml::Table,
    queue: Option<RawQueue>,
    main: Option<RawMain>,
    secrets: Option<RawSecrets>,
    ci: Option<RawCi>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawCi {
    select: Option<String>,
    reuse_hours: Option<i64>,
    strict: Option<Vec<String>>,
    second_look: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawQueue {
    checks: Option<Vec<String>>,
    batch_size: Option<i64>,
    timeout: Option<i64>,
    require_change_checks: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawMain {
    auto_revert: Option<bool>,
    every: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawSecrets {
    unstored_credentials: Option<String>,
    /// roll secrets' suggestion for teammates, which the `roll` CLI reads and checks itself
    /// (`roll-cli/src/secrets/repo.rs`, which ignores and names what it can't use): allowed here,
    /// never read, so a table that holds both is no error.
    #[serde(rename = "project")]
    _project: Option<toml::Value>,
    #[serde(rename = "environment")]
    _environment: Option<toml::Value>,
    #[serde(rename = "path")]
    _path: Option<toml::Value>,
    #[serde(rename = "branches")]
    _branches: Option<toml::Value>,
}

/// The landing settings in a `roll.toml`. Other tables are ignored here (code-preview checks
/// them); errors name the key at fault.
pub fn parse(text: &str) -> Result<Settings, String> {
    if text.len() > MAX_BYTES {
        return Err(format!("{FILE} is larger than {} KiB", MAX_BYTES >> 10));
    }
    let raw: RawFile = toml::from_str(text).map_err(|e| format!("{FILE}: {}", e.to_string().trim()))?;
    let queue = match raw.queue {
        None => QueueSettings::default(),
        Some(q) => queue(q)?,
    };
    let main = raw.main.map(main).transpose()?.unwrap_or_default();
    let secrets = raw.secrets.map(secrets).transpose()?.unwrap_or_default();
    let secrets_environment = raw.checks.values().find_map(|c| c.get("secrets")?.as_str().map(str::to_string));
    let ci = ci(&raw.checks, raw.ci)?;
    Ok(Settings { queue, main, secrets, secrets_environment, declared_checks: raw.checks.keys().cloned().collect(), ci, ..Settings::default() })
}

/// Whether `p` is a `paths` pattern roll keeps: 1 to 200 characters, no control characters, and
/// no negation (narrow the list instead).
pub fn path_pattern_ok(p: &str) -> bool {
    // `.` and `..` name nothing a tree holds: such a pattern would never match, and its check
    // would be skipped for ever.
    let dots = p.split('/').any(|s| s == "." || s == "..");
    (1..=200).contains(&p.len()) && !p.starts_with('!') && !dots && !p.chars().any(char::is_control) && crate::review::pattern::Pattern::new(p).is_some()
}

/// Validate the CI keys of every `[checks.*]` table (`paths`, `needs`, `reuse`; the rest are
/// the runner's) and `[ci]`.
pub fn ci(checks: &toml::Table, raw: Option<RawCi>) -> Result<CiSettings, String> {
    if checks.len() > MAX_CHECKS {
        return Err(format!("{FILE}: at most {MAX_CHECKS} checks"));
    }
    let mut rules = std::collections::BTreeMap::new();
    for (name, table) in checks {
        let at = format!("[checks.{name}]");
        let strings = |key: &str| -> Result<Vec<String>, String> {
            match table.get(key) {
                None => Ok(Vec::new()),
                Some(toml::Value::Array(a)) => a.iter().map(|v| v.as_str().map(str::to_string).ok_or_else(|| format!("{FILE} {at}: {key} is a list of strings"))).collect(),
                Some(_) => Err(format!("{FILE} {at}: {key} is a list of strings")),
            }
        };
        let paths = strings("paths")?;
        if paths.len() > MAX_PATHS || !paths.iter().all(|p| path_pattern_ok(p)) {
            return Err(format!("{FILE} {at}: paths is at most {MAX_PATHS} path patterns (gitignore-style, no !negation, no . or .. segments)"));
        }
        let needs = strings("needs")?;
        if let Some(bad) = needs.iter().find(|n| *n == name || !checks.contains_key(n.as_str())) {
            return Err(format!("{FILE} {at}: needs names {bad:?}, which isn't another [checks.*] table"));
        }
        let reuse = match table.get("reuse") {
            None => true,
            Some(toml::Value::Boolean(b)) => *b,
            Some(_) => return Err(format!("{FILE} {at}: reuse is true or false")),
        };
        rules.insert(name.clone(), CheckRule { paths, needs, reuse });
    }
    // `needs` must order the checks: no cycles.
    let mut done = std::collections::BTreeSet::new();
    while done.len() < rules.len() {
        let ready: Vec<String> = rules.iter().filter(|(n, r)| !done.contains(*n) && r.needs.iter().all(|x| done.contains(x))).map(|(n, _)| n.clone()).collect();
        if ready.is_empty() {
            let left: Vec<&str> = rules.keys().filter(|n| !done.contains(*n)).map(String::as_str).collect();
            return Err(format!("{FILE}: needs goes round in a circle between {}", left.join(", ")));
        }
        done.extend(ready);
    }
    let raw = raw.unwrap_or(RawCi { select: None, reuse_hours: None, strict: None, second_look: None });
    let select = match raw.select.as_deref() {
        None | Some("all") => Select::All,
        Some("auto") => Select::Auto,
        Some(_) => return Err(format!("{FILE} [ci]: select is \"all\" or \"auto\"")),
    };
    let reuse_hours = raw.reuse_hours.unwrap_or(DEFAULT_REUSE_HOURS as i64);
    if !(1..=MAX_REUSE_HOURS as i64).contains(&reuse_hours) {
        return Err(format!("{FILE} [ci]: reuse_hours must be 1-{MAX_REUSE_HOURS}"));
    }
    let strict = raw.strict.unwrap_or_default();
    if strict.len() > MAX_PATHS || !strict.iter().all(|p| path_pattern_ok(p)) {
        return Err(format!("{FILE} [ci]: strict is at most {MAX_PATHS} path patterns (gitignore-style, no !negation, no . or .. segments)"));
    }
    let second_look = match raw.second_look.as_deref() {
        None | Some("ask") => SecondLook::Ask,
        Some("auto") => SecondLook::Auto,
        Some(_) => return Err(format!("{FILE} [ci]: second_look is \"ask\" or \"auto\"")),
    };
    Ok(CiSettings { select, reuse_hours: reuse_hours as u32, strict, second_look, checks: rules })
}

/// Validate `[queue]` (code-preview's strict parser hands it here).
pub fn queue(q: RawQueue) -> Result<QueueSettings, String> {
    let batch_size = q.batch_size.unwrap_or(DEFAULT_BATCH as i64);
    if !(1..=MAX_BATCH as i64).contains(&batch_size) {
        return Err(format!("{FILE} [queue]: batch_size must be 1-{MAX_BATCH}"));
    }
    let timeout = q.timeout.unwrap_or(DEFAULT_TIMEOUT_S as i64);
    if !(1..=MAX_TIMEOUT_S as i64).contains(&timeout) {
        return Err(format!("{FILE} [queue]: timeout must be 1-{MAX_TIMEOUT_S} seconds"));
    }
    if let Some(checks) = &q.checks {
        if checks.len() > 32 {
            return Err(format!("{FILE} [queue]: at most 32 checks"));
        }
        if let Some(bad) = checks.iter().find(|c| c.is_empty() || c.len() > 100) {
            return Err(format!("{FILE} [queue]: check name {bad:?} must be 1-100 characters"));
        }
    }
    Ok(QueueSettings {
        checks: q.checks,
        batch_size: batch_size as usize,
        timeout_s: timeout as u64,
        require_change_checks: q.require_change_checks.unwrap_or(false),
    })
}

/// Validate `[main]`.
pub fn main(m: RawMain) -> Result<MainSettings, String> {
    let every = m.every.unwrap_or(0);
    if !(0..=86_400).contains(&every) {
        return Err(format!("{FILE} [main]: every must be 0-86400 seconds"));
    }
    Ok(MainSettings { auto_revert: m.auto_revert.unwrap_or(false), every_s: every as u64 })
}

/// Validate `[secrets]`.
pub fn secrets(s: RawSecrets) -> Result<SecretsSettings, String> {
    let unstored_credentials = match s.unstored_credentials.as_deref() {
        None | Some("warn") => Unstored::Warn,
        Some("block") => Unstored::Block,
        Some(_) => return Err(format!("{FILE} [secrets]: unstored_credentials is \"warn\" or \"block\"")),
    };
    Ok(SecretsSettings { unstored_credentials })
}

impl Settings {
    /// The checks a batch must pass: `[queue] checks`, else every check declared.
    pub fn batch_checks(&self) -> Vec<String> {
        self.queue.checks.clone().unwrap_or_else(|| self.declared_checks.clone())
    }

    /// The checks a change must have passed before it can be queued: the repo's
    /// `required_checks` (any source, external CI included) and, with
    /// `require_change_checks`, the batch's checks too.
    pub fn change_checks(&self, repo_required: &[String]) -> Vec<String> {
        let mut out = repo_required.to_vec();
        if self.queue.require_change_checks {
            for c in self.batch_checks() {
                if !out.contains(&c) {
                    out.push(c);
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_and_main_tables() {
        let d = parse("[checks.test]\nimage = \"alpine\"\nrun = \"true\"\n").unwrap();
        assert_eq!(d.queue, QueueSettings::default());
        assert!(!d.main.auto_revert);
        assert_eq!(d.declared_checks, vec!["test".to_string()]);
        assert_eq!(d.batch_checks(), vec!["test".to_string()]);
        assert!(d.change_checks(&[]).is_empty(), "a change's own checks aren't required by default");
        assert_eq!(d.change_checks(&["ci/external".into()]), vec!["ci/external".to_string()]);
        let s = parse(
            "[queue]\nchecks = [\"a\"]\nbatch_size = 3\ntimeout = 60\nrequire_change_checks = true\n[main]\nauto_revert = true\nevery = 600\n",
        )
        .unwrap();
        assert_eq!(s.queue, QueueSettings { checks: Some(vec!["a".into()]), batch_size: 3, timeout_s: 60, require_change_checks: true });
        assert_eq!(s.main, MainSettings { auto_revert: true, every_s: 600 });
        assert_eq!(s.batch_checks(), vec!["a".to_string()]);
        assert_eq!(s.change_checks(&["ext".into(), "a".into()]), vec!["ext".to_string(), "a".to_string()]);
    }

    #[test]
    fn errors_name_the_key() {
        for (text, needle) in [
            ("[queue]\nbatch_size = 0\n", "batch_size"),
            ("[queue]\nbatch_size = 65\n", "batch_size"),
            ("[queue]\ntimeout = 0\n", "timeout"),
            ("[queue]\nbogus = 1\n", "bogus"),
            ("[main]\nrevert = true\n", "revert"),
            ("[secrets]\nunstored_credentials = \"deny\"\n", "unstored_credentials"),
            ("[queue]\nchecks = [\"\"]\n", "check name"),
            ("[checks.a]\npaths = \"src\"\n", "paths"),
            ("[checks.a]\npaths = [\"!src/**\"]\n", "paths"),
            ("[checks.a]\npaths = [\"./src/**\"]\n", "no . or .."),
            ("[checks.a]\npaths = [\"src/../x\"]\n", "no . or .."),
            ("[checks.a]\nneeds = [\"b\"]\n", "needs"),
            ("[checks.a]\nneeds = [\"b\"]\n[checks.b]\nneeds = [\"a\"]\n", "circle"),
            ("[checks.a]\nreuse = 1\n", "reuse"),
            ("[ci]\nselect = \"some\"\n", "select"),
            ("[ci]\nreuse_hours = 0\n", "reuse_hours"),
            ("[ci]\nstrict = [\"!auth/**\"]\n", "strict"),
            ("[ci]\nsecond_look = \"always\"\n", "second_look"),
            ("[ci]\nbogus = 1\n", "bogus"),
            ("not toml", "roll.toml"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(needle), "{text:?}: {e}");
        }
        assert!(parse(&"#".repeat(MAX_BYTES + 1)).unwrap_err().contains("larger"));
    }
}
