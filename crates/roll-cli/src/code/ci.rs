//! `roll code ci runs|receipt|look|init|show|logs|cancel|rerun|usage|reset`: roll CI's runs over the HTTP API
//! (docs/code/http-api.md, "CI runs"; docs/code/ci-runs.md).
//!
//! What a check printed is its code's text, a fork's included: a log is printed line by line
//! through [`crate::preview::log_line`] (colours kept; every other escape and control character
//! dropped or shown as U+FFFD), and summaries through [`crate::preview::printable`], so nothing in
//! it can move the cursor, set the title or write the clipboard. `--json` prints the API's JSON
//! through [`json_text`].

use super::{Client, Spec, enc};
use crate::mcp_upstream::json_text;
use crate::preview::{log_line, printable};
use crate::s;
use anyhow::{Context, bail};
use clap::Subcommand;
use reqwest::Method;
use serde_json::{Value, json};
use std::io::Write;

#[derive(Subcommand)]
pub enum CiCmd {
    /// A repo's CI runs and decisions, newest first.
    Runs {
        /// owner/repo
        repo: String,
        /// Only this change's (its number or chg_…).
        #[arg(long)]
        change: Option<String>,
        /// Only this check's.
        #[arg(long)]
        check: Option<String>,
        /// queued, running, success, failure, skipped or cancelled.
        #[arg(long)]
        status: Option<String>,
        /// change, queue, main, probe or look.
        #[arg(long)]
        stage: Option<String>,
        /// Runs numbered below this (the next page).
        #[arg(long)]
        before: Option<i64>,
        #[arg(long, default_value_t = 30)]
        limit: i64,
    },
    /// What was checked on a change and what wasn't: checks that ran, earlier passes that still hold,
    /// and changed files no check used.
    Receipt {
        /// chg_… or owner/repo#number
        change: String,
        /// Until its checks end; exit 1 when one failed.
        #[arg(long)]
        wait: bool,
    },
    /// Look again at a change, for what its own tests can't say: the tests it edited or removed run
    /// as they were (`--old-tests`), or roll writes a few that pass before it and fail after
    /// (`--new-tests`). It's charged like a check and blocks nothing.
    #[command(group(clap::ArgGroup::new("what").required(true)))]
    Look {
        /// chg_… or owner/repo#number
        change: String,
        #[arg(long, group = "what")]
        old_tests: bool,
        #[arg(long, group = "what")]
        new_tests: bool,
        /// Until it ends; exit 1 when it found something.
        #[arg(long)]
        wait: bool,
    },
    /// The checks a repo without any could start from, read from its GitHub Actions jobs or its
    /// own project files. Prints a roll.toml; nothing changes unless `--open`.
    Init {
        /// owner/repo
        repo: String,
        /// Open it as a change, where the checks run once before it lands.
        #[arg(long)]
        open: bool,
    },
    /// What CI saves here: of the last landings, how many needed each check. Nothing runs.
    Estimate {
        /// owner/repo
        repo: String,
    },
    /// One run: what it was for, the decision, how it ended, timings and cost.
    Show { repo: String, run: i64 },
    /// A run's whole output (secret values masked); `-f` follows a running one to its end.
    Logs {
        repo: String,
        run: i64,
        #[arg(short = 'f', long)]
        follow: bool,
        /// Only the last this many bytes.
        #[arg(long)]
        tail: Option<u64>,
    },
    /// Stop a change's run that's queued or running.
    Cancel { repo: String, run: i64 },
    /// Run that run's check again on its change's head.
    Rerun { repo: String, run: i64 },
    /// What CI runs cost in a month: an owner's, or owner/repo's. Those who manage the owner.
    Usage {
        /// An owner, or owner/repo.
        of: String,
        /// YYYY-MM (default: this UTC month).
        #[arg(long)]
        month: Option<String>,
    },
    /// Throw away what CI keeps for owner/repo (build outputs and caches of landed runs): the next
    /// checks start from the default branch's tree. Whoever manages the repo.
    Reset { repo: String },
    /// GitHub Actions on roll's machines. For owner/repo: which of its jobs can run there, and with
    /// `--open` the pull request that moves them. For an owner: whether its GitHub organisations use
    /// them, what runs now, and what a size costs.
    Actions {
        /// The owner on roll, or owner/repo for one repository of its GitHub organisation.
        of: String,
        /// Open the pull request on GitHub that changes the jobs' `runs-on` lines, and turn it on for
        /// the organisation.
        #[arg(long, conflicts_with = "state")]
        open: bool,
        /// Turn it on for an owner, or off again (jobs going end where they are).
        #[arg(value_parser = ["on", "off"])]
        state: Option<String>,
        /// The organisation's name on GitHub, when several are connected.
        #[arg(long, requires = "state")]
        org: Option<String>,
    },
    /// Runners on your own machines: register one, enable it for a repo, run it (`up`).
    #[command(subcommand)]
    Runner(RunnerCmd),
}

