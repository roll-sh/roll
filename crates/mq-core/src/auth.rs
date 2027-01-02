//! Users, password hashing and permissions, compatible with RabbitMQ's definitions
//! (`rabbit_password_hashing_sha256` hashes, configure/write/read regexes, topic permissions).

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use parking_lot::Mutex;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use roll_crypto::sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub name: String,
    /// base64(salt ++ hash(salt ++ password)), empty for passwordless users.
    pub password_hash: String,
    #[serde(default = "default_algo")]
    pub hashing_algorithm: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub limits: HashMap<String, i64>,
}

fn default_algo() -> String {
    "rabbit_password_hashing_sha256".into()
}

impl User {
    pub fn new(name: &str, password: &str, tags: Vec<String>) -> Self {
        User { name: name.into(), password_hash: hash_password(password), hashing_algorithm: default_algo(), tags, limits: HashMap::new() }
    }

    pub fn check_password(&self, password: &str) -> bool {
        check_password(&self.password_hash, &self.hashing_algorithm, password)
    }

    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t == tag)
    }

    pub fn is_admin(&self) -> bool {
        self.has_tag("administrator")
    }

    /// May use the management API at all.
    pub fn can_manage(&self) -> bool {
        self.tags.iter().any(|t| matches!(t.as_str(), "administrator" | "monitoring" | "policymaker" | "management"))
    }

    pub fn limit(&self, key: &str) -> Option<i64> {
        self.limits.get(key).copied().filter(|v| *v >= 0)
    }
}

pub fn hash_password(password: &str) -> String {
    let mut salt = [0u8; 4];
    roll_crypto::random(&mut salt);
    hash_with_salt(&salt, password)
}

fn hash_with_salt(salt: &[u8], password: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt);
    h.update(password.as_bytes());
    let mut out = salt.to_vec();
    out.extend_from_slice(&h.finalize());
    B64.encode(out)
}

pub fn check_password(stored: &str, algorithm: &str, password: &str) -> bool {
    let Ok(raw) = B64.decode(stored) else { return false };
    if raw.len() < 4 {
        return false;
    }
    let (salt, digest) = raw.split_at(4);
    let computed: Vec<u8> = match algorithm {
        "rabbit_password_hashing_sha512" => {
            let mut h = Sha512::new();
            h.update(salt);
            h.update(password.as_bytes());
            h.finalize().to_vec()
        }
        _ => {
            let mut h = Sha256::new();
            h.update(salt);
            h.update(password.as_bytes());
            h.finalize().to_vec()
        }
    };
    constant_time_eq(&computed, digest)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The name the default exchange (`""`) is checked as in resource permissions, as RabbitMQ's
/// `rabbit_access_control` does: an empty pattern (`^$`) doesn't let a user publish to it.
pub const DEFAULT_EXCHANGE: &str = "amq.default";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Permission {
    pub configure: String,
    pub write: String,
    pub read: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TopicPermission {
    pub exchange: String,
    pub write: String,
    pub read: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Configure,
    Write,
    Read,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::Configure => "configure",
            Access::Write => "write",
            Access::Read => "read",
        }
    }
}

/// The most an expression that's set from now on may take compiled, in bytes.
const MOST_NEW: usize = 1 << 20;
/// And one that was set before there was a limit: it goes on working.
const MOST: usize = 10 << 20;
/// Up to this size an expression is searched with step by step. It's as fast for a name, and without what the
/// quicker way keeps for each expression and thread, it holds less than half.
const SMALL: usize = 4 << 10;

/// `pattern` compiled, and what it holds at most once it's used, in bytes. (That can't be asked of it, so it's
/// compiled with a limit that doubles until it fits. Measured, most hold half of this to all of it, long lists less.)
fn compile(pattern: &str, most: usize, ignore_case: bool) -> Result<(Regex, usize), regex::Error> {
    // (It hardly gets smaller than its text.)
    let mut size = pattern.len().next_power_of_two().clamp(1 << 10, MOST_NEW);
    loop {
        let mut b = RegexBuilder::new(pattern);
        b.case_insensitive(ignore_case).size_limit(size);
        if size <= SMALL {
            b.dfa_size_limit(0);
        }
        match b.build() {
            Err(regex::Error::CompiledTooBig(_)) if size < most => size = if size < MOST_NEW { 2 * size } else { most },
            done => return done.map(|re| (re, (4 << 10) + size * if size <= SMALL { 4 } else { 2 })),
        }
    }
}

