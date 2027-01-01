//! The merge queue (`land_policy = "queue"`): nothing lands on the default branch untested.
//!
//! Changes wait in two lanes (`urgent` before `normal`, FIFO within each). Each repo has one
//! worker that takes up to `batch_size` waiting changes, rebases them one after another onto
//! the default branch's head on a scratch ref (`refs/roll/queue`, with the lander's merge
//! semantics, so a textual conflict ejects that change right away) and runs the queue's
//! checks once, on the tip. Green: the whole batch lands with one compare-and-swap
//! ([`Store::advance`](code_store::Store::advance)). Red: the batch is bisected (each prefix
//! of it is already a tested-ready tree) to the first change that breaks it; the changes
//! before it land, it's ejected with the failure, and the rest go back in line. A check only
//! counts against a batch if it passes on the head the batch is built on, so a broken default
//! branch doesn't eject everything (and its fix can still get through).
//!
//! One batch is in flight per repo (speculative depth 1). The batch size adapts: halved after
//! a failure, doubled after a success, never above `[queue] batch_size`. Dequeuing, revising
//! or closing a change in the batch makes the worker throw the batch away and rebuild it. A
//! restart re-tests whatever was in flight; a batch that was landing when the process died is
//! recognized as landed if its tip is on the default branch.

use crate::change_reads::Reads;
use crate::ci::{Job, Stage};
use crate::db::{EntryRow, now};
use crate::model::*;
use crate::profile::{Contribution, Credit};
use crate::service::short_ref;
use crate::settings::{FILE, Settings};
use crate::{Caller, Code, Error, Result, cs_id, new_id, webhooks};
use code_store::{ChangesetId, Conflict, Expect, LandError};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Notify;
use tracing::{info, warn};

/// Where batches are built: one scratch ref per repo, never listed or counted.
pub const SCRATCH: &str = "refs/roll/queue";
/// A worker with nothing to do for this long stops; enqueueing starts a new one.
const IDLE: Duration = Duration::from_secs(300);
/// Finished entries `GET …/queue` shows.
const RECENT: usize = 20;

/// The batch being tested.
#[derive(Clone, Debug, Serialize)]
pub struct BatchView {
    pub id: String,
    /// Change ids, in landing order.
    pub changes: Vec<String>,
    /// The speculative tip being tested.
    pub tip: Option<String>,
    pub started_at: i64,
    /// `testing`, `bisecting` or `landing`.
    pub state: &'static str,
    /// How many of `changes` (from the first) the test running now covers: all of them while
    /// testing, fewer while bisecting.
    pub testing_prefix: Option<usize>,
    /// The latest test's checks.
    pub checks: Vec<Check>,
}

/// A repo's queue worker (its state; the task runs [`Code::work`]).
#[derive(Default)]
pub struct Worker {
    notify: Notify,
    /// Something changed under the batch in flight (a member dequeued, revised or closed).
    dirty: AtomicBool,
    view: Mutex<Option<BatchView>>,
    /// The task running it (aborted when the repo moves to another node).
    task: Mutex<Option<tokio::task::AbortHandle>>,
    /// Held: the default branch's settings can't be used (said once on entering and leaving).
    held: AtomicBool,
    /// The default branch is being moved to its batch.
    landing: AtomicBool,
}

#[derive(Default)]
pub struct Queues {
    workers: Mutex<HashMap<String, Arc<Worker>>>,
    /// Workers only start once the runner is plugged in ([`Code::start_queues`]): a batch
    /// tested without one would land untested.
    ready: AtomicBool,
}

/// The checks of one test run.
#[derive(Clone, Debug, Default)]
pub struct TestResult {
    pub checks: Vec<Check>,
    /// It didn't finish (the queue's timeout ran out): it fails, and it excuses nothing.
    pub incomplete: bool,
}

/// How a tree is tested, for roll CI's decisions ([`crate::ci`]): its stage, the head a batch is
/// built on (its paths are every member's), and whether all of its code is trusted.
#[derive(Clone, Copy, Debug)]
pub struct Under<'a> {
    pub stage: Stage,
    pub base: Option<ChangesetId>,
    pub trusted: bool,
    /// Checks of the default branch's that changes in this tree removed from `roll.toml`: the
    /// tree may lack those that are `credited`; any other required check it lacks fails (saying
    /// which change removed it, when one did).
    pub removed: Option<&'a BTreeMap<String, Removal>>,
    /// Run what's asked afresh, taking no substitute (no skip, reuse or tested tree): a question
    /// about now (the base answering for a batch's failure).
    pub probe: bool,
    /// The changes the tree is for (their numbers, in landing order), for its run records.
    pub changes: &'a [u64],
}

/// A required check a batch's change removed from `roll.toml` ([`Under::removed`]).
#[derive(Clone, Debug)]
pub struct Removal {
    /// It may be missing: a trusted change removed it and no member owes it.
    pub credited: bool,
    /// "removed by change #12", or why that doesn't count.
    pub why: String,
    /// The number of the change that removed it.
    pub by: u64,
}

impl Under<'static> {
    /// A head of the default branch (a batch's base, bisecting a broken main).
    pub fn main() -> Under<'static> {
        Under { stage: Stage::Main, base: None, trusted: true, removed: None, probe: false, changes: &[] }
    }

    /// The head a batch is built on, answering now whether a check the batch failed fails there
    /// too: run afresh, never from an earlier pass or a skip.
    pub fn base_now() -> Under<'static> {
        Under { probe: true, ..Under::main() }
    }
}

impl TestResult {
    /// Every check that didn't pass: failed, cancelled, left unfinished, or skipped for any
    /// reason but untouched inputs. An empty or partial result is never a pass.
    pub fn failed(&self) -> BTreeSet<String> {
        self.checks.iter().filter(|k| !k.satisfied()).map(|k| k.name.clone()).collect()
    }
}

/// What a batch's failures come to, judged against the head it's built on.
enum Judged {
    /// The failures that count against the batch (none: it may land).
    Against(BTreeSet<String>),
    /// The base had to answer for a check the tip failed, and roll couldn't run it there (or the
    /// run didn't finish): no answer, so nobody is blamed; the batch is retried as roll's.
    BaseCouldntRun(Box<Check>),
}

/// Whether a check runs on a tree now ([`Code::runs_on`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunsNow {
    Runs,
    Not,
    /// roll couldn't ask (its runner failed to plan, the timeout): no answer either way.
    Unknown,
}

/// One change in the batch: its entry, the change, and the changeset its rebased copy ends at.
#[derive(Clone)]
struct Member {
    entry: EntryRow,
    change: Change,
    tip: ChangesetId,
    /// The batch's tip before it: where its range on the default branch starts.
    onto: Option<ChangesetId>,
}

impl Code {
    // ── settings and blockers ──

    /// The repo's landing settings, from `roll.toml` on its default branch's head.
    pub async fn settings(&self, r: &RepoRow) -> Arc<Settings> {
        let head = self.head(r).ok().flatten();
        if let Some((h, s)) = self.settings_cache.lock().get(&r.id)
            && *h == head
        {
            return s.clone();
        }
        let (s, keep) = self.settings_at(&r.id, head.as_ref()).await;
        let s = Arc::new(s);
        // A store that didn't answer isn't the head's settings: never kept, read again next time.
        if keep {
            self.settings_cache.lock().insert(r.id.clone(), (head, s.clone()));
        }
        s
    }

    /// The landing settings `roll.toml` at `head` makes: what [`Code::settings`] reads once
    /// `head` is the default branch's (the merge queue reads a batch's tip the same way, so no
    /// change can land settings that would hold the queue). `false`: not to be kept (the store
    /// didn't answer).
    pub async fn settings_at(&self, repo: &str, head: Option<&ChangesetId>) -> (Settings, bool) {
        let Some(h) = head else { return (Settings::default(), true) };
        let mut keep = true;
        let mut s = match self.roll_toml_at(repo, h).await {
            Ok(crate::ci::RollTomlAt::None) => Settings::default(),
            Ok(crate::ci::RollTomlAt::Unreadable(why)) => Settings { error: Some(why), ..Settings::default() },
            Ok(crate::ci::RollTomlAt::Text(text)) => match crate::settings::parse(&text) {
                Ok(mut s) => {
                    s.error = self.runner.read().as_ref().and_then(|r| r.validate(&text));
                    s
                }
                Err(e) => Settings { error: Some(e), ..Settings::default() },
            },
            Err(e) => {
                keep = false;
                Settings { error: Some(format!("{FILE} couldn't be read: {e}")), ..Settings::default() }
            }
        };
        // The allow-list for credentials, from the same head (never the change's).
        match self.store.read_file_within(repo, h, roll_auth::credentials::ALLOW_FILE, crate::secret_leaks::MAX_FILE).await {
            Ok(code_store::Within::File(f)) if f.mode == code_store::Mode::Regular => s.secrets_allow = roll_auth::credentials::Allow::parse(&String::from_utf8_lossy(&f.data)),
            Ok(code_store::Within::Longer(size)) => tracing::warn!(repo, size, "the repo's allow-list for credentials is too long to read: it keeps nothing"),
            Ok(_) => {}
            // (Read again at the next question, as roll.toml is.)
            Err(e) => {
                tracing::warn!(repo, error = %e, "reading the repo's allow-list for credentials");
                keep = false;
            }
        }
        (s, keep)
    }

    /// The settings last read for a repo (defaults before the first read).
    pub fn settings_cached(&self, repo_id: &str) -> Arc<Settings> {
        self.settings_cache.lock().get(repo_id).map(|(_, s)| s.clone()).unwrap_or_default()
    }

    /// Why `c` can't land right now: its state and checks ([`base_blockers`](Self::base_blockers)),
    /// its reviews and the secrets it adds (from the review config and facts last read;
    /// [`mergeable`](Self::mergeable) reads them first).
    pub fn blockers(&self, r: &RepoRow, c: &Change, settings: &Settings) -> Vec<Blocker> {
        self.blockers_seen(r, c, settings, &self.unstored_validity(r, c, &Reads::Each), &Reads::Each)
    }

    /// [`blockers`](Self::blockers) once [`prepare_leaks`](Self::prepare_leaks) said whether it could look.
    pub(crate) fn blockers_after(&self, looked: bool, r: &RepoRow, c: &Change, settings: &Settings) -> Vec<Blocker> {
        let mut out = self.blockers(r, c, settings);
        if !looked && !out.iter().any(|b| b.kind == crate::review::UNREAD) {
            out.push(crate::review::unread("what it adds"));
        }
        out
    }