/// `roll code ci runner …` (docs/code/ci-runners.md).
#[derive(Subcommand)]
pub enum RunnerCmd {
    /// Register a runner for an owner and print its token, once (those who manage the owner).
    Add {
        owner: String,
        /// What to call it: letters, digits, dots, dashes, underscores.
        name: String,
    },
    /// An owner's runners: online or not, and the repos that enabled them.
    #[command(alias = "ls")]
    List { owner: String },
    /// Revoke a runner: its token and link stop at once, its passes stop counting, and what it
    /// was running is roll's to run again.
    Revoke { owner: String, runner: String },
    /// The runners owner/repo's checks go to, what each may receive, and the fallback.
    Show { repo: String },
    /// Let owner/repo's checks run on one of the owner's runners (the repo's managers). It gets
    /// none of the repo's secrets environments unless named here.
    Enable {
        repo: String,
        runner: String,
        /// A secrets environment this runner may receive for the repo's checks (repeat it).
        #[arg(long = "env", value_name = "ENVIRONMENT")]
        environments: Vec<String>,
    },
    /// Stop owner/repo's checks going to a runner: its passes there stop counting.
    Disable { repo: String, runner: String },
    /// Whether owner/repo's checks run on roll's own runner when none of its runners takes them
    /// (off: they wait for one).
    Fallback {
        repo: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// Run this machine's runner until it's stopped: it takes the owner's jobs over one outbound
    /// link and runs each in a hardened container of this machine's Docker. Linux and macOS.
    Up(super::runner::Up),
    /// Which runner a token is, as roll answers it (without taking jobs).
    Status(super::runner::TokenArgs),
}

/// The API's JSON as a terminal can be shown it (`--json`): a check's output is its code's text.
fn out(v: &Value) -> anyhow::Result<()> {
    println!("{}", json_text(v));
    Ok(())
}

/// Nano-dollars as dollars, to the micro-dollar (what the API's `_usd` fields say).
fn usd(v: &Value) -> String {
    format!("${:.6}", v.as_f64().unwrap_or(0.0))
}

fn ms(v: &Value) -> String {
    match v.as_i64() {
        Some(n) if n >= 60_000 => format!("{}m{}s", n / 60_000, n % 60_000 / 1000),
        Some(n) => format!("{:.1}s", n as f64 / 1000.0),
        None => "-".into(),
    }
}

/// One line per run.
fn run_line(r: &Value) -> String {
    let change = match r["change"]["number"].as_u64() {
        Some(n) => format!("#{n}"),
        None => s(&r["stage"]),
    };
    let how = match (r["outcome"]["kind"].as_str(), r["outcome"]["exit_code"].as_i64()) {
        (Some("failed"), Some(c)) => format!("exit {c}"),
        (Some(k), _) => k.replace('_', " "),
        (None, _) => s(&r["decision"]["kind"]),
    };
    let took = r["timings"]["running_ms"].as_i64().map(|n| ms(&json!(n))).unwrap_or_default();
    format!("{:>6}  {:<20} {:<9} {:<14} {:<8} {took}", r["number"], printable(&s(&r["check"])), s(&r["status"]), how, change)
}

fn receipt(v: &Value) {
    println!("{}", printable(&s(&v["said"])));
    for k in v["checks"].as_array().into_iter().flatten() {
        println!("  {:<14} {:<20} {}", s(&k["how"]).replace('_', " "), printable(&s(&k["name"])), printable(&s(&k["why"])));
        if let Some(why) = k["always_runs"].as_str() {
            println!("  {:<14} {:<20} runs on every change: {}", "", "", printable(why));
        }
    }
    let unchecked: Vec<&Value> = v["files"].as_array().into_iter().flatten().filter(|f| f["state"] == "unchecked").collect();
    if !unchecked.is_empty() {
        println!("not checked:");
        for f in unchecked {
            println!("  {}", printable(&s(&f["path"])));
        }
    }
    for u in v["unknown"].as_array().into_iter().flatten() {
        println!("can't say what {} checked: {}", printable(&s(&u["check"])), printable(&s(&u["why"])));
    }
    let list = |v: &Value| v.as_array().into_iter().flatten().map(|x| printable(&s(x))).collect::<Vec<_>>();
    if v["risk"]["level"].as_str().is_some_and(|l| l != "low") {
        println!("{} risk: {}", s(&v["risk"]["level"]), list(&v["risk"]["reasons"]).join(", "));
    }
    for (k, said) in [("edited", "test edited"), ("removed", "test removed")] {
        for p in list(&v["tests"][k]) {
            println!("{said}: {p}");
        }
    }
    if let Some(n) = v["preview"]["new_errors"].as_u64() {
        println!("its preview against {}'s: new errors {n}, slower routes {}", printable(&s(&v["preview"]["against"])), v["preview"]["slower_routes"].as_array().map_or(0, Vec::len));
        if let Some(asked) = v["preview"]["replay"]["asked"].as_u64() {
            println!("the same {asked} requests asked of both: {} answered differently", v["preview"]["replay"]["differs"]);
        }
        for q in v["preview"]["replay"]["differ"].as_array().into_iter().flatten() {
            println!("  {} {}: {}, was {}", printable(&s(&q["method"])), printable(&s(&q["path"])), q["status"], q["main_status"]);
        }
    }
    for l in v["second_look"]["looks"].as_array().into_iter().flatten() {
        look(l);
    }
}

fn estimate(v: &Value) {
    let (landings, every, needed) = (&v["landings"], v["every"]["runs"].as_u64().unwrap_or(0), v["needed"]["runs"].as_u64().unwrap_or(0));
    if every == 0 {
        println!("roll can't say yet: it needs one passing run of a check, on any change");
    } else {
        println!("of the last {landings} landings' {every} check runs, roll would have run {needed} (an estimate)");
        if let Some((all, some)) = v["every"]["ms"].as_u64().filter(|m| *m > 0).zip(v["needed"]["ms"].as_u64()) {
            println!("run time: {} instead of {}", ms(&json!(some)), ms(&json!(all)));
        }
        if v["saved_nanos"].as_i64().is_some_and(|n| n > 0) {
            println!("saved: about {}", usd(&json!(v["saved_nanos"].as_f64().unwrap_or(0.0) / 1e9)));
        }
    }
    for k in v["checks"].as_array().into_iter().flatten() {
        let needed = match k["needed"].as_u64() {
            Some(n) => format!("{n} of {landings}"),
            None => "not known yet".into(),
        };
        println!("  {:<20} {needed:<14} {}", printable(&s(&k["name"])), k["always_runs"].as_str().map(|w| format!("always runs: {}", printable(w))).unwrap_or_default());
    }
}

/// A second look, as `ci look` and the receipt print it.
fn look(l: &Value) {
    let what = if l["what"] == "old_tests" { "old tests" } else { "new tests" };
    match l["state"].as_str() {
        Some("done") => println!("{what}: {}", printable(&s(&l["result"]["said"]))),
        Some("failed") => println!("{what}: it didn't run: {}", printable(&s(&l["error"]))),
        _ => println!("{what}: running"),
    }
    for t in l["result"]["tests"].as_array().into_iter().flatten().filter(|t| t["state"] == "found") {
        println!("  {}", printable(&s(if t["why"].is_null() { &t["checks"] } else { &t["why"] })));
        println!("  {} (run {} before, {} after): {}", printable(&s(&t["path"])), t["before"], t["after"], printable(&s(&t["command"])));
    }
}

/// `roll code green`.
pub(super) async fn green(c: &Client<'_>, json_out: bool, repo: &str, start: bool) -> anyhow::Result<()> {
    let v = c.get(&format!("{}/green", Spec::parse(repo)?.path())).await?;
    if json_out {
        return out(&v);
    }
    let commit = |k: &str| v[k]["git"].as_str().map(str::to_string);
    if start {
        println!("{}", commit("start").context("nothing has landed there yet")?);
        return Ok(());
    }
    let short = |k: &str| commit(k).map(|g| g.chars().take(12).collect::<String>()).unwrap_or_else(|| s(&v[k]["changeset"]));
    let branch = printable(&s(&v["branch"]));
    if v["green"].is_null() {
        println!("no commit of {branch} has passed every check yet");
    } else {
        let behind = match v["behind"].as_u64() {
            Some(0) => "the newest commit".to_string(),
            Some(1) => "1 landing since".into(),
            Some(n) => format!("{n} landings since"),
            None => String::new(),
        };
        println!("{branch} is green at {} ({behind})  {}", short("green"), printable(&s(&v["green"]["summary"])));
    }
    for b in v["broken"].as_array().into_iter().flatten() {
        println!("broken: #{} {}", b["number"], printable(&s(&b["title"])));
    }
    if !v["start"].is_null() {
        println!("start new work from {}", short("start"));
    }
    Ok(())
}

fn show(r: &Value) {
    println!("run {} · {} · {}", r["number"], printable(&s(&r["check"])), s(&r["status"]));
    let what = match r["change"]["number"].as_u64() {
        Some(n) => format!("change #{n}"),
        None => format!("{} stage", s(&r["stage"])),
    };
    println!("  for       {what} at {}{}", s(&r["changeset"]), if r["trusted"] == false { " (code from outside the repo)" } else { "" });
    println!("  decision  {}: {}", s(&r["decision"]["kind"]), printable(&s(&r["decision"]["reason"])));
    if let Some(from) = r["decision"]["from"].as_object() {
        println!("  from      {} ({}), run {}", s(&from["changeset"].clone()), s(&from["stage"].clone()), s(&from["run"].clone()));
    }
    if let Some(n) = r["decision"]["retry_of"].as_i64() {
        println!("  retry of  run {n}");
    }
    if let Some(by) = r["decision"]["rerun_by"].as_str() {
        println!("  rerun by  {}", printable(by));
    }
    if let Some(o) = r["outcome"].as_object() {
        let mut said = s(&o["kind"].clone());
        if let Some(c) = o["exit_code"].as_i64() {
            said.push_str(&format!(", exit code {c}"));
        }
        if let Some(w) = o["whose"].as_str() {
            said.push_str(&format!(", {} ({})", if w == "roll" { "roll's failure" } else { "its roll.toml's" }, s(&o["about"].clone())));
        }
        if let Some(by) = o["stopped_by"].as_str() {
            said.push_str(&format!(", stopped by {}", printable(by)));
        }
        println!("  outcome   {said}");
    }
    if r["runner"]["class"] == "self" {
        println!("  runner    {} (the owner's own machine)", printable(&s(&r["runner"]["name"])));
    }
    if let Some(w) = r["warm"].as_object() {
        println!("  workspace {}", printable(&s(&w["why"].clone())));
    }
    if r["timings"].is_object() {
        let t = &r["timings"];
        println!("  timings   queued {} · preparing {} · running {} · first output {}", ms(&t["queued_ms"]), ms(&t["preparing_ms"]), ms(&t["running_ms"]), ms(&t["first_output_ms"]));
    }
    if r["size"].is_object() {
        println!("  size      {} CPU, {} MiB · node {}", s(&r["size"]["cpus"]), s(&r["size"]["memory_mb"]), s(&r["node"]));
    }
    println!("  log       {} bytes{}{}", s(&r["log"]["bytes"]), if r["log"]["cut"] == true { ", cut at its cap" } else { "" }, if r["log"]["live"] == true { ", still being written" } else { "" });
    if let Some(c) = r["cost"].as_object() {
        match c["charged_to"].as_str() {
            Some("owner") => println!("  cost      {} for {}", usd(&c["price_usd"]), ms(&c["billed_ms"])),
            _ => println!("  cost      nothing: {}", printable(&s(&c["free"]))),
        }
    }
    if let Some(sum) = r["summary"].as_str() {
        println!();
        for l in sum.lines() {
            println!("  {}", log_line(l));
        }
    }
}

/// Print log text line by line, made safe; `carry` holds a line not ended yet (a piece of a
/// followed log may end mid-line).
fn print_log(text: &str, carry: &mut String, last: bool) {
    carry.push_str(&text.replace("\r\n", "\n"));
    let mut out = std::io::stdout().lock();
    while let Some(i) = carry.find('\n') {
        let line: String = carry.drain(..=i).collect();
        let _ = writeln!(out, "{}", log_line(line.trim_end_matches('\n')));
    }
    if last && !carry.is_empty() {
        let _ = writeln!(out, "{}", log_line(carry));
        carry.clear();
    }
    let _ = out.flush();
}

pub(super) async fn ci(c: &Client<'_>, json_out: bool, cmd: CiCmd) -> anyhow::Result<()> {
    match cmd {
        CiCmd::Runner(cmd) => return runner(c, json_out, cmd).await,
        CiCmd::Reset { repo } => {
            let v = c.post(&format!("{}/ci/reset", Spec::parse(&repo)?.path()), json!({})).await?;
            if json_out {
                return out(&v);
            }
            println!("reset what CI keeps for {}", s(&v["repo"]));
        }
        CiCmd::Runs { repo, change, check, status, stage, before, limit } => {
            let mut q = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in [("change", change), ("check", check), ("status", status), ("stage", stage), ("before", before.map(|b| b.to_string())), ("limit", Some(limit.to_string()))] {
                if let Some(v) = v {
                    q.append_pair(k, &v);
                }
            }
            let v = c.get(&format!("{}/ci/runs?{}", Spec::parse(&repo)?.path(), q.finish())).await?;
            if json_out {
                return out(&v);
            }
            let runs = v["runs"].as_array().cloned().unwrap_or_default();
            if runs.is_empty() {
                println!("no runs");
            }
            for r in &runs {
                println!("{}", run_line(r));
            }
            if let Some(n) = v["next_before"].as_i64() {
                println!("more: --before {n}");
            }
        }
        CiCmd::Receipt { change, wait } => {
            let path = format!("{}/receipt", c.item("changes", &change).await?.0);
            // Its checks are planned a moment after a push: none yet isn't none.
            let mut unplanned = 5;
            let v = loop {
                let v = c.get(&path).await?;
                let checks = v["checks"].as_array().map(Vec::as_slice).unwrap_or_default();
                let planning = checks.is_empty() && unplanned > 0;
                if !wait || !(planning || checks.iter().any(|k| k["how"] == "running")) {
                    break v;
                }
                unplanned -= u32::from(planning);
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            };
            let failed = v["checks"].as_array().is_some_and(|k| k.iter().any(|k| k["how"] == "failed"));
            if json_out {
                out(&v)?;
            } else {
                receipt(&v);
            }
            if wait && failed {
                bail!("a check failed");
            }
        }
        CiCmd::Look { change, old_tests, new_tests: _, wait } => {
            let path = c.item("changes", &change).await?.0;
            let mut l = c.post(&format!("{path}/second-look"), json!({ "what": if old_tests { "old_tests" } else { "new_tests" } })).await?;
            while wait && l["state"] == "running" {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let v = c.get(&format!("{path}/receipt")).await?;
                // Gone from the receipt: the change has a newer head.
                l = v["second_look"]["looks"].as_array().into_iter().flatten().find(|x| x["id"] == l["id"]).cloned().context("the change moved on: ask again for its new head")?;
            }
            if json_out {
                out(&l)?;
            } else {
                look(&l);
            }
            if wait && (l["state"] == "failed" || l["result"]["found"] == true) {
                bail!(if l["state"] == "failed" { "it didn't run" } else { "it found something to look at" });
            }
        }
        CiCmd::Init { repo, open } => {
            let path = Spec::parse(&repo)?.path();
            let v = c.get(&format!("{path}/ci/starter")).await?;
            if json_out && !open {
                return out(&v);
            }
            for l in v["left_out"].as_array().into_iter().flatten() {
                eprintln!("left out: {}: {}", printable(&s(&l["what"])), printable(&s(&l["why"])));
            }
            let Some(text) = v["files"]["roll.toml"]["content"].as_str() else {
                bail!(if v["declares"] == true { "its roll.toml has checks already" } else { "roll didn't find how this repository is tested: write a check in roll.toml (docs/code/ci.md)" });
            };
            if !open {
                for line in text.lines() {
                    println!("{}", printable(line));
                }
                return Ok(());
            }
            const TITLE: &str = "Add checks to roll.toml";
            let from: std::collections::BTreeSet<String> = v["checks"].as_array().into_iter().flatten().map(|k| s(&k["from"])).collect();
            let body = format!("roll suggested these checks from {}.", from.into_iter().collect::<Vec<_>>().join(", "));
            let made = c.post(&format!("{path}/changes"), json!({ "title": TITLE, "message": TITLE, "body": body, "base": v["base"], "files": v["files"] })).await?;
            if json_out {
                return out(&made);
            }
            println!("opened change #{}: its checks run there first (roll code ci receipt {repo}#{} --wait)", made["number"], made["number"]);
        }
        CiCmd::Estimate { repo } => {
            let v = c.get(&format!("{}/ci/estimate", Spec::parse(&repo)?.path())).await?;
            if json_out {
                out(&v)?;
            } else {
                estimate(&v);
            }
        }
        CiCmd::Show { repo, run } => {
            let v = c.get(&format!("{}/ci/runs/{run}", Spec::parse(&repo)?.path())).await?;
            if json_out {
                return out(&v);
            }
            show(&v);
        }
        CiCmd::Logs { repo, run, follow, tail } => {
            let base = format!("{}/ci/runs/{run}", Spec::parse(&repo)?.path());
            if follow {
                return follow_log(c, json_out, &base, tail).await;
            }
            let mut offset = 0u64;
            let mut carry = String::new();
            let mut first = true;
            loop {
                let q = match (first, tail) {
                    (true, Some(t)) => format!("tail={t}"),
                    _ => format!("offset={offset}&limit=1048576"),
                };
                first = false;
                let v = c.get(&format!("{base}/log?{q}")).await?;
                if json_out {
                    println!("{}", json_text(&v));
                } else {
                    print_log(v["text"].as_str().unwrap_or(""), &mut carry, false);
                }
                let next = v["next"].as_u64().unwrap_or(offset);
                let size = v["size"].as_u64().unwrap_or(0);
                if next <= offset && tail.is_none() || next >= size {
                    if !json_out {
                        print_log("", &mut carry, true);
                        if v["cut"] == true {
                            eprintln!("(the log was cut at its cap: the end of the output is in the run's summary, `roll code ci show`)");
                        }
                    }
                    break;
                }
                offset = next;
            }
        }
        CiCmd::Cancel { repo, run } => {
            let v = c.post(&format!("{}/ci/runs/{run}/cancel", Spec::parse(&repo)?.path()), json!({})).await?;
            if json_out {
                return out(&v);
            }
            println!("run {} · {} · {}", v["number"], printable(&s(&v["check"])), s(&v["status"]));
        }
        CiCmd::Rerun { repo, run } => {
            let v = c.post(&format!("{}/ci/runs/{run}/rerun", Spec::parse(&repo)?.path()), json!({})).await?;
            if json_out {
                return out(&v);
            }
            println!("run {} · {} · {} (follow it: roll code ci logs {repo} {} -f)", v["number"], printable(&s(&v["check"])), s(&v["status"]), v["number"]);
        }
        CiCmd::Actions { of, open, state, .. } if of.contains('/') => {
            if state.is_some() {
                bail!("on and off are an owner's: roll ci actions {} on", of.split('/').next().unwrap_or(&of));
            }
            let (owner, repo) = of.split_once('/').unwrap_or((&of, ""));
            let path = format!("/v1/code/owners/{}/ci/actions/repos", enc(owner));
            let list = c.get(&format!("{path}?q={}", enc(&format!("/{repo}")))).await?;
            let found = list["repos"].as_array().into_iter().flatten().find(|r| s(&r["repo"]).rsplit('/').next().is_some_and(|n| n.eq_ignore_ascii_case(repo)));
            let Some(found) = found.cloned() else {
                if let Some(why) = list["unavailable_because"].as_str() {
                    bail!("not yet: {why}");
                }
                bail!("no repository {repo} with GitHub Actions in the GitHub organisations connected to {owner}");
            };
            let v = match s(&found["repo"]).split_once('/') {
                Some((account, name)) if open => c.post(&format!("{path}/{}/{}", enc(account), enc(name)), json!({})).await?,
                _ => found,
            };
            if json_out {
                return out(&v);
            }
            moves_view(&of, &v);
        }
        CiCmd::Actions { of: owner, open, state, org } => {
            if open {
                bail!("--open is a repository's: roll ci actions {owner}/<repo> --open");
            }
            let path = format!("/v1/code/owners/{}/ci/actions", enc(&owner));
            let mut v = c.get(&path).await?;
            if let Some(state) = state {
                let mut body = json!({ "on": state == "on" });
                if let Some(org) = org {
                    let found = v["organisations"].as_array().into_iter().flatten().find(|o| s(&o["account"]).eq_ignore_ascii_case(&org));
                    body["installation_id"] = found.with_context(|| format!("{owner} has no GitHub organisation {org} connected"))?["installation_id"].clone();
                }
                v = c.call(Method::PUT, &path, Some(body)).await?;
            }
            if json_out {
                return out(&v);
            }
            actions_view(&owner, &v);
        }
        CiCmd::Usage { of, month } => {
            let m = month.map(|m| format!("?month={}", enc(&m))).unwrap_or_default();
            let path = if of.contains('/') { format!("{}/ci/usage{m}", Spec::parse(&of)?.path()) } else { format!("/v1/code/owners/{}/ci/usage{m}", enc(&of)) };
            let v = c.get(&path).await?;
            if json_out {
                return out(&v);
            }
            let t = &v["totals"];
            println!(
                "{} · {} · {} runs charged, {} decided without running, {} on roll · {} billed · {}",
                s(&v["owner"]),
                s(&v["month"]),
                s(&t["runs"]),
                s(&t["not_run"]),
                s(&t["free_runs"]),
                ms(&t["billed_ms"]),
                usd(&t["price_usd"]),
            );
            if let Some(p) = v["plan"].as_object() {
                let used = p["used_minutes"].as_f64().unwrap_or(0.0);
                println!("  this month: {:.0} of {} free minutes used (a 2 CPU check's)", used.min(p["free_minutes"].as_f64().unwrap_or(0.0)), s(&p["free_minutes"]));
            }
            for r in v["repos"].as_array().into_iter().flatten() {
                println!("  {:<30} {:>5} runs  {:>9}  {}", s(&r["repo"]), s(&r["runs"]), ms(&r["billed_ms"]), usd(&r["price_usd"]));
                for k in r["checks"].as_array().into_iter().flatten() {
                    println!("    {:<28} {:>5} runs  {:>9}  {}", printable(&s(&k["check"])), s(&k["runs"]), ms(&k["billed_ms"]), usd(&k["price_usd"]));
                }
            }
        }
    }
    Ok(())
}

/// Follow a run's log over its stream (`…/log/stream`) to its end: what's there, then what comes.
async fn follow_log(c: &Client<'_>, json_out: bool, base: &str, tail: Option<u64>) -> anyhow::Result<()> {
    let offset = match tail {
        Some(t) => {
            let v = c.get(&format!("{base}/log?tail={t}")).await?;
            v["offset"].as_u64().unwrap_or(0)
        }
        None => 0,
    };
    // A run that hasn't started ends the stream with `waiting` (nothing printed yet): follow again.
    loop {
        let mut res = c
            .request(Method::GET, &format!("{base}/log/stream?offset={offset}"))
            .header("accept", "text/event-stream")
            .send()
            .await
            .with_context(|| format!("can't reach {} (is rolld running?)", c.api.base))?;
        if !res.status().is_success() {
            let status = res.status();
            let v = serde_json::from_str(&res.text().await?).unwrap_or(Value::Null);
            bail!("{}", super::err(status, &v));
        }
        let mut sse = super::Sse::default();
        let mut carry = String::new();
        // A character the network split between two chunks waits for its other half.
        let mut raw: Vec<u8> = Vec::new();
        let mut waiting = false;
        'stream: while let Some(chunk) = res.chunk().await? {
            raw.extend_from_slice(&chunk);
            let used = match std::str::from_utf8(&raw) {
                Err(e) if e.error_len().is_none() => e.valid_up_to(),
                _ => raw.len(),
            };
            let text = String::from_utf8_lossy(&raw[..used]).into_owned();
            raw.drain(..used);
            for ev in sse.feed(&text) {
                let data: Value = serde_json::from_str(&ev.data).unwrap_or(Value::Null);
                if ev.kind == "waiting" {
                    if !json_out {
                        eprintln!("the run hasn't started yet; still following");
                    }
                    waiting = true;
                    break 'stream;
                }
                if json_out {
                    println!("{}", json_text(&json!({ "event": ev.kind, "data": data })));
                    if ev.kind == "end" || ev.kind == "error" {
                        return Ok(());
                    }
                    continue;
                }
                match ev.kind.as_str() {
                    "log" => print_log(data["text"].as_str().unwrap_or(""), &mut carry, false),
                    "end" => {
                        print_log("", &mut carry, true);
                        if data["cut"] == true {
                            eprintln!("(the log was cut at its cap: the end of the output is in the run's summary)");
                        }
                        if data["incomplete"] == true {
                            eprintln!("(the log's end couldn't be stored: it stops short)");
                        }
                        eprintln!("run ended: {}{}", s(&data["status"]), data["outcome"].as_str().map(|o| format!(" ({})", o.replace('_', " "))).unwrap_or_default());
                        return Ok(());
                    }
                    "error" => bail!("{}", s(&data["error"])),
                    _ => {}
                }
            }
        }
        if !waiting {
            print_log("", &mut carry, true);
            bail!("the log's stream ended before the run did: follow it again with `--tail`");
        }
    }
}

