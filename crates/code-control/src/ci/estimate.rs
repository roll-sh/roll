//! What a repo would save (docs/code/proofs.md, "The estimate"): each check's last watched pass,
//! held against the default branch's own last landings. A landing needs a check when it changes
//! something that pass used. Nothing runs for it and it decides nothing.

use super::proof::Kept;
use super::{Differs, RollTomlAt, canonical, on_preview, spec_id};
use crate::apart::off;
use crate::model::RepoRow;
use crate::places::{Asker, WAITS};
use crate::review::pattern::{Pattern, any_match};
use crate::settings::{CheckRule, FILE, MAX_CHECKS};
use crate::{Code, Error, Result, cs_id};
use code_store::{ChangesetId, LogQuery};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// The landings looked at, and what looking may cost: files read and time spent.
const LANDINGS: usize = 200;
const MAX_FILES: usize = 100_000;
const MAX_TIME: Duration = Duration::from_secs(8);

/// The last answer per repo, by what it was worked out from.
type Cache = parking_lot::Mutex<HashMap<String, (Key, Arc<Value>)>>;
static ANSWERS: LazyLock<Cache> = LazyLock::new(Default::default);
type Key = (ChangesetId, i64, i64);

/// One check, and what says when it's needed.
struct Subject {
    name: String,
    patterns: Vec<Pattern>,
    kept: Option<Kept>,
    /// Why it runs whatever changes.
    always: Option<String>,
    needed: usize,
}

struct Landing {
    differs: Vec<(String, Differs)>,
    cs: ChangesetId,
    parent: Option<ChangesetId>,
}

impl Code {
    /// `GET …/ci/estimate`: of the default branch's last landings, how many each check was needed
    /// for, against running every check on every one.
    pub(crate) async fn ci_estimate(self: &Arc<Self>, asker: &Asker, r: &RepoRow) -> Result<Value> {
        let Some(head) = self.head(r)? else { 
            let none = json!({ "runs": 0, "ms": 0 });
            return Ok(json!({ "repo": r.full_name(), "head": null, "landings": 0, "cut_short": false, "since": null, "declares": false, "checks": [], "every": none, "needed": none, "saved_nanos": null }));
        };
        let (newest, standing) = self.db.ci_proofs_at(&r.id)?;
        let key = (head, newest, standing);
        let kept = || ANSWERS.lock().get(&r.id).filter(|(k, _)| *k == key).map(|(_, v)| (**v).clone());
        if let Some(v) = kept() {
            return Ok(v);
        }
        let place = self.slow.take(asker, WAITS).await?;
        // (Somebody before us in the line may have asked the same.)
        if let Some(v) = kept() {
            return Ok(v);
        }
        let text = match self.roll_toml_at(&r.id, &head).await.map_err(Error::Internal)? {
            RollTomlAt::Text(t) => t,
            _ => String::new(),
        };
        let declared: BTreeMap<String, String> = text
            .parse::<toml::Table>()
            .ok()
            .and_then(|t| t.get("checks")?.as_table().cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|(n, t)| (n, canonical(&serde_json::to_value(t).unwrap_or(Value::Null))))
            .collect();
        let rules = self.settings(r).await.ci.checks.clone();
        let (code, repo) = (self.clone(), r.clone());
        // Reads trees: off the async threads.
        off(move || {
            let _place = place;
            let v = code.estimate(&repo, &head, &declared, &rules)?;
            let mut cache = ANSWERS.lock();
            if cache.len() > 1000 {
                cache.clear();
            }
            cache.insert(repo.id, (key, Arc::new(v.clone())));
            Ok(v)
        })
        .await
    }

