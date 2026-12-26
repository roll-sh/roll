//! What a pass proves (docs/code/proofs.md). A watched run says which files of its tree it read,
//! which it looked at, which directories it listed and which names it looked for and didn't find
//! ([`ci_watch::Report`]). Its pass then stands for every tree where all of those are the same:
//! the check would do exactly what it did.
//!
//! - A pass stands for nothing when the run reached the network after its setup, or when roll
//!   couldn't follow everything it did: it says why, and the check runs again.
//! - Paths the tree doesn't track (`node_modules`, `target`: built or installed, kept warm
//!   between runs) are named by the first part the tree doesn't have. A run on the kept state is
//!   a function of the tracked files it read and that state; so is the pass that stands for one.
//! - Checking a pass costs the files that differ between two trees, never the tree.
//! - Untrusted code's runs aren't watched, and never read or write a pass.

use crate::Result;
use crate::db::Db;
use code_sql::{OptionalExtension, params};
use code_store::{ChangesetId, FileDiff, Store};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS ci_proofs (
    repo_id TEXT NOT NULL,
    run INTEGER NOT NULL,
    check_name TEXT NOT NULL,
    landing INTEGER NOT NULL,
    standing INTEGER NOT NULL,
    spec TEXT NOT NULL,
    changeset TEXT NOT NULL,
    stage TEXT NOT NULL,
    at INTEGER NOT NULL,
    proof BLOB NOT NULL,
    runner TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (repo_id, run)
);
CREATE INDEX IF NOT EXISTS ci_proofs_newest ON ci_proofs (repo_id, check_name, landing, at);
"#;

/// The most paths one pass keeps: a run that used more than this proves nothing.
const MAX_PATHS: usize = 200_000;
/// The most a kept proof holds, compressed.
const MAX_BYTES: usize = 4 << 20;
/// How many of a check's newest passes are tried for a tree: older ones are rarely closer to it.
pub(super) const TRIED: usize = 8;
/// How many passes of each class (change heads', landings') a check keeps.
pub(super) const KEEP: usize = 32;

/// What a run used of its tree. Paths are the tree's, sorted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    /// Files whose contents it read.
    pub read: BTreeSet<String>,
    /// Files and directories it asked about without reading them.
    pub looked: BTreeSet<String>,
    /// Directories it listed (`""`: the root).
    pub listed: BTreeSet<String>,
    /// Names it looked for that the tree doesn't have, each cut at its first missing part.
    pub absent: BTreeSet<String>,
    /// Addresses it reached after its setup.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub network: Vec<String>,
    /// Why roll couldn't follow everything it did.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lost: Vec<String>,
}

/// A path that differs between a pass's tree and another, and how.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Differs {
    Changed,
    Added,
    Removed,
}

impl Differs {
    pub fn of(d: &FileDiff) -> Differs {
        match (d.old_oid, d.new_oid) {
            (None, _) => Differs::Added,
            (_, None) => Differs::Removed,
            _ => Differs::Changed,
        }
    }

    fn said(self) -> &'static str {
        match self {
            Differs::Changed => "changed",
            Differs::Added => "was added",
            Differs::Removed => "was removed",
        }
    }
}

fn parent(p: &str) -> Option<&str> {
    if p.is_empty() { None } else { Some(p.rsplit_once('/').map_or("", |(d, _)| d)) }
}