/// Which of a repository's GitHub Actions jobs move, and what's next.
fn moves_view(of: &str, v: &Value) {
    let list = |k: &str| v[k].as_array().cloned().unwrap_or_default();
    for m in list("moves") {
        let price = m["nanos_per_minute"].as_f64().unwrap_or(0.0) / 1e9;
        println!("  {}:{}  {}  {} -> {}  ${price:.4} a minute", printable(&s(&m["workflow"])), m["line"], printable(&s(&m["job"])), printable(&s(&m["from"])), s(&m["to"]));
    }
    for k in list("stays") {
        println!("  {}  {}  stays: {}", printable(&s(&k["workflow"])), printable(&s(&k["job"])), printable(&s(&k["why"])));
    }
    if let Some(here) = v["here"].as_u64().filter(|n| *n > 0) {
        println!("{here} of its jobs say roll already");
    }
    if let Some(url) = v["pull"]["url"].as_str() {
        println!("the pull request is open: {}", printable(url));
    } else if let Some(why) = v["needs_because"].as_str() {
        println!("not yet: {}", printable(why));
        if let Some(url) = v["approve_url"].as_str() {
            println!("approve it at {}", printable(url));
        }
    } else if list("moves").is_empty() {
        println!("no GitHub Actions job to move");
    } else {
        println!("open the pull request: roll ci actions {of} --open");
    }
}