    fn estimate(&self, r: &RepoRow, head: &ChangesetId, declared: &BTreeMap<String, String>, rules: &BTreeMap<String, CheckRule>) -> Result<Value> {
        // A repo whose checks are still a change's: what they used there.
        let names: Vec<String> = if declared.is_empty() { self.db.ci_proof_checks(&r.id, MAX_CHECKS)? } else { declared.keys().cloned().collect() };
        let mut subjects = Vec::new();
        for name in names {
            let spec = declared.get(&name);
            let rule = rules.get(&name).cloned().unwrap_or_default();
            let kept = self.db.ci_proof_of_check(&r.id, &name, spec.map(|s| spec_id(s)).as_deref())?;
            let always = if spec.is_some_and(|s| on_preview(s)) {
                Some("it runs on each change's preview".to_string())
            } else if !rule.reuse {
                Some("its passes are never reused (reuse = false)".to_string())
            } else {
                kept.as_ref().and_then(|k| k.proof.unfit())
            };
            let patterns = rule.paths.iter().filter_map(|p| Pattern::new(p)).collect();
            subjects.push(Subject { name, patterns, kept, always, needed: 0 });
        }

        let started = Instant::now();
        let log = self.store.log(&r.id, head, &LogQuery { limit: LANDINGS, ..Default::default() })?;
        let (mut looked, mut files, mut since) = (0usize, 0usize, None);
        for info in &log {
            if looked > 0 && (files > MAX_FILES || started.elapsed() > MAX_TIME) {
                break;
            }
            let diff = self.store.diff(&r.id, &info.id)?;
            files += diff.len();
            let l = Landing { differs: diff.iter().map(|d| (d.path.as_str().to_string(), Differs::of(d))).collect(), cs: info.id, parent: info.parents.first().copied() };
            for s in &mut subjects {
                s.needed += usize::from(self.needed(&r.id, s, &l));
            }
            looked += 1;
            since = Some(json!(info.committer.time()));
        }

        let stats = self.db.ci_stats(&r.id)?;
        let mut mean = BTreeMap::new();
        for s in &subjects {
            let ms = match stats.get(&s.name).filter(|s| s.runs > 0) {
                Some(s) => Some(s.mean_ms),
                // No history while the default branch doesn't declare it: the watched run's own.
                None => match &s.kept {
                    Some(k) => self.db.ci_run(&r.id, k.run)?.and_then(|r| r.running_ms).map(|ms| ms.max(0) as u64),
                    None => None,
                },
            };
            mean.insert(s.name.clone(), ms);
        }
        let known = |s: &Subject| s.kept.is_some() || s.always.is_some() || !s.patterns.is_empty();
        let (mut every, mut needed, mut every_ms, mut needed_ms) = (0u64, 0u64, 0u64, 0u64);
        for s in subjects.iter().filter(|s| known(s)) {
            every += looked as u64;
            needed += s.needed as u64;
            let ms = mean[&s.name].unwrap_or(0);
            every_ms += ms * looked as u64;
            needed_ms += ms * s.needed as u64;
        }
        // At what this repo has paid for a run's time; `None` where it paid nothing.
        let saved = self.db.ci_price(&r.id)?.map(|(nanos, ms)| ((every_ms - needed_ms) as i128 * nanos as i128 / ms as i128) as i64);
        Ok(json!({
            "repo": r.full_name(),
            "head": cs_id(head),
            "landings": looked,
            // Fewer than asked for: looking was cut short, not the history.
            "cut_short": looked < log.len(),
            "since": since,
            "declares": !declared.is_empty(),
            "checks": subjects.iter().map(|s| json!({
                "name": s.name,
                "known": known(s),
                "needed": known(s).then_some(s.needed),
                "mean_ms": mean[&s.name],
                "always_runs": s.always,
                "from_run": s.kept.as_ref().map(|k| k.run),
            })).collect::<Vec<_>>(),
            "every": { "runs": every, "ms": every_ms },
            "needed": { "runs": needed, "ms": needed_ms },
            "saved_nanos": saved,
        }))
    }

    fn needed(&self, repo: &str, s: &Subject, l: &Landing) -> bool {
        // What the checks are changed with it: every one runs.
        if s.always.is_some() || l.differs.iter().any(|(p, _)| p == FILE) {
            return true;
        }
        if !s.patterns.is_empty() && !l.differs.iter().any(|(p, _)| any_match(&s.patterns, p)) {
            return false;
        }
        let Some(k) = &s.kept else { return true };
        let is_dir = |cs: Option<&ChangesetId>, dir: &str| cs.is_some_and(|cs| self.store.entry(repo, cs, dir).ok().flatten().is_some_and(|e| e.is_tree()));
        k.proof.touched(&l.differs, |d| is_dir(l.parent.as_ref(), d), |d| is_dir(Some(&l.cs), d)).is_some()
    }
}