impl Proof {
    /// What `report` says of `cs`'s tree. Reads the directories it names, each once.
    pub fn of(store: &Store, repo: &str, cs: &ChangesetId, report: ci_watch::Report) -> anyhow::Result<Proof> {
        let mut p = Proof { network: report.network, lost: report.lost, ..Default::default() };
        p.network.sort();
        p.network.truncate(20);
        p.lost.truncate(5);
        if report.read.len() + report.looked.len() + report.listed.len() + report.missing.len() > MAX_PATHS {
            p.lost.push(format!("it used more than {MAX_PATHS} files"));
            return Ok(p);
        }
        // Each directory's names, once; `None`: not a directory of the tree.
        let mut dirs: HashMap<String, Option<BTreeSet<String>>> = HashMap::new();
        // The first part of `path` the tree doesn't have, or `None` when it has all of it.
        let mut absent = |path: &str| -> anyhow::Result<Option<String>> {
            let mut dir = String::new();
            for part in path.split('/').filter(|s| !s.is_empty()) {
                if !dirs.contains_key(&dir) {
                    let names = store.names(repo, cs, &dir)?;
                    dirs.insert(dir.clone(), names);
                }
                let here = if dir.is_empty() { part.to_string() } else { format!("{dir}/{part}") };
                if !dirs[&dir].as_ref().is_some_and(|n| n.contains(part)) {
                    return Ok(Some(here));
                }
                dir = here;
            }
            Ok(None)
        };
        for (paths, to) in [(report.read, 0), (report.looked, 1), (report.listed, 2), (report.missing, 3)] {
            for path in paths {
                match absent(&path)? {
                    Some(first) => p.absent.insert(first),
                    None => match to {
                        0 => p.read.insert(path),
                        2 => p.listed.insert(path),
                        // Missing, though the tree has it: the run removed it first.
                        _ => p.looked.insert(path),
                    },
                };
            }
        }
        // A file it read says more than that it looked at it.
        p.looked = p.looked.difference(&p.read).cloned().collect();
        Ok(p)
    }

    /// Why its pass can't stand for another run, if it can't.
    pub fn unfit(&self) -> Option<String> {
        if let Some(why) = self.lost.first() {
            return Some(format!("roll couldn't follow everything it did ({why})"));
        }
        if !self.network.is_empty() {
            let more = if self.network.len() > 1 { format!(" and {} more", self.network.len() - 1) } else { String::new() };
            return Some(format!("it used the network ({}{more}); if that's installing packages, move it to the check's setup", self.network[0]));
        }
        None
    }

    /// How many of the tree's files it used.
    pub fn files(&self) -> usize {
        self.read.len() + self.looked.len()
    }

    /// The first difference that touches what it used, or `None`: the pass holds. `then` and
    /// `now` say whether a directory is in the pass's tree and in the other.
    pub fn touched(&self, differs: &[(String, Differs)], then: impl Fn(&str) -> bool, now: impl Fn(&str) -> bool) -> Option<String> {
        for (path, how) in differs {
            let said = |what: &str| Some(format!("{path} {}{what}", how.said()));
            if self.read.contains(path) || self.looked.contains(path) {
                return said("");
            }
            if *how == Differs::Changed {
                continue;
            }
            if *how == Differs::Added {
                let mut at = Some(path.as_str());
                while let Some(p) = at.filter(|p| !p.is_empty()) {
                    if self.absent.contains(p) {
                        return said(", which it looked for");
                    }
                    at = parent(p);
                }
            }
            // The directories whose entries changed with it: its own, and each one that came or
            // went with it.
            let mut at = parent(path);
            while let Some(dir) = at {
                if self.listed.contains(dir) {
                    let shown = if dir.is_empty() { "the root" } else { dir };
                    return said(&format!(", and it lists {shown}"));
                }
                if dir.is_empty() || (then(dir) && now(dir)) {
                    break;
                }
                if self.looked.contains(dir) {
                    return said(&format!(", and it looks for {dir}"));
                }
                at = parent(dir);
            }
        }
        None
    }

    fn pack(&self) -> anyhow::Result<Vec<u8>> {
        Ok(zstd::bulk::compress(&serde_json::to_vec(self)?, 3)?)
    }

    fn unpack(b: &[u8]) -> anyhow::Result<Proof> {
        // What roll wrote itself: at most MAX_PATHS paths.
        let raw = zstd::stream::decode_all(b)?;
        Ok(serde_json::from_slice(&raw)?)
    }
}

/// A kept pass with what it used.
#[derive(Clone, Debug)]
pub struct Kept {
    pub run: i64,
    pub check: String,
    pub landing: bool,
    /// Whether it may stand for another run.
    pub standing: bool,
    /// Its check's `roll.toml` table, hashed.
    pub spec: String,
    pub changeset: String,
    pub stage: String,
    pub at: i64,
    pub proof: Proof,
    /// The owner's runner it ran on, whose word this is: it stands only for runs that would go
    /// to that same runner, while the repo has it enabled. `None`: roll's own.
    pub runner: Option<String>,
}

