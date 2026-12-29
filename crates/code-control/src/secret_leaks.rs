//! Leaked secrets don't land (docs/secrets.md): a change whose added lines hold the value of a
//! secret in its repo's workspace project is blocked with `secret_leak`. The lines a change adds
//! since its merge base are cut into candidate tokens, roll secrets matches them by fingerprint
//! ([`crate::SecretEnv::leaks`]), and the answer is cached per (repo, head) with the merge base it
//! was found from, as review facts are. Blockers name keys and environments, never a value or a line.
//!
//! The same pass finds credentials roll secrets doesn't hold yet (`roll_auth::credentials::find_all`:
//! AWS, GitHub, Slack, Stripe, Google, Anthropic, OpenAI keys, private keys, roll's tokens) in the
//! added lines: one that isn't a stored value, isn't obviously a placeholder
//! (`credentials::placeholder`) and isn't in the repo's `.roll/secrets-allow` (read from the default
//! branch's head) is a `secret_unstored` notice naming its kind, path and line, or a blocker when
//! the default branch's `roll.toml` says `[secrets] unstored_credentials = "block"`. It works
//! without roll secrets too (then nothing counts as stored).
//!
//! A scan ([`Code::scan_leaks`], `GET …/repos/{owner}/{name}/leaks`, for the repo's managers)
//! checks the default branch's whole head tree the same way, for values that landed before the
//! repo was on a project's canvas or before the secret was set, and says where: path and line,
//! never the value.

use crate::change_reads::Reads;
use crate::model::{Blocker, Change, ChangeState, RepoRow};
use crate::{Code, Result};
use code_store::{ChangesetId, EntryKind, Mode};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// The most candidate tokens checked per change.
const MAX_CANDIDATES: usize = 20_000;
/// Added lines longer than this (bytes) are skipped: minified or generated text.
const MAX_LINE: usize = 4096;
/// Files larger than this (bytes, either side) aren't diffed.
pub(crate) const MAX_FILE: u64 = 1 << 20;

/// The most files a scan reads, the most candidates it checks, and how many go to roll secrets at
/// once.
const SCAN_FILES: usize = 20_000;
const SCAN_CANDIDATES: usize = 200_000;
const SCAN_BATCH: usize = 20_000;
/// The most files and folders a scan looks at to find them.
const SCAN_ENTRIES: usize = 200_000;
/// Places reported per value.
const SCAN_PLACES: usize = 5;
/// The most a scan reads (file bytes for the head, patch bytes for history) and keeps as
/// candidates, whatever a repo holds.
const SCAN_BYTES: usize = 256 << 20;
const SCAN_CANDIDATE_BYTES: usize = 32 << 20;
/// Scans running at once on a server: each reads a lot.
static SCANS: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| tokio::sync::Semaphore::new(2));

/// Candidates once each, with the first few places each is at, within the byte budgets.
struct Candidates<P> {
    index: HashMap<String, usize>,
    places: Vec<Vec<P>>,
    read: usize,
    kept: usize,
}

impl<P> Candidates<P> {
    fn new() -> Self {
        Candidates { index: HashMap::new(), places: Vec::new(), read: 0, kept: 0 }
    }

    /// Note `bytes` read; false once a budget is spent.
    fn read(&mut self, bytes: usize) -> bool {
        self.read += bytes;
        self.read <= SCAN_BYTES && self.kept <= SCAN_CANDIDATE_BYTES && self.index.len() < SCAN_CANDIDATES
    }

    fn add(&mut self, c: String, at: impl FnOnce() -> P) {
        let n = self.index.len();
        let len = c.len();
        let i = *self.index.entry(c).or_insert_with(|| n);
        if i == n {
            self.kept += len;
            self.places.push(Vec::new());
        }
        if self.places[i].len() < SCAN_PLACES {
            self.places[i].push(at());
        }
    }

    /// The candidates in index order (moved, not copied).
    fn candidates(&mut self) -> Vec<String> {
        let mut out = vec![String::new(); self.index.len()];
        for (c, i) in self.index.drain() {
            out[i] = c;
        }
        out
    }
}
/// The most first-parent commits a history scan walks.
pub const SCAN_HISTORY_MAX: usize = 1000;

/// Where a secret's value sits in the default branch.
#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct Found {
    pub key: String,
    pub environment: String,
    /// The secret's folder in its environment.
    pub folder: String,
    pub path: String,
    /// 1-based.
    pub line: usize,
}

/// A scan of the default branch's head for secrets' values.
#[derive(Debug, Default, Serialize)]
pub struct LeakScan {
    /// The changeset scanned (none if nothing has landed).
    pub head: Option<String>,
    pub files: usize,
    pub found: Vec<Found>,
    /// Files not read, and why (over 1 MiB).
    pub skipped: Vec<String>,
    /// The scan stopped at its file or candidate limit: what's past it wasn't checked.
    pub truncated: bool,
    /// With `history`: the commits (first parent, newest first) that added a value, whether or
    /// not it's still there. A value in history is out: rotate it.
    pub history: Vec<InHistory>,
    /// How many commits the history scan read.
    pub commits: usize,
}

