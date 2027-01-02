//! roll CI's runs over HTTP (docs/code/http-api.md, "CI runs"): list and read runs, read or
//! follow a run's log, cancel a change's run, run a check again, and what runs cost.
//!
//! - Reading follows who can read the repo: a private repo's runs and logs are as private as its
//!   code. A public repo's runs are readable by anyone, a fork's untrusted ones too: masked like
//!   every run (an approved fork head runs with the secrets environment its own `roll.toml`
//!   names), marked `outside`, and data (text, never markup) wherever they're shown.
//! - Cancel and rerun are writers'. A fork's change runs again only while a writer's `approve-run`
//!   stands for its head: asking for a rerun approves nothing.
//! - Usage is the owner's: those who manage it.

use super::runs::{RunFilter, RunRow, UsageRow, money};
use super::look::What;
use super::{Job, Rerun, Stage};
use crate::api::{Body, Q};
use crate::places::Asker;
use crate::model::{Change, ChangeState, Check, CheckStatus, DecisionKind, RepoRow};
use crate::{Caller, Code, Error, Result, cs_id};
use axum::extract::{Path, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

type S = State<Arc<Code>>;

/// The most of a log one read returns.
const MAX_READ: u64 = 1 << 20;
/// What one read returns unless asked.
const DEFAULT_READ: u64 = 64 << 10;
/// What one event of a followed log carries at most.
const EVENT_BYTES: u64 = 64 << 10;
/// How long a follower waits for a run that hasn't started before its stream ends.
const QUEUED_WAIT: Duration = Duration::from_secs(300);

pub fn routes() -> Router<Arc<Code>> {
    let repo = |p: &str| format!("/v1/code/repos/{{owner}}/{{repo}}{p}");
    Router::new()
        .route(&repo("/ci/runs"), get(list))
        .route(&repo("/ci/runs/{number}"), get(one))
        .route(&repo("/ci/runs/{number}/log"), get(log))
        .route(&repo("/ci/runs/{number}/files"), get(files))
        .route(&repo("/ci/runs/{number}/log/stream"), get(follow))
        .route(&repo("/ci/runs/{number}/cancel"), post(cancel))
        .route(&repo("/ci/runs/{number}/rerun"), post(rerun))
        .route(&repo("/ci/usage"), get(repo_usage))
        .route(&repo("/green"), get(green))
        .route(&repo("/ci/starter"), get(starter))
        .route(&repo("/ci/estimate"), get(estimate))
        .route("/v1/code/changes/{id}/runs", get(change_runs))
        .route("/v1/code/changes/{id}/receipt", get(receipt))
        .route("/v1/code/changes/{id}/second-look", post(second_look))
        .route("/v1/code/changes/{id}/second-look/{look}/verdict", post(look_verdict))
        .route("/v1/code/owners/{owner}/ci/usage", get(owner_usage))
}

fn number_of(s: &str) -> Result<i64> {
    s.trim_start_matches('#').parse::<i64>().ok().filter(|n| *n > 0).ok_or_else(|| Error::NotFound(format!("run {s}")))
}

impl Code {
    fn run_or_404(&self, r: &RepoRow, number: &str) -> Result<RunRow> {
        let n = number_of(number)?;
        self.db.ci_run(&r.id, n)?.ok_or_else(|| Error::NotFound(format!("run {n} of {}", r.full_name())))
    }

    /// A record as the API shows it, with its change's number and its log's progress while it goes
    /// here.
    pub(crate) fn run_view(&self, r: &RepoRow, row: &RunRow) -> Value {
        let change = row.change_id.as_ref().and_then(|id| self.db.change(id).ok().flatten()).map(|c| c.number);
        let live = self.ci_live.log(&r.id, row.number).map(|l| (l.progress(), l.short_why()));
        row.view(&r.full_name(), change, live)
    }

    /// The bytes of a run's log so far and whether it ended: live here while it goes, the record's
    /// once it ended.
    fn log_extent(&self, r: &RepoRow, row: &RunRow) -> (u64, bool, bool) {
        match self.ci_live.log(&r.id, row.number) {
            Some(l) => {
                let p = l.progress();
                (p.bytes, p.done, p.cut)
            }
            None => (row.log_bytes.max(0) as u64, !matches!(row.status.as_str(), "queued" | "running"), row.log_cut),
        }
    }

    /// `POST …/ci/runs/{n}/rerun`: run the check of a change's run again on the change's head,
    /// as a run (never a skip, a reuse or a retry of history's): its record, queued.
    pub async fn ci_rerun(self: &Arc<Self>, r: &RepoRow, caller: &Caller, row: &RunRow) -> Result<Value> {
        self.check_write(caller, r)?;
        let Some(change_id) = row.change_id.as_deref().filter(|_| row.stage == "change") else {
            return Err(Error::Conflict(format!(
                "run {} was the {}'s: only a change's checks run again on request (the default branch's run again with its next landing, the merge queue's when the change is queued again)",
                row.number,
                match row.stage.as_str() { "main" => "default branch", "look" => "second look", _ => "merge queue" }
            )));
        };
        let c = self.change_or_404(change_id)?;
        if !matches!(c.state, ChangeState::Open | ChangeState::Queued) {
            return Err(Error::Conflict(format!("change #{} is {}: its checks don't run any more", c.number, c.state.as_str())));
        }
        // A fork's code runs with the repo's data only while a writer's approval stands for this
        // head: asking for a rerun approves nothing.
        if (!c.trusted || c.outside) && !c.run_approved {
            return Err(Error::Forbidden(format!("change #{} holds code from outside the repo: a writer approves its head first (POST /v1/code/changes/{}/approve-run)", c.number, c.id)));
        }
        if self.runner.read().is_none() {
            return Err(Error::Unprocessable("checks don't run on this server".into()));
        }
        let cs = self.store.resolve_or_404(&r.id, &c.head)?;
        let declared = match self.roll_toml_at(&r.id, &cs).await.map_err(Error::Internal)? {
            super::RollTomlAt::Text(t) => t.parse::<toml::Table>().ok().and_then(|t| t.get("checks")?.as_table().map(|c| c.contains_key(&row.check))).unwrap_or(false),
            _ => false,
        };
        if !declared {
            return Err(Error::NotFound(format!("check {} isn't in roll.toml at change #{}'s head", row.check, c.number)));
        }
        let by = caller.identity().unwrap_or_else(|| "someone".into());
        let new = super::runs::NewRun {
            check: row.check.clone(),
            stage: super::RunStage::Change,
            change_id: Some(c.id.clone()),
            changes: vec![c.number],
            changeset: cs_id(&cs),
            tree: None,
            trusted: c.trusted && !c.outside,
            decision: DecisionKind::Run,
            reason: format!("runs again: {by} asked for it"),
            from_changeset: None,
            from_stage: None,
            from_run: None,
            retry_of: None,
            rerun_by: Some(by.clone()),
            status: CheckStatus::Queued,
            summary: None,
        };
        let name = r.full_name();
        let usage = self.ci_usage_of(&r.owner_id, &name);
        let number = self.db.create_ci_runs(&r.id, &usage, std::slice::from_ref(&new))?.into_iter().next().ok_or_else(|| Error::Internal(anyhow::anyhow!("no record made")))?;
        self.db.audit(&r.id, &by, "ci_rerun", &json!({ "run": number, "of": row.number, "check": row.check, "change": c.id }))?;
        // Read before the run starts: what's answered is its record, queued.
        let made = self.db.ci_run(&r.id, number);
        let code = self.clone();
        let (repo, check) = (r.clone(), row.check.clone());
        tokio::spawn(async move { code.rerun_now(repo, c, cs, check, by, number).await });
        let made = made?.ok_or_else(|| Error::NotFound(format!("run {number}")))?;
        Ok(self.run_view(r, &made))
    }

    async fn rerun_now(self: Arc<Self>, r: RepoRow, c: Change, cs: code_store::ChangesetId, check: String, by: String, number: i64) {
        let Some(runner) = self.runner.read().clone() else { return };
        let settings = self.settings(&r).await;
        let only: BTreeSet<String> = [check.clone()].into();
        let numbers = [c.number];
        let job = Job {
            repo: &r,
            settings: &settings,
            stage: Stage::Change,
            cs,
            trusted: c.trusted && !c.outside,
            change: Some(&c),
            base: None,
            only: Some(&only),
            probe: false,
            changes: &numbers,
            rerun: Some(Rerun { check: &check, by: &by, number }),
            look: false,
        };
        // As the checks service reports a change's checks: only for the head it ran on, only here.
        let reports = super::reports::Reports::new(&self, &c.id, &c.head);
        let live = || reports.live();
        let report = |k: &Check| reports.say(k);
        let said = match reports.during(self.ci_check(&job, &*runner, &live, &report)).await {
            Ok(_) => None,
            Err(e) => Some(format!("roll couldn't plan the tree's checks: {e:#}")),
        };
        // The runner didn't plan it (a roll.toml it refuses): the record says why.
        if let Ok(Some(row)) = self.db.ci_run(&r.id, number)
            && row.status == "queued"
        {
            let fin = super::runs::Finished {
                status: Some(CheckStatus::Failure),
                outcome: "not_run".into(),
                summary: Some(said.unwrap_or_else(|| "not run: the runner didn't plan it (see the change's roll.toml check)".into())),
                charge: super::runs::Charge::free(super::runs::Free::NotRun, "it didn't run"),
                ..Default::default()
            };
            let _ = self.db.finish_ci_run(&r.id, number, &check, &fin, &self.ci_usage_of(&r.owner_id, &r.full_name()));
        }
    }

    /// `POST …/ci/runs/{n}/cancel`: stop a change's run that's going. Its container is removed
    /// and its room given back; the record says who stopped it. Answers once it stopped.
    pub async fn ci_cancel(&self, r: &RepoRow, caller: &Caller, row: &RunRow) -> Result<Value> {
        self.check_write(caller, r)?;
        if !matches!(row.status.as_str(), "queued" | "running") {
            return Err(Error::Conflict(format!("run {} already ended ({})", row.number, row.status)));
        }
        let by = caller.identity().unwrap_or_else(|| "someone".into());
        const NOT_A_CHANGES: &str = "only a change's runs can be cancelled: the merge queue's stop when it's paused or the change is dequeued, and the default branch's run to their end";
        if row.stage != "change" || row.change_id.is_none() {
            return Err(Error::Conflict(NOT_A_CHANGES.into()));
        }
        // Not started yet: it never will (the record decides, so a start racing this loses or wins whole).
        if row.status == "queued" && self.db.cancel_queued_ci_run(&r.id, row.number, &by)? {
            self.db.audit(&r.id, &by, "ci_cancel", &json!({ "run": row.number, "check": row.check }))?;
            let now = self.db.ci_run(&r.id, row.number)?.ok_or_else(|| Error::NotFound(format!("run {}", row.number)))?;
            return Ok(self.run_view(r, &now));
        }
        match self.ci_live.stop(&r.id, row.number, &by) {
            Err(why) => return Err(Error::Conflict(why.into())),
            Ok(Some(mut gone)) => {
                self.db.audit(&r.id, &by, "ci_cancel", &json!({ "run": row.number, "check": row.check }))?;
                // The run's end is written before it leaves the node's live runs.
                let _ = tokio::time::timeout(Duration::from_secs(30), gone.wait_for(|_| false)).await;
            }
            // Its process went away (a restart, a repo moved): it's lost, not going.
            Ok(None) => self.ci_runs_lost(Some(&r.id)).await,
        }
        let now = self.db.ci_run(&r.id, row.number)?.ok_or_else(|| Error::NotFound(format!("run {}", row.number)))?;
        Ok(self.run_view(r, &now))
    }

    /// An owner's (or one repo's) CI usage in `month`: per repo, per check, and totals, each with
    /// its price.
    fn ci_usage_view(&self, owner: &str, owner_id: &str, month: &str, repo: Option<&RepoRow>) -> Result<Value> {
        let rows = self.db.ci_usage(owner_id, month, repo.map(|r| r.id.as_str()))?;
        let sum = |rows: &[&UsageRow]| {
            let n = |f: fn(&UsageRow) -> i64| rows.iter().map(|r| f(r)).sum::<i64>();
            let mut v = money(n(|r| r.price_nanos));
            v["runs"] = json!(n(|r| r.runs));
            v["not_run"] = json!(n(|r| r.not_run));
            v["free_runs"] = json!(n(|r| r.free_runs));
            // Free runs by why; usage from before roll counted why is `unrecorded`.
            let (no_rates, roll, probe, unrunnable, stopped) = (n(|r| r.free_no_rates), n(|r| r.free_roll), n(|r| r.free_probe), n(|r| r.free_unrunnable), n(|r| r.free_stopped));
            let (own_runner, audit) = (n(|r| r.free_own_runner), n(|r| r.free_audit));
            v["free"] = json!({
                "no_rates": no_rates,
                "roll": roll,
                "probe": probe,
                "audit": audit,
                "unrunnable": unrunnable,
                "stopped": stopped,
                "own_runner": own_runner,
                "unrecorded": (n(|r| r.free_runs) - no_rates - roll - probe - unrunnable - stopped - own_runner - audit).max(0),
            });
            v["preparing_ms"] = json!(n(|r| r.preparing_ms));
            v["running_ms"] = json!(n(|r| r.running_ms));
            v["billed_ms"] = json!(n(|r| r.billed_ms));
            v
        };
        let mut repos: Vec<Value> = Vec::new();
        let mut names: Vec<(&str, &str)> = rows.iter().map(|r| (r.repo_id.as_str(), r.repo.as_str())).collect();
        names.dedup_by_key(|(id, _)| *id);
        for (id, name) in names {
            let of: Vec<&UsageRow> = rows.iter().filter(|r| r.repo_id == id).collect();
            let mut v = sum(&of);
            v["repo"] = json!(name);
            v["checks"] = of
                .iter()
                .map(|r| {
                    let mut c = sum(std::slice::from_ref(r));
                    c["check"] = json!(r.check);
                    c
                })
                .collect();
            repos.push(v);
        }
        let all: Vec<&UsageRow> = rows.iter().collect();
        Ok(json!({
            "owner": owner,
            "repo": repo.map(|r| r.full_name()),
            "month": month,
            "repos": repos,
            "totals": sum(&all),
            "plan": self.ci_plan(owner_id),
        }))
    }
}

impl Code {
    /// What the owner's plan gives its checks, and how much of it this month has used: `null` when
    /// this server bills nobody.
    fn ci_plan(&self, owner_id: &str) -> Value {
        let month = || self.roll_billing()?.ci_month(&self.sandbox_account(owner_id, None).ok()?, self.ci_unreported(owner_id)).ok()?;
        json!(month())
    }
}

fn month_param(m: Option<&str>) -> Result<String> {
    match m {
        Some(m) if m.len() == 7 && m.as_bytes()[4] == b'-' && m.chars().enumerate().all(|(i, c)| i == 4 || c.is_ascii_digit()) => Ok(m.to_string()),
        Some(m) => Err(Error::Invalid(format!("month is YYYY-MM, not {m}"))),
        None => Ok(super::runs::month_of(crate::db::now())),
    }
}

#[derive(Deserialize, Default)]
struct ListQuery {
    change: Option<String>,
    check: Option<String>,
    status: Option<String>,
    stage: Option<String>,
    changeset: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}

const STATUSES: [&str; 6] = ["queued", "running", "success", "failure", "skipped", "cancelled"];
const STAGES: [&str; 5] = ["change", "queue", "main", "probe", "look"];

async fn list(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Q(q): Q<ListQuery>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    if let Some(s) = q.status.as_deref().filter(|s| !STATUSES.contains(s)) {
        return Err(Error::Invalid(format!("status is one of {}, not {s}", STATUSES.join(", "))));
    }
    if let Some(s) = q.stage.as_deref().filter(|s| !STAGES.contains(s)) {
        return Err(Error::Invalid(format!("stage is one of {}, not {s}", STAGES.join(", "))));
    }
    // A change by its id or its number in this repo.
    let change_id = match q.change.as_deref() {
        None => None,
        Some(id) if id.starts_with("chg_") => Some(code.db.change(id)?.filter(|c| c.repo_id == r.id).map(|c| c.id).ok_or_else(|| Error::NotFound(format!("change {id}")))?),
        Some(n) => {
            let n: u64 = n.trim_start_matches('#').parse().map_err(|_| Error::Invalid(format!("change is a number or chg_…, not {n}")))?;
            Some(code.db.change_by_number(&r.id, n)?.map(|c| c.id).ok_or_else(|| Error::NotFound(format!("change #{n}")))?)
        }
    };
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let f = RunFilter { change_id, check: q.check, status: q.status, stage: q.stage, changeset: q.changeset, before: q.before, limit };
    let rows = code.db.ci_runs(&r.id, &f)?;
    let next = (rows.len() as i64 == limit).then(|| rows.last().map(|x| x.number)).flatten();
    Ok(Json(json!({
        "repo": r.full_name(),
        "runs": rows.iter().map(|x| code.run_view(&r, x)).collect::<Vec<_>>(),
        "next_before": next,
    })))
}

async fn one(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    Ok(Json(code.run_view(&r, &row)))
}

async fn files(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    Ok(Json(code.run_files(&r, &row)?))
}

/// `GET …/green`: the default branch's newest commit where everything passed.
async fn green(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.green_view(&r)?))
}

