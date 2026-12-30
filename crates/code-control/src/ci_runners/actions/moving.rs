//! A repository's GitHub Actions jobs moved to roll (docs/code/ci-actions.md, "Turning it on"): which
//! of them can run here, the one line of each that changes, and the pull request that changes it.
//!
//! Only `runs-on` lines are written, as text, so comments and layout stay. What comes out has to be
//! the same workflow with nothing but those values changed, or the file is left alone. What stays
//! where it is says why.
//!
//! The repository stays on GitHub: its workflows are read there and the pull request is made there,
//! with the installation's token. It doesn't have to be on roll.

use super::{SIZES, store};
use crate::ci::bill::Refused;
use crate::ci::starter::trigger;
use crate::github::bindings;
use crate::model::Owner;
use crate::{Caller, Code, Error, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use code_github::GitHub;
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::collections::BTreeMap;

/// The most repositories read for one answer, newest push first, and in one request to GitHub.
const MAX_REPOS: usize = 100;
const AT_ONCE: usize = 25;
/// The most workflow files read.
const MAX_WORKFLOWS: usize = 100;
/// The branch the pull request comes from: one at a time per repository.
const BRANCH: &str = "roll/github-actions";
const TITLE: &str = "Run GitHub Actions on roll";

/// What roll's GitHub App needs before it can do this, as GitHub's API calls it, and as its pages do.
const PERMISSIONS: [(&str, &str); 2] = [("organization_self_hosted_runners", "Self-hosted runners"), ("workflows", "Workflows")];

/// A job that can run on roll.
#[derive(Debug, PartialEq)]
struct Move {
    workflow: String,
    job: String,
    /// Its `runs-on` line, from 1.
    line: usize,
    from: String,
    to: &'static str,
    /// It runs on the pull request that moves it.
    tried: bool,
}

/// A job (or a whole file) that stays where it is.
#[derive(Debug, PartialEq)]
struct Stays {
    workflow: String,
    job: Option<String>,
    why: String,
}

#[derive(Debug, Default)]
struct Plan {
    moves: Vec<Move>,
    stays: Vec<Stays>,
    /// Jobs that say one of roll's sizes already.
    here: usize,
    /// The files as they'd be, by path.
    files: BTreeMap<String, String>,
}

fn size(vcpus: u32) -> std::result::Result<&'static str, String> {
    SIZES.iter().find(|(_, v)| *v == vcpus).map(|(label, _)| *label).ok_or_else(|| format!("it asks for {vcpus} vCPUs, and roll has machines of 1, 2, 4, 8 and 16"))
}