/// A commit that added a secret's value.
#[derive(Debug, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct InHistory {
    pub key: String,
    pub environment: String,
    pub folder: String,
    pub changeset: String,
    pub path: String,
}

/// What a change's added lines hold, per head.
#[derive(Default)]
pub(crate) struct LeakFacts {
    /// Every secret whose value it adds.
    leaks: Vec<crate::FoundLeak>,
    /// The credentials it adds that roll secrets doesn't hold, in order (placeholders left out;
    /// the allow-list is applied when they're shown, as it can change without the change moving).
    pub(crate) unstored: Vec<Unstored>,
    /// Its diff couldn't be read: nothing is known, so under `block` that's a blocker.
    unread: bool,
    /// Something failed (the diff, or roll secrets' lookup, when every credential counts as
    /// unstored): the next prepare tries again.
    retry: bool,
    /// roll secrets couldn't say which values it holds.
    unasked: bool,
    /// Unread because what it changes isn't known ([`crate::review::MergeBase::TooFar`]).
    too_far: bool,
}
pub(crate) type Leaks = Arc<LeakFacts>;

/// A credential a change adds that roll secrets doesn't hold: never its value.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unstored {
    pub(crate) kind: &'static str,
    pub(crate) path: String,
    /// 1-based, in the change's version of the file.
    pub(crate) line: usize,
    pub(crate) fingerprint: String,
    /// The key it would be stored as (`credentials::suggested_key`).
    pub(crate) key: String,
}

impl Unstored {
    /// Whether the default branch's `.roll/secrets-allow` keeps it, by fingerprint or path.
    pub(crate) fn allowed(&self, allow: &roll_auth::credentials::Allow) -> bool {
        allow.fingerprints.contains(&self.fingerprint) || code_review::glob::any(&allow.paths, &self.path)
    }
}

/// A credential found in a change's added lines, before roll secrets is asked about it.
struct Added {
    value: String,
    /// An AWS access key id's secret access key, when one is next to it (for its validity check).
    pair: Option<String>,
    unstored: Unstored,
}

/// The most credentials kept per change, and the most shown (the rest are counted).
const MAX_UNSTORED: usize = 200;
const UNSTORED_SHOWN: usize = 20;
/// (key, environments that lack it) of every environment variable a change starts reading.
pub(crate) type Missing = Arc<Vec<(String, Vec<String>)>>;
/// The most variable names a change's reads are looked up for.
const MAX_ENV_READS: usize = 200;