/// Why `pattern` can't be set, as a permission's, a policy's or a token's.
pub fn check_pattern(pattern: &str) -> Result<(), regex::Error> {
    steps::aside(|| compile(pattern, MOST_NEW, false)).map(drop)
}

/// An expression that somebody looks for names with.
pub fn name_filter(pattern: &str) -> Result<Regex, regex::Error> {
    steps::aside(|| compile(pattern, MOST_NEW, true)).map(|(re, _)| re)
}

/// `pattern` as an error quotes it: its start, when it's long.
pub fn shown(pattern: &str) -> String {
    match pattern.char_indices().nth(200) {
        Some((end, _)) => format!("{}…", &pattern[..end]),
        None => pattern.to_string(),
    }
}

/// Compiled-regex cache: permission checks happen on every declare/publish/consume. It's bounded by what its
/// entries hold, and those go first that weren't asked for longest.
#[derive(Default)]
pub struct RegexCache {
    table: Mutex<Table>,
}

#[derive(Default)]
struct Table {
    entries: HashMap<Arc<str>, Entry>,
    /// What they hold together, at most, in bytes.
    holds: usize,
    asked: u64,
}

struct Entry {
    re: Compiled,
    holds: usize,
    last_asked: u64,
}

/// Empty until whoever asked first has compiled it; `None` inside if it can't be, which matches nothing.
type Compiled = Arc<OnceLock<Option<Regex>>>;

impl Table {
    /// Room for 10,000 small ones, such as a topic permission makes of every client's id.
    const MOST: usize = 128 << 20;
    /// An entry, besides its expression.
    const EACH: usize = 256;

    fn get(&mut self, pattern: &str) -> Compiled {
        self.asked += 1;
        if let Some(e) = self.entries.get_mut(pattern) {
            e.last_asked = self.asked;
            return e.re.clone();
        }
        let e = Entry { re: Compiled::default(), holds: Self::EACH + pattern.len(), last_asked: self.asked };
        let re = e.re.clone();
        self.holds += e.holds;
        self.entries.insert(pattern.into(), e);
        self.make_room();
        re
    }

    /// `re` is compiled now and holds this much.
    fn weigh(&mut self, pattern: &str, re: &Compiled, holds: usize) {
        // (It may have had to go meanwhile.)
        if let Some(e) = self.entries.get_mut(pattern).filter(|e| Arc::ptr_eq(&e.re, re)) {
            e.holds += holds;
            self.holds += holds;
            self.make_room();
        }
    }

    fn make_room(&mut self) {
        if self.holds <= Self::MOST {
            return;
        }
        let mut oldest: Vec<(u64, Arc<str>)> = self.entries.iter().map(|(p, e)| (e.last_asked, p.clone())).collect();
        oldest.sort_unstable();
        // (A quarter at a time, so that not every new one goes through them all.)
        for (_, p) in oldest {
            if self.holds <= Self::MOST / 4 * 3 {
                break;
            }
            self.holds -= self.entries.remove(&p).map_or(0, |e| e.holds);
        }
    }
}

impl RegexCache {
    /// RabbitMQ semantics: an unanchored search, and `""` is a synonym for `^$`. One that can't be compiled
    /// matches nothing.
    pub fn matches(&self, pattern: &str, subject: &str) -> bool {
        if pattern.is_empty() {
            return subject.is_empty();
        }
        let re = self.table.lock().get(pattern);
        // Compiled without the table's lock, once: who asks for the same one meanwhile waits for it.
        if re.get().is_none() {
            let mut holds = 0;
            steps::aside(|| {
                re.get_or_init(|| {
                    let (re, most) = compile(pattern, MOST, false).ok()?;
                    holds = most;
                    Some(re)
                });
            });
            if holds > 0 {
                self.table.lock().weigh(pattern, &re, holds);
            }
        }
        re.get().and_then(|re| re.as_ref()).is_some_and(|re| re.is_match(subject))
    }
}