/// The machine at roll that is what `label` gets elsewhere: GitHub's own (a private repository's), or
/// another runner provider's.
fn at_roll(label: &str) -> std::result::Result<&'static str, String> {
    let l = label.to_ascii_lowercase();
    // Blacksmith's options come after a semicolon.
    let l = l.split(';').next().unwrap_or(&l).trim();
    if l.contains("${{") {
        return Err("its machine comes from an expression or a matrix".into());
    }
    let provider = ["blacksmith-", "buildjet-", "depot-", "jog-", "ubicloud-", "warp-"].iter().any(|p| l.starts_with(p)) || matches!(l, "jog" | "ubicloud");
    if !provider && !["ubuntu-", "windows-", "macos-", "xcode-"].iter().any(|p| l.starts_with(p)) {
        return Err(format!("it runs on {label}, a machine roll doesn't know"));
    }
    let part = |p: &str| l.split('-').any(|x| x == p);
    if part("windows") || part("macos") || l.starts_with("xcode-") {
        return Err(format!("it runs on {label}, and roll's machines run Linux"));
    }
    if part("arm") || part("arm64") {
        return Err(format!("it runs on {label}, and roll's machines are x86-64"));
    }
    // The first of `22.04`, `2204`: what comes after `ubuntu-`, when that's a version.
    let version = l.split("ubuntu-").nth(1).map(|r| r.split('-').next().unwrap_or(r).replace('.', "")).filter(|v| v.len() == 4 && v.bytes().all(|b| b.is_ascii_digit()));
    if let Some(v) = version.filter(|v| v != "2404") {
        return Err(format!("it asks for Ubuntu {}.{}, and roll's machines have 24.04", &v[..2], &v[2..]));
    }
    if !provider {
        return match l {
            "ubuntu-latest" | "ubuntu-24.04" => size(2),
            "ubuntu-slim" => size(1),
            _ => Err(format!("it runs on {label}, a machine roll doesn't know")),
        };
    }
    // `4vcpu`, `standard-4`, `x64-4x`, `ubuntu-24.04-4`. Without a number it's their smallest: 2.
    let parts: Vec<&str> = l.split('-').collect();
    let number = |s: &str| s.parse::<u32>().ok();
    let vcpus = if let Some(n) = parts.iter().find_map(|p| p.strip_suffix("vcpu")) {
        number(n)
    } else if let Some(at) = parts.iter().position(|p| *p == "standard") {
        parts.get(at + 1).and_then(|n| number(n))
    } else if l.starts_with("warp-") {
        // An `xfast` one has more than its name says.
        parts.last().and_then(|p| p.strip_suffix('x')).and_then(number)
    } else if l.starts_with("depot-") && parts.len() > 3 {
        parts.last().and_then(|n| number(n))
    } else {
        Some(2)
    };
    size(vcpus.ok_or_else(|| format!("it runs on {label}, a machine roll doesn't know"))?)
}

/// `text` with `to` as the `runs-on` of those jobs, and the line each is on.
fn rewrite(text: &str, to: &BTreeMap<String, &'static str>) -> (String, BTreeMap<String, usize>) {
    let mut out = String::with_capacity(text.len() + 16);
    let mut lines = BTreeMap::new();
    let mut in_jobs = false;
    // The column of the jobs' names, of the job's own keys, and the job, when it's one of `to`.
    let (mut names_at, mut keys_at, mut job): (Option<usize>, Option<usize>, Option<String>) = (None, None, None);
    for (n, line) in text.split_inclusive('\n').enumerate() {
        let bare = line.trim();
        if bare.is_empty() || bare.starts_with('#') {
            out.push_str(line);
            continue;
        }
        let at = line.len() - line.trim_start_matches(' ').len();
        if at == 0 {
            in_jobs = bare.starts_with("jobs:");
            (names_at, keys_at, job) = (None, None, None);
        } else if in_jobs {
            if at == *names_at.get_or_insert(at) {
                keys_at = None;
                job = bare.split(':').next().map(|k| k.trim().trim_matches(['"', '\'']).to_string()).filter(|k| to.contains_key(k));
            } else if let Some(id) = &job
                && at == *keys_at.get_or_insert(at)
                && let Some(rest) = bare.strip_prefix("runs-on:")
            {
                let comment = rest.find(" #").map_or("", |i| &rest[i..]);
                let end = &line[line.trim_end().len()..];
                out.push_str(&format!("{:at$}runs-on: {}{comment}{end}", "", to[id]));
                lines.insert(id.clone(), n + 1);
                continue;
            }
        }
        out.push_str(line);
    }
    (out, lines)
}

/// Whether the workflow runs on the pull request that changes it: not where only some paths count.
fn on_this_pull(w: &Yaml) -> bool {
    trigger(w, "pull_request").is_some_and(|t| t.get("paths").is_none())
}