/// `GET …/ci/starter`: checks for a repo that declares none, as a `roll.toml` to open as a change.
async fn starter(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.ci_starter(&r).await?))
}

/// `GET …/ci/estimate`: how many of its last landings needed each check.
async fn estimate(State(code): S, caller: Caller, parts: Parts, Path((owner, repo)): Path<(String, String)>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    Ok(Json(code.ci_estimate(&Asker::of(&caller, &parts), &r).await?))
}

/// `GET /v1/code/changes/{id}/receipt`: what was checked on the change's head, and what wasn't.
async fn receipt(State(code): S, caller: Caller, Path(id): Path<String>) -> Result<Json<Value>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    // Reads trees and kept passes: off the async threads.
    let v = tokio::task::spawn_blocking(move || code.change_receipt(&r, &c)).await.map_err(|e| Error::Internal(e.into()))??;
    Ok(Json(v))
}

#[derive(Deserialize, Default)]
struct LogQuery {
    offset: Option<u64>,
    limit: Option<u64>,
    /// The last this many bytes.
    tail: Option<u64>,
}

async fn log(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>, Q(q): Q<LogQuery>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    let (size, done, cut) = code.log_extent(&r, &row);
    let (offset, limit) = match (q.tail, q.offset) {
        (Some(_), Some(_)) => return Err(Error::Invalid("ask for offset or tail, not both".into())),
        (Some(t), None) => (size.saturating_sub(t.min(MAX_READ)), t.min(MAX_READ)),
        (None, o) => (o.unwrap_or(0), q.limit.unwrap_or(DEFAULT_READ).clamp(1, MAX_READ)),
    };
    let slice = code.read_log(&r.id, row.number, offset, limit, size, done).await.map_err(Error::Internal)?;
    Ok(Json(json!({
        "repo": r.full_name(),
        "run": row.number,
        "offset": slice.offset,
        "next": slice.next,
        "size": size,
        "done": done,
        "cut": cut,
        "outside": !row.trusted,
        "text": slice.text,
    })))
}