/// [`Kept`] as its row holds it.
#[derive(Clone, Debug)]
pub(crate) struct Packed {
    pub run: i64,
    pub check: String,
    pub landing: bool,
    pub standing: bool,
    pub spec: String,
    pub changeset: String,
    pub stage: String,
    pub at: i64,
    pub proof: Vec<u8>,
    /// Empty: roll's own.
    pub runner: String,
}

pub(super) const KEEP_ONE: &str =
    "INSERT INTO ci_proofs (repo_id, run, check_name, landing, standing, spec, changeset, stage, at, proof, runner) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (repo_id, run) DO NOTHING";

/// The newest few of a class stay, whatever their age: a change's receipt reads them.
pub(super) const KEEP_NEWEST: &str = "DELETE FROM ci_proofs WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 AND run NOT IN \
     (SELECT run FROM ci_proofs WHERE repo_id = ?1 AND check_name = ?2 AND landing = ?3 ORDER BY run DESC LIMIT ?4)";

const COLUMNS: &str = "run, check_name, landing, standing, spec, changeset, stage, at, proof, runner";

fn row(r: &code_sql::Row<'_>) -> code_sql::Result<(Kept, Vec<u8>)> {
    let k = Kept {
        run: r.get(0)?,
        check: r.get(1)?,
        landing: r.get::<_, i64>(2)? != 0,
        standing: r.get::<_, i64>(3)? != 0,
        spec: r.get(4)?,
        changeset: r.get(5)?,
        stage: r.get(6)?,
        at: r.get(7)?,
        proof: Proof::default(),
        runner: Some(r.get::<_, String>(9)?).filter(|r| !r.is_empty()),
    };
    Ok((k, r.get(8)?))
}

fn whole((mut k, b): (Kept, Vec<u8>)) -> Option<Kept> {
    match Proof::unpack(&b) {
        Ok(p) => {
            k.proof = p;
            Some(k)
        }
        // Unreadable: it proves nothing, and the check runs.
        Err(e) => {
            tracing::warn!(run = k.run, error = %format!("{e:#}"), "roll CI: a kept pass can't be read");
            None
        }
    }
}

impl Db {
    pub(crate) fn put_ci_proof(&self, repo: &str, k: &Kept) -> Result<()> {
        let mut proof = k.proof.clone();
        let mut bytes = proof.pack().map_err(crate::Error::Internal)?;
        let mut standing = k.standing;
        if bytes.len() > MAX_BYTES {
            proof = Proof { lost: vec!["the list of files it used is too long to keep".into()], ..Default::default() };
            bytes = proof.pack().map_err(crate::Error::Internal)?;
            standing = false;
        }
        let kept = Packed {
            run: k.run,
            check: k.check.clone(),
            landing: k.landing,
            standing,
            spec: k.spec.clone(),
            changeset: k.changeset.clone(),
            stage: k.stage.clone(),
            at: k.at,
            proof: bytes,
            runner: k.runner.clone().unwrap_or_default(),
        };
        self.ci.write(self.sql(), super::writes::Write::Proof { repo: repo.into(), kept: Box::new(kept) })?;
        Ok(())
    }

    /// A check's newest passes with this `spec` since `newer_than`; with `landing_only`, only a
    /// landing's. roll's own, and `runner`'s (the one this run would go to).
    pub(crate) fn ci_proofs(&self, repo: &str, check: &str, spec: &str, newer_than: i64, landing_only: bool, runner: Option<&str>) -> Result<Vec<Kept>> {
        let rows = self.sql().query(
            &format!("SELECT {COLUMNS} FROM ci_proofs WHERE repo_id = ? AND check_name = ? AND spec = ? AND at >= ? AND landing >= ? AND runner IN ('', ?) ORDER BY at DESC, run DESC LIMIT ?"),
            params![repo, check, spec, newer_than, landing_only as i64, runner.unwrap_or(""), TRIED as i64],
            row,
        )?;
        Ok(rows.into_iter().filter_map(whole).collect())
    }

    /// What one run used.
    pub(crate) fn ci_proof(&self, repo: &str, run: i64) -> Result<Option<Kept>> {
        Ok(self.sql().query_row(&format!("SELECT {COLUMNS} FROM ci_proofs WHERE repo_id = ? AND run = ?"), params![repo, run], row).optional()?.and_then(whole))
    }