impl Code {
    /// Make sure [`leak_blockers`](Self::leak_blockers) knows whether `c`'s head adds a
    /// secret's value. Without roll secrets only the credentials are looked for (none counts as
    /// stored). An error is logged and tried again next time, and fails closed for credentials:
    /// a diff that can't be read is marked unread, and when roll secrets can't say which values
    /// it holds, every credential counts as unstored and the change waits until it can.
    /// `false`: its head couldn't be read, so nothing is known, and it isn't to land.
    pub(crate) async fn prepare_leaks(&self, r: &RepoRow, c: &Change) -> bool {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) {
            return true;
        }
        match self.store.resolve(&r.id, &c.head) {
            Ok(Some(head)) => self.look_for_leaks(r, c, head).await,
            Ok(None) => {}
            Err(e) => {
                tracing::warn!(change = %c.id, error = %e, "reading a change's head");
                return false;
            }
        }
        true
    }

    async fn look_for_leaks(&self, r: &RepoRow, c: &Change, head: ChangesetId) {
        let secrets = self.secret_env.get().cloned();
        let key = (r.id.clone(), head);
        let unread = |e: &dyn std::fmt::Display, mb: Option<ChangesetId>| {
            tracing::warn!(change = %c.id, error = %e, "checking a change for leaked secrets");
            self.leak_facts.put(key.clone(), (mb, Arc::new(LeakFacts { unread: true, retry: true, ..Default::default() })));
        };
        let base = match self.merge_base_of(r, &head) {
            Ok(base) => base,
            Err(e) => return unread(&e, None),
        };
        let mb = base.id();
        if self.leak_facts.get(&key).is_some_and(|(at, f)| at == mb && !f.retry) {
            return;
        }
        let (mut candidates, reads, added) = match self.added_candidates(r, base, &head).await {
            Ok(Some(found)) => found,
            // A part of the diff would pass what the rest adds: nothing is known.
            Ok(None) => {
                self.leak_facts.put(key, (mb, Arc::new(LeakFacts { unread: true, too_far: true, ..Default::default() })));
                return;
            }
            Err(e) => return unread(&e, mb),
        };
        let Some(secrets) = secrets else {
            let unstored = added.into_iter().map(|a| a.unstored).collect();
            self.leak_facts.put(key, (mb, Arc::new(LeakFacts { unstored, ..Default::default() })));
            return;
        };
        let repo = r.id.clone();
        // The variables it starts reading that an environment lacks: a notice, never a blocker.
        match if reads.is_empty() { Ok(Vec::new()) } else { secrets.missing(&r.full_name(), reads.into_iter().collect()).await } {
            Ok(missing) => self.env_facts.put(key.clone(), (mb, Arc::new(missing))),
            Err(e) => tracing::warn!(change = %c.id, error = %e, "checking a change's environment variables"),
        }
        // The credentials go with the candidates: one roll secrets holds is a `secret_leak`.
        let mut index: HashMap<String, usize> = candidates.iter().enumerate().map(|(i, c)| (c.clone(), i)).collect();
        let at: Vec<usize> = added
            .iter()
            .map(|a| {
                *index.entry(a.value.clone()).or_insert_with(|| {
                    candidates.push(a.value.clone());
                    candidates.len() - 1
                })
            })
            .collect();
        let found = if candidates.is_empty() { Ok(Vec::new()) } else { secrets.leaks(&r.full_name(), candidates).await };
        match found {
            Ok(found) => {
                let stored: HashSet<usize> = found.iter().map(|l| l.index).collect();
                let mut leaks: Vec<crate::FoundLeak> = found.into_iter().map(|l| crate::FoundLeak { index: 0, ..l }).collect();
                leaks.sort_by(|a, b| (&a.key, &a.environment, &a.folder).cmp(&(&b.key, &b.environment, &b.folder)));
                leaks.dedup();
                let unstored: Vec<Added> = added.into_iter().zip(at).filter(|(_, i)| !stored.contains(i)).map(|(a, _)| a).collect();
                // Only the repo's own changes: a fork's would make the notice an oracle for whether
                // anyone's credential works, at the project's expense.
                if c.trusted {
                    self.check_validity(&repo, &r.full_name(), &secrets, &unstored);
                }
                let unstored = unstored.into_iter().map(|a| a.unstored).collect();
                self.leak_facts.put(key, (mb, Arc::new(LeakFacts { leaks, unstored, ..Default::default() })));
            }
            // Finding credentials needs nothing from roll secrets: they all count as unstored
            // until the lookup answers (a `secret_leak` is found then).
            Err(e) => {
                tracing::warn!(change = %c.id, error = %e, "checking a change for leaked secrets");
                let unstored = added.into_iter().map(|a| a.unstored).collect();
                self.leak_facts.put(key, (mb, Arc::new(LeakFacts { unstored, retry: true, unasked: true, ..Default::default() })));
            }
        }
    }

    /// Ask roll secrets' validity checks (docs/secrets.md, "Is it live?") about the credentials in
    /// `found` whose kind a provider can be asked about and that no fresh answer covers, in
    /// background work: the answers land in `validity_facts`, and the notices show them from then
    /// on. The values go only to roll secrets (which sends each to its provider when the project
    /// has the checks on) and are dropped when it answers.
    fn check_validity(&self, repo_id: &str, repo: &str, secrets: &Arc<dyn crate::SecretEnv>, found: &[Added]) {
        let now = now_ms();
        let probes: Vec<(String, Option<String>)> = found
            .iter()
            .filter(|a| roll_auth::credentials::VERIFIABLE.contains(&a.unstored.kind))
            .filter(|a| !self.validity_facts.get(&(repo_id.to_string(), a.unstored.fingerprint.clone())).is_some_and(|v| fresh(&v, now)))
            .map(|a| (a.value.clone(), a.pair.clone()))
            .collect();
        if probes.is_empty() {
            return;
        }
        let (secrets, facts, repo_id, repo) = (secrets.clone(), self.validity_facts.clone(), repo_id.to_string(), repo.to_string());
        tokio::spawn(async move {
            match secrets.validity(&repo, probes).await {
                Ok(answers) => {
                    for v in answers {
                        facts.put((repo_id.clone(), v.fingerprint.clone()), v);
                    }
                }
                Err(e) => tracing::warn!(repo = %repo, error = %e, "checking whether a change's credentials work"),
            }
        });
    }

    /// One `secret_leak` blocker per key whose value `c` adds (from what
    /// [`prepare_leaks`](Self::prepare_leaks) last found for its head).
    pub(crate) fn leak_blockers(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Vec<Blocker> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) || self.secret_env.get().is_none() {
            return Vec::new();
        }
        let head = match reads.head(self, r, c) {
            Ok(Some(head)) => head,
            Ok(None) => return Vec::new(),
            Err(_) => return vec![crate::review::unread("its head")],
        };
        let Some((_, leaks)) = self.leak_facts.get(&(r.id.clone(), head)) else { return Vec::new() };
        if leaks.unasked {
            return vec![Blocker::new(crate::review::UNASKED, "couldn't ask roll secrets whether it adds a secret's value: try again in a moment")];
        }
        let mut by_key: BTreeMap<&str, Vec<&crate::FoundLeak>> = BTreeMap::new();
        for l in leaks.leaks.iter() {
            by_key.entry(&l.key).or_default().push(l);
        }
        by_key
            .into_iter()
            .map(|(key, found)| {
                let mut envs: Vec<String> = found.iter().map(|l| l.environment.clone()).collect();
                envs.dedup();
                let mut rotate: Vec<crate::model::RotateAt> = found.iter().filter(|l| l.rotatable).map(|l| crate::model::RotateAt { environment: l.environment.clone(), folder: l.folder.clone() }).collect();
                rotate.dedup();
                Blocker { rotate, ..Blocker::secret("secret_leak", format!("adds the value of {key} ({}): rotate it and remove it from the change", envs.join(", ")), key, envs) }
            })
            .collect()
    }

    /// One `secret_unstored` finding per credential `c` adds that roll secrets doesn't hold and the
    /// default branch's `.roll/secrets-allow` doesn't allow (from what
    /// [`prepare_leaks`](Self::prepare_leaks) last found): the ones that block (`blockers`), or
    /// the ones that are notices. All are notices by default; under `[secrets]
    /// unstored_credentials = "block"` they block, except one its provider said is revoked or
    /// invalid (a fresh validity result, on a change of the repo's own), which stays a notice:
    /// unknown and live ones block. The first [`UNSTORED_SHOWN`], then one that counts the rest.
    /// Kind, path and line, never the value. Under `block`, a head whose diff couldn't be read is
    /// a blocker too (an admin may land over it).
    /// `validity` is one [`Validity`] reading for the request, so its blockers and notices never
    /// disagree about a check that answered between them.
    pub(crate) fn unstored_findings(&self, r: &RepoRow, c: &Change, settings: &crate::settings::Settings, blockers: bool, validity: &Validity, reads: &Reads) -> Vec<Blocker> {
        let block = settings.secrets.unstored_credentials == crate::settings::Unstored::Block;
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) || (blockers && !block) {
            return Vec::new();
        }
        let head = match reads.head(self, r, c) {
            Ok(Some(head)) => head,
            Err(_) if blockers => return vec![crate::review::unread("its head")],
            _ => return Vec::new(),
        };
        let Some((_, facts)) = self.leak_facts.get(&(r.id.clone(), head)) else { return Vec::new() };
        if facts.unread {
            let why = if facts.too_far { format!("couldn't check this change for credentials: {}", crate::review::PATHS_UNKNOWN) } else { "couldn't check this change for credentials: try again, or an admin can land it over this".to_string() };
            return if blockers { vec![Blocker::new("secret_unstored", why)] } else { Vec::new() };
        }
        let mut found: Vec<(&Unstored, Option<crate::model::CredentialValidity>)> = facts
            .unstored
            .iter()
            .filter(|u| !u.allowed(&settings.secrets_allow))
            .map(|u| (u, validity.of(&u.fingerprint).cloned()))
            .filter(|(_, v)| !block || v.as_ref().is_some_and(|v| v.result == "invalid") != blockers)
            .collect();
        // A credential that works ranks first: it's the one to rotate now.
        found.sort_by_key(|(_, v)| v.as_ref().is_none_or(|v| v.result != "live"));
        let mut out: Vec<Blocker> = found
            .iter()
            .take(UNSTORED_SHOWN)
            .map(|(u, validity)| {
                let at = format!("{}:{}", u.path, u.line);
                let read = roll_auth::credentials::env_read(&u.path, &u.key);
                let result = validity.as_ref().map(|v| v.result.as_str());
                let said = match (result, validity.as_ref().and_then(|v| v.account.as_deref())) {
                    (Some("live"), Some(a)) => format!(" (live: its provider accepted it, account {a})"),
                    (Some("live"), None) => " (live: its provider accepted it)".to_string(),
                    (Some("invalid"), _) => " (revoked or invalid, its provider said)".to_string(),
                    // An AWS key's account, read from the key id: it isn't tried.
                    (Some("unknown"), Some(a)) => format!(" (account {a}, not tried)"),
                    _ => String::new(),
                };
                let rotate = if result == Some("live") { "rotate it, then " } else { "" };
                Blocker {
                    path: Some(u.path.clone()),
                    line: Some(u.line),
                    fingerprint: Some(u.fingerprint.clone()),
                    validity: validity.clone(),
                    ..Blocker::new(
                        "secret_unstored",
                        format!("adds what looks like {} at {at}{said}, which roll secrets doesn't hold: {rotate}store it as {} (roll secrets scan --store {}={at}) and read it with {read}, or allow it in .roll/secrets-allow", u.kind, u.key, u.key),
                    )
                }
            })
            .collect();
        // Two of one kind on one line read the same: one line in the list.
        out.dedup_by(|a, b| a.message == b.message);
        if found.len() > UNSTORED_SHOWN {
            out.push(Blocker::new("secret_unstored", format!("and {} more credentials roll secrets doesn't hold", found.len() - UNSTORED_SHOWN)));
        }
        out
    }

    /// The validity answers `c`'s credentials have now (fresh, and only on a change of the repo's
    /// own), read once for a request's blockers and notices alike.
    pub(crate) fn unstored_validity(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Validity {
        let mut seen = HashMap::new();
        if !c.trusted {
            return Validity(seen);
        }
        let Ok(Some(head)) = reads.head(self, r, c) else { return Validity(seen) };
        let Some((_, facts)) = self.leak_facts.get(&(r.id.clone(), head)) else { return Validity(seen) };
        let now = now_ms();
        for u in &facts.unstored {
            if let Some(v) = self.validity_facts.get(&(r.id.clone(), u.fingerprint.clone())).filter(|v| fresh(v, now)) {
                seen.insert(u.fingerprint.clone(), v);
            }
        }
        Validity(seen)
    }

    /// One `secret_missing` notice per environment variable `c` starts reading that a roll secrets
    /// environment lacks (from what [`prepare_leaks`](Self::prepare_leaks) last found).
    /// Only on a change of the repo's own (`trusted`) in a repo that isn't public, and naming the
    /// key only: which environments lack it would tell anyone who can read the change, guessing
    /// names in a diff, what roll secrets holds.
    pub(crate) fn env_notices(&self, r: &RepoRow, c: &Change, reads: &Reads) -> Vec<Blocker> {
        if matches!(c.state, ChangeState::Landed | ChangeState::Closed) || self.secret_env.get().is_none() || !c.trusted || r.visibility == crate::model::Visibility::Public {
            return Vec::new();
        }
        let Ok(Some(head)) = reads.head(self, r, c) else { return Vec::new() };
        let Some((_, missing)) = self.env_facts.get(&(r.id.clone(), head)) else { return Vec::new() };
        missing.iter().map(|(key, _)| Blocker::secret("secret_missing", format!("reads {key}, which isn't set in every roll secrets environment"), key, Vec::new())).collect()
    }

    /// Scan the default branch's head (see the module doc). Text files up to 1 MiB, lines up to
    /// 4 KiB, the same candidates as a change; nothing about a value comes back but where it is.
    pub async fn scan_leaks(&self, r: &RepoRow, history: usize) -> Result<LeakScan> {
        let secrets = self.secret_env.get().cloned().ok_or_else(|| crate::Error::Invalid("roll secrets isn't on this server".into()))?;
        let Some(head) = self.head(r)? else { return Ok(LeakScan::default()) };
        let mut scan = LeakScan { head: Some(head.to_string()), ..Default::default() };
        let _turn = SCANS.acquire().await.map_err(|e| crate::Error::Invalid(e.to_string()))?;
        // The walk is the store's synchronous reads: off the async threads.
        let (store, repo, cs) = (self.store.clone(), r.id.clone(), head);
        let (files, truncated) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let mut files = Vec::new();
            let mut dirs = vec![String::new()];
            let mut seen = 0;
            while let Some(d) = dirs.pop() {
                for e in store.list_tree(&repo, &cs, &d)?.unwrap_or_default() {
                    seen += 1;
                    if seen > SCAN_ENTRIES {
                        return Ok((files, true));
                    }
                    match e.kind {
                        EntryKind::Dir => dirs.push(e.path),
                        EntryKind::File if files.len() >= SCAN_FILES => return Ok((files, true)),
                        EntryKind::File => files.push(e),
                        _ => {}
                    }
                }
            }
            Ok((files, false))
        })
        .await
        .map_err(|e| crate::Error::Invalid(e.to_string()))??;
        scan.truncated |= truncated;
        let mut acc: Candidates<(String, usize)> = Candidates::new();
        'files: for f in &files {
            if f.size.unwrap_or(u64::MAX) > MAX_FILE {
                scan.skipped.push(format!("{}: over 1 MiB", f.path));
                continue;
            }
            if !acc.read(f.size.unwrap_or(0) as usize) {
                scan.truncated = true;
                break;
            }
            let Some(data) = self.store.get_blob(&r.id, &f.oid).await? else { continue };
            if data.contains(&0) {
                continue;
            }
            scan.files += 1;
            for (n, line) in String::from_utf8_lossy(&data).lines().enumerate().filter(|(_, l)| l.len() <= MAX_LINE) {
                let mut found = HashSet::new();
                candidates(line, &mut found);
                for c in found {
                    acc.add(c, || (f.path.clone(), n + 1));
                }
                if !acc.read(0) {
                    scan.truncated = true;
                    break 'files;
                }
            }
        }
        let cands = acc.candidates();
        for (b, chunk) in cands.chunks(SCAN_BATCH).enumerate() {
            for l in secrets.leaks(&r.full_name(), chunk.to_vec()).await? {
                for (path, line) in acc.places.get(b * SCAN_BATCH + l.index).into_iter().flatten() {
                    scan.found.push(Found { key: l.key.clone(), environment: l.environment.clone(), folder: l.folder.clone(), path: path.clone(), line: *line });
                }
            }
        }
        scan.found.sort();
        scan.found.dedup();
        if history > 0 {
            self.scan_history(r, &head, history.min(SCAN_HISTORY_MAX), &mut scan).await?;
        }
        Ok(scan)
    }

    /// What `n` first-parent commits from `head` added, each matched like a change's lines.
    async fn scan_history(&self, r: &RepoRow, head: &ChangesetId, n: usize, scan: &mut LeakScan) -> Result<()> {
        let secrets = self.secret_env.get().cloned().ok_or_else(|| crate::Error::Invalid("roll secrets isn't on this server".into()))?;
        // The log and each commit's file list are the store's synchronous reads: off the async threads.
        let (store, repo, from) = (self.store.clone(), r.id.clone(), *head);
        let (commits, truncated) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let mut out = Vec::new();
            let mut held = 0;
            let mut cursor = None;
            while out.len() < n {
                let q = code_store::LogQuery { limit: (n - out.len()).min(1000), cursor, ..Default::default() };
                let page = store.log(&repo, &from, &q)?;
                let Some(last) = page.last() else { break };
                cursor = Some(last.id);
                for c in page {
                    let diffs = store.diff(&repo, &c.id)?;
                    held += diffs.iter().map(|d| code_store::change_bytes(&d.path)).sum::<usize>();
                    if held > code_store::MAX_CHANGES_BYTES {
                        return Ok((out, true));
                    }
                    out.push((c.short, diffs));
                }
            }
            Ok((out, false))
        })
        .await
        .map_err(|e| crate::Error::Invalid(e.to_string()))??;
        scan.truncated |= truncated;
        let mut acc: Candidates<(String, String)> = Candidates::new();
        'commits: for (short, diffs) in &commits {
            scan.commits += 1;
            for d in diffs {
                let Some(patch) = self.added_patch(r, d).await? else { continue };
                if !acc.read(patch.len()) {
                    scan.truncated = true;
                    break 'commits;
                }
                let mut found = HashSet::new();
                for line in added_lines(&patch) {
                    candidates(line, &mut found);
                }
                for c in found {
                    acc.add(c, || (short.clone(), d.path.as_str().to_string()));
                }
            }
        }
        let cands = acc.candidates();
        for (b, chunk) in cands.chunks(SCAN_BATCH).enumerate() {
            for l in secrets.leaks(&r.full_name(), chunk.to_vec()).await? {
                for (changeset, path) in acc.places.get(b * SCAN_BATCH + l.index).into_iter().flatten() {
                    scan.history.push(InHistory { key: l.key.clone(), environment: l.environment.clone(), folder: l.folder.clone(), changeset: changeset.clone(), path: path.clone() });
                }
            }
        }
        scan.history.sort();
        scan.history.dedup();
        Ok(())
    }

    /// The candidate tokens of the lines `head` adds since `mb` (bounded by [`MAX_CANDIDATES`]),
    /// the environment variables they read, and the credentials they hold that aren't
    /// placeholders (at most [`MAX_UNSTORED`]). Binary files, files over [`MAX_FILE`] and lines
    /// over [`MAX_LINE`] are skipped.
    /// `None` when what `head` changes isn't known.
    async fn added_candidates(&self, r: &RepoRow, mb: crate::review::MergeBase, head: &ChangesetId) -> Result<Option<(Vec<String>, BTreeSet<String>, Vec<Added>)>> {
        let (mut out, mut reads, mut added) = (HashSet::new(), BTreeSet::new(), Vec::new());
        let Some(diffs) = self.changed_paths(r, mb, head)? else { return Ok(None) };
        for d in diffs {
            if out.len() >= MAX_CANDIDATES {
                break;
            }
            let Some(patch) = self.added_patch(r, &d).await? else { continue };
            for line in added_lines(&patch) {
                candidates(line, &mut out);
                if reads.len() < MAX_ENV_READS {
                    env_reads(line, &mut reads);
                }
                if out.len() >= MAX_CANDIDATES {
                    break;
                }
            }
            if added.len() < MAX_UNSTORED {
                credentials_in(d.path.as_str(), &patch, &mut added);
            }
        }
        added.truncate(MAX_UNSTORED);
        Ok(Some((out.into_iter().take(MAX_CANDIDATES).collect(), reads, added)))
    }

    /// A file diff's unified patch, when it adds text worth reading: not a deletion, a
    /// submodule, a binary file or a file over [`MAX_FILE`].
    async fn added_patch(&self, r: &RepoRow, d: &code_store::FileDiff) -> Result<Option<String>> {
        if d.new_oid.is_none() || d.new_mode == Some(Mode::Gitlink) {
            return Ok(None);
        }
        let size = |oid| self.store.blob_size(&r.id, &oid).ok().flatten().unwrap_or(u64::MAX);
        if [d.old_oid, d.new_oid].into_iter().flatten().any(|o| size(o) > MAX_FILE) {
            return Ok(None);
        }
        let patch = self.store.unified_diff(&r.id, d).await?;
        Ok((!patch.starts_with("Binary files")).then_some(patch))
    }
}