#[derive(Deserialize, Default)]
struct FollowQuery {
    offset: Option<u64>,
}

/// `GET …/log/stream?offset=N`: the log from `offset` as `log` events (`{offset, next, text}`), then
/// as it's written, then one `end` event (`{size, cut, status, outcome}`). Under the event streams'
/// limits; on a cluster it runs on the repo's owner, where the run goes.
async fn follow(State(code): S, caller: Caller, parts: Parts, Path((owner, repo, number)): Path<(String, String, String)>, Q(q): Q<FollowQuery>) -> Result<Response> {
    let r = code.readable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    let permit = match code.stream_permit(crate::api::stream_key(&code, &caller, &parts)) {
        Ok(p) => p,
        Err(resp) => return Ok(*resp),
    };
    struct St {
        code: Arc<Code>,
        repo: RepoRow,
        number: i64,
        offset: u64,
        rx: Option<tokio::sync::watch::Receiver<super::LogProgress>>,
        ended: bool,
        /// How long a run that hasn't started is waited for.
        wait_until: Instant,
    }
    let rx = code.ci_live.log(&r.id, row.number).map(|l| l.subscribe());
    let st = St { code: code.clone(), repo: r, number: row.number, offset: q.offset.unwrap_or(0), rx, ended: false, wait_until: Instant::now() + QUEUED_WAIT };
    let stream = futures::stream::unfold(st, |mut st| async move {
        if st.ended {
            return None;
        }
        loop {
            let (size, done, cut) = match &st.rx {
                Some(rx) => {
                    let p = *rx.borrow();
                    (p.bytes, p.done, p.cut)
                }
                None => match st.code.db.ci_run(&st.repo.id, st.number).ok().flatten() {
                    // Waiting to start: follow it once it does (the stream's slot is held meanwhile).
                    Some(x) if x.status == "queued" => {
                        if Instant::now() >= st.wait_until {
                            // Not started within the wait: the stream ends, saying so; the client
                            // follows again. The slot isn't held for a run that may wait for hours.
                            st.ended = true;
                            let ev = SseEvent::default().event("waiting").data(json!({ "status": "queued", "said": "the run hasn't started yet: follow it again" }).to_string());
                            return Some((ev, st));
                        }
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        st.rx = st.code.ci_live.log(&st.repo.id, st.number).map(|l| l.subscribe());
                        continue;
                    }
                    Some(x) => (x.log_bytes.max(0) as u64, true, x.log_cut),
                    None => (0, true, false),
                },
            };
            if st.offset < size {
                match st.code.read_log(&st.repo.id, st.number, st.offset, EVENT_BYTES, size, done).await {
                    Ok(s) if s.next > st.offset => {
                        st.offset = s.next;
                        let ev = SseEvent::default().event("log").data(json!({ "offset": s.offset, "next": s.next, "text": s.text }).to_string());
                        return Some((ev, st));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        st.ended = true;
                        let ev = SseEvent::default().event("error").data(json!({ "error": format!("reading the log: {e:#}") }).to_string());
                        return Some((ev, st));
                    }
                }
            }
            if done {
                st.ended = true;
                let row = st.code.db.ci_run(&st.repo.id, st.number).ok().flatten();
                let ev = SseEvent::default().event("end").data(
                    json!({ "size": size, "cut": cut, "incomplete": row.as_ref().is_some_and(|x| x.log_incomplete), "status": row.as_ref().map(|x| x.status.clone()), "outcome": row.as_ref().and_then(|x| x.outcome.clone()) }).to_string(),
                );
                return Some((ev, st));
            }
            match st.rx.as_mut() {
                Some(rx) => {
                    if rx.changed().await.is_err() {
                        // The run left this node: what's left is in its record.
                        st.rx = None;
                    }
                }
                None => return None,
            }
        }
    });
    let stream = futures::StreamExt::map(stream, move |ev| {
        let _held = &permit;
        Ok::<_, std::convert::Infallible>(ev)
    });
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))).into_response())
}

