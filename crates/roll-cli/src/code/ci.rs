//! `roll code ci runs|show|logs|cancel|rerun|usage|reset`: roll CI's runs over the HTTP API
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
        /// change, queue, main or probe.
        #[arg(long)]
        stage: Option<String>,
        /// Runs numbered below this (the next page).
        #[arg(long)]
        before: Option<i64>,
        #[arg(long, default_value_t = 30)]
        limit: i64,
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
    /// Runners on your own machines: register one, enable it for a repo, run it (`up`).
    #[command(subcommand)]
    Runner(RunnerCmd),
}

/// `roll code ci runner …` (docs/code/ci-runners.md).
#[derive(Subcommand)]
pub enum RunnerCmd {
    /// Register this machine as a runner with a code someone who manages the owner confirms in
    /// the dashboard; its token goes into a new 0600 file for `up --token-file`.
    Login(super::runner::Login),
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
            Some("owner") => println!("  cost      {} ({} the runner's provider + {} roll's markup) for {} billed", usd(&c["price_usd"]), usd(&c["cost_usd"]), usd(&c["markup_usd"]), ms(&c["billed_ms"])),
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
        CiCmd::Usage { of, month } => {
            let m = month.map(|m| format!("?month={}", enc(&m))).unwrap_or_default();
            let path = if of.contains('/') { format!("{}/ci/usage{m}", Spec::parse(&of)?.path()) } else { format!("/v1/code/owners/{}/ci/usage{m}", enc(&of)) };
            let v = c.get(&path).await?;
            if json_out {
                return out(&v);
            }
            let t = &v["totals"];
            println!(
                "{} · {} · {} runs charged, {} decided without running, {} on roll · {} billed · {} ({} the runners' provider + {} roll's {}% markup)",
                s(&v["owner"]),
                s(&v["month"]),
                s(&t["runs"]),
                s(&t["not_run"]),
                s(&t["free_runs"]),
                ms(&t["billed_ms"]),
                usd(&t["price_usd"]),
                usd(&t["cost_usd"]),
                usd(&t["markup_usd"]),
                s(&v["markup_percent"]),
            );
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

fn runner_line(r: &Value) -> String {
    let (name, id) = (printable(&s(&r["name"])), s(&r["id"]));
    // Revoked lately: listed a while, with who revoked it.
    if r["revoked"] == true {
        return format!("{name:<24} {:<8} {id}  revoked by {}", "revoked", printable(&s(&r["revoked_by"])));
    }
    let state = if r["online"] == true { "online" } else { "offline" };
    let repos: Vec<String> = r["repos"].as_array().into_iter().flatten().filter_map(Value::as_str).map(printable).collect();
    format!("{name:<24} {state:<8} {id}  {}", if repos.is_empty() { "enabled for no repo".into() } else { repos.join(", ") })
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
        RunnerCmd::Login(l) => return super::runner::login(&c.api.base, json_out, l).await,
        RunnerCmd::Up(up) => return super::runner::up(&c.api.base, up).await,
        RunnerCmd::Status(t) => return super::runner::status(&c.api.base, json_out, t).await,
    };
    out(&v)
}