    /// [`blockers`](Self::blockers) with the validity answers already read for this request
    /// (a change's view reads them once for its blockers and notices).
    pub(crate) fn blockers_seen(&self, r: &RepoRow, c: &Change, settings: &Settings, validity: &crate::secret_leaks::Validity, reads: &Reads) -> Vec<Blocker> {
        let mut out = Self::base_blockers(r, c, settings);
        // roll couldn't run the queue's checks lately: said on each change waiting for it.
        if r.land_policy == LandPolicy::Queue
            && let Some(t) = self.ci_trouble(&r.id).into_iter().find(|t| t.scope == "queue")
        {
            out.push(Blocker::new("ci", format!("the merge queue is {}", t.said())));
        }
        out.extend(self.strict_blocker(r, c, settings));
        out.extend(self.review_blockers(r, c, reads));
        out.extend(self.bot_blocker(r, c, reads).unwrap_or_else(|e| {
            tracing::warn!(change = %c.id, error = %e, "whether a bot wrote a change");
            Some(crate::review::unread("whether a bot wrote it"))
        }));
        out.extend(self.leak_blockers(r, c, reads));
        out.extend(self.unstored_findings(r, c, settings, true, validity, reads));
        // (Said once, whatever it is that can't be read.)
        let mut said = false;
        out.retain(|b| b.kind != crate::review::UNREAD || !std::mem::replace(&mut said, true));
        out
    }

    /// Why `c` can't land right now, reviews aside. `settings` are the repo's (from its default
    /// branch).
    pub fn base_blockers(r: &RepoRow, c: &Change, settings: &Settings) -> Vec<Blocker> {
        let mut out = Vec::new();
        match c.state {
            ChangeState::Landed => out.push(Blocker::new("state", "already landed")),
            ChangeState::Closed => out.push(Blocker::new("state", "closed; a person reopens it from its page")),
            // A conflict is found again (or not) when it's tried: the branch may have moved on.
            ChangeState::Open | ChangeState::Queued | ChangeState::Conflict => {}
        }
        // A host's merge request into another branch: roll lands on the default branch only.
        out.extend(c.into_blocker(r));
        if c.draft {
            out.push(Blocker::new("draft", "draft: mark it ready first"));
        }
        if !c.trusted && !c.run_approved {
            out.push(Blocker::new("untrusted", "from someone without write access: a writer must approve running it"));
        }
        // The previews rules that are `required` (the projects', never the change's): every
        // project's with the repo on its canvas (`RepoRow::preview_rules`, from a change's first
        // head on), and its environment's. Read from its preview environment, or, with none (not
        // made yet, skipped, past its TTL, deleted), from what its last preview said at its head.
        // A project whose own filters (`ignore_paths`, `skip_authors`) left it out at its head has
        // no preview coming: its rules don't hold it (as a build step that ignores a commit
        // passes). What its author chose (`[skip preview]`, `no-preview`, its branch) still holds.
        let env = c.preview.as_ref().and_then(|p| p.environment.as_ref());
        let left_out = |project: &str| c.preview_hold.as_ref().and_then(|h| h.left_out.get(project)).is_some_and(|l| same_head(&l.head, &c.head));
        let mut rules = r.preview_rules_of(|project| !left_out(project));
        for rule in env.map(|e| e.required_rules()).unwrap_or_default() {
            if !rules.contains(&rule) {
                rules.push(rule);
            }
        }
        rules.sort_by_key(|r| crate::model::PREVIEW_RULES.iter().position(|k| k == r));
        match env {
            Some(e) => out.extend(rules.iter().filter_map(|rule| Self::preview_rule(c, e, rule))),
            None => out.extend(Self::preview_held(c, c.preview_hold.as_ref().and_then(|h| h.last.as_ref()), &rules)),
        }
        // What a batch must pass comes from the default branch's roll.toml: while it can't be
        // read, the queue holds rather than test against defaults (an admin's bypass lands the fix).
        if r.land_policy == LandPolicy::Queue
            && let Some(e) = &settings.error
        {
            out.push(Blocker::new("settings", format!("the merge queue holds: {FILE} on the default branch can't be used ({e}); an admin can bypass the queue to land a fix")));
        }
        if r.land_policy == LandPolicy::Queue {
            let pending: Vec<String> = settings
                .change_checks(&r.required_checks)
                .into_iter()
                .filter_map(|name| match c.check(&name) {
                    // A skip counts only because the paths it reads are untouched; a check left to
                    // the queue hasn't passed anything yet.
                    Some(k) if k.satisfied() => None,
                    Some(k) => Some(format!("{name} ({})", k.status.as_str())),
                    None => Some(format!("{name} (not run)")),
                })
                .collect();
            if !pending.is_empty() {
                out.push(Blocker::new("checks", format!("required checks haven't passed: {}", pending.join(", "))));
            }
        }
        out
    }

    /// What one `required` previews rule says of `c` from its preview environment `e`.
    fn preview_rule(c: &Change, e: &crate::model::PreviewEnvironment, rule: &str) -> Option<Blocker> {
        let own = |by: Option<&str>| by.is_some_and(|by| by.eq_ignore_ascii_case(&c.author) || by.eq_ignore_ascii_case(c.author.trim_start_matches('@')));
        match rule {
            // Pages that differ from main wait for someone. Accepted by its own author doesn't
            // count (as with approvals).
            "visual" => {
                // Compared, and accepted, at its head: a review of an earlier head says nothing
                // of this one.
                let Some(v) = e.visual_review.as_ref().filter(|v| v.head.as_deref().or(e.head.as_deref()).is_none_or(|h| same_head(h, &c.head))) else {
                    return Some(Blocker::new("visual", "its pages haven't been compared with main's at its head yet"));
                };
                match v.state.as_str() {
                    // Only stories it touched that its run didn't take: said as that.
                    "changed" if !v.pages_waiting() && v.untaken_waiting().is_some() => {
                        let n = v.untaken_waiting().unwrap_or(0);
                        Some(Blocker::new("visual", format!("{n} {} it touched {} taken by its preview's run: someone must accept {} as not taken", if n == 1 { "story" } else { "stories" }, if n == 1 { "wasn't" } else { "weren't" }, if n == 1 { "it" } else { "them" })))
                    }
                    // A flow that failed where main's same steps didn't: a broken flow, not a picture.
                    // At which step, not why: a blocker is for every reader.
                    "changed" if let Some((flow, inn, failed)) = v.flow_failed() => Some(Blocker::new("visual", format!("its flow {flow}{inn} failed at {}, where main's doesn't: fix it, or someone else accepts it on its preview", crate::preview_readers::at_step(failed)))),
                    "changed" => Some(Blocker::new("visual", format!("its pages differ from {} by {:.1}%: someone must accept them on its preview", v.branch, v.percent.max(0.1)))),
                    "accepted" if own(v.by.as_deref()) => Some(Blocker::new("visual", "its visual change was accepted by its own author: someone else must accept it")),
                    "refused" => Some(Blocker::new("visual", format!("{} refused its visual change: push again, or someone accepts it on its preview", v.by.as_deref().unwrap_or("someone")))),
                    _ => None,
                }
            }
            // Reviewers' notes on its preview that are open: resolved there, it's free.
            "notes" => match e.open_notes.as_ref() {
                None => Some(Blocker::new("notes", "its preview's notes haven't been counted yet")),
                Some(n) if n.open > 0 => Some(Blocker::new("notes", format!("{} on its preview: resolve them there", n.said()))),
                Some(_) => None,
            },
            // Its release, rehearsed on the parents' data as it is now, and main's code on its
            // migrated data (pgroll's expand/contract), both at its head, before it lands.
            "release" => {
                // Settled at its head: main's code on its migrated data runs before a preview
                // settles, so a report sent while it converges says nothing of it yet.
                let current = e.head.as_deref().is_none_or(|h| same_head(h, &c.head)) && matches!(e.state.as_str(), "ready" | "sleeping");
                let broke: Vec<String> = e.main_on_change.as_ref().map(|m| m.broke.iter().take(3).map(|(path, status, _)| format!("{path} ({})", if *status == 0 { "no answer".to_string() } else { status.to_string() })).collect()).unwrap_or_default();
                match e.rehearsal.as_ref().filter(|_| current) {
                    None | Some(crate::model::PreviewRehearsal { ok: None, .. }) => Some(Blocker::new("release", "its release hasn't been rehearsed on today's data at its head yet")),
                    // The preview has what the release said.
                    Some(crate::model::PreviewRehearsal { ok: Some(false), .. }) => Some(Blocker::new("release", "its release failed on today's data: see its preview")),
                    Some(_) if !broke.is_empty() => Some(Blocker::new("release", format!("main's code breaks on its migrated data: {}: expand first, contract in a later change", broke.join(", ")))),
                    Some(_) => None,
                }
            }
            // Production's browser checks: not read at its head yet, failing or still running, it
            // waits. None in production is nothing to wait for, once they were read at its head: a
            // new head has none until its preview is up and they're read.
            "browser" => {
                let current = e.head.as_deref().is_none_or(|h| same_head(h, &c.head));
                if !current || !e.browser_checks_read {
                    return Some(Blocker::new("browser", "production's browser checks haven't been read on its preview's head yet"));
                }
                let failed: Vec<String> = e.browser_checks.iter().filter(|x| x.state == "failed").map(|x| format!("{}: {}", x.service, x.name)).collect();
                if e.browser_checks.iter().any(|x| x.state == "pending") {
                    Some(Blocker::new("browser", "production's browser checks haven't finished on its preview's head yet"))
                } else if !failed.is_empty() {
                    Some(Blocker::new("browser", format!("production's browser checks failed on its preview: {}", failed.join(", "))))
                } else {
                    None
                }
            }
            // Regressions against main: routes slower or errors new, until someone other than
            // the author accepts them.
            "regressions" => {
                let routes = e.slower_routes.as_ref().map_or(0, |s| s.routes.len());
                let errors = e.new_errors.as_ref().map_or(0, |n| n.total);
                let own = own(e.regressions_accepted_by.as_deref());
                let over_budget = e.slower_routes.as_ref().is_some_and(|s| s.routes.iter().any(|x| x.budget_ms.is_some()));
                let accepted = e.regressions_accepted_by.is_some() && !own;
                let current = e.head.as_deref().is_none_or(|h| same_head(h, &c.head));
                // A route over its budget needs no comparison with main: it waits now.
                if over_budget && current && !accepted {
                    Some(Blocker::new("regressions", format!("against its budgets and main's preview: {routes} route(s) over budget or slower, {errors} new error(s): fix them, or someone else accepts them on its preview")))
                // Not compared at the change's own head isn't clean: it waits for the comparison.
                } else if !e.regressions_compared || !current {
                    Some(Blocker::new("regressions", "not compared with main's preview at its head yet (a few minutes after its preview is ready, while main's preview is kept)"))
                } else if routes + errors > 0 && (e.regressions_accepted_by.is_none() || own) {
                    Some(Blocker::new("regressions", format!("against main's preview: {routes} route(s) slower, {errors} new error(s): fix them, or someone else accepts them on its preview")))
                } else {
                    None
                }
            }
            // The people named sign off on its preview as a whole, each at its head (asked once
            // the preview is up there). Its own author's never counts: previews never asks them.
            "sign_off" => {
                let Some(s) = e.sign_off.as_ref().filter(|s| same_head(&s.head, &c.head)) else {
                    return Some(Blocker::new("sign_off", "nobody has been asked to sign off on its preview at its head yet"));
                };
                let own: Vec<&str> = s.signed.iter().map(String::as_str).filter(|by| own(Some(by))).collect();
                match s.state.as_str() {
                    "signed" if own.is_empty() => None,
                    "signed" => Some(Blocker::new("sign_off", "its preview was signed off by its own author: someone else must sign off")),
                    "waiting" => Some(Blocker::new("sign_off", format!("its preview waits for a sign-off from {}", s.waiting.join(", ")))),
                    "nobody" => Some(Blocker::new("sign_off", "nobody named to sign off on its preview can: name someone other than its author (`@roll preview sign-off @handle`, or the project's preview rules)")),
                    _ => Some(Blocker::new("sign_off", "nobody has been asked to sign off on its preview at its head yet (they're asked once it's up)")),
                }
            }
            _ => None,
        }
    }