/// Variables a platform or roll sets itself: never a roll secrets key to miss.
const ENV_IGNORED: &[&str] = &["NODE_ENV", "PATH", "HOME", "USER", "PWD", "SHELL", "TERM", "LANG", "TZ", "CI", "HOSTNAME", "TMPDIR", "TEMP", "TMP", "PORT", "DEBUG", "RUST_LOG", "RUST_BACKTRACE", "LOG_LEVEL"];
const ENV_IGNORED_PREFIXES: &[&str] = &["ROLL_", "GITHUB_", "GITLAB_", "VERCEL_", "CI_", "RUNNER_", "npm_", "CARGO_", "AWS_LAMBDA_"];

/// The environment variables a line reads, by the usual spellings: `process.env.X`,
/// `process.env["X"]`, `import.meta.env.X`, `os.environ["X"]`, `os.environ.get("X")`,
/// `os.getenv("X")`, `env::var("X")`, `os.Getenv("X")`, `os.LookupEnv("X")`, `ENV["X"]`,
/// `ENV.fetch("X")`, `System.getenv("X")`. Upper-case names only (`DATABASE_URL`), which is
/// what environment variables are; the ones platforms set themselves are left out.
fn env_reads(line: &str, out: &mut BTreeSet<String>) {
    let name = |s: &str| -> Option<String> {
        let n: String = s.chars().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '_').collect();
        let ok = (2..=128).contains(&n.len())
            && n.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
            && n.chars().any(|c| c.is_ascii_uppercase())
            && !ENV_IGNORED.contains(&n.as_str())
            && !ENV_IGNORED_PREFIXES.iter().any(|p| n.starts_with(p));
        ok.then_some(n)
    };
    // A dotted name right after the marker.
    for marker in ["process.env.", "import.meta.env."] {
        for (i, _) in line.match_indices(marker) {
            out.extend(name(&line[i + marker.len()..]));
        }
    }
    // A quoted name right after the marker.
    for marker in ["process.env[", "os.environ[", "os.environ.get(", "getenv(", "env::var(", "env::var_os(", "os.Getenv(", "os.LookupEnv(", "ENV[", "ENV.fetch(", "System.getenv("] {
        for (i, _) in line.match_indices(marker) {
            let rest = line[i + marker.len()..].trim_start();
            if let Some(q) = rest.chars().next().filter(|q| ['"', '\'', '`'].contains(q))
                && let Some(n) = name(&rest[q.len_utf8()..])
                && rest[q.len_utf8() + n.len()..].starts_with(q)
            {
                out.insert(n);
            }
        }
    }
}