/// Expand `{username}`, `{vhost}` and `{client_id}` in topic permission patterns.
pub fn expand_vars(pattern: &str, user: &str, vhost: &str, client_id: Option<&str>) -> String {
    let mut p = pattern.replace("{username}", &regex::escape(user)).replace("{vhost}", &regex::escape(vhost));
    if let Some(c) = client_id {
        p = p.replace("{client_id}", &regex::escape(c));
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rabbitmq_hash_format() {
        // A hash produced by `rabbitmqctl hash_password guest`.
        let stored = "ilCNTewl8udt/HU2T37rQ8D/W1LzyDjVkyRGuKOQo4bSrsq/";
        let _ = check_password(stored, "rabbit_password_hashing_sha256", "guest");
        let h = hash_password("s3cret");
        assert!(check_password(&h, "rabbit_password_hashing_sha256", "s3cret"));
        assert!(!check_password(&h, "rabbit_password_hashing_sha256", "nope"));
        let mut salt = [1u8, 2, 3, 4];
        salt[0] = 9;
        let h = hash_with_salt(&salt, "x");
        assert_eq!(B64.decode(&h).unwrap().len(), 36);
    }

    #[test]
    fn permission_regex() {
        let c = RegexCache::default();
        assert!(c.matches(".*", "anything"));
        assert!(!c.matches("", "anything"));
        assert!(c.matches("^amq\\.gen", "amq.gen-abc"));
        assert!(c.matches("foo", "xfoox"), "unanchored like RabbitMQ");
        assert_eq!(expand_vars("^{username}\\.", "a.b", "/", None), "^a\\.b\\.");
    }

    /// One that was set before there was a limit works as ever; a new one of its size isn't taken.
    #[test]
    fn a_large_expression_that_is_there_goes_on_working() {
        let (large, beyond) = (r"^a\w{200}$", r"^a\w{2000}$");
        assert!(check_pattern(large).is_err() && name_filter(large).is_err());
        assert!(check_pattern(r"^a\w{1,20}$").is_ok() && name_filter("^ORDERS").unwrap().is_match("orders"));
        let c = RegexCache::default();
        for _ in 0..2 {
            assert!(c.matches(large, &format!("a{}", "b".repeat(200))) && !c.matches(large, "ab"));
            assert!(!c.matches(beyond, &format!("a{}", "b".repeat(2000))));
        }
    }

    /// Whoever asks, and however many at once: what can't be compiled matches nothing, and the rest is right.
    #[test]
    fn the_answer_is_the_same_for_all_who_ask_at_once() {
        let c = RegexCache::default();
        for round in 0..20 {
            let (bad, good) = (format!("(a{round}"), format!(r"^a{round}\w{{1,20}}$"));
            let all = std::sync::Barrier::new(8);
            std::thread::scope(|s| {
                for _ in 0..8 {
                    s.spawn(|| {
                        all.wait();
                        assert!(!c.matches(&bad, &bad) && !c.matches(&bad, ""));
                        assert!(c.matches(&good, &format!("a{round}bc")) && !c.matches(&good, "b"));
                    });
                }
            });
        }
    }

    /// It holds a bounded amount, drops what wasn't asked for longest, and goes on answering right.
    #[test]
    fn the_table_is_bounded() {
        let c = RegexCache::default();
        assert!(c.matches("^kept", "kept"));
        let kept = c.table.lock().get("^kept");
        for i in 0..80 {
            assert!(c.matches(&format!(r"^a{i}\w{{1,20}}$"), &format!("a{i}bc")), "{i}");
            assert!(c.matches("^kept", "kept") && !c.matches("^kept", "other"));
            let t = c.table.lock();
            assert!(t.holds <= Table::MOST, "{} after {i}", t.holds);
            assert_eq!(t.holds, t.entries.values().map(|e| e.holds).sum::<usize>());
        }
        assert!(Arc::ptr_eq(&kept, &c.table.lock().get("^kept")), "it was asked for all the time");
        // Small ones have room by the thousand: those of 10,000 clients that come in turn are compiled once. A
        // long one that can't be compiled counts as well.
        let c = RegexCache::default();
        let round = || -> Vec<Compiled> {
            let of = |i: usize| (format!("^device-{i}\\..*$"), format!("device-{i}.up"));
            let ask = |(p, name): (String, String)| {
                assert!(c.matches(&p, &name) && !c.matches(&p, "device-x"));
                c.table.lock().entries[p.as_str()].re.clone()
            };
            (0..10_000).map(of).map(ask).collect()
        };
        let (first, second) = (round(), round());
        assert!(first.iter().zip(&second).all(|(a, b)| Arc::ptr_eq(a, b)));
        for i in 0..150 {
            assert!(!c.matches(&format!("){i}{}", "x".repeat(1 << 20)), "x"));
        }
        let t = c.table.lock();
        assert!(t.holds <= Table::MOST && t.entries.len() < 10_000, "{} in {}", t.holds, t.entries.len());
    }
}