    /// What tells one state of a repo's kept passes from another: the newest, and how many stand.
    pub(crate) fn ci_proofs_at(&self, repo: &str) -> Result<(i64, i64)> {
        let newest = self.sql().query_row("SELECT COALESCE(MAX(run), 0) FROM ci_proofs WHERE repo_id = ?", [repo], |r| r.get(0))?;
        let standing = self.sql().query_row("SELECT COUNT(*) FROM ci_proofs WHERE repo_id = ? AND standing = 1", [repo], |r| r.get(0))?;
        Ok((newest, standing))
    }

    /// The checks with a kept pass, by name.
    pub(crate) fn ci_proof_checks(&self, repo: &str, limit: usize) -> Result<Vec<String>> {
        Ok(self.sql().query("SELECT DISTINCT check_name FROM ci_proofs WHERE repo_id = ? ORDER BY check_name LIMIT ?", params![repo, limit as i64], |r| r.get(0))?)
    }

    /// A check's newest pass, one that stands first; with `spec`, only of that table.
    pub(crate) fn ci_proof_of_check(&self, repo: &str, check: &str, spec: Option<&str>) -> Result<Option<Kept>> {
        let found = match spec {
            Some(s) => self.sql().query_row(&format!("SELECT {COLUMNS} FROM ci_proofs WHERE repo_id = ? AND check_name = ? AND spec = ? ORDER BY standing DESC, run DESC LIMIT 1"), params![repo, check, s], row),
            None => self.sql().query_row(&format!("SELECT {COLUMNS} FROM ci_proofs WHERE repo_id = ? AND check_name = ? ORDER BY standing DESC, run DESC LIMIT 1"), params![repo, check], row),
        };
        Ok(found.optional()?.and_then(whole))
    }

    /// A pass that shouldn't have stood did: none of the check's does any more.
    pub(crate) fn distrust_ci_proofs(&self, repo: &str, check: &str) -> Result<()> {
        self.sql().execute("UPDATE ci_proofs SET standing = 0 WHERE repo_id = ? AND check_name = ?", params![repo, check])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_pass_holds_until_something_it_used_differs() {
        use Differs::*;
        let p = Proof { read: set(&["src/a.ts"]), looked: set(&["pkg", "tsconfig.json"]), listed: set(&["src"]), absent: set(&["src/a.js", "node_modules"]), ..Default::default() };
        let dirs = ["", "src", "docs", "pkg"];
        let had = |d: &str| dirs.contains(&d);
        let hit = |path: &str, how| p.touched(&[(path.to_string(), how)], had, had);
        assert_eq!(hit("docs/x.md", Changed), None);
        assert_eq!(hit("src/b.ts", Changed), None, "a file it only saw in a listing");
        assert_eq!(hit("src/a.ts", Changed).as_deref(), Some("src/a.ts changed"));
        assert_eq!(hit("tsconfig.json", Removed).as_deref(), Some("tsconfig.json was removed"));
        assert_eq!(hit("src/b.ts", Added).as_deref(), Some("src/b.ts was added, and it lists src"));
        assert_eq!(hit("docs/new.md", Added), None, "it never listed docs, nor the root");
        assert_eq!(hit("node_modules/x/i.js", Added).as_deref(), Some("node_modules/x/i.js was added, which it looked for"));
        // A new directory in one it lists is a new name there.
        assert_eq!(hit("src/deep/er/c.ts", Added).as_deref(), Some("src/deep/er/c.ts was added, and it lists src"));
        // Every file of a directory it asked for went.
        assert_eq!(p.touched(&[("pkg/x.ts".into(), Removed)], had, |d| d != "pkg").as_deref(), Some("pkg/x.ts was removed, and it looks for pkg"));
        assert_eq!(p.touched(&[("pkg/x.ts".into(), Removed)], had, had), None, "the directory is still there");
        assert_eq!(Proof::unpack(&p.pack().unwrap()).unwrap(), p);
    }

    #[test]
    fn a_run_that_reached_out_or_wasnt_followed_proves_nothing() {
        assert_eq!(Proof::default().unfit(), None);
        assert!(Proof { network: vec!["1.2.3.4:443".into()], ..Default::default() }.unfit().unwrap().contains("setup"));
        assert!(Proof { lost: vec!["x".into()], ..Default::default() }.unfit().is_some());
    }
}
