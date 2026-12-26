//! How likely a change is to break something its checks won't see (docs/code/proofs.md, "Risk"):
//! a level and the reasons for it, from facts roll has. No model is asked, and the same facts
//! always give the same answer. It decides nothing about landing. It says where a second look
//! ([`super::look`]) is worth its cost.

use super::history::{Stats, prefixes_of};
use crate::settings::FILE;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Low,
    Medium,
    High,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Risk {
    pub level: Level,
    /// Most telling first; empty when nothing stands out.
    pub reasons: Vec<String>,
}

/// What's known of a change, from its receipt and the repo's history.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// Every path it changes.
    pub paths: Vec<String>,
    pub tests: TestEdits,
    /// Code files no check used; `None` when that isn't known.
    pub unchecked: Option<usize>,
    pub has_checks: bool,
    /// The first protected path (`[ci] strict`) it touches.
    pub protected: Option<String>,
    /// A path it touches that a revert put back lately.
    pub reverted: Option<String>,
}

/// Tests a change edits or removes: the exam its author also changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct TestEdits {
    pub edited: Vec<String>,
    pub removed: Vec<String>,
}

/// Files a check has nothing to run on: prose, pictures, and what git and hosts read themselves.
pub fn no_code(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("md" | "txt" | "rst" | "adoc" | "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "ico" | "pdf"))
        || matches!(name, "LICENSE" | "NOTICE" | "AUTHORS" | "CODEOWNERS" | ".gitignore" | ".gitattributes" | ".mailmap" | ".editorconfig")
}

/// A test by the names the common languages and frameworks give them.
pub fn is_test(path: &str) -> bool {
    if no_code(path) {
        return false;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    if parts.iter().any(|p| matches!(*p, "test" | "tests" | "__tests__" | "spec" | "specs" | "e2e")) {
        return true;
    }
    let (stem, _) = name.rsplit_once('.').unwrap_or((name, ""));
    let lower = stem.to_ascii_lowercase();
    lower.ends_with(".test")
        || lower.ends_with(".spec")
        || lower.ends_with("_test")
        || lower.ends_with("_tests")
        || lower.ends_with("_spec")
        || lower.starts_with("test_")
        // JUnit and xUnit classes: `LoginTest`, never `latest`.
        || stem.ends_with("Test")
        || stem.ends_with("Tests")
        || stem.ends_with("Spec")
}

fn migration(path: &str) -> bool {
    path.ends_with(".sql") || path.split('/').any(|p| matches!(p, "migrations" | "migrate"))
}

fn dependencies(path: &str) -> bool {
    matches!(
        path.rsplit('/').next().unwrap_or(path),
        "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock" | "bun.lock" | "Cargo.lock" | "go.sum" | "poetry.lock" | "uv.lock" | "Gemfile.lock" | "composer.lock" | "requirements.txt"
    )
}

/// A prefix whose changes failed a check at least this often counts...
const SHAKY_PER_CENT: u32 = 20;
/// ...once it was seen this many times.
const SHAKY_MIN_RUNS: u32 = 5;

/// Where changes like this one failed before: the worst prefix, and how often.
fn shaky(paths: &[String], stats: &BTreeMap<String, Stats>) -> Option<(String, String, u32, u32)> {
    let touched = prefixes_of(paths);
    stats
        .iter()
        .flat_map(|(check, s)| s.prefixes.iter().map(move |(p, [runs, failures])| (check, p, *failures, *runs)))
        .filter(|(_, p, failures, runs)| touched.contains(p) && *runs >= SHAKY_MIN_RUNS && failures * 100 >= runs * SHAKY_PER_CENT)
        .max_by(|a, b| (a.2 * b.3).cmp(&(b.2 * a.3)).then_with(|| b.1.cmp(a.1)))
        .map(|(c, p, f, r)| (c.clone(), p.clone(), f, r))
}

pub fn risk(f: &Facts, stats: &BTreeMap<String, Stats>) -> Risk {
    let code = f.paths.iter().filter(|p| !no_code(p)).count();
    if code == 0 {
        return Risk { level: Level::Low, reasons: Vec::new() };
    }
    let n = |n: usize, one: &str, many: &str| if n == 1 { format!("1 {one}") } else { format!("{n} {many}") };
    let mut found: Vec<(u32, String)> = Vec::new();
    if let Some(p) = f.protected.as_ref().filter(|p| !p.is_empty()) {
        // The owner said so: enough on its own.
        found.push((5, format!("it touches a protected path ({p})")));
    }
    if !f.tests.removed.is_empty() {
        found.push((3, format!("it removes {}", n(f.tests.removed.len(), "test file", "test files"))));
    }
    if let Some(p) = &f.reverted {
        found.push((3, format!("a change to {p} was reverted lately")));
    }
    if !f.has_checks {
        found.push((3, "no check runs on it".into()));
    } else if let Some(u) = f.unchecked.filter(|u| *u > 0) {
        found.push((2, format!("no check uses {}", n(u, "of its files", "of its files"))));
    }
    if let Some(p) = f.paths.iter().find(|p| migration(p)) {
        found.push((2, format!("it changes a database migration ({p})")));
    }
    if let Some((check, prefix, failures, runs)) = shaky(&f.paths, stats) {
        found.push((2, format!("{check} failed for {failures} of the last {runs} changes under {prefix}")));
    }
    if !f.tests.edited.is_empty() && code > f.tests.edited.len() {
        found.push((1, format!("it edits {} along with the code", n(f.tests.edited.len(), "existing test file", "existing test files"))));
    }
    if let Some(p) = f.paths.iter().find(|p| dependencies(p)) {
        found.push((1, format!("it changes dependencies ({p})")));
    }
    if f.paths.iter().any(|p| p == FILE) {
        found.push((1, format!("it changes {FILE}")));
    }
    match code {
        100.. => found.push((2, format!("it changes {code} code files"))),
        20..100 => found.push((1, format!("it changes {code} code files"))),
        _ => {}
    }
    let score: u32 = found.iter().map(|(s, _)| s).sum();
    found.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
    let level = match score {
        0..=1 => Level::Low,
        2..=4 => Level::Medium,
        _ => Level::High,
    };
    Risk { level, reasons: found.into_iter().map(|(_, r)| r).collect() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(paths: &[&str]) -> Facts {
        Facts { paths: paths.iter().map(|p| p.to_string()).collect(), has_checks: true, unchecked: Some(0), ..Default::default() }
    }

    #[test]
    fn it_follows_the_facts_and_says_why() {
        let none = BTreeMap::new();
        assert_eq!(risk(&facts(&["docs/a.md", "logo.png"]), &none), Risk { level: Level::Low, reasons: vec![] }, "a copy edit");
        assert_eq!(risk(&facts(&["src/a.ts"]), &none).level, Level::Low);
        let mut f = facts(&["src/a.ts", "src/a.test.ts"]);
        f.unchecked = Some(1);
        f.tests.edited = vec!["src/a.test.ts".into()];
        let r = risk(&f, &none);
        assert_eq!((r.level, r.reasons.len()), (Level::Medium, 2), "{r:?}");
        f.tests.removed = vec!["src/b.test.ts".into()];
        let r = risk(&f, &none);
        assert_eq!((r.level, r.reasons[0].as_str()), (Level::High, "it removes 1 test file"), "the most telling first");
        let mut s = Stats::default();
        s.prefixes.insert("src".into(), [10, 4]);
        assert_eq!(risk(&facts(&["src/a.ts"]), &BTreeMap::from([("test".to_string(), s)])).reasons, ["test failed for 4 of the last 10 changes under src"]);
    }

    #[test]
    fn tests_are_told_by_their_names() {
        for p in ["src/a.test.ts", "tests/a.rs", "pkg/a_test.go", "test_a.py", "src/LoginTest.java", "app/__tests__/x.js", "spec/a_spec.rb"] {
            assert!(is_test(p), "{p}");
        }
        for p in ["src/latest.ts", "src/contest.py", "tests/README.md", "src/a.ts", "attest.go"] {
            assert!(!is_test(p), "{p}");
        }
    }
}