async fn cancel(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<Json<Value>> {
    let r = code.writable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    Ok(Json(code.ci_cancel(&r, &caller, &row).await?))
}

async fn rerun(State(code): S, caller: Caller, Path((owner, repo, number)): Path<(String, String, String)>) -> Result<(StatusCode, Json<Value>)> {
    let r = code.writable(&caller, &owner, &repo)?;
    let row = code.run_or_404(&r, &number)?;
    Ok((StatusCode::ACCEPTED, Json(code.ci_rerun(&r, &caller, &row).await?)))
}

/// `POST /v1/code/changes/{id}/second-look`: run its old tests on its new code, or tests roll writes.
async fn second_look(State(code): S, caller: Caller, Path(id): Path<String>, Body(b): Body) -> Result<(StatusCode, Json<Value>)> {
    let (r, c) = code.readable_change(&caller, &id)?;
    code.check_write(&caller, &r)?;
    let what = b["what"].as_str().and_then(What::parse).ok_or_else(|| Error::Invalid("what is old_tests or new_tests".into()))?;
    Ok((StatusCode::ACCEPTED, Json(code.second_look(&r, &caller, &c, what).await?)))
}

/// `POST …/second-look/{look}/verdict` {test: its place in the look's `tests`, from 0, right}: a
/// person says whether a finding was right.
async fn look_verdict(State(code): S, caller: Caller, Path((id, look)): Path<(String, String)>, Body(b): Body) -> Result<Json<Value>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    code.check_write(&caller, &r)?;
    let (Some(test), Some(right)) = (b["test"].as_i64(), b["right"].as_bool()) else {
        return Err(Error::Invalid("give test (a number) and right (true or false)".into()));
    };
    Ok(Json(code.look_verdict(&r, &caller, &c, &look, test, right)?))
}