fn actions_view(owner: &str, v: &Value) {
    if let Some(why) = v["unavailable_because"].as_str() {
        println!("not available: {why}");
        return;
    }
    let organisations = v["organisations"].as_array().cloned().unwrap_or_default();
    if organisations.is_empty() {
        println!("no GitHub organisation connected to {owner}: connect one in the dashboard first");
    }
    let mut on = false;
    for o in &organisations {
        let state = match (o["on"] == true, o["organisation"] == true) {
            (true, _) => "on",
            (_, true) => "off",
            _ => "a personal account: GitHub shares runners in organisations only",
        };
        on |= o["on"] == true;
        println!("{:<24} {state}", printable(&s(&o["account"])));
        if let Some(p) = o["problem"].as_str() {
            println!("  {}", printable(p));
        }
    }
    if let Some(why) = v["refused_because"].as_str() {
        println!("jobs wait: {why}");
    } else if v["waits_for_room"] == true {
        println!("some jobs wait: roll's machines are all busy. They start in turn, and waiting is free");
    }
    for z in v["sizes"].as_array().into_iter().flatten() {
        let price = z["nanos_per_minute"].as_f64().unwrap_or(0.0) / 1e9;
        println!("  runs-on: {:<8} {:>2} vCPU, {:>2} GB  ${price:.4} a minute  {} running, {} starting", s(&z["label"]), s(&z["vcpus"]), s(&z["memory_gb"]), s(&z["running"]), s(&z["starting"]));
    }
    if !on && !organisations.is_empty() {
        println!("move a repository's jobs here, which turns it on: roll ci actions {owner}/<repo> --open");
    }
}