/// The credentials in the lines a file's patch adds, with the line each starts on in the new
/// file: each run of added lines is read as one text (a private key's block spans lines), a line
/// over [`MAX_LINE`] read as empty. Placeholders are left out.
fn credentials_in(path: &str, patch: &str, out: &mut Vec<Added>) {
    // The run of added lines being read: its text and the line it starts on.
    let mut run: Option<(String, usize)> = None;
    let mut next = 0usize;
    let flush = |run: &mut Option<(String, usize)>, out: &mut Vec<Added>| {
        let Some((text, first)) = run.take() else { return };
        // Matches come in order: the line is counted on from the last one.
        let (mut line, mut seen) = (first, 0);
        for m in roll_auth::credentials::find_all(&text) {
            if out.len() >= MAX_UNSTORED {
                return;
            }
            line += text[seen..m.start].matches('\n').count();
            seen = m.start;
            let value = &text[m.start..m.end];
            if roll_auth::credentials::placeholder(value) {
                continue;
            }
            let line_start = text[..m.start].rfind('\n').map_or(0, |i| i + 1);
            let unstored = Unstored {
                kind: m.kind,
                path: path.to_string(),
                line,
                fingerprint: roll_auth::credentials::fingerprint(value),
                key: roll_auth::credentials::suggested_key(m.kind, &text[line_start..m.start]),
            };
            if !out.iter().any(|a| a.unstored == unstored) {
                let pair = (m.kind == "an AWS access key").then(|| roll_auth::credentials::aws_secret_near(&text, &m)).flatten().map(str::to_string);
                out.push(Added { value: value.to_string(), pair, unstored });
            }
        }
    };
    for l in patch.lines().skip_while(|l| !l.starts_with("@@")) {
        if let Some(h) = l.strip_prefix("@@ ") {
            flush(&mut run, out);
            // `@@ -a,b +c,d @@`: the new file's lines start at c.
            next = h.split(' ').find_map(|p| p.strip_prefix('+')).and_then(|p| p.split(',').next()?.parse().ok()).unwrap_or(1);
        } else if let Some(added) = l.strip_prefix('+') {
            let line = if added.len() <= MAX_LINE { added } else { "" };
            match &mut run {
                Some((text, _)) => {
                    text.push('\n');
                    text.push_str(line);
                }
                None => run = Some((line.to_string(), next)),
            }
            next += 1;
        } else if l.starts_with(' ') || l.is_empty() {
            // A context line (diffy writes a blank one as an empty line, without its space).
            flush(&mut run, out);
            next += 1;
        } else if l.starts_with('-') {
            flush(&mut run, out);
        }
    }
    flush(&mut run, out);
}