fn plan(workflows: &BTreeMap<String, String>) -> Plan {
    let mut out = Plan::default();
    for (path, text) in workflows {
        let stays = |job: Option<&str>, why: String| Stays { workflow: path.clone(), job: job.map(str::to_string), why };
        let Ok(w) = serde_yaml_ng::from_str::<Yaml>(text) else {
            out.stays.push(stays(None, "it isn't YAML roll can read".into()));
            continue;
        };
        let mut to = BTreeMap::new();
        let mut from = BTreeMap::new();
        for (id, j) in w["jobs"].as_mapping().into_iter().flatten() {
            // One without `runs-on` calls another workflow, whose own jobs say it.
            let (Some(id), Some(on)) = (id.as_str(), j.get("runs-on")) else { continue };
            let label = match on {
                Yaml::String(s) => Some(s.as_str()),
                Yaml::Sequence(l) if l.len() == 1 => l[0].as_str(),
                _ => None,
            };
            let Some(label) = label.map(str::trim) else {
                out.stays.push(stays(Some(id), "it runs on machines picked by several labels or a group".into()));
                continue;
            };
            if SIZES.iter().any(|(l, _)| *l == label) {
                out.here += 1;
                continue;
            }
            match at_roll(label) {
                Ok(size) => {
                    to.insert(id.to_string(), size);
                    from.insert(id.to_string(), label.to_string());
                }
                Err(why) => out.stays.push(stays(Some(id), why)),
            }
        }
        if to.is_empty() {
            continue;
        }
        let mut want = w.clone();
        for (id, size) in &to {
            want["jobs"][id.as_str()]["runs-on"] = Yaml::String(size.to_string());
        }
        let (new, lines) = rewrite(text, &to);
        if serde_yaml_ng::from_str::<Yaml>(&new).ok().as_ref() != Some(&want) {
            out.stays.extend(to.iter().map(|(id, size)| stays(Some(id), format!("its line is written in a way roll doesn't change by itself: write runs-on: {size} there"))));
            continue;
        }
        let tried = on_this_pull(&w);
        out.moves.extend(to.iter().map(|(id, size)| Move { workflow: path.clone(), job: id.clone(), line: lines.get(id).copied().unwrap_or(0), from: from[id].clone(), to: size, tried }));
        out.files.insert(path.clone(), new);
    }
    out.moves.sort_by(|a, b| (&a.workflow, a.line).cmp(&(&b.workflow, b.line)));
    out
}

/// What the pull request says.
fn body(p: &Plan) -> String {
    let mut out = String::from("These jobs run on a fresh machine at roll, one for each job. Only their `runs-on` lines change.\n\n");
    for m in &p.moves {
        out.push_str(&format!("- `{}` in `{}`: `{}` → `{}`\n", m.job, m.workflow, m.from, m.to));
    }
    let later = p.moves.iter().filter(|m| !m.tried).count();
    out.push_str(match (later, p.moves.len()) {
        (0, _) => "\nThey run at roll on this pull request, so you see them work before you merge it.\n",
        (l, n) if l == n => "\nNone of them runs on pull requests like this one: they run at roll once it's merged.\n",
        _ => "\nThose that run on pull requests run at roll on this one, so you see them work before you merge it. The others run there once it's merged.\n",
    });
    if !p.stays.is_empty() {
        out.push_str("\nThese stay where they are:\n\n");
        for s in &p.stays {
            match &s.job {
                Some(j) => out.push_str(&format!("- `{j}` in `{}`: {}\n", s.workflow, s.why)),
                None => out.push_str(&format!("- `{}`: {}\n", s.workflow, s.why)),
            }
        }
    }
    out.push_str("\nTo go back, revert this pull request.\n");
    out
}