fn runner_line(r: &Value) -> String {
    let state = if r["online"] == true { "online" } else { "offline" };
    let repos: Vec<String> = r["repos"].as_array().into_iter().flatten().filter_map(Value::as_str).map(printable).collect();
    format!("{:<24} {:<8} {}  {}", printable(&s(&r["name"])), state, s(&r["id"]), if repos.is_empty() { "enabled for no repo".into() } else { repos.join(", ") })
}

fn repo_runners(v: &Value) {
    println!("{} · fallback to roll's own runner: {}", s(&v["repo"]), if v["fallback"] == true { "on" } else { "off" });
    let runners = v["runners"].as_array().cloned().unwrap_or_default();
    if runners.is_empty() {
        println!("  no runner enabled: checks run on roll's own runner");
    }
    for r in runners {
        let envs: Vec<String> = r["environments"].as_array().into_iter().flatten().filter_map(Value::as_str).map(printable).collect();
        let envs = if envs.is_empty() { "no secrets environments".to_string() } else { envs.join(", ") };
        println!("  {:<24} {:<8} receives {envs}", printable(&s(&r["name"])), if r["online"] == true { "online" } else { "offline" });
    }
}

async fn runner(c: &Client<'_>, json_out: bool, cmd: RunnerCmd) -> anyhow::Result<()> {
    let v = match cmd {
        RunnerCmd::Add { owner, name } => {
            let v = c.post(&format!("/v1/code/owners/{}/ci/runners", enc(&owner)), json!({ "name": name })).await?;
            if !json_out {
                println!("registered runner {} ({}) for {owner}", printable(&s(&v["runner"]["name"])), s(&v["runner"]["id"]));
                println!("its token, shown once (keep it in a file only the runner's user reads):\n{}", s(&v["token"]));
                println!("then: roll ci runner up --token-file <file>, and enable it for a repo: roll ci runner enable {owner}/<repo> {}", s(&v["runner"]["name"]));
                return Ok(());
            }
            v
        }
        RunnerCmd::List { owner } => {
            let v = c.get(&format!("/v1/code/owners/{}/ci/runners", enc(&owner))).await?;
            if !json_out {
                let rs = v["runners"].as_array().cloned().unwrap_or_default();
                if rs.is_empty() {
                    println!("no runners: roll ci runner add {owner} <name>");
                }
                for r in rs {
                    println!("{}", runner_line(&r));
                }
                return Ok(());
            }
            v
        }
        RunnerCmd::Revoke { owner, runner } => {
            c.call(Method::DELETE, &format!("/v1/code/owners/{}/ci/runners/{}", enc(&owner), enc(&runner)), None).await?;
            if !json_out {
                println!("revoked runner {}", printable(&runner));
                return Ok(());
            }
            json!({ "revoked": runner })
        }
        RunnerCmd::Show { repo } => {
            let v = c.get(&format!("{}/ci/runners", Spec::parse(&repo)?.path())).await?;
            if !json_out {
                repo_runners(&v);
                return Ok(());
            }
            v
        }
        RunnerCmd::Enable { repo, runner, environments } => {
            let v = c.call(Method::PUT, &format!("{}/ci/runners/{}", Spec::parse(&repo)?.path(), enc(&runner)), Some(json!({ "environments": environments }))).await?;
            if !json_out {
                repo_runners(&v);
                return Ok(());
            }
            v
        }
        RunnerCmd::Disable { repo, runner } => {
            c.call(Method::DELETE, &format!("{}/ci/runners/{}", Spec::parse(&repo)?.path(), enc(&runner)), None).await?;
            if !json_out {
                println!("{repo}'s checks no longer go to {}", printable(&runner));
                return Ok(());
            }
            json!({ "disabled": runner })
        }
        RunnerCmd::Fallback { repo, state } => {
            let v = c.patch(&format!("{}/ci/runners", Spec::parse(&repo)?.path()), json!({ "fallback": state == "on" })).await?;
            if !json_out {
                repo_runners(&v);
                return Ok(());
            }
            v
        }
        RunnerCmd::Up(up) => return super::runner::up(&c.api.base, up).await,
        RunnerCmd::Status(t) => return super::runner::status(&c.api.base, json_out, t).await,
    };
    out(&v)
}