    /// The `required` previews `rules` of a change that has no preview environment (`last`: what
    /// its last one said): each holds unless its last preview passed it at the change's head (a
    /// preview past its TTL at a head that passed doesn't hold it); the author can't switch a rule
    /// off by taking the preview away, and a new change waits for its first preview.
    fn preview_held(c: &Change, last: Option<&crate::model::PreviewEnvironment>, rules: &[&str]) -> Vec<Blocker> {
        const GONE: &str = "it has no preview: wait for its preview, take `[skip preview]` out of its title or the `no-preview` label off, put `[preview]` in its title (also on a branch the project doesn't preview), or push again after its preview was deleted; or an admin lands it over the rule";
        let last = last.filter(|e| e.head.as_deref().is_some_and(|x| same_head(x, &c.head)));
        rules
            .iter()
            .filter_map(|&rule| match last {
                None => Some(Blocker::new(rule, format!("no preview has passed it at its head; {GONE}"))),
                Some(e) => Self::preview_rule(c, e, rule).map(|b| Blocker::new(rule, format!("{}; {GONE}", b.message))),
            })
            .collect()
    }

    /// Can `c` be queued (or land)? The extension point for landing rules: every rule adds
    /// blockers here.
    pub async fn mergeable(&self, r: &RepoRow, c: &Change) -> Result<(), Vec<Blocker>> {
        let settings = self.settings(r).await;
        self.prepare_review(r, c).await;
        let looked = self.prepare_leaks(r, c).await;
        let blockers = self.blockers_after(looked, r, c, &settings);
        if blockers.is_empty() { Ok(()) } else { Err(blockers) }
    }

    /// A change's queue entry as the API shows it.
    pub(crate) fn queue_info(&self, e: &EntryRow) -> Result<QueueInfo> {
        let position = if e.state.active() { Some(self.db.position(e)?) } else { None };
        Ok(Self::queue_info_at(e, position))
    }

    pub(crate) fn queue_info_at(e: &EntryRow, position: Option<u64>) -> QueueInfo {
        QueueInfo {
            id: e.id.clone(),
            position,
            lane: e.lane,
            state: e.state,
            error: e.error.clone(),
            output: e.output.clone(),
            batch: e.batch_id.clone(),
            enqueued_at: e.enqueued_at,
            enqueued_by: e.enqueued_by.clone(),
            finished_at: e.finished_at,
        }
    }

    // ── enqueue, dequeue, pause ──

    /// Queue a change. With the repo's `land_policy = "queue"` this is how it lands; on
    /// `post_merge` repos the queue still tests before landing if asked to.
    pub async fn enqueue(&self, r: &RepoRow, c: &Change, lane: Lane, caller: &Caller) -> Result<Value> {
        self.enqueue_by(r, c, lane, caller.identity().as_deref(), self.credit(caller).as_ref()).await
    }

    /// [`enqueue`](Self::enqueue), recording `by` as who queued it and `credit` as whose profile
    /// its landing counts on (nobody's when it isn't a person's doing).
    pub async fn enqueue_by(&self, r: &RepoRow, c: &Change, lane: Lane, by: Option<&str>, credit: Option<&Credit>) -> Result<Value> {
        match c.state {
            ChangeState::Landed => return Err(Error::Conflict(format!("change {} already landed", c.number))),
            ChangeState::Closed => return Err(Error::Conflict(format!("change {} is closed", c.number))),
            _ => {}
        }
        // What holds the whole queue (its settings, roll's own trouble) doesn't keep a change out
        // of line: it waits there with the rest.
        if let Err(blockers) = self.mergeable(r, c).await
            && blockers.iter().any(|b| !queue_wide(&b.kind))
        {
            return Err(Error::Blocked(blockers));
        }
        let e = self.db.enqueue(&new_id("qe"), &r.id, &c.id, lane, by, credit.map(Credit::stored).as_deref())?;
        let mut promised = self.db.set_change_state_promised(&c.id, ChangeState::Queued, None, None, None)?;
        // A line on its timeline, however it was queued (the button, Land on a queue repo, a
        // revert, a bot), by the person when it was one's doing.
        if c.state != ChangeState::Queued {
            let person = credit.filter(|k| !k.agent).map(|k| k.owner_id.as_str());
            self.db.add_change_events(&c.id, &[("queued", json!({ "lane": lane.as_str() }))], person)?;
        }
        let change = self.change_or_404(&c.id)?;
        self.emit_kept(&mut promised, &r.id, "change", serde_json::to_value(&change).unwrap_or_default());
        self.emit_queue(r);
        self.kick(&r.id);
        let position = self.db.position(&e)?;
        Ok(json!({ "status": "queued", "position": position, "queue_id": e.id, "change": change }))
    }

    /// Take a change out of the queue (it goes back to `open`).
    pub fn dequeue(&self, r: &RepoRow, c: &Change) -> Result<Change> {
        if self.db.remove_entry(&c.id)?.is_none() {
            return Err(Error::Conflict(format!("change {} isn't queued", c.number)));
        }
        // Even a waiting entry may be in a batch being built right now.
        self.unsettle(&r.id);
        if c.state == ChangeState::Queued {
            self.db.set_change_state(&c.id, ChangeState::Open, None, None)?;
        }
        let c = self.change_or_404(&c.id)?;
        self.emit(&r.id, "change", serde_json::to_value(&c).unwrap_or_default());
        self.emit_queue(r);
        Ok(c)
    }

    /// A change in the queue was revised, closed or marked draft: the batch it's in (if any)
    /// is stale, and a revision stays queued.
    pub(crate) fn queued_change_moved(&self, r: &RepoRow, c: &Change, keep: bool) -> Result<()> {
        let Some(e) = self.db.entry_for_change(&c.id)?.filter(|e| e.state.active()) else { return Ok(()) };
        self.unsettle(&r.id);
        if e.state != EntryState::Waiting {
            self.db.set_entry(&e.id, EntryState::Waiting, None, None)?;
        }
        if keep {
            self.db.set_change_state(&c.id, ChangeState::Queued, None, None)?;
            self.kick(&r.id);
        } else {
            self.db.remove_entry(&c.id)?;
            // Marked draft or closed: out of the queue, said on its timeline.
            self.db.add_change_events(&c.id, &[("dequeued", json!({}))], None)?;
        }
        self.emit_queue(r);
        Ok(())
    }

    /// `PATCH /changes/{id}/enqueue`: move a queued change to another lane. It keeps its place
    /// in time, so its position is recomputed by the lane order (urgent first, then by when it
    /// was queued). A change in the batch being tested is moved for the next batch.
    pub fn set_lane(&self, r: &RepoRow, c: &Change, lane: Lane, caller: &Caller) -> Result<Change> {
        if !self.db.set_entry_lane(&c.id, lane)? {
            return Err(Error::Conflict(format!("change {} isn't in the merge queue", c.number)));
        }
        self.db.audit(&r.id, &caller.identity().unwrap_or_default(), "queue_lane", &json!({ "change": c.id, "lane": lane }))?;
        self.emit_queue(r);
        let c = self.change_or_404(&c.id)?;
        self.emit_change(&c);
        Ok(c)
    }

    /// How many changes the batch in flight has (0 when none is).
    pub fn queue_batch_len(&self, repo_id: &str) -> u64 {
        self.queues.workers.lock().get(repo_id).and_then(|w| w.view.lock().as_ref().map(|v| v.changes.len() as u64)).unwrap_or(0)
    }

    pub fn set_queue_paused(&self, r: &RepoRow, caller: &Caller, paused: bool) -> Result<Value> {
        self.db.set_paused(&r.id, paused)?;
        self.db.audit(&r.id, &caller.identity().unwrap_or_default(), if paused { "queue_pause" } else { "queue_resume" }, &json!({}))?;
        if !paused {
            self.kick(&r.id);
        }
        self.emit_queue(r);
        self.queue_view(r)
    }

    /// Throw away what roll CI keeps for `r` here (`Runner::drop_repo`): the next checks start
    /// from the default branch's tree. Audited as `ci_reset`.
    pub async fn reset_ci(&self, r: &RepoRow, caller: &Caller) -> Result<()> {
        let runner = self.runner.read().clone();
        if let Some(runner) = runner {
            runner.drop_repo(&r.id).await;
        }
        self.db.audit(&r.id, &caller.identity().unwrap_or_default(), "ci_reset", &json!({}))?;
        Ok(())
    }

    /// Running queue workers (one per repo with recent queue activity).
    pub fn queue_workers(&self) -> usize {
        self.queues.workers.lock().len()
    }

    /// Mark a worker's batch stale and wake it.
    pub(crate) fn unsettle(&self, repo_id: &str) {
        if let Some(w) = self.queues.workers.lock().get(repo_id) {
            w.dirty.store(true, Ordering::SeqCst);
            w.notify.notify_one();
        }
    }

    // ── views ──