/// The validity answers of one change's credentials, by fingerprint, as read once for a request
/// ([`Code::unstored_validity`]).
#[derive(Default)]
pub(crate) struct Validity(HashMap<String, crate::model::CredentialValidity>);

impl Validity {
    fn of(&self, fingerprint: &str) -> Option<&crate::model::CredentialValidity> {
        self.0.get(fingerprint)
    }
}

/// How long a validity answer counts (roll secrets keeps them a day too).
const VALIDITY_TTL_MS: i64 = 24 * 3_600_000;

fn fresh(v: &crate::model::CredentialValidity, now: i64) -> bool {
    v.checked_at.is_some_and(|at| now - at < VALIDITY_TTL_MS)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or_default()
}

/// The lines a unified patch adds (up to [`MAX_LINE`] bytes each).
fn added_lines(patch: &str) -> impl Iterator<Item = &str> {
    patch.lines().skip_while(|l| !l.starts_with("@@")).filter_map(|l| l.strip_prefix('+')).filter(|l| l.len() <= MAX_LINE)
}

/// Whether `s` could be a credential rather than ordinary configuration that's also kept as an
/// environment variable (`https://shop.example`, `production`, `staging-database`): at least 12
/// characters, two kinds of character (a digit or a capital among them), 3 bits of entropy a character, and never a URL without a
/// password in it. A low-entropy password slips through; a shared URL never blocks a landing.
pub fn credential_like(s: &str) -> bool {
    let n = s.chars().count();
    if n < CREDENTIAL_MIN_LEN {
        return false;
    }
    if let Some((_, rest)) = s.split_once("://") {
        let userinfo = rest.split(['/', '?', '#']).next().unwrap_or_default().rsplit_once('@').map(|(u, _)| u);
        if !userinfo.is_some_and(|u| u.contains(':')) {
            return false;
        }
    }
    let kinds = [s.chars().any(|c| c.is_ascii_lowercase()), s.chars().any(|c| c.is_ascii_uppercase()), s.chars().any(|c| c.is_ascii_digit()), s.chars().any(|c| !c.is_ascii_alphanumeric())];
    // Hyphenated words (`staging-database`) are configuration: a credential has a digit or a
    // capital in it.
    if kinds.iter().filter(|k| **k).count() < 2 || !(kinds[1] || kinds[2]) {
        return false;
    }
    let mut counts = std::collections::HashMap::new();
    for c in s.chars() {
        *counts.entry(c).or_insert(0usize) += 1;
    }
    let entropy: f64 = counts.values().map(|&k| {
        let p = k as f64 / n as f64;
        -p * p.log2()
    }).sum();
    entropy >= 3.0
}

