//! A repository's GitHub Actions jobs moved to roll (docs/code/ci-actions.md, "Turning it on"): which
//! of them can run here, the one line of each that changes, and the pull request that changes it.
//!
//! Only `runs-on` lines are written, as text, so comments and layout stay. What comes out has to be
//! the same workflow with nothing but those values changed, or the file is left alone. What stays
//! where it is says why.

use super::{SIZES, store};
use crate::ci::bill::Refused;
use crate::ci::starter::trigger;
use crate::github::{bindings, link_of};
use crate::model::{Change, RepoRow, Visibility};
use crate::{Caller, Code, Error, Result, cs_id};
use code_store::ChangesetId;
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::collections::BTreeMap;
use std::sync::Arc;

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

/// Where a repository stands.
struct Standing {
    head: Option<ChangesetId>,
    plan: Plan,
    organisation: Option<bindings::Binding>,
    on: bool,
    needs: Option<Needs>,
    /// Its pull request, while it's open.
    change: Option<Change>,
}

impl Code {
    async fn standing(&self, r: &RepoRow, caller: &Caller) -> Result<Standing> {
        let head = self.head(r)?;
        let mut workflows = BTreeMap::new();
        let mut more = 0;
        if let Some(head) = &head {
            let paths = self.workflow_paths(r, head)?;
            more = paths.len().saturating_sub(MAX_WORKFLOWS);
            for path in paths.into_iter().take(MAX_WORKFLOWS) {
                if let Some(text) = self.small_text(r, head, &path).await? {
                    workflows.insert(path, text);
                }
            }
        }
        let mut plan = plan(&workflows);
        if more > 0 {
            plan.stays.push(Stays { workflow: ".github/workflows".into(), job: None, why: format!("roll changes {MAX_WORKFLOWS} workflows at a time: {more} are left for the next") });
        }
        let link = link_of(r).filter(|l| l.connected);
        let organisation = match &link {
            Some(l) => bindings::of_owner(self, &r.owner_id)?.into_iter().find(|b| b.installation_id == l.installation_id),
            None => None,
        };
        let on = match &organisation {
            Some(b) if self.actions_missing().is_none() => store::on_of_owner(self.db.sql(), &r.owner_id)?.iter().any(|o| o.installation == b.installation_id && !o.going),
            _ => false,
        };
        let change = self.db.change_by_branch(&r.id, BRANCH)?;
        let public = link.as_ref().and_then(|l| l.private).map_or(r.visibility == Visibility::Public, |private| !private);
        let needs = match &organisation {
            _ if self.actions_missing().is_some() => self.actions_missing().map(|why| Needs("machines", why.into())),
            None => Some(Needs("github", format!("connect {} to the GitHub organisation {} is in", r.owner, r.full_name()))),
            Some(b) if b.account_type.as_deref() == Some("User") => Some(Needs("organisation", format!("{} is a personal account on GitHub, and GitHub lets only organisations share runners between their repositories", b.account))),
            Some(_) if public => Some(Needs("public", "GitHub runs a public repository's jobs for free, and keeps them off an organisation's shared runners".into())),
            Some(_) if plan.moves.is_empty() => None,
            Some(b) => match self.lacks(b.installation_id).await {
                lacks if !lacks.is_empty() => Some(Needs("permission", format!("roll's GitHub App needs {} on {}: GitHub asks an owner of it to approve that", lacks.join(" and "), b.account))),
                _ if !on && !Code::manages(caller, &r.owner_id) => Some(Needs("manager", format!("someone who manages {} turns GitHub Actions on first: its jobs are on their bill", r.owner))),
                _ => self.ci_refused(&r.owner_id).map(|why| {
                    let what = match why {
                        Refused::Minutes => "free CI minutes are used up",
                        Refused::SpendCap => "spend cap is reached",
                    };
                    Needs("minutes", format!("{}'s {what} this month, so the jobs would only wait here", r.owner))
                }),
            },
        };
        Ok(Standing { head, plan, organisation, on, needs, change })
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

    fn standing_view(&self, r: &RepoRow, s: &Standing) -> Value {
        let price = |label: &str| SIZES.iter().find(|(l, _)| *l == label).map(|(_, v)| (*v, roll_billing::ci::price(i64::from(*v) * 1000, 60_000)));
        json!({
            "repo": r.full_name(),
            "base": s.head.as_ref().map(cs_id),
            "account": s.organisation.as_ref().map(|b| &b.account),
            "on": s.on,
            "needs": s.needs.as_ref().map(|n| n.0),
            "needs_because": s.needs.as_ref().map(|n| &n.1),
            "approve_url": s.needs.as_ref().filter(|n| n.0 == "permission").and(s.organisation.as_ref()).and_then(|b| bindings::manage_url(self, b)),
            "moves": s.plan.moves.iter().map(|m| {
                let (vcpus, nanos) = price(m.to).unzip();
                json!({ "workflow": m.workflow, "job": m.job, "line": m.line, "from": m.from, "to": m.to, "vcpus": vcpus,
                        "memory_gb": vcpus.map(|v| v * crate::ci_runners::hosted::GB_PER_VCPU), "nanos_per_minute": nanos, "tried": m.tried })
            }).collect::<Vec<_>>(),
            "stays": s.plan.stays.iter().map(|k| json!({ "workflow": k.workflow, "job": k.job, "why": k.why })).collect::<Vec<_>>(),
            "here": s.plan.here,
            "change": s.change.as_ref().map(|c| json!({ "number": c.number, "github_url": c.github_url })),
        })
    }

    /// `GET /v1/code/repos/{owner}/{repo}/ci/actions`.
    pub(super) async fn actions_of_repo(&self, r: &RepoRow, caller: &Caller) -> Result<Value> {
        let s = self.standing(r, caller).await?;
        Ok(self.standing_view(r, &s))
    }

    /// `POST /v1/code/repos/{owner}/{repo}/ci/actions`: turned on for the organisation when it wasn't, and the
    /// pull request opened on GitHub, where its jobs run. Asked again, it's the same pull request.
    pub(super) async fn move_actions(self: &Arc<Self>, r: &RepoRow, caller: &Caller) -> Result<Value> {
        let mut s = self.standing(r, caller).await?;
        match s.needs.take() {
            Some(Needs("machines", why)) => return Err(Error::Unavailable(why)),
            Some(Needs("manager", why)) => return Err(Error::Forbidden(why)),
            Some(Needs(_, why)) => return Err(Error::Conflict(why)),
            None => {}
        }
        let (Some(organisation), Some(head)) = (&s.organisation, &s.head) else { return Err(Error::Conflict("nothing to move".into())) };
        if s.change.as_ref().is_some_and(|c| c.github_url.is_some()) {
            return Ok(self.standing_view(r, &s));
        }
        if s.plan.moves.is_empty() {
            return Err(Error::Conflict(if s.plan.here > 0 { "its jobs run on roll already".into() } else { "roll found no GitHub Actions job it can run".into() }));
        }
        if !s.on {
            super::api::turn_on(self, &r.owner_id, organisation, caller)?;
            s.on = true;
        }
        let text = body(&s.plan);
        let change = match s.change.take() {
            // Made before, when GitHub didn't take it.
            Some(c) => c,
            None => {
                let files: serde_json::Map<String, Value> = s.plan.files.iter().map(|(p, t)| (p.clone(), json!({ "content": t }))).collect();
                self.create_change(r, caller, &json!({ "title": TITLE, "message": TITLE, "body": text, "base": cs_id(head), "files": files }), Some(BRANCH)).await?
            }
        };
        crate::github::pulls::open(self, r, &change, &change.title, &change.body, false).await.map_err(|(transient, why)| if transient { Error::Unavailable(why) } else { Error::Conflict(why) })?;
        s.change = Some(self.change_or_404(&change.id)?);
        Ok(self.standing_view(r, &s))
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