/// Why the button can't be pressed yet: a word for programs, and one for people.
struct Needs(&'static str, String);

/// What roll reads of a repository, on GitHub: nothing of it is kept here.
const FIELDS: &str = "fragment F on Repository { id nameWithOwner isPrivate defaultBranchRef { name target { oid } } \
    ref(qualifiedName: \"refs/heads/roll/github-actions\") { id } \
    pullRequests(headRefName: \"roll/github-actions\", states: OPEN, first: 5) { nodes { number url isCrossRepository } } \
    object(expression: \"HEAD:.github/workflows\") { ... on Tree { entries { path object { ... on Blob { text isTruncated } } } } } }";

/// A repository as GitHub has it now.
struct Hosted {
    node: String,
    /// `owner/name`.
    name: String,
    private: bool,
    /// Its default branch and that branch's commit; `None` while it's empty.
    head: Option<(String, String)>,
    /// roll's branch there, if an earlier pull request left it.
    branch: Option<String>,
    /// Its pull request, while it's open.
    pull: Option<(u64, String)>,
    plan: Plan,
}

fn hosted_of(v: &Value) -> Option<Hosted> {
    let text = |v: &Value| v.as_str().map(str::to_string);
    let (mut workflows, mut unread, mut more) = (BTreeMap::new(), Vec::new(), 0);
    for e in v["object"]["entries"].as_array().into_iter().flatten() {
        let Some(path) = e["path"].as_str().filter(|p| p.ends_with(".yml") || p.ends_with(".yaml")) else { continue };
        if workflows.len() == MAX_WORKFLOWS {
            more += 1;
            continue;
        }
        match e["object"]["text"].as_str().filter(|_| e["object"]["isTruncated"] != true) {
            Some(t) => {
                workflows.insert(path.to_string(), t.to_string());
            }
            None => unread.push(path.to_string()),
        }
    }
    let mut plan = plan(&workflows);
    plan.stays.extend(unread.into_iter().map(|workflow| Stays { workflow, job: None, why: "it's too large for roll to read".into() }));
    if more > 0 {
        plan.stays.push(Stays { workflow: ".github/workflows".into(), job: None, why: format!("roll changes {MAX_WORKFLOWS} workflows at a time: {more} are left for the next") });
    }
    let branch = &v["defaultBranchRef"];
    Some(Hosted {
        node: text(&v["id"])?,
        name: text(&v["nameWithOwner"])?,
        private: v["isPrivate"] == true,
        head: text(&branch["name"]).zip(text(&branch["target"]["oid"])),
        branch: text(&v["ref"]["id"]),
        // A fork may have a branch of that name too.
        pull: v["pullRequests"]["nodes"].as_array().into_iter().flatten().find(|p| p["isCrossRepository"] == false).and_then(|p| Some((p["number"].as_u64()?, text(&p["url"])?))),
        plan,
    })
}

/// Those repositories in one request; `None` when GitHub refuses it for one of them.
async fn asked(client: &GitHub, installation: u64, names: &[String]) -> Result<Option<Vec<Hosted>>> {
    let (mut takes, mut asks, mut variables) = (Vec::new(), Vec::new(), serde_json::Map::new());
    for (i, (owner, name)) in names.iter().filter_map(|n| n.split_once('/')).enumerate() {
        takes.push(format!("$o{i}: String!, $n{i}: String!"));
        asks.push(format!("r{i}: repository(owner: $o{i}, name: $n{i}) {{ ...F }}"));
        variables.insert(format!("o{i}"), json!(owner));
        variables.insert(format!("n{i}"), json!(name));
    }
    let query = format!("query({}) {{ {} }} {FIELDS}", takes.join(", "), asks.join(" "));
    match client.graphql(installation, &query, Value::Object(variables)).await {
        Ok(v) => Ok(Some((0..names.len()).filter_map(|i| hosted_of(&v[format!("r{i}")])).collect())),
        Err(e) if e.status() == Some(422) => Ok(None),
        Err(e) => Err(bindings::gh_error(e)),
    }
}

/// Those repositories; the ones GitHub doesn't show (gone since they were listed) are left out.
async fn hosted(client: &GitHub, installation: u64, names: &[String]) -> Result<Vec<Hosted>> {
    if let Some(all) = asked(client, installation, names).await? {
        return Ok(all);
    }
    let mut out = Vec::new();
    if names.len() > 1 {
        for n in names {
            out.extend(asked(client, installation, std::slice::from_ref(n)).await?.unwrap_or_default());
        }
    }
    Ok(out)
}

/// GitHub's no to a write, in its own words.
fn refused(e: code_github::Error) -> Error {
    match e.status() {
        Some(403 | 404 | 409 | 422) => Error::Conflict(format!("GitHub refused the pull request: {e}")),
        _ => bindings::gh_error(e),
    }
}

/// A connected GitHub account, as everything in it stands.
struct Account {
    binding: bindings::Binding,
    /// Its `runs-on: roll` jobs run on roll.
    on: bool,
    /// What keeps every private repository of it from moving.
    needs: Option<Needs>,
}

impl Account {
    fn needs(&self, h: &Hosted) -> Option<(&'static str, &str)> {
        const FREE: &str = "GitHub runs a public repository's jobs for free, and keeps them off an organisation's shared runners";
        match &self.needs {
            Some(Needs(k, why)) if matches!(*k, "machines" | "organisation") => Some((*k, why.as_str())),
            _ if !h.private => Some(("public", FREE)),
            // Nothing to move, and what's here runs: nothing is needed.
            _ if h.plan.moves.is_empty() && (self.on || h.plan.here == 0) => None,
            needs => needs.as_ref().map(|Needs(k, why)| (*k, why.as_str())),
        }
    }
}

impl Code {
    async fn actions_account(&self, o: &Owner, binding: bindings::Binding, caller: &Caller) -> Result<Account> {
        let off = self.actions_off_for(o);
        let on = off.is_none() && store::on_of_owner(self.db.sql(), &o.id)?.iter().any(|x| x.installation == binding.installation_id && !x.going);
        let needs = if let Some(why) = off {
            Some(Needs("machines", why.into()))
        } else if binding.account_type.as_deref() == Some("User") {
            Some(Needs("organisation", format!("{} is a personal account on GitHub, and GitHub lets only organisations share runners between their repositories", binding.account)))
        } else {
            match self.lacks(binding.installation_id).await {
                lacks if !lacks.is_empty() => Some(Needs("permission", format!("roll's GitHub App needs {} on {}: GitHub asks an owner of it to approve that", lacks.join(" and "), binding.account))),
                _ if !on && !Code::manages(caller, &o.id) => Some(Needs("manager", format!("someone who manages {} turns GitHub Actions on first: its jobs are on their bill", o.name))),
                _ => self.ci_refused(&o.id).map(|why| {
                    let what = match why {
                        Refused::Minutes => "free CI minutes are used up",
                        Refused::SpendCap => "spend cap is reached",
                    };
                    Needs("minutes", format!("{}'s {what} this month, so the jobs would only wait here", o.name))
                }),
            }
        };
        Ok(Account { binding, on, needs })
    }

    /// The permissions roll's App needs for this and doesn't have there, as GitHub's pages call them.
    /// GitHub not answering isn't a no: what it refuses later is said then.
    async fn lacks(&self, installation: u64) -> Vec<&'static str> {
        let Some(hub) = self.github_hub() else { return Vec::new() };
        match hub.client.installation(installation).await {
            Ok(i) => i.permissions.map_or(Vec::new(), |has| PERMISSIONS.iter().filter(|(p, _)| has.get(*p).is_none_or(|a| a != "write")).map(|(_, said)| *said).collect()),
            Err(e) => {
                tracing::warn!(installation, error = %e, "asking GitHub what roll's App may do there");
                Vec::new()
            }
        }
    }

    fn repo_actions_view(&self, a: &Account, h: &Hosted) -> Value {
        let price = |label: &str| SIZES.iter().find(|(l, _)| *l == label).map(|(_, v)| (*v, roll_billing::ci::price(i64::from(*v) * 1000, 60_000)));
        let needs = a.needs(h);
        json!({
            "repo": h.name,
            "account": a.binding.account,
            "private": h.private,
            "on": a.on,
            "needs": needs.map(|n| n.0),
            "needs_because": needs.map(|n| n.1),
            "approve_url": needs.filter(|n| n.0 == "permission").and_then(|_| bindings::manage_url(self, &a.binding)),
            "moves": h.plan.moves.iter().map(|m| {
                let (vcpus, nanos) = price(m.to).unzip();
                json!({ "workflow": m.workflow, "job": m.job, "line": m.line, "from": m.from, "to": m.to, "vcpus": vcpus,
                        "memory_gb": vcpus.map(|v| v * crate::ci_runners::hosted::GB_PER_VCPU), "nanos_per_minute": nanos, "tried": m.tried })
            }).collect::<Vec<_>>(),
            "stays": h.plan.stays.iter().map(|k| json!({ "workflow": k.workflow, "job": k.job, "why": k.why })).collect::<Vec<_>>(),
            "here": h.plan.here,
            "pull": h.pull.as_ref().map(|(number, url)| json!({ "number": number, "url": url })),
        })
    }

    /// `GET /v1/code/owners/{owner}/ci/actions/repos?q=`: the repositories its GitHub organisations have,
    /// read there, newest push first. None of them has to be on roll.
    pub(super) async fn actions_repos(&self, o: &Owner, caller: &Caller, q: Option<&str>) -> Result<Value> {
        let q = q.map(|q| q.trim().to_ascii_lowercase()).filter(|q| !q.is_empty());
        let (mut accounts, mut found) = (Vec::new(), Vec::new());
        for b in bindings::of_owner(self, &o.id)? {
            let a = self.actions_account(o, b, caller).await?;
            if let Some(hub) = self.github_hub().filter(|_| a.binding.account_type.as_deref() != Some("User")) {
                match hub.client.installation_repositories(a.binding.installation_id).await {
                    Ok(repos) => {
                        let of = accounts.len();
                        let wanted = repos.into_iter().filter(|r| !r.archived && q.as_ref().is_none_or(|q| r.full_name.to_ascii_lowercase().contains(q.as_str())));
                        found.extend(wanted.map(|r| (std::cmp::Reverse(r.pushed_at_unix()), of, r.full_name)));
                    }
                    // Suspended or gone: nothing from it.
                    Err(e) if matches!(e.status(), Some(401 | 403 | 404)) => {}
                    Err(e) => return Err(bindings::gh_error(e)),
                }
            }
            accounts.push(a);
        }
        found.sort();
        let more = found.len().saturating_sub(MAX_REPOS);
        found.truncate(MAX_REPOS);
        let mut rows: BTreeMap<String, Value> = BTreeMap::new();
        if let Some(hub) = self.github_hub() {
            let mut asks = Vec::new();
            for (of, a) in accounts.iter().enumerate() {
                let names: Vec<String> = found.iter().filter(|f| f.1 == of).map(|f| f.2.clone()).collect();
                asks.extend(names.chunks(AT_ONCE).map(|names| (a, names.to_vec())).collect::<Vec<_>>());
            }
            let read = asks.iter().map(|(a, names)| async move { hosted(&hub.client, a.binding.installation_id, names).await.map(|h| (*a, h)) });
            for (a, all) in futures::future::try_join_all(read).await? {
                for h in all.iter().filter(|h| h.plan.here > 0 || !h.plan.moves.is_empty() || !h.plan.stays.is_empty()) {
                    rows.insert(h.name.to_ascii_lowercase(), self.repo_actions_view(a, h));
                }
            }
        }
        let repos: Vec<Value> = found.iter().filter_map(|f| rows.remove(&f.2.to_ascii_lowercase())).collect();
        Ok(json!({
            "unavailable_because": self.actions_off_for(o),
            "accounts": accounts.iter().map(|a| json!({
                "installation_id": a.binding.installation_id, "account": a.binding.account,
                "organisation": a.binding.account_type.as_deref() != Some("User"), "on": a.on,
            })).collect::<Vec<_>>(),
            // Repositories read that have no GitHub Actions.
            "without": found.len() - repos.len(),
            // Older ones not read: `q` finds them.
            "more": more,
            "repos": repos,
        }))
    }

    /// `POST /v1/code/owners/{owner}/ci/actions/repos/{account}/{repo}`: turned on for the organisation when it
    /// wasn't, and the pull request opened on GitHub, where its jobs run. Asked again, it's the same one.
    pub(super) async fn move_actions(&self, o: &Owner, caller: &Caller, account: &str, repo: &str) -> Result<Value> {
        let hub = self.github_hub().ok_or_else(|| Error::NotFound("GitHub (roll's App isn't configured)".into()))?;
        let missing = || Error::NotFound(format!("{account}/{repo} in {}'s GitHub", o.name));
        let b = bindings::of_owner(self, &o.id)?.into_iter().find(|b| b.account.eq_ignore_ascii_case(account)).ok_or_else(missing)?;
        let installation = b.installation_id;
        let mut a = self.actions_account(o, b, caller).await?;
        let mut h = hosted(&hub.client, installation, &[format!("{account}/{repo}")]).await?.pop().ok_or_else(missing)?;
        if h.pull.is_some() && a.on {
            return Ok(self.repo_actions_view(&a, &h));
        }
        match a.needs(&h) {
            Some(("machines", why)) => return Err(Error::Unavailable(why.into())),
            Some(("manager", why)) => return Err(Error::Forbidden(why.into())),
            Some((_, why)) => return Err(Error::Conflict(why.into())),
            None if h.plan.moves.is_empty() && (a.on || h.plan.here == 0) => {
                return Err(Error::Conflict(if h.plan.here > 0 { "its jobs run on roll already".into() } else { "roll found no GitHub Actions job it can run".into() }));
            }
            None => {}
        }
        if !a.on {
            super::api::turn_on(self, &o.id, &a.binding, caller)?;
            a.on = true;
        }
        // Someone wrote the lines by hand, or the pull request was there already: on is all it took.
        let Some((base, oid)) = h.head.as_ref().filter(|_| h.pull.is_none() && !h.plan.moves.is_empty()) else {
            return Ok(self.repo_actions_view(&a, &h));
        };
        // roll's own branch, from the default branch as it is now.
        let (query, variables) = match &h.branch {
            Some(id) => ("mutation($id: ID!, $oid: GitObjectID!) { updateRef(input: {refId: $id, oid: $oid, force: true}) { ref { id } } }", json!({ "id": id, "oid": oid })),
            None => (
                "mutation($repo: ID!, $name: String!, $oid: GitObjectID!) { createRef(input: {repositoryId: $repo, name: $name, oid: $oid}) { ref { id } } }",
                json!({ "repo": h.node, "name": format!("refs/heads/{BRANCH}"), "oid": oid }),
            ),
        };
        hub.client.graphql(installation, query, variables).await.map_err(refused)?;
        let files: Vec<Value> = h.plan.files.iter().map(|(path, text)| json!({ "path": path, "contents": STANDARD.encode(text) })).collect();
        let commit = json!({ "input": {
            "branch": { "repositoryNameWithOwner": h.name, "branchName": BRANCH },
            "message": { "headline": TITLE },
            "expectedHeadOid": oid,
            "fileChanges": { "additions": files },
        } });
        hub.client.graphql(installation, "mutation($input: CreateCommitOnBranchInput!) { createCommitOnBranch(input: $input) { commit { oid } } }", commit).await.map_err(refused)?;
        let (owner, name) = h.name.split_once('/').ok_or_else(missing)?;
        let pr = hub.client.create_pull_request(installation, owner, name, TITLE, BRANCH, base, &body(&h.plan), false).await.map_err(refused)?;
        let url = pr.html_url.clone().unwrap_or_else(|| format!("{}/{}/pull/{}", hub.config.web_base, h.name, pr.number));
        let by = super::api::by(caller);
        self.db.write(|c| crate::bots::audit(c, &o.id, None, &by, "ci.actions_moved", &json!({ "repo": h.name, "pull": pr.number })))?;
        h.pull = Some((pr.number, url));
        Ok(self.repo_actions_view(&a, &h))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_gets_the_same_machine_at_roll_or_says_why_not() {
        for (label, to) in [
            ("ubuntu-latest", "roll"),
            ("ubuntu-24.04", "roll"),
            ("ubuntu-slim", "roll-1"),
            ("blacksmith-4vcpu-ubuntu-2404", "roll-4"),
            ("blacksmith-2vcpu-ubuntu-2404;scheduling=flex", "roll"),
            ("jog", "roll"),
            ("jog-8vcpu", "roll-8"),
            ("depot-ubuntu-latest", "roll"),
            ("depot-ubuntu-24.04", "roll"),
            ("depot-ubuntu-24.04-16", "roll-16"),
            ("ubicloud", "roll"),
            ("ubicloud-standard-4", "roll-4"),
            ("ubicloud-standard-4-ubuntu-2404", "roll-4"),
            ("warp-ubuntu-latest-x64-8x", "roll-8"),
        ] {
            assert_eq!(at_roll(label), Ok(to), "{label}");
        }
        for (label, why) in [
            ("macos-15", "Linux"),
            ("blacksmith-2vcpu-windows-2025", "Linux"),
            ("ubuntu-24.04-arm", "x86-64"),
            ("warp-ubuntu-latest-arm64-2x", "x86-64"),
            ("ubuntu-22.04", "Ubuntu 22.04"),
            ("blacksmith-4vcpu-ubuntu-2604", "Ubuntu 26.04"),
            ("jog-32vcpu", "32 vCPUs"),
            ("warp-ubuntu-latest-x64-2x-xfast", "doesn't know"),
            ("${{ matrix.os }}", "matrix"),
            ("self-hosted", "doesn't know"),
        ] {
            assert!(at_roll(label).unwrap_err().contains(why), "{label}: {:?}", at_roll(label));
        }
    }

    #[test]
    fn only_the_lines_that_say_where_a_job_runs_change() {
        let ci = "# Ours.\nname: CI\non:\n  pull_request:\n  push: { branches: [main] }\n\njobs:\n  test:\n    # Fast.\n    runs-on: ubuntu-latest # cheap\n    steps:\n      - run: |\n          runs-on: ubuntu-latest\n          npm test\n\n  \"e2e\":\n    needs: test\n    runs-on: [blacksmith-4vcpu-ubuntu-2404]\n    steps: [{ run: make }]\n  mac:\n    runs-on: macos-15\n    steps: [{ run: make }]\n  done:\n    runs-on: roll-4\n    steps: [{ run: make }]\n  shared:\n    uses: ./.github/workflows/shared.yml\n";
        // One line, a job per map: right YAML that isn't changed line by line.
        let flow = "on: push\njobs: { ship: { runs-on: ubuntu-latest, steps: [{ run: ./ship }] } }\n";
        let nightly = "on: { schedule: [{ cron: '0 3 * * *' }] }\r\njobs:\r\n  night:\r\n    runs-on: ubuntu-latest\r\n    steps: [{ run: make }]\r\n";
        let p = plan(&BTreeMap::from([("ci.yml", ci), ("flow.yml", flow), ("night.yml", nightly), ("not.yml", "a: [")].map(|(p, t)| (p.to_string(), t.to_string()))));
        let got: Vec<_> = p.moves.iter().map(|m| (m.workflow.as_str(), m.job.as_str(), m.line, m.from.as_str(), m.to, m.tried)).collect();
        assert_eq!(got, [("ci.yml", "test", 10, "ubuntu-latest", "roll", true), ("ci.yml", "e2e", 18, "blacksmith-4vcpu-ubuntu-2404", "roll-4", true), ("night.yml", "night", 4, "ubuntu-latest", "roll", false)]);
        assert_eq!(p.here, 1);
        assert_eq!(p.files["ci.yml"], ci.replacen("    runs-on: ubuntu-latest #", "    runs-on: roll #", 1).replace("[blacksmith-4vcpu-ubuntu-2404]", "roll-4"), "comments, layout and a script that says runs-on stay");
        assert_eq!(p.files["night.yml"], nightly.replace("ubuntu-latest", "roll"));
        assert_eq!(p.files.len(), 2);
        let stays: Vec<_> = p.stays.iter().map(|s| (s.workflow.as_str(), s.job.as_deref())).collect();
        assert_eq!(stays, [("ci.yml", Some("mac")), ("flow.yml", Some("ship")), ("not.yml", None)]);
        assert!(p.stays[1].why.contains("runs-on: roll"), "{:?}", p.stays);
    }
}