#[derive(Deserialize, Default)]
struct ChangeRunsQuery {
    /// Every head's runs, not only the current head's.
    all: Option<bool>,
}

/// `GET /v1/code/changes/{id}/runs`: the change's runs at its head (every head's with `all=true`),
/// newest first: which check failed, why, and where its log is, in one call.
async fn change_runs(State(code): S, caller: Caller, Path(id): Path<String>, Q(q): Q<ChangeRunsQuery>) -> Result<Json<Value>> {
    let (r, c) = code.readable_change(&caller, &id)?;
    let head = (!q.all.unwrap_or(false)).then(|| code.store.resolve(&r.id, &c.head).ok().flatten().map(|cs| cs_id(&cs))).flatten();
    let f = RunFilter { change_id: Some(c.id.clone()), changeset: head, limit: 200, ..Default::default() };
    let rows = code.db.ci_runs(&r.id, &f)?;
    let failed: Vec<Value> = rows
        .iter()
        .filter(|x| x.status == "failure")
        .map(|x| json!({ "run": x.number, "check": x.check, "outside": !x.trusted, "summary": x.summary, "log_bytes": x.log_bytes }))
        .collect();
    Ok(Json(json!({
        "repo": r.full_name(),
        "change": c.number,
        "id": c.id,
        "head": c.head,
        "runs": rows.iter().map(|x| code.run_view(&r, x)).collect::<Vec<_>>(),
        "failed": failed,
    })))
}

#[derive(Deserialize, Default)]
struct MonthQuery {
    month: Option<String>,
}

async fn repo_usage(State(code): S, caller: Caller, Path((owner, repo)): Path<(String, String)>, Q(q): Q<MonthQuery>) -> Result<Json<Value>> {
    let r = code.readable(&caller, &owner, &repo)?;
    code.check_manage(&caller, &r)?;
    let month = month_param(q.month.as_deref())?;
    Ok(Json(code.ci_usage_view(&r.owner, &r.owner_id, &month, Some(&r))?))
}

async fn owner_usage(State(code): S, caller: Caller, Path(owner): Path<String>, Q(q): Q<MonthQuery>) -> Result<Json<Value>> {
    let o = code.owner_or_404(&owner)?;
    code.check_manages_owner(&caller, &o, "read the CI usage of")?;
    let month = month_param(q.month.as_deref())?;
    Ok(Json(code.ci_usage_view(&o.name, &o.id, &month, None)?))
}