    pub fn queue_view(&self, r: &RepoRow) -> Result<Value> {
        let q = self.db.repo_queue(&r.id)?;
        let settings = self.settings_cached(&r.id);
        let batch = self.queues.workers.lock().get(&r.id).and_then(|w| w.view.lock().clone());
        let entry = |e: &EntryRow, position: Option<u64>| -> Result<Value> {
            let c = self.db.change(&e.change_id)?;
            Ok(json!({
                "id": e.id,
                "change": e.change_id,
                "number": c.as_ref().map(|c| c.number),
                "title": c.as_ref().map(|c| c.title.clone()),
                "author": c.as_ref().map(|c| c.author.clone()),
                // A fork's change (approved to run): its title and what its checks printed are its
                // author's (MCP's lockdown).
                "outside": c.as_ref().is_some_and(|c| c.outside),
                "position": position,
                "lane": e.lane,
                "state": e.state,
                "error": e.error,
                "output": e.output,
                "batch": e.batch_id,
                "enqueued_at": e.enqueued_at,
                "enqueued_by": e.enqueued_by,
                "finished_at": e.finished_at,
            }))
        };
        let active = self.db.active_entries(&r.id)?;
        let entries = active.iter().enumerate().map(|(i, e)| entry(e, Some(i as u64 + 1))).collect::<Result<Vec<_>>>()?;
        let recent = self.db.finished_entries(&r.id, RECENT)?.iter().map(|e| entry(e, None)).collect::<Result<Vec<_>>>()?;
        let (landed_1h, avg_wait_s) = self.db.queue_throughput(&r.id)?;
        let max = settings.queue.batch_size;
        let trouble = self.ci_trouble(&r.id).into_iter().find(|t| t.scope == "queue");
        let state = match (&batch, q.paused) {
            (Some(b), _) => b.state,
            (None, true) => "paused",
            (None, false) if settings.error.is_some() => "held",
            (None, false) => trouble.as_ref().map_or("idle", |t| t.state),
        };
        // A batch with a fork's change in it ran its code: what its checks said is its author's too
        // (MCP's lockdown).
        let mut batch = serde_json::to_value(&batch).unwrap_or(Value::Null);
        let fork_in = batch["changes"].as_array().into_iter().flatten().filter_map(Value::as_str).any(|id| self.db.change(id).ok().flatten().is_some_and(|c| c.outside));
        if fork_in {
            batch["outside"] = json!(true);
        }
        Ok(json!({
            "repo": r.full_name(),
            "policy": r.land_policy,
            "state": state,
            "paused": q.paused,
            "batch": batch,
            "entries": entries,
            "recent": recent,
            "stats": {
                "depth": active.len(),
                "landed_1h": landed_1h,
                "avg_wait_s": avg_wait_s.round(),
                "batch_size": q.batch_size.unwrap_or(max).clamp(1, max),
                "max_batch_size": max,
            },
            "settings": {
                "checks": settings.queue.checks,
                "change_checks": settings.change_checks(&r.required_checks),
                "batch_size": max,
                "timeout_s": settings.queue.timeout_s,
                "require_change_checks": settings.queue.require_change_checks,
                "auto_revert": settings.main.auto_revert,
                "error": settings.error,
            },
            "last_green": q.last_green,
            "trouble": trouble.map(|t| t.view()),
        }))
    }

    /// The `queue` event: enough for a client to know it should refetch `GET …/queue`.
    fn emit_queue(&self, r: &RepoRow) {
        let paused = self.db.repo_queue(&r.id).map(|q| q.paused).unwrap_or(false);
        let depth = self.db.active_entries(&r.id).map(|a| a.len()).unwrap_or(0);
        let batch = self.queues.workers.lock().get(&r.id).and_then(|w| w.view.lock().clone());
        let held = self.settings_cached(&r.id).error.is_some();
        let trouble = self.ci_trouble(&r.id).into_iter().find(|t| t.scope == "queue");
        let state = match (&batch, paused) {
            (Some(b), _) => b.state,
            (None, true) => "paused",
            (None, false) if held => "held",
            (None, false) => trouble.as_ref().map_or("idle", |t| t.state),
        };
        let trouble = trouble.map(|t| t.said());
        self.emit(&r.id, "queue", json!({ "state": state, "paused": paused, "depth": depth, "batch": batch, "trouble": trouble }));
    }

    // ── workers ──

    /// Start processing queues: call once the runner (if any) is plugged in. Resumes what a
    /// previous process left: batches in flight are tested again, and a batch that was landing
    /// counts as landed if its tip made it onto the default branch.
    pub fn start_queues(&self) -> anyhow::Result<()> {
        self.queues.ready.store(true, Ordering::SeqCst);
        let repos = match self.cluster() {
            // In a cluster, the repos this node owns; the rest start on their owners, and a repo
            // taken over later starts when it's taken.
            Some(c) => c.owned().into_iter().map(|(k, _)| k).filter(|k| crate::cluster::is_repo_key(k)).collect(),
            None => self.db.queued_repos()?,
        };
        for repo_id in repos {
            if self.cluster().is_none()
                && let Err(e) = self.recover_queue(&repo_id)
            {
                warn!(repo = %repo_id, error = %e, "recovering a merge queue");
            }
            self.kick(&repo_id);
        }
        Ok(())
    }

    /// Stop a repo's queue worker now (the repo moved to another node, which recovers its batch).
    pub(crate) fn stop_queue(&self, repo_id: &str) {
        if let Some(w) = self.queues.workers.lock().remove(repo_id)
            && let Some(t) = w.task.lock().take()
        {
            t.abort();
        }
        self.set_ci_trouble(repo_id, "queue", None);
    }

    fn recover_queue(&self, repo_id: &str) -> Result<()> {
        let Some(r) = self.db.repo_by_id(repo_id)? else { return Ok(()) };
        let head = self.head(&r)?;
        for e in self.db.active_entries(repo_id)? {
            match e.state {
                EntryState::Waiting => {}
                EntryState::Landing => {
                    let landed = match (&e.landed_as, &head) {
                        (Some(tip), Some(head)) => match self.store.resolve(repo_id, tip)? {
                            Some(tip) => self.store.is_fp_ancestor(repo_id, &tip, head)?,
                            None => false,
                        },
                        _ => false,
                    };
                    if landed {
                        let tip = e.landed_as.clone().unwrap_or_default();
                        self.db.finish_entry(&e.id, EntryState::Landed, None, Some(&tip))?;
                        if let Some(c) = self.db.change(&e.change_id)? {
                            self.mark_landed_as(&c, &tip, None, None)?;
                        }
                        self.queue_landed(&e);
                        info!(repo = %r.full_name(), change = %e.change_id, "a batch that was landing when roll stopped did land");
                    } else {
                        self.db.set_entry(&e.id, EntryState::Waiting, None, None)?;
                    }
                }
                _ => self.db.set_entry(&e.id, EntryState::Waiting, None, None)?,
            }
        }
        Ok(())
    }

    /// Wake (or start) a repo's queue worker. In a cluster only the repo's owner runs it: another
    /// node wakes the owner instead.
    pub(crate) fn kick(&self, repo_id: &str) {
        if !self.queues.ready.load(Ordering::SeqCst) {
            return;
        }
        if self.cluster().is_some() && !self.owns_repo(repo_id) {
            self.kick_owner(repo_id);
            return;
        }
        let Some(code) = self.me.upgrade() else { return };
        let mut workers = self.queues.workers.lock();
        if let Some(w) = workers.get(repo_id) {
            w.notify.notify_one();
            return;
        }
        let w = Arc::new(Worker::default());
        workers.insert(repo_id.to_string(), w.clone());
        let repo_id = repo_id.to_string();
        let task = tokio::spawn({
            let w = w.clone();
            async move { code.work(repo_id, w).await }
        });
        *w.task.lock() = Some(task.abort_handle());
    }

    async fn work(self: Arc<Self>, repo_id: String, w: Arc<Worker>) {
        let clustered = self.cluster().is_some();
        // A node that just took the repo over picks up the batch the previous owner left.
        if clustered && let Err(e) = self.recover_queue(&repo_id) {
            warn!(repo = %repo_id, error = %e, "recovering a merge queue");
        }
        let mut failures = 0u32;
        loop {
            // In a cluster a batch runs only while this node owns the repo. A handoff waits for it, but not for long: the next owner puts
            // a batch that isn't through back in line ([`Code::recover_queue`]). Only one that is landing has all the time a handoff
            // gives: whether it did is best known here.
            w.landing.store(false, Ordering::SeqCst);
            let step = match self.cluster() {
                Some(c) => match c.guard(&repo_id) {
                    Some(g) => {
                        let over = async {
                            g.ending().await;
                            tokio::time::sleep(c.patience()).await;
                            while w.landing.load(Ordering::SeqCst) {
                                tokio::time::sleep(Duration::from_millis(50)).await;
                            }
                        };
                        tokio::select! {
                            biased;
                            step = c.while_guarded(&g, self.step(&repo_id, &w)) => step,
                            () = over => None,
                        }
                    }
                    None => None,
                },
                None => Some(self.step(&repo_id, &w).await),
            };
            let Some(step) = step else {
                let mut workers = self.queues.workers.lock();
                if workers.get(&repo_id).is_some_and(|x| Arc::ptr_eq(x, &w)) {
                    workers.remove(&repo_id);
                    self.set_ci_trouble(&repo_id, "queue", None);
                }
                return;
            };
            let progressed = match step {
                Ok(p) => {
                    failures = 0;
                    p
                }
                Err(e) => {
                    failures += 1;
                    warn!(repo = %repo_id, error = %format!("{e:#}"), "merge queue step failed");
                    *w.view.lock() = None;
                    // Put the batch back in line (or finish it, if it had landed) and try again a
                    // little later.
                    if let Err(e) = self.recover_queue(&repo_id) {
                        warn!(repo = %repo_id, error = %e, "resetting a merge queue after a failure");
                    }
                    tokio::time::sleep(Duration::from_millis(250 * u64::from(failures.min(40)))).await;
                    true
                }
            };
            // The repo is gone (the step removed this worker), or another worker took over.
            if !self.queues.workers.lock().get(&repo_id).is_some_and(|x| Arc::ptr_eq(x, &w)) {
                return;
            }
            if progressed {
                continue;
            }
            tokio::select! {
                _ = w.notify.notified() => {}
                _ = tokio::time::sleep(IDLE) => {
                    let mut workers = self.queues.workers.lock();
                    let idle = self.db.waiting_entries(&repo_id, 1).map(|e| e.is_empty()).unwrap_or(false);
                    if idle && workers.get(&repo_id).is_some_and(|x| Arc::ptr_eq(x, &w)) {
                        workers.remove(&repo_id);
                        self.set_ci_trouble(&repo_id, "queue", None);
                        return;
                    }
                }
            }
        }
    }