/// The shortest candidate (roll secrets also never matches values under 8 characters).
const CREDENTIAL_MIN_LEN: usize = 12;

/// A line's candidates: runs of `[A-Za-z0-9_\-+/=.:@~]`, the right-hand side of `KEY=VALUE` and
/// `key: value` (quotes and a trailing `,` or `;` stripped), and the whole trimmed line.
pub(crate) fn candidates(line: &str, out: &mut HashSet<String>) {
    let mut add = |s: &str| {
        if credential_like(s) {
            out.insert(s.to_string());
        }
    };
    let token = |ch: char| ch.is_ascii_alphanumeric() || "_-+/=.:@~".contains(ch);
    for run in line.split(|ch| !token(ch)) {
        add(run);
    }
    let trimmed = line.trim();
    add(trimmed);
    if let Some(i) = trimmed.find(['=', ':']) {
        let rhs = trimmed[i + 1..].trim().trim_end_matches([',', ';']).trim();
        let unquoted = ['"', '\'', '`'].iter().find_map(|q| rhs.strip_prefix(*q).and_then(|s| s.strip_suffix(*q))).unwrap_or(rhs);
        add(unquoted);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_line_reads_environment_variables_by_their_usual_spellings() {
        let mut found = std::collections::BTreeSet::new();
        for line in [
            "const db = process.env.DATABASE_URL ?? process.env['REDIS_URL'];",
            "url = os.environ[\"SENTRY_DSN\"]; key = os.getenv('API_KEY')",
            "let s = std::env::var(\"STRIPE_KEY\")?; let t = os.Getenv(\"TOKEN\")",
            "port = process.env.PORT; home = os.getenv('HOME'); ci = ENV['GITHUB_SHA']; x = process.env.lower",
        ] {
            super::env_reads(line, &mut found);
        }
        let found: Vec<&str> = found.iter().map(String::as_str).collect();
        assert_eq!(found, ["API_KEY", "DATABASE_URL", "REDIS_URL", "SENTRY_DSN", "STRIPE_KEY", "TOKEN"]);
    }

    #[test]
    fn a_credential_is_on_its_line_of_the_new_file_past_blank_context() {
        let key = ["AKIA", "ROLLFIXTURE", "23456"].concat();
        // diffy's patch: the blank context line is empty, without a leading space.
        let patch = format!("--- a/deploy.py\n+++ b/deploy.py\n@@ -1,3 +1,4 @@\n import os\n\n REGION = 1\n+aws_access_key_id = \"{key}\"\n");
        let mut out = Vec::new();
        super::credentials_in("deploy.py", &patch, &mut out);
        assert_eq!(out.iter().map(|a| a.unstored.line).collect::<Vec<_>>(), [4]);
    }

    #[test]
    fn configuration_never_looks_like_a_credential() {
        for plain in ["https://shop.example.com/api", "production", "staging-database", "aaaaaaaaaaaaaaaa", "postgres://db.internal:5432/app"] {
            assert!(!super::credential_like(plain), "{plain}");
        }
        for secret in ["sk_live_51Hx9Q2abc", "postgres://app:s3cr3t-Pw@db.internal/app", "AKIAIOSFODNN7EXAMPLE"] {
            assert!(super::credential_like(secret), "{secret}");
        }
    }
}