    /// One batch: build, test, land or bisect. `false` when there was nothing to do.
    async fn step(&self, repo_id: &str, w: &Worker) -> anyhow::Result<bool> {
        let Some(r) = self.db.repo_by_id(repo_id)? else {
            self.queues.workers.lock().remove(repo_id);
            return Ok(false);
        };
        let q = self.db.repo_queue(repo_id)?;
        if q.paused {
            return Ok(false);
        }
        // Before the settings are read: a landing after this point wakes a held queue.
        let mut landed = self.store.subscribe(repo_id);
        let settings = self.settings(&r).await;
        let max = settings.queue.batch_size;
        let size = q.batch_size.unwrap_or(max).clamp(1, max);
        let waiting = self.db.waiting_entries(repo_id, size)?;
        if waiting.is_empty() {
            // Nothing waits (the batch roll couldn't test was dequeued): nothing is in trouble.
            self.trouble_over(&r);
            return Ok(false);
        }
        // The default branch's roll.toml can't be used: nothing is tested or landed against
        // defaults. Waiting changes stay (their blocker says why); the worker waits to be woken
        // (a landing on the default branch wakes it) and says so on entering and leaving.
        if settings.error.is_some() {
            if !w.held.swap(true, Ordering::SeqCst) {
                self.emit_queue(&r);
            }
            tokio::select! {
                _ = w.notify.notified() => {}
                _ = landed.recv() => {}
                _ = tokio::time::sleep(IDLE) => {}
            }
            return Ok(true);
        }
        if w.held.swap(false, Ordering::SeqCst) {
            self.emit_queue(&r);
        }
        w.dirty.store(false, Ordering::SeqCst);
        let head = self.head(&r)?;

        // Gate: whatever stopped being mergeable while it waited leaves the queue.
        let mut ready = Vec::new();
        let mut unread = None;
        for e in waiting {
            let Some(c) = self.db.change(&e.change_id)? else {
                self.db.finish_entry(&e.id, EntryState::Ejected, Some("the change no longer exists"), None)?;
                continue;
            };
            let c = self.change_view(c)?;
            // A blocker throws it out, so this doesn't leave anything to try again.
            self.prepare_review_fully(&r, &c).await;
            if let Err(blockers) = self.mergeable(&r, &c).await
                && blockers.iter().any(|b| !queue_wide(&b.kind))
            {
                // It stays, and is looked at again: nobody knows that it can't land.
                if let Some(b) = blockers.iter().find(|b| crate::review::is_unread(b)) {
                    unread = Some(b.message.clone());
                    continue;
                }
                let why = blockers.iter().map(|b| b.message.as_str()).collect::<Vec<_>>().join("; ");
                self.eject(&r, &e, &c, &format!("can't land: {why}"), None)?;
                continue;
            }
            // Its commits, or (squashing) its one changeset, made once a head.
            let cs = match self.land_tip(&r, &c, &self.signature(&Caller::Admin, None)).await {
                Ok(cs) => cs,
                Err(err @ Error::Coded(409, ..)) => {
                    self.eject(&r, &e, &c, &format!("can't land: {err}"), None)?;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            ready.push((e, c, cs));
        }
        if ready.is_empty() {
            self.emit_queue(&r);
            return match unread {
                Some(why) => Err(anyhow::anyhow!("a queued change: {why}")),
                None => Ok(true),
            };
        }

        // Build the speculative chain on the scratch ref, starting at the head.
        let batch_id = new_id("qb");
        self.store.update_ref(repo_id, SCRATCH, Expect::Any, head).await?;
        for (e, _, _) in &ready {
            self.db.set_entry(&e.id, EntryState::Testing, Some(&batch_id), None)?;
        }
        *w.view.lock() = Some(BatchView {
            id: batch_id.clone(),
            changes: ready.iter().map(|(e, _, _)| e.change_id.clone()).collect(),
            tip: None,
            started_at: now(),
            state: "testing",
            testing_prefix: None,
            checks: Vec::new(),
        });
        self.emit_queue(&r);
        let mut members: Vec<Member> = Vec::new();
        for (e, c, cs) in ready {
            match self.store.land(repo_id, SCRATCH, cs).await {
                Ok(l) if l.already => {
                    // Already on the default branch (it landed some other way).
                    self.db.finish_entry(&e.id, EntryState::Landed, None, Some(&cs_id(&l.changeset)))?;
                    self.mark_landed_as(&c, &cs_id(&l.changeset), None, None)?;
                }
                Ok(l) => members.push(Member { entry: e, change: c, tip: l.changeset, onto: l.previous }),
                Err(LandError::Conflict(k)) => self.eject_conflict(&r, &e, &c, &k)?,
                // (The database didn't answer: it's no fault of the change's.)
                Err(LandError::Other(err)) if code_sql::unavailable(&err) => return Err(err),
                Err(LandError::Other(err)) => self.eject(&r, &e, &c, &format!("couldn't be rebased onto {}: {err:#}", r.default_branch), None)?,
            }
        }
        if members.is_empty() {
            *w.view.lock() = None;
            self.emit_queue(&r);
            return Ok(true);
        }
        // A tip built on a fork's change (approved to run) holds its words, and so does every tip
        // after it (MCP's lockdown).
        if let Some(first) = members.iter().position(|m| m.change.outside) {
            self.db.mark_outside(repo_id, &members[first..].iter().map(|m| cs_id(&m.tip)).collect::<Vec<_>>())?;
        }
        let tip = members.last().map(|m| m.tip).expect("non-empty");
        if let Some(v) = w.view.lock().as_mut() {
            v.changes = members.iter().map(|m| m.change.id.clone()).collect();
            v.tip = Some(cs_id(&tip));
            v.testing_prefix = Some(members.len());
        }
        self.emit_queue(&r);

        // A tree holding a fork's change (approved to run) is tested alone, sharing nothing, and
        // neither reads nor keeps passes or history; a bisect's prefix without it is the repo's own.
        let trusted = |upto: usize| members[..upto].iter().all(|m| m.change.trusted && !m.change.outside);
        // A check a member deferred to the queue that this batch's tip no longer declares (a
        // batch-mate removed it) is run for that member now, on its own head: the queue still
        // tests what it was promised, and the member answers for its own result.
        let tip_declared = self.declared_checks(&r.id, &tip).await?;
        let removals = self.removed_by(&r, head, &members, &BTreeSet::new()).await?;
        let mut paid = BTreeSet::new();
        for (i, m) in members.iter().enumerate() {
            let owed: BTreeSet<String> = self
                .db
                .checks(&m.change.id)?
                .into_iter()
                .filter(|k| k.decision.as_ref().is_some_and(|d| d.kind == crate::model::DecisionKind::Deferred))
                .map(|k| k.name)
                .filter(|n| tip_declared.as_ref().is_some_and(|d| !d.contains(n)))
                .collect();
            if owed.is_empty() {
                continue;
            }
            // What was deferred is a change-stage run of the change's own head (its class
            // `change`: a landing never takes a pass from it), shown in the batch while it runs.
            let cs = self.store.resolve_or_404(repo_id, &m.change.head)?;
            let own = Under { stage: Stage::Change, base: None, trusted: m.change.trusted && !m.change.outside, removed: None, probe: false, changes: std::slice::from_ref(&m.change.number) };
            let res = self.test_at(&r, &settings, &cs, Some(&owed), Some(w), own).await?;
            let failed = res.failed();
            // Only a run answers for the change: an owed check roll couldn't run, that timed out
            // or whose plan failed is retried like any check roll couldn't run, never ejected.
            if let Some(k) = res.checks.iter().find(|k| k.errored()).or_else(|| res.checks.iter().find(|k| failed.contains(&k.name) && !k.ran())) {
                return self.couldnt_run(&r, head, &members, w, k, &res.checks).await;
            }
            if !failed.is_empty() {
                let names = failed.iter().cloned().collect::<Vec<_>>().join(", ");
                let output: String = res.checks.iter().filter(|k| failed.contains(&k.name)).filter_map(|k| k.summary.as_deref().map(|s| format!("{}:\n{s}", k.name))).collect::<Vec<_>>().join("\n\n");
                let by: BTreeSet<String> = failed.iter().filter_map(|n| removals.get(n)).map(|rm| format!("#{}", rm.by)).collect();
                let by = if by.is_empty() { "the batch".to_string() } else { format!("change {}", by.into_iter().collect::<Vec<_>>().join(", ")) };
                let why = format!("failed the checks it deferred to the merge queue ({names}), run on its own head because {by} removed them from {FILE}");
                self.eject_with(&r, &m.entry, &m.change, &why, Some(&output).filter(|o| !o.is_empty()).map(|o| o.as_str()), None)?;
                self.trouble_over(&r);
                for (j, other) in members.iter().enumerate() {
                    if j != i {
                        self.db.set_entry(&other.entry.id, EntryState::Waiting, None, None)?;
                    }
                }
                *w.view.lock() = None;
                self.emit_queue(&r);
                return Ok(true);
            }
            paid.extend(owed);
        }
        // Checks the default branch requires that this batch removes from roll.toml itself.
        let numbers: Vec<u64> = members.iter().map(|m| m.change.number).collect();
        let removed = self.removed_by(&r, head, &members, &paid).await?;
        let under = Under { stage: Stage::Queue, base: head, trusted: trusted(members.len()), removed: Some(&removed), probe: false, changes: &numbers };
        let result = self.test_at(&r, &settings, &tip, None, Some(w), under).await?;
        if self.restart_if_dirty(&r, &members, w)? {
            return Ok(true);
        }
        // roll couldn't run a check (its runner, not the change): no one is blamed. The batch
        // goes back in line and is tried again a little later.
        if let Some(k) = result.checks.iter().find(|k| k.errored()) {
            return self.couldnt_run(&r, head, &members, w, k, &result.checks).await;
        }
        // The base's answers, for this batch only: its tip and its bisecting steps ask the base
        // the same thing within moments; a batch tried again later asks again.
        let mut answers: BTreeMap<String, bool> = BTreeMap::new();
        let regressions = match self.regressions(&r, &settings, head.as_ref(), &result, &mut answers).await? {
            Judged::Against(failed) => failed,
            Judged::BaseCouldntRun(k) => return self.couldnt_run(&r, head, &members, w, &k, std::slice::from_ref(&*k)).await,
        };
        if regressions.is_empty() {
            // Green only when nothing was excused, the result is whole, and every check is known
            // to pass on this tree.
            let green = self.green(&r, head.as_ref(), &result)?;
            if self.land_members(&r, head, &members, &batch_id, w, green).await? {
                self.db.set_batch_size(repo_id, (size * 2).min(max))?;
                self.trouble_over(&r);
            }
            *w.view.lock() = None;
            self.emit_queue(&r);
            return Ok(true);
        }

        // Bisect: prefix k of the chain is members[..k]; the head (k = 0) passes and the whole
        // batch (k = n) doesn't. Find the first k that fails.
        for m in &members {
            self.db.set_entry(&m.entry.id, EntryState::Bisecting, Some(&batch_id), None)?;
        }
        if let Some(v) = w.view.lock().as_mut() {
            v.state = "bisecting";
        }
        self.emit_queue(&r);
        let (mut lo, mut hi) = (0usize, members.len());
        let mut lo_green = false;
        let mut failure = result;
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if let Some(v) = w.view.lock().as_mut() {
                v.testing_prefix = Some(mid);
                v.tip = Some(cs_id(&members[mid - 1].tip));
            }
            self.emit_queue(&r);
            let removed = self.removed_by(&r, head, &members[..mid], &paid).await?;
            let result = self.test_at(&r, &settings, &members[mid - 1].tip, None, Some(w), Under { trusted: trusted(mid), removed: Some(&removed), changes: &numbers[..mid], ..under }).await?;
            if let Some(k) = result.checks.iter().find(|k| k.errored()) {
                return self.couldnt_run(&r, head, &members, w, k, &result.checks).await;
            }
            if self.restart_if_dirty(&r, &members, w)? {
                return Ok(true);
            }
            let against = match self.regressions(&r, &settings, head.as_ref(), &result, &mut answers).await? {
                Judged::Against(failed) => failed,
                Judged::BaseCouldntRun(k) => return self.couldnt_run(&r, head, &members, w, &k, std::slice::from_ref(&*k)).await,
            };
            if against.is_empty() {
                lo = mid;
                lo_green = self.green(&r, head.as_ref(), &result)?;
            } else {
                hi = mid;
                failure = result;
            }
        }
        // The changes before the culprit were tested together (prefix `lo` passed).
        if lo > 0 && !self.land_members(&r, head, &members[..lo], &batch_id, w, lo_green).await? {
            // The branch moved: everything is rebuilt and tested again.
            for m in &members {
                self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
            }
            *w.view.lock() = None;
            self.emit_queue(&r);
            return Ok(true);
        }
        let culprit = &members[hi - 1];
        let failed = match self.regressions(&r, &settings, head.as_ref(), &failure, &mut answers).await? {
            Judged::Against(failed) => failed,
            Judged::BaseCouldntRun(k) => return self.couldnt_run(&r, head, &members, w, &k, std::slice::from_ref(&*k)).await,
        };
        let why = format!("failed the queue's checks: {}", failed.iter().cloned().collect::<Vec<_>>().join(", "));
        let mut output = String::new();
        for k in failure.checks.iter().filter(|k| failed.contains(&k.name)) {
            if let Some(s) = k.summary.as_deref().filter(|s| !s.is_empty()) {
                let tail: String = s.chars().rev().take(1500).collect::<Vec<_>>().into_iter().rev().collect();
                if !output.is_empty() {
                    output.push_str("\n\n");
                }
                output.push_str(&format!("{}:\n{tail}", k.name));
            }
        }
        self.eject_with(&r, &culprit.entry, &culprit.change, &why, Some(&output).filter(|o| !o.is_empty()).map(|o| o.as_str()), None)?;
        for m in &members[hi..] {
            self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
        }
        self.db.set_batch_size(repo_id, (size / 2).max(1))?;
        self.trouble_over(&r);
        info!(repo = %r.full_name(), change = culprit.change.number, "merge queue ejected a change that failed checks");
        *w.view.lock() = None;
        self.emit_queue(&r);
        Ok(true)
    }

    /// roll couldn't run `k` (its runner, not the change): nobody is blamed or landed. The
    /// batch goes back in line; the queue says so (state, event, a blocker on each waiting change)
    /// and tries again, `[ci_retry]` attempts apart and doubling. Past the bound a batch of more
    /// than one is halved and tried again (a tree-specific failure the runner took for roll's ends
    /// up alone, naming its change, and the changes before it land). A change alone past the
    /// bound is compared with the batch's base: when the same check runs there, what roll can't
    /// run is the change's (a registry host it misspelled fails like an outage) and it's ejected
    /// saying so; when it can't run on the base either, the queue is `stalled`, probing until a
    /// run works. A wake-up doesn't cut the wait short: only time does.
    async fn couldnt_run(&self, r: &RepoRow, base: Option<ChangesetId>, members: &[Member], w: &Worker, k: &Check, all: &[Check]) -> anyhow::Result<bool> {
        // The default branch's (cached): what the base and the change are run with.
        let settings = self.settings(r).await;
        let settings: &Settings = &settings;
        for m in members {
            self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
        }
        *w.view.lock() = None;
        let retry = self.config.ci_retry;
        let changes: Vec<u64> = members.iter().map(|m| m.change.number).collect();
        // The count belongs to the change at the front of the line and the check: changes
        // queued or dequeued behind it don't start it again (a halved batch keeps its front, and
        // starts at 1 below), a new front or another check does. It only says when to compare: a
        // change is ejected only by fresh runs, of the base and then of that change alone.
        let before = self.ci_trouble(&r.id).into_iter().find(|t| t.scope == "queue" && t.check == k.name && t.changes.first() == changes.first());
        let since = before.as_ref().map_or(now(), |t| t.since);
        let mut attempt = before.as_ref().map_or(1, |t| t.attempt + 1);
        if let ([m], Some(base)) = (members, base)
            && attempt > retry.attempts
        {
            let why: String = k.summary.as_deref().unwrap_or("").chars().take(1500).collect();
            let eject = |message: String| -> anyhow::Result<bool> {
                self.eject_with(r, &m.entry, &m.change, &message, Some(&why).filter(|w| !w.is_empty()).map(|w| w.as_str()), None)?;
                info!(repo = %r.full_name(), change = m.change.number, check = %k.name, "merge queue: {message}");
                self.trouble_over(r);
                Ok(true)
            };
            let declared = self.declared_checks(&r.id, &base).await?.unwrap_or_default();
            let errored: BTreeSet<&str> = all.iter().filter(|c| c.errored()).map(|c| c.name.as_str()).chain([k.name.as_str()]).collect();
            if errored.iter().all(|n| !declared.contains(*n)) {
                // Only checks the default branch doesn't declare couldn't run: they can't be
                // compared with it, so making them runnable is the change's to do (as `blame`
                // holds for `Spec`), but only while roll demonstrably runs checks: one of the
                // base's own, afresh, now. Otherwise it's an outage, and the queue stalls.
                if let Some(own) = declared.iter().next()
                    && self.runs_on(r, settings, &base, own, Stage::Main, true).await? == RunsNow::Runs
                {
                    let names = errored.iter().copied().collect::<Vec<_>>().join(", ");
                    return eject(format!("roll couldn't run {names}, which this change adds; it can't be compared with {}, which doesn't declare it, while {own} runs there", r.default_branch));
                }
            } else if self.runs_on(r, settings, &base, &k.name, Stage::Main, true).await? == RunsNow::Runs {
                // Both fresh, in this order: the check runs on the base, and then still can't
                // run on the change. A partial outage that ended meanwhile ejects nobody: the
                // change goes back in line. Nor does roll failing to ask (its runner couldn't
                // plan, the timeout): that is one more failure of roll's own, waited out below
                // like the others, never tried again at once (each try runs the base afresh).
                let trusted = m.change.trusted && !m.change.outside;
                match self.runs_on(r, settings, &m.tip, &k.name, Stage::Queue, trusted).await? {
                    RunsNow::Not => return eject(format!("roll couldn't run {} on this change, while it runs on {}", k.name, r.default_branch)),
                    RunsNow::Runs => {
                        info!(repo = %r.full_name(), change = m.change.number, check = %k.name, "merge queue: the check runs again; the change goes back in line");
                        return Ok(true);
                    }
                    RunsNow::Unknown => {}
                }
            }
        }
        let mut why: String = k.summary.as_deref().unwrap_or("").chars().take(300).collect();
        if attempt > retry.attempts && members.len() > 1 {
            let half = (members.len() / 2).max(1);
            self.db.set_batch_size(&r.id, half)?;
            attempt = 1;
            why = format!("{why}; trying the batch of {} in halves of {half} to find the change it's about", members.len());
        }
        let state = if attempt <= retry.attempts { "retrying" } else { "stalled" };
        let t = crate::ci::Trouble { scope: "queue", state, check: k.name.clone(), attempt: attempt.min(retry.attempts), of: retry.attempts, why, since, changes };
        warn!(repo = %r.full_name(), "{}", t.said());
        self.set_ci_trouble(&r.id, "queue", Some(t));
        self.emit_queue(r);
        tokio::time::sleep(retry.wait(attempt)).await;
        Ok(true)
    }

    /// Whether `check` runs on `cs` now, run there afresh (an earlier pass, a skip or a reuse
    /// proves nothing about now): it ran to an end, passing or failing; it didn't (roll's runner
    /// couldn't run it, or its table makes it impossible); or roll couldn't even ask (no runner,
    /// the runner failed to plan, the queue's timeout).
    async fn runs_on(&self, r: &RepoRow, settings: &Settings, cs: &ChangesetId, check: &str, stage: Stage, trusted: bool) -> anyhow::Result<RunsNow> {
        let Some(runner) = self.runner.read().clone() else { return Ok(RunsNow::Unknown) };
        let only: BTreeSet<String> = [check.to_string()].into();
        let job = Job { repo: r, settings, stage, cs: *cs, trusted, change: None, base: None, only: Some(&only), probe: true, changes: &[], rerun: None, look: false };
        let timeout = Duration::from_secs(settings.queue.timeout_s);
        let Ok(Ok(checks)) = tokio::time::timeout(timeout, self.ci_check(&job, &*runner, &|| true, &|_| {})).await else { return Ok(RunsNow::Unknown) };
        Ok(if checks.iter().any(|k| k.name == check && k.ran() && !k.decision.as_ref().is_some_and(|d| d.unrunnable)) { RunsNow::Runs } else { RunsNow::Not })
    }

    /// A batch ended (it landed, a change was ejected, or nothing waits any more): whatever roll
    /// couldn't run for it is over. A tip that merely ran isn't the end: its bisect may still be
    /// roll's to retry.
    fn trouble_over(&self, r: &RepoRow) {
        if self.ci_trouble(&r.id).iter().any(|t| t.scope == "queue") {
            self.set_ci_trouble(&r.id, "queue", None);
            self.emit_queue(r);
        }
    }

    /// The batch went stale while it tested: its changes go back in line, untouched.
    fn restart_if_dirty(&self, r: &RepoRow, members: &[Member], w: &Worker) -> anyhow::Result<bool> {
        if !w.dirty.swap(false, Ordering::SeqCst) {
            return Ok(false);
        }
        for m in members {
            self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
        }
        *w.view.lock() = None;
        self.emit_queue(r);
        Ok(true)
    }

    /// Land `members` (a tested prefix of the chain) with one compare-and-swap from `head`.
    /// `false` if the default branch moved meanwhile: they go back in line to be rebuilt.
    async fn land_members(&self, r: &RepoRow, head: Option<ChangesetId>, members: &[Member], batch: &str, w: &Worker, green: bool) -> anyhow::Result<bool> {
        let tip = members.last().map(|m| m.tip).expect("non-empty");
        let settings = self.settings(r).await;
        // Each one must still be queued, at the head that was tested, and still mergeable (a
        // required check may have gone red, or the change been closed, while the batch tested).
        for m in members {
            let entry = self.db.entry_for_change(&m.change.id)?;
            let current = self.db.change(&m.change.id)?;
            let moved = entry.is_none_or(|e| e.id != m.entry.id || !e.state.active()) || current.as_ref().is_none_or(|c| c.head != m.change.head);
            let blocked = match current {
                Some(c) if !moved => !Self::base_blockers(r, &self.change_view(c)?, &settings).is_empty(),
                _ => false,
            };
            if moved || blocked {
                for m in members {
                    self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
                }
                return Ok(false);
            }
        }
        if let Some(v) = w.view.lock().as_mut() {
            v.state = "landing";
        }
        w.landing.store(true, Ordering::SeqCst);
        for m in members {
            self.db.set_entry(&m.entry.id, EntryState::Landing, Some(batch), Some(&cs_id(&m.tip)))?;
            self.landing_changes.put((r.id.clone(), m.tip), m.change.id.clone());
        }
        self.emit_queue(r);
        let advanced = self.store.advance(&r.id, &r.default_branch, head, tip).await;
        w.landing.store(false, Ordering::SeqCst);
        match advanced {
            Ok(_) => {}
            Err(e) => {
                info!(repo = %r.full_name(), error = %e, "the default branch moved under the merge queue; rebuilding the batch");
                for m in members {
                    self.db.set_entry(&m.entry.id, EntryState::Waiting, None, None)?;
                }
                return Ok(false);
            }
        }
        for m in members {
            let tip = cs_id(&m.tip);
            self.db.finish_entry(&m.entry.id, EntryState::Landed, None, Some(&tip))?;
            if let Some(c) = self.db.change(&m.change.id)? {
                self.mark_landed_as(&c, &tip, m.onto.as_ref(), None)?;
            }
            self.queue_landed(&m.entry);
        }
        // The tip is green only when its result was whole and nothing in it was excused.
        if green {
            self.set_green(r, &tip)?;
        }
        self.db.touch_repo(&r.id)?;
        Ok(true)
    }

    fn eject_conflict(&self, r: &RepoRow, e: &EntryRow, c: &Change, k: &Conflict) -> anyhow::Result<()> {
        let paths: Vec<String> = k.paths.iter().map(|p| p.path.as_str().to_string()).collect();
        let info = ConflictInfo { paths: paths.clone(), head: k.head.as_ref().map(cs_id).unwrap_or_default() };
        let why = format!("conflicts with changes ahead of it in {}", paths.join(", "));
        self.eject(r, e, c, &why, Some(info))
    }

    /// Take a change out of the queue: `conflict` with the paths, or back to `open`.
    fn eject(&self, r: &RepoRow, e: &EntryRow, c: &Change, why: &str, conflict: Option<ConflictInfo>) -> anyhow::Result<()> {
        self.eject_with(r, e, c, why, None, conflict)
    }

    /// [`eject`](Self::eject), keeping the output (log tail) behind the reason apart.
    fn eject_with(&self, r: &RepoRow, e: &EntryRow, c: &Change, why: &str, output: Option<&str>, conflict: Option<ConflictInfo>) -> anyhow::Result<()> {
        if !self.db.finish_entry_with(&e.id, EntryState::Ejected, Some(why), output, None)? {
            return Ok(());
        }
        self.db.add_change_events(&c.id, &[("dequeued", json!({ "reason": why }))], None)?;
        let mut promised = webhooks::Promises::default();
        if c.state == ChangeState::Queued {
            promised = match &conflict {
                Some(info) => self.db.set_change_state_promised(&c.id, ChangeState::Conflict, None, Some(info), None)?,
                None => self.db.set_change_state_promised(&c.id, ChangeState::Open, None, None, None)?,
            };
        }
        if let Ok(c) = self.change_or_404(&c.id) {
            self.emit_kept(&mut promised, &r.id, "change", serde_json::to_value(&c).unwrap_or_default());
        }
        Ok(())
    }

    // ── testing trees ──

    /// Run checks on `cs`, where a landing is decided: the queue's required checks (or, with
    /// `only`, just those), as roll CI decides them ([`Code::ci_check`]: a check whose paths
    /// didn't change is skipped, a pass on the same inputs stands). `under.trusted`: everything
    /// in it is the repo's own (a tree holding a fork's change isn't). Without a runner (or a
    /// `roll.toml` and an explicit list) there's nothing to run: a pass.
    pub async fn test_at(
        &self,
        r: &RepoRow,
        settings: &Settings,
        cs: &ChangesetId,
        only: Option<&BTreeSet<String>>,
        progress: Option<&Worker>,
        under: Under<'_>,
    ) -> anyhow::Result<TestResult> {
        let Some(runner) = self.runner.read().clone() else {
            // Nothing to run, but no change lands settings that would hold the queue.
            let checks: Vec<Check> = self.tip_settings_guard(r, cs, under).await.into_iter().collect();
            let incomplete = checks.iter().any(Check::errored);
            return Ok(TestResult { checks, incomplete });
        };
        // What runs: `only`, `[queue] checks`, or every check the tree declares. What must pass:
        // the same, but from the default branch: without `[queue] checks`, every check it
        // declares (a batch can't drop a check it's held to by leaving it out of its roll.toml).
        let run_only: Option<BTreeSet<String>> = match only {
            Some(only) => Some(only.clone()),
            None => settings.queue.checks.as_ref().map(|c| c.iter().cloned().collect()),
        };
        let required: BTreeSet<String> = run_only.clone().unwrap_or_else(|| settings.batch_checks().into_iter().collect());
        let set_view = |checks: &[Check]| {
            if let Some(w) = progress
                && let Some(v) = w.view.lock().as_mut()
            {
                v.checks = checks.to_vec();
            }
        };
        let running: Mutex<Vec<Check>> = Mutex::new(Vec::new());
        let report = |k: &Check| {
            let mut all = running.lock();
            match all.iter_mut().find(|x| x.name == k.name) {
                Some(slot) => *slot = k.clone(),
                None => all.push(k.clone()),
            }
            set_view(&all);
        };
        let ran_out = format!("the merge queue's timeout ({}s) ran out", settings.queue.timeout_s);
        let failure = |name: String, summary: String| Check {
            name,
            status: CheckStatus::Failure,
            source: "runner".into(),
            url: None,
            summary: Some(summary),
            started_at: None,
            finished_at: Some(now()),
            decision: None,
            diagnosis: None,
        };
        // A required check this tree no longer declares: removed by a change in it (said so),
        // or a failure of the batch. Shown before anything runs.
        let declared = self.declared_checks(&r.id, cs).await?;
        let mut absent: Vec<Check> = Vec::new();
        if let Some(declared) = &declared {
            for name in required.iter().filter(|n| !declared.contains(*n)) {
                let k = match under.removed.and_then(|m| m.get(name)) {
                    Some(Removal { credited: true, why, .. }) => {
                        let d = crate::model::Decision { kind: crate::model::DecisionKind::Removed, reason: why.clone(), from: None, stage: None, retried: false, errored: false, unrunnable: false, run: None, from_run: None, from_runner: None, used: None, audit: false };
                        Check { name: name.clone(), status: CheckStatus::Skipped, source: "runner".into(), url: None, summary: Some(why.clone()), started_at: None, finished_at: Some(now()), decision: Some(d), diagnosis: None }
                    }
                    Some(Removal { credited: false, why, .. }) => failure(name.clone(), format!("required by the merge queue (the default branch declares it): {why}")),
                    None => failure(name.clone(), format!("required by the merge queue (the default branch declares it), but this tree's {FILE} doesn't")),
                };
                report(&k);
                absent.push(k);
            }
        }
        let job = Job { repo: r, settings, stage: under.stage, cs: *cs, trusted: under.trusted, change: None, base: under.base, only: run_only.as_ref(), probe: under.probe, changes: under.changes, rerun: None, look: false };
        let timeout = Duration::from_secs(settings.queue.timeout_s);
        let mut incomplete = false;
        let mut checks = match tokio::time::timeout(timeout, self.ci_check(&job, &*runner, &|| true, &report)).await {
            Ok(Ok(checks)) => checks,
            // The runner couldn't plan at all (a plan the tree's roll.toml fails is a failed
            // check, not this): roll's side, retried.
            Ok(Err(e)) => vec![errored(FILE, format!("roll's runner couldn't plan this tree's checks: {e:#}"))],
            // An empty or partial result is never a pass: what didn't finish fails, and so does
            // a timeout that came before any check was even planned.
            Err(_) => {
                incomplete = true;
                let mut all = running.lock().clone();
                all.retain(|k| !absent.iter().any(|a| a.name == k.name));
                for k in all.iter_mut().filter(|k| !k.status.finished()) {
                    k.status = CheckStatus::Failure;
                    k.summary = Some(ran_out.clone());
                    k.finished_at = Some(now());
                    // It never finished: not a run (`ran()` false by construction).
                    k.decision = None;
                }
                // Required checks it never got to fail with the timeout, not as undeclared.
                let unrun: Vec<String> = required.iter().filter(|n| !all.iter().any(|k| &k.name == *n) && !absent.iter().any(|a| &a.name == *n)).cloned().collect();
                for name in unrun {
                    all.push(failure(name, format!("{ran_out} before it ran")));
                }
                if !all.iter().any(|k| k.status == CheckStatus::Failure) {
                    all.push(failure("timeout".into(), format!("{ran_out} before its checks finished")));
                }
                all
            }
        };
        checks.extend(absent);
        let missing: Vec<String> = required.iter().filter(|n| !checks.iter().any(|k| &k.name == *n)).cloned().collect();
        for name in missing {
            checks.push(failure(name, format!("required by the merge queue, but {FILE} doesn't declare it")));
        }
        if let Some(k) = self.tip_settings_guard(r, cs, under).await
            && !checks.iter().any(|x| x.name == FILE && x.status == CheckStatus::Failure && !k.errored())
        {
            checks.retain(|x| x.name != FILE);
            checks.push(k);
        }
        set_view(&checks);
        // A check roll couldn't run makes the whole result unusable: it excuses nothing and isn't
        // kept as a baseline.
        let incomplete = incomplete || checks.iter().any(Check::errored);
        Ok(TestResult { checks, incomplete })
    }

    /// The tip's settings, read the way the default branch's will be once it lands, at the
    /// queue: a failure when they'd hold the queue (no change may land that), and roll's own
    /// (`errored`, retried) when the store didn't answer.
    async fn tip_settings_guard(&self, r: &RepoRow, cs: &ChangesetId, under: Under<'_>) -> Option<Check> {
        if under.stage != Stage::Queue {
            return None;
        }
        let (at_tip, keep) = self.settings_at(&r.id, Some(cs)).await;
        let e = at_tip.error?;
        Some(if keep {
            Check { decision: None, ..errored(FILE, format!("this tree's {FILE} would hold the merge queue once it lands: {e}")) }
        } else {
            errored(FILE, format!("couldn't read this tree's {FILE} (the store didn't answer): {e}"))
        })
    }

    /// Whether a batch's tip (built on `base`) may be recorded as the default branch's last green
    /// head: its result is whole, nothing failed, and every check passed on evidence about this
    /// tree (it ran, or a pass on the same inputs, or the tested-tree rule), or was skipped for
    /// unchanged paths on a base that is itself the recorded green (a skip only says the tip
    /// behaves like its base). A check a batch removed is the tip's own table's business. Not
    /// green, the batch still lands: `last_green` just doesn't move.
    fn green(&self, r: &RepoRow, base: Option<&ChangesetId>, result: &TestResult) -> Result<bool> {
        if result.incomplete || !result.failed().is_empty() {
            return Ok(false);
        }
        let path_skip = |k: &Check| k.status == CheckStatus::Skipped && k.decision.as_ref().is_some_and(|d| d.kind == crate::model::DecisionKind::Skipped);
        if !result.checks.iter().any(path_skip) {
            return Ok(true);
        }
        let last = self.db.repo_queue(&r.id)?.last_green;
        Ok(base.is_some_and(|b| last.as_deref() == Some(cs_id(b).as_str())))
    }

    /// Checks that fail in `result` but pass on `base` (the head a batch is built on): only
    /// those count against the batch. Only checks the tip failed are asked of the base, each
    /// once per batch (`known`: the batch's own answers, its tip's and its bisecting steps';
    /// never kept past it). A failure on the tip is excused only by the same check having run and
    /// failed on the base; a base that couldn't answer (roll couldn't run the check there, or
    /// the run didn't finish) decides nothing, and the batch is retried as roll's.
    async fn regressions(&self, r: &RepoRow, settings: &Settings, base: Option<&ChangesetId>, result: &TestResult, known: &mut BTreeMap<String, bool>) -> anyhow::Result<Judged> {
        let failed = result.failed();
        // A tip that didn't finish is excused nothing.
        if failed.is_empty() || result.incomplete {
            return Ok(Judged::Against(failed));
        }
        // Even a recorded green base is asked: a check can start failing everywhere since (a
        // mutable image tag moved), and only a run now says so.
        let Some(base) = base else { return Ok(Judged::Against(failed)) };
        let ask: BTreeSet<String> = failed.iter().filter(|n| !known.contains_key(*n)).cloned().collect();
        if !ask.is_empty() {
            // Never green from here: a run of only the tip's failed checks isn't the base's
            // required checks.
            let b = self.test_at(r, settings, base, Some(&ask), None, Under::base_now()).await?;
            if let Some(k) = b.checks.iter().find(|k| k.errored()) {
                return Ok(Judged::BaseCouldntRun(Box::new(k.clone())));
            }
            if b.incomplete {
                let k = b.checks.iter().find(|k| k.status == CheckStatus::Failure && !k.ran()).cloned();
                return Ok(Judged::BaseCouldntRun(Box::new(k.unwrap_or_else(|| errored("timeout", "the base's run didn't finish".into())))));
            }
            // A synthetic failure on the base (a check it doesn't declare, a plan that failed)
            // says nothing of the check: it excuses nothing.
            for n in ask {
                let ran_failed = b.checks.iter().any(|k| k.name == n && k.status == CheckStatus::Failure && k.ran());
                known.insert(n, ran_failed);
            }
        }
        let excused = |n: &String| known.get(n) == Some(&true) && result.checks.iter().any(|k| &k.name == n && k.status == CheckStatus::Failure && k.ran());
        Ok(Judged::Against(failed.into_iter().filter(|n| !excused(n)).collect()))
    }

    /// The `[checks.*]` names of `cs`'s `roll.toml`: none without one, `None` when it can't be read.
    async fn declared_checks(&self, repo: &str, cs: &ChangesetId) -> anyhow::Result<Option<BTreeSet<String>>> {
        Ok(match self.roll_toml_at(repo, cs).await? {
            crate::ci::RollTomlAt::None => Some(BTreeSet::new()),
            crate::ci::RollTomlAt::Text(t) => t.parse::<toml::Table>().ok().map(|t| t.get("checks").and_then(|c| c.as_table()).map(|c| c.keys().cloned().collect()).unwrap_or_default()),
            crate::ci::RollTomlAt::Unreadable(_) => None,
        })
    }

    /// The checks the default branch requires that `members` (a batch, or a prefix of one, in
    /// landing order) remove from `roll.toml`, each with the change that did. The tip may lack a
    /// removal that's `credited`: by a trusted change, of a check no member still owes (deferred
    /// from its head to the queue and not yet run for it: `paid` ones were).
    async fn removed_by(&self, r: &RepoRow, base: Option<ChangesetId>, members: &[Member], paid: &BTreeSet<String>) -> anyhow::Result<BTreeMap<String, Removal>> {
        // Checks the owner named (the repo's required checks, the default branch's
        // `[queue] checks`) are delisted first, in a change or setting of their own.
        let settings = self.settings(r).await;
        let listed = |n: &str| r.required_checks.iter().any(|x| x == n) || settings.queue.checks.as_ref().is_some_and(|c| c.iter().any(|x| x == n));
        let mut prev = match base {
            Some(b) => self.declared_checks(&r.id, &b).await?.unwrap_or_default(),
            None => BTreeSet::new(),
        };
        let mut owed: BTreeMap<String, u64> = BTreeMap::new();
        let mut out = BTreeMap::new();
        // After a member whose roll.toml couldn't be read, or one from outside the repo, the table
        // isn't one trusted changes made: nothing removed from then on is credited.
        let mut tainted: Option<String> = None;
        for m in members {
            for k in self.db.checks(&m.change.id)? {
                if k.decision.as_ref().is_some_and(|d| d.kind == crate::model::DecisionKind::Deferred) && !paid.contains(&k.name) {
                    owed.entry(k.name).or_insert(m.change.number);
                }
            }
            let Some(now) = self.declared_checks(&r.id, &m.tip).await? else {
                tainted.get_or_insert_with(|| format!("change #{}'s {FILE} can't be read", m.change.number));
                continue;
            };
            let trusted = m.change.trusted && !m.change.outside;
            for n in prev.difference(&now) {
                let why = match (&tainted, trusted) {
                    _ if listed(n) => format!("change #{} removed it from {FILE}, but it's listed as required (the repo's required checks or [queue] checks): delist it first, on its own", m.change.number),
                    (None, true) => format!("removed by change #{}: this batch's {FILE} no longer declares it", m.change.number),
                    (None, false) => format!("change #{} removed it from {FILE}, but a change from outside the repo can't remove a check", m.change.number),
                    (Some(t), _) => format!("change #{} removed it from {FILE}, but no removal counts after {t}", m.change.number),
                };
                out.entry(n.clone()).or_insert(Removal { credited: trusted && tainted.is_none() && !listed(n), why, by: m.change.number });
            }
            if !trusted {
                tainted.get_or_insert_with(|| format!("change #{} from outside the repo", m.change.number));
            }
            prev = now;
        }
        for (n, by) in owed {
            if let Some(rm) = out.get_mut(&n) {
                rm.credited = false;
                rm.why = format!("{}, but change #{by} still owes it (deferred from its head to the merge queue)", rm.why.split(':').next().unwrap_or(&rm.why));
            }
        }
        Ok(out)
    }

    // ── landing policy ──

    /// `POST …/land` on a queue repo: the write becomes a change, and the change is queued.
    /// `credit` is whose profile the landing counts on (a git push's pusher, who isn't `caller`).
    pub(crate) async fn land_via_queue(&self, r: &RepoRow, caller: &Caller, cs: ChangesetId, lane: Lane, by: Option<&str>, credit: Option<&Credit>) -> Result<Value> {
        let head = cs_id(&cs);
        let c = match self.db.change_by_head(&r.id, &head)? {
            Some(c) => self.change_view(c)?,
            None => {
                let info = self.store.info(&r.id, &cs)?.ok_or_else(|| Error::NotFound(format!("changeset {head}")))?;
                let input = json!({
                    "title": info.summary,
                    "body": info.message.split_once('\n').map(|(_, b)| b.trim()).unwrap_or(""),
                    "changeset": head,
                });
                self.create_change(r, caller, &input, None).await?
            }
        };
        let by = by.map(str::to_string).or_else(|| caller.identity());
        let credit = credit.cloned().or_else(|| self.credit(caller));
        self.enqueue_by(r, &c, lane, by.as_deref(), credit.as_ref()).await
    }

    /// A queued change landed: it counts on the profile of whoever queued it (one landing a
    /// change, whatever it was squashed from).
    fn queue_landed(&self, e: &EntryRow) {
        match self.db.entry_credit(&e.id) {
            Ok(Some(credit)) => {
                if let Some(credit) = Credit::parse(&credit) {
                    self.credited(&credit, &e.repo_id, Contribution::Landing, 1);
                }
            }
            Ok(None) => {}
            Err(err) => warn!(entry = %e.id, error = %err, "a queue landing's credit wasn't read"),
        }
    }

    /// An admin landing straight on a queue repo's default branch. Recorded in the audit log.
    pub(crate) fn audit_bypass(&self, r: &RepoRow, caller: &Caller, change: Option<&str>, cs: &ChangesetId, ref_name: &str) -> Result<()> {
        if *caller != Caller::Admin {
            return Err(Error::Forbidden("bypassing the merge queue needs the admin token".into()));
        }
        self.db.audit(
            &r.id,
            &caller.identity().unwrap_or_default(),
            "queue_bypass",
            &json!({ "change": change, "changeset": cs_id(cs), "ref": short_ref(ref_name) }),
        )?;
        warn!(repo = %r.full_name(), changeset = %cs_id(cs), "landed around the merge queue");
        Ok(())
    }
}

/// A check roll couldn't run (its side, never the tree's): it excuses, accuses and passes nothing.
fn errored(name: &str, summary: String) -> Check {
    let decision = crate::model::Decision { kind: crate::model::DecisionKind::Run, reason: summary.clone(), from: None, stage: None, retried: false, errored: true, unrunnable: false, run: None, from_run: None, from_runner: None, used: None, audit: false };
    Check { name: name.into(), status: CheckStatus::Failure, source: "runner".into(), url: None, summary: Some(summary), started_at: None, finished_at: Some(now()), decision: Some(decision), diagnosis: None }
}

/// Blockers that hold the whole queue (the default branch's settings can't be used, roll
/// couldn't run a check): they keep nothing out of the queue and eject nobody.
fn queue_wide(kind: &str) -> bool {
    matches!(kind, "settings" | "ci")
}

/// Whether a preview's head (roll previews names a changeset by its bare id) is the change's
/// (`cs_…`).
fn same_head(preview: &str, change: &str) -> bool {
    preview.trim_start_matches("cs_") == change.trim_start_matches("cs_")
}
