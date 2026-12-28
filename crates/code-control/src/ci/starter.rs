//! Checks for a repo that declares none (docs/code/ci.md, "Starting without a roll.toml"): the
//! `roll.toml` its own files already describe, ready to open as a change. Its GitHub Actions jobs
//! come first, being commands its people chose. Without one roll can run, its manifests
//! (`package.json`, `Cargo.toml`, `go.mod`…). No model is asked, nothing runs and nothing is
//! applied: a check costs run time, so a person opens the change.
//!
//! What can't be carried over is said with why, never dropped silently.

use super::RollTomlAt;
use crate::model::RepoRow;
use crate::settings::FILE;
use crate::{Code, Error, Result, cs_id};
use code_store::{ChangesetId, EntryKind};
use serde_json::{Value, json};
use serde_yaml_ng::Value as Yaml;
use std::collections::{BTreeMap, BTreeSet};

/// The most of one file read, of workflow files, and of folders looked in below the root.
const MAX_FILE: u64 = 256 << 10;
const MAX_WORKFLOWS: usize = 20;
const MAX_FOLDERS: usize = 40;
/// The most checks suggested.
const MAX_CHECKS: usize = 8;

const NODE: u32 = 22;
const PYTHON: &str = "3.13";

/// The files at the root or one folder down that say how a project is tested.
const MANIFESTS: [&str; 34] = [
    "package.json", "pnpm-lock.yaml", "yarn.lock", "package-lock.json", "bun.lock", "bun.lockb", ".nvmrc", ".node-version", "Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", "go.mod", "pyproject.toml",
    "requirements.txt", "requirements-dev.txt", "uv.lock", "poetry.lock", ".python-version", "pytest.ini", "tox.ini", "setup.py", "manage.py", "Gemfile", ".ruby-version", "Rakefile", "pom.xml", "gradlew", "composer.json", "phpunit.xml",
    "phpunit.xml.dist", "mix.exs", "deno.json", "deno.lock",
];

/// What a suggestion is made from: names (folders end in `/`) and the text of [`MANIFESTS`] and
/// workflow files.
#[derive(Default)]
struct Files {
    names: BTreeSet<String>,
    text: BTreeMap<String, String>,
}

impl Files {
    fn has(&self, dir: &str, name: &str) -> bool {
        self.names.contains(&at(dir, name))
    }

    fn read(&self, dir: &str, name: &str) -> Option<&str> {
        self.text.get(&at(dir, name)).map(String::as_str)
    }
}

fn at(dir: &str, name: &str) -> String {
    if dir.is_empty() { name.into() } else { format!("{dir}/{name}") }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Found {
    name: String,
    image: String,
    setup: Vec<String>,
    run: Vec<String>,
    env: BTreeMap<String, String>,
    /// The file it comes from.
    from: String,
}

/// Something found that roll can't run as it is, and why.
#[derive(Clone, Debug, PartialEq)]
struct LeftOut {
    what: String,
    why: String,
}

#[derive(Default)]
struct Starter {
    checks: Vec<Found>,
    left_out: Vec<LeftOut>,
}

/// A check's name of anything: `[a-z0-9-]`, 40 characters at most.
fn check_name(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.chars().take(40).collect();
    let out = out.trim_matches('-');
    if out.is_empty() { "check".into() } else { out.into() }
}

/// The first number of a version (`>=20.1`, `v22`, `lts/*`): its major.
fn major(s: &str) -> Option<u32> {
    s.split(|c: char| !c.is_ascii_digit()).find(|p| !p.is_empty())?.parse().ok()
}

/// `1.24` of `1.24.3`, `^3.12`, `>=3.12,<4`.
fn minor(s: &str) -> Option<String> {
    let start = s.find(|c: char| c.is_ascii_digit())?;
    let v: String = s[start..].chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let mut p = v.split('.').filter(|p| !p.is_empty());
    let (a, b) = (p.next()?, p.next()?);
    Some(format!("{a}.{b}"))
}

// ── from manifests ──

fn node(f: &Files, dir: &str) -> Vec<Found> {
    let Some(pkg) = f.read(dir, "package.json").and_then(|t| serde_json::from_str::<Value>(t).ok()) else { return Vec::new() };
    // One script for each: the first of the names people give it.
    let script = |names: &[&str]| names.iter().find(|n| pkg["scripts"][**n].as_str().is_some_and(|s| !s.trim().is_empty() && !s.contains("no test specified"))).map(|n| n.to_string());
    let test = script(&["test", "test:unit", "test:ci"]);
    let still: Vec<String> = [script(&["lint"]), script(&["typecheck", "type-check", "check-types", "tsc"])].into_iter().flatten().collect();
    let pinned = pkg["packageManager"].as_str().unwrap_or("");
    let bun = f.has(dir, "bun.lock") || f.has(dir, "bun.lockb") || pinned.starts_with("bun");
    // A folder's own lock file, or the workspace's at the root.
    let lock = |n: &str| f.has(dir, n) || f.has("", n);
    let (install, by) = if bun {
        ("bun install --frozen-lockfile", "bun run")
    } else if lock("pnpm-lock.yaml") || pinned.starts_with("pnpm") {
        ("corepack enable\npnpm install --frozen-lockfile", "pnpm run")
    } else if lock("yarn.lock") || pinned.starts_with("yarn") {
        let classic = f.read(dir, "yarn.lock").or(f.read("", "yarn.lock")).is_some_and(|t| t.contains("yarn lockfile v1"));
        (if classic { "corepack enable\nyarn install --frozen-lockfile" } else { "corepack enable\nyarn install --immutable" }, "yarn run")
    } else if f.has(dir, "package-lock.json") {
        ("npm ci", "npm run")
    } else {
        ("npm install", "npm run")
    };
    let version = f.read(dir, ".nvmrc").or(f.read(dir, ".node-version")).and_then(major).or(pkg["engines"]["node"].as_str().and_then(major)).filter(|v| (18..100).contains(v)).unwrap_or(NODE);
    let image = if bun { "oven/bun:1".to_string() } else { format!("node:{version}") };
    let made = |name: &str, scripts: &[String]| Found {
        name: name.into(),
        image: image.clone(),
        setup: install.lines().map(str::to_string).collect(),
        run: scripts.iter().map(|s| format!("{by} {s}")).collect(),
        from: at(dir, "package.json"),
        ..Default::default()
    };
    let mut out = Vec::new();
    if let Some(t) = test {
        out.push(made("test", &[t]));
    }
    // One check for what reads all of the source either way: one install, not two.
    if let [one] = still.as_slice() {
        out.push(made(if one == "lint" { "lint" } else { "typecheck" }, &still));
    } else if !still.is_empty() {
        out.push(made("lint", &still));
    }
    if out.is_empty()
        && let Some(b) = script(&["build"])
    {
        out.push(made("build", &[b]));
    }
    out
}

fn rust(f: &Files, dir: &str) -> Option<Found> {
    f.read(dir, "Cargo.toml")?;
    let locked = if f.has(dir, "Cargo.lock") { " --locked" } else { "" };
    let channel = f.read(dir, "rust-toolchain.toml").or(f.read(dir, "rust-toolchain")).and_then(|t| {
        let named = t.lines().find_map(|l| l.trim().strip_prefix("channel")).map(|v| v.trim_start_matches([' ', '=']).trim_matches(['"', ' ']).to_string());
        named.or_else(|| Some(t.trim().to_string()))
    });
    let image = channel.as_deref().filter(|c| c.starts_with(|c: char| c.is_ascii_digit())).and_then(minor).map_or("rust:1".into(), |v| format!("rust:{v}"));
    // With a toolchain file, the first call of the toolchain downloads it.
    let mut setup = if channel.is_some() { vec!["rustc --version".to_string()] } else { Vec::new() };
    setup.push(format!("cargo fetch{locked}"));
    Some(Found { name: "test".into(), image, setup, run: vec![format!("cargo test{locked}")], from: at(dir, "Cargo.toml"), ..Default::default() })
}

fn go(f: &Files, dir: &str) -> Option<Found> {
    let text = f.read(dir, "go.mod")?;
    let v = text.lines().find_map(|l| l.trim().strip_prefix("go ")).and_then(minor);
    Some(Found { name: "test".into(), image: v.map_or("golang:1".into(), |v| format!("golang:{v}")), setup: vec!["go mod download".into()], run: vec!["go test ./...".into()], from: at(dir, "go.mod"), ..Default::default() })
}

fn python(f: &Files, dir: &str) -> Option<Found> {
    let project = f.read(dir, "pyproject.toml").unwrap_or("");
    let needs = f.read(dir, "requirements.txt");
    let from = ["pyproject.toml", "requirements.txt", "setup.py"].into_iter().find(|n| f.has(dir, n))?;
    let dev = f.read(dir, "requirements-dev.txt");
    let pytest = f.has(dir, "pytest.ini") || f.has(dir, "tests/") || f.has(dir, "test/") || [Some(project), needs, dev].into_iter().flatten().any(|t| t.contains("pytest"));
    let django = f.has(dir, "manage.py");
    if !pytest && !django {
        return None;
    }
    let version = f.read(dir, ".python-version").and_then(minor).or_else(|| project.lines().find(|l| l.trim_start().starts_with("requires-python")).and_then(minor)).filter(|v| v.starts_with("3.")).unwrap_or(PYTHON.into());
    let test = if pytest { "pytest" } else { "python manage.py test" };
    let (image, setup, run) = if f.has(dir, "uv.lock") {
        (format!("ghcr.io/astral-sh/uv:python{version}-bookworm"), vec!["uv sync --frozen".to_string()], format!("uv run --no-sync {test}"))
    } else if f.has(dir, "poetry.lock") {
        (format!("python:{version}"), vec!["pip install poetry".into(), "poetry install".into()], format!("poetry run {test}"))
    } else {
        let files: String = [("requirements.txt", needs.is_some()), ("requirements-dev.txt", dev.is_some())].into_iter().filter(|(_, has)| *has).map(|(n, _)| format!(" -r {n}")).collect();
        let itself = if from == "requirements.txt" { "" } else { " -e ." };
        (format!("python:{version}"), vec![format!("pip install{files}{itself}{}", if pytest { " pytest" } else { "" })], if pytest { "python -m pytest".into() } else { test.into() })
    };
    Some(Found { name: "test".into(), image, setup, run: vec![run], from: at(dir, from), ..Default::default() })
}

/// The rest, each by the one command its tools agree on.
fn others(f: &Files, dir: &str) -> Vec<Found> {
    let made = |from: &str, image: String, setup: &[&str], run: &str| Found { name: "test".into(), image, setup: setup.iter().map(|s| s.to_string()).collect(), run: vec![run.into()], from: at(dir, from), ..Default::default() };
    let mut out = Vec::new();
    if f.has(dir, "Gemfile") && (f.has(dir, "spec/") || (f.has(dir, "test/") && f.has(dir, "Rakefile"))) {
        let v = f.read(dir, ".ruby-version").and_then(minor).unwrap_or("3.4".into());
        out.push(made("Gemfile", format!("ruby:{v}"), &["bundle install"], if f.has(dir, "spec/") { "bundle exec rspec" } else { "bundle exec rake test" }));
    }
    if f.has(dir, "pom.xml") {
        out.push(made("pom.xml", "maven:3-eclipse-temurin-21".into(), &["mvn -B -q test-compile"], "mvn -B test"));
    } else if f.has(dir, "gradlew") {
        out.push(made("gradlew", "eclipse-temurin:21".into(), &["./gradlew --no-daemon testClasses"], "./gradlew --no-daemon test"));
    }
    if f.has(dir, "composer.json") && (f.has(dir, "phpunit.xml") || f.has(dir, "phpunit.xml.dist")) {
        out.push(made("composer.json", "composer:2".into(), &["composer install --no-interaction"], "vendor/bin/phpunit"));
    }
    if f.has(dir, "mix.exs") {
        out.push(made("mix.exs", "elixir:1.18".into(), &["mix local.hex --force", "mix local.rebar --force", "mix deps.get"], "mix test"));
    }
    if f.has(dir, "deno.json") {
        out.push(made("deno.json", "denoland/deno:2".into(), &["deno install"], "deno test -A"));
    }
    out
}

fn from_manifests(f: &Files, dir: &str) -> Vec<Found> {
    let mut out = node(f, dir);
    out.extend(rust(f, dir));
    out.extend(go(f, dir));
    out.extend(python(f, dir));
    out.extend(others(f, dir));
    // In a folder: from there, and named for it.
    if !dir.is_empty() {
        for c in &mut out {
            c.name = check_name(&format!("{dir}-{}", c.name));
            for part in [&mut c.setup, &mut c.run] {
                part.insert(0, format!("cd {}", quoted(dir)));
            }
        }
    }
    out
}

fn quoted(s: &str) -> String {
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b)) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

// ── from GitHub Actions ──

/// Commands that only fetch what a project depends on, by how they start.
const INSTALLS: [&str; 24] = [
    "npm ci", "npm install", "npm i ", "pnpm install", "pnpm i ", "yarn install", "yarn --", "bun install", "corepack", "pip install", "pip3 install", "python -m pip install", "poetry install", "uv sync", "uv pip install", "cargo fetch",
    "go mod download", "go get", "bundle install", "gem install", "composer install", "mix deps.get", "apt-get", "apt ",
];

fn installs(line: &str) -> bool {
    let l = line.trim().trim_start_matches("sudo ");
    l == "yarn" || l.is_empty() || l.starts_with('#') || INSTALLS.iter().any(|i| l.starts_with(i) || l == i.trim_end())
}

fn text_of(v: &Yaml) -> Option<String> {
    match v {
        Yaml::String(s) => Some(s.clone()),
        Yaml::Number(n) => Some(n.to_string()),
        Yaml::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `env:` of a workflow, job or step: `Err` names one roll can't know the value of.
fn env_of(v: &Yaml) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (k, v) in v["env"].as_mapping().into_iter().flatten() {
        let (Some(k), Some(v)) = (text_of(k), text_of(v)) else { continue };
        if v.contains("${{") {
            return Err(k);
        }
        out.insert(k, v);
    }
    Ok(out)
}

/// A workflow's `on`: YAML 1.1 reads a bare one as true.
fn on_of(w: &Yaml) -> Option<&Yaml> {
    w.get("on").or_else(|| w.get(Yaml::Bool(true)))
}

/// What `on` says of `event`, null when it's only named; `None` when the workflow doesn't run on it.
pub(crate) fn trigger<'a>(w: &'a Yaml, event: &str) -> Option<&'a Yaml> {
    match on_of(w)? {
        Yaml::String(s) => (s == event).then_some(&Yaml::Null),
        Yaml::Sequence(l) => l.iter().any(|e| e.as_str() == Some(event)).then_some(&Yaml::Null),
        m => m.get(event),
    }
}

/// Whether a workflow runs on what a check runs on: a push or a pull request.
fn on_code(w: &Yaml) -> bool {
    let on = on_of(w);
    let is = |s: &str| matches!(s, "push" | "pull_request" | "merge_group");
    match on {
        Some(Yaml::String(s)) => is(s),
        Some(Yaml::Sequence(l)) => l.iter().filter_map(Yaml::as_str).any(is),
        // Pushed tags alone are a release.
        Some(Yaml::Mapping(m)) => m.iter().any(|(k, v)| k.as_str().is_some_and(is) && !(v.get("tags").is_some() && v.get("branches").is_none())),
        _ => false,
    }
}

/// A job as a check, or why it can't be one.
fn job(name: &str, w: &Yaml, j: &Yaml, from: &str) -> std::result::Result<Found, String> {
    const GITHUB_ONLY: &str = "which only runs on GitHub";
    if j.get("uses").is_some() {
        return Err("it calls another workflow".into());
    }
    if j.get("services").is_some() {
        return Err("it needs services beside it (a database): give the check roll secrets with one's address, or start it in setup".into());
    }
    if j.get("environment").is_some() {
        return Err("it deploys to an environment".into());
    }
    if let Some(os) = j.get("runs-on").and_then(text_of).filter(|o| !o.contains("ubuntu") && !o.contains("linux")) {
        return Err(if os.contains("${{") { "it runs on a matrix of systems".into() } else { format!("it runs on {os}, and checks run on Linux") });
    }
    let mut c = Found { name: check_name(name), from: from.into(), ..Default::default() };
    for level in [w, j] {
        c.env.extend(env_of(level).map_err(|k| format!("its {k} comes from GitHub"))?);
    }
    let image = match &j["container"] {
        Yaml::String(s) => Some(s.clone()),
        m => m["image"].as_str().map(str::to_string),
    };
    let default_dir = j["defaults"]["run"]["working-directory"].as_str().or(w["defaults"]["run"]["working-directory"].as_str());
    let mut tool: Option<String> = None;
    let mut corepack = false;
    let mut ran = false;
    for s in j["steps"].as_sequence().into_iter().flatten() {
        if let Some(uses) = s["uses"].as_str() {
            let action = uses.split('@').next().unwrap_or(uses);
            let with = |k: &str| s["with"].get(k).and_then(text_of);
            // A matrix or a version file: roll's own choice.
            let version = |k: &str| with(k).filter(|v| !v.contains("${{"));
            let image = match action {
                "actions/checkout" | "actions/cache" | "actions/upload-artifact" | "actions/cache/restore" | "actions/cache/save" | "Swatinem/rust-cache" | "codecov/codecov-action" => None,
                "actions/setup-node" => Some(format!("node:{}", version("node-version").as_deref().and_then(major).unwrap_or(NODE))),
                "actions/setup-python" => Some(format!("python:{}", version("python-version").as_deref().and_then(minor).unwrap_or(PYTHON.into()))),
                "actions/setup-go" => Some(version("go-version").as_deref().and_then(minor).map_or("golang:1".into(), |v| format!("golang:{v}"))),
                "actions/setup-java" => Some(format!("maven:3-eclipse-temurin-{}", version("java-version").as_deref().and_then(major).unwrap_or(21))),
                "ruby/setup-ruby" => Some(format!("ruby:{}", version("ruby-version").as_deref().and_then(minor).unwrap_or("3.4".into()))),
                "oven-sh/setup-bun" => Some("oven/bun:1".into()),
                "denoland/setup-deno" => Some("denoland/deno:2".into()),
                "astral-sh/setup-uv" => Some(format!("ghcr.io/astral-sh/uv:python{PYTHON}-bookworm")),
                "pnpm/action-setup" => {
                    corepack = true;
                    None
                }
                a if a.starts_with("dtolnay/rust-toolchain") || a.starts_with("actions-rs/toolchain") || a.starts_with("actions-rust-lang/setup-rust-toolchain") => Some("rust:1".into()),
                _ => return Err(format!("it uses {action}, {GITHUB_ONLY}")),
            };
            if let Some(i) = image {
                // Two languages in one image: nobody publishes that.
                if tool.as_ref().is_some_and(|t| t != &i) {
                    return Err("it needs two toolchains: name an image that has both".into());
                }
                tool = Some(i);
            }
            continue;
        }
        let Some(run) = s["run"].as_str() else { continue };
        if s.get("if").is_some() {
            return Err("one of its steps runs only sometimes (`if`)".into());
        }
        if run.contains("${{") || s["shell"].as_str().is_some_and(|sh| sh != "bash" && sh != "sh") {
            return Err(format!("a step of it uses a GitHub expression or shell, {GITHUB_ONLY}"));
        }
        if run.contains("GITHUB_") {
            return Err("a step of it reads or writes what only GitHub sets (`GITHUB_…`)".into());
        }
        c.env.extend(env_of(s).map_err(|k| format!("its {k} comes from GitHub"))?);
        let lines: Vec<String> = run.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).map(|l| l.replace("sudo ", "")).collect();
        let setup = !ran && lines.iter().all(|l| installs(l));
        ran |= !setup;
        let dir = s["working-directory"].as_str().or(default_dir).filter(|d| !matches!(*d, "." | "./"));
        let into = if setup { &mut c.setup } else { &mut c.run };
        match dir {
            Some(d) => {
                into.push(format!("(cd {}", quoted(d)));
                into.extend(lines);
                into.push(")".into());
            }
            None => into.extend(lines),
        }
    }
    if c.run.is_empty() {
        return Err("it runs no command of its own".into());
    }
    if corepack {
        c.setup.insert(0, "corepack enable".into());
    }
    c.image = image.or(tool).ok_or("it doesn't say what it runs with: name an image that has its tools")?;
    if c.image.contains("${{") {
        return Err("its image comes from a matrix".into());
    }
    Ok(c)
}

fn from_workflows(f: &Files) -> Starter {
    let mut out = Starter::default();
    for (path, text) in f.text.iter().filter(|(p, _)| p.starts_with(".github/workflows/")) {
        let w: Yaml = match serde_yaml_ng::from_str(text) {
            Ok(w) => w,
            Err(_) => {
                out.left_out.push(LeftOut { what: path.clone(), why: "it isn't YAML roll can read".into() });
                continue;
            }
        };
        if !on_code(&w) {
            continue;
        }
        for (id, j) in w["jobs"].as_mapping().into_iter().flatten() {
            let Some(id) = id.as_str() else { continue };
            match job(id, &w, j, path) {
                Ok(mut c) => {
                    // The same job id in two workflows.
                    let (base, mut n) = (c.name.clone(), 2);
                    while out.checks.iter().any(|x| x.name == c.name) {
                        c.name = format!("{base}-{n}");
                        n += 1;
                    }
                    out.checks.push(c);
                }
                Err(why) => out.left_out.push(LeftOut { what: format!("{path}: {id}"), why }),
            }
        }
    }
    out
}

fn starter(f: &Files, folders: &[String]) -> Starter {
    let mut s = from_workflows(f);
    if s.checks.is_empty() {
        s.checks = from_manifests(f, "");
        // Nothing at the root: a repo of folders, each its own project.
        if s.checks.is_empty() {
            s.checks = folders.iter().flat_map(|d| from_manifests(f, d)).collect();
        }
        // Two languages side by side, both with a `test`.
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for c in &mut s.checks {
            let n = seen.entry(c.name.clone()).or_default();
            *n += 1;
            if *n > 1 {
                let kind = c.image.split(':').next().and_then(|i| i.rsplit('/').next()).unwrap_or("more").to_string();
                c.name = check_name(&format!("{}-{kind}", c.name));
            }
        }
    }
    for c in s.checks.iter().skip(MAX_CHECKS) {
        s.left_out.push(LeftOut { what: format!("{}: {}", c.from, c.name), why: format!("roll suggests {MAX_CHECKS} checks at most") });
    }
    s.checks.truncate(MAX_CHECKS);
    s
}

/// A shell command as TOML: one line as it is, more in a literal block.
fn command(lines: &[String]) -> String {
    let s = lines.join("\n");
    if lines.len() > 1 && !s.contains("'''") && !s.contains('\r') {
        // A block of several commands stops at the first that fails, as GitHub's shell does.
        format!("'''\nset -e\n{s}\n'''")
    } else {
        toml::Value::String(s).to_string()
    }
}

fn to_toml(checks: &[Found]) -> String {
    let string = |s: &str| toml::Value::String(s.into()).to_string();
    let mut out = String::new();
    for c in checks {
        out.push_str(&format!("# From {}.\n[checks.{}]\nimage = {}\n", c.from, c.name, string(&c.image)));
        if !c.setup.is_empty() {
            out.push_str(&format!("setup = {}\n", command(&c.setup)));
        }
        out.push_str(&format!("run = {}\n", command(&c.run)));
        if !c.env.is_empty() {
            let env: toml::Table = c.env.iter().map(|(k, v)| (k.clone(), toml::Value::String(v.clone()))).collect();
            out.push_str(&format!("env = {}\n", toml::Value::Table(env)));
        }
        out.push('\n');
    }
    out.trim_end().to_string() + "\n"
}

impl Code {
    /// `GET …/ci/starter`: checks for a default branch that declares none, as the `roll.toml`
    /// they'd make.
    pub async fn ci_starter(&self, r: &RepoRow) -> Result<Value> {
        let head = self.head(r)?.ok_or_else(|| Error::Unprocessable(format!("{} has no commits", r.default_branch)))?;
        let had = match self.roll_toml_at(&r.id, &head).await? {
            RollTomlAt::Text(t) => t,
            RollTomlAt::None => String::new(),
            RollTomlAt::Unreadable(why) => return Err(Error::Unprocessable(format!("{FILE} on {} can't be read: {why}", r.default_branch))),
        };
        let table: toml::Table = had.parse().map_err(|e| Error::Unprocessable(format!("{FILE}: {e}")))?;
        let answer = |checks: Vec<Value>, left_out: Vec<Value>, files: Value, declares: bool| json!({ "repo": r.full_name(), "base": cs_id(&head), "declares": declares, "checks": checks, "left_out": left_out, "files": files });
        if table.get("checks").and_then(|c| c.as_table()).is_some_and(|c| !c.is_empty()) {
            return Ok(answer(Vec::new(), Vec::new(), Value::Null, true));
        }
        let (files, folders) = self.starter_files(r, &head).await?;
        let mut s = starter(&files, &folders);
        // Each has to be one the default branch would take, on its own: one roll refuses says why.
        let validate = |text: &str| crate::settings::parse(text).err().or_else(|| self.runner.read().as_ref().and_then(|run| run.validate(text)));
        s.checks.retain(|c| match validate(&to_toml(std::slice::from_ref(c))) {
            None => true,
            Some(why) => {
                s.left_out.push(LeftOut { what: format!("{}: {}", c.from, c.name), why: why.chars().take(300).collect() });
                false
            }
        });
        let left_out = s.left_out.iter().map(|l| json!({ "what": l.what, "why": l.why })).collect();
        let checks: Vec<Value> = s
            .checks
            .iter()
            .map(|c| json!({ "name": c.name, "image": c.image, "setup": (!c.setup.is_empty()).then(|| c.setup.join("\n")), "run": c.run.join("\n"), "from": c.from }))
            .collect();
        let before = if had.trim().is_empty() { String::new() } else { format!("{}\n\n", had.trim_end()) };
        let text = before + &to_toml(&s.checks);
        let files = if checks.is_empty() || validate(&text).is_some() { Value::Null } else { json!({ FILE: { "content": text } }) };
        Ok(answer(checks, left_out, files, false))
    }

    /// The names at the root and in its folders, and what the suggestion reads of them, bounded.
    async fn starter_files(&self, r: &RepoRow, head: &ChangesetId) -> Result<(Files, Vec<String>)> {
        let mut f = Files::default();
        let mut wanted: Vec<String> = Vec::new();
        let mut folders = Vec::new();
        let entries = self.store.list_tree(&r.id, head, "")?.unwrap_or_default();
        for e in &entries {
            let dir = e.kind == EntryKind::Dir;
            f.names.insert(if dir { format!("{}/", e.path) } else { e.path.clone() });
            if dir && !e.path.starts_with('.') && !matches!(e.path.as_str(), "node_modules" | "vendor" | "examples" | "docs") && folders.len() < MAX_FOLDERS {
                folders.push(e.path.clone());
            }
        }
        for dir in &folders {
            for e in self.store.list_tree(&r.id, head, dir)?.unwrap_or_default() {
                f.names.insert(if e.kind == EntryKind::Dir { format!("{}/", e.path) } else { e.path });
            }
        }
        for dir in std::iter::once("").chain(folders.iter().map(String::as_str)) {
            wanted.extend(MANIFESTS.iter().map(|m| at(dir, m)).filter(|p| f.names.contains(p)));
        }
        wanted.extend(self.workflow_paths(r, head)?.into_iter().take(MAX_WORKFLOWS));
        for path in wanted {
            // A big lock file: that it's there is enough.
            if let Some(text) = self.small_text(r, head, &path).await? {
                f.text.insert(path, text);
            }
        }
        Ok((f, folders))
    }

    /// The repo's GitHub Actions workflow files.
    pub(crate) fn workflow_paths(&self, r: &RepoRow, head: &ChangesetId) -> Result<Vec<String>> {
        let files = self.store.list_tree(&r.id, head, ".github/workflows")?.unwrap_or_default();
        Ok(files.into_iter().filter(|e| e.kind == EntryKind::File && (e.path.ends_with(".yml") || e.path.ends_with(".yaml"))).map(|e| e.path).collect())
    }

    /// A file's text; `None` when there's none, it isn't text or it's over [`MAX_FILE`].
    pub(crate) async fn small_text(&self, r: &RepoRow, head: &ChangesetId, path: &str) -> Result<Option<String>> {
        let Some(e) = self.store.entry(&r.id, head, path)? else { return Ok(None) };
        if self.store.blob_size(&r.id, &e.oid)?.is_none_or(|n| n > MAX_FILE) {
            return Ok(None);
        }
        Ok(self.store.read_file(&r.id, head, path).await?.and_then(|f| String::from_utf8(f.data.to_vec()).ok()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(of: &[(&str, &str)]) -> Files {
        let mut f = Files::default();
        for (p, t) in of {
            f.names.insert(p.to_string());
            if let Some((d, _)) = p.rsplit_once('/') {
                f.names.insert(format!("{d}/"));
            }
            f.text.insert(p.to_string(), t.to_string());
        }
        f
    }

    fn line(c: &Found) -> (String, String, String, String) {
        (c.name.clone(), c.image.clone(), c.setup.join("; "), c.run.join("; "))
    }

    fn said(name: &str, image: &str, setup: &str, run: &str) -> (String, String, String, String) {
        (name.into(), image.into(), setup.into(), run.into())
    }

    #[test]
    fn a_projects_own_manifest_says_how_its_tested() {
        let pkg = r#"{ "scripts": { "test": "vitest run", "lint": "eslint .", "typecheck": "tsc" }, "engines": { "node": ">=24" } }"#;
        let s = starter(&files(&[("package.json", pkg), ("pnpm-lock.yaml", "")]), &[]);
        let install = "corepack enable; pnpm install --frozen-lockfile";
        assert_eq!(s.checks.iter().map(line).collect::<Vec<_>>(), [said("test", "node:24", install, "pnpm run test"), said("lint", "node:24", install, "pnpm run lint; pnpm run typecheck")]);
        let one = |of: &[(&str, &str)]| starter(&files(of), &["api".into()]).checks.iter().map(line).collect::<Vec<_>>();
        assert_eq!(one(&[("package.json", r#"{ "scripts": { "test": "echo \"Error: no test specified\" && exit 1" } }"#)]), [], "npm init's placeholder is no test");
        assert_eq!(one(&[("Cargo.toml", ""), ("Cargo.lock", "")]), [said("test", "rust:1", "cargo fetch --locked", "cargo test --locked")]);
        assert_eq!(one(&[("go.mod", "module x\n\ngo 1.24.1\n")]), [said("test", "golang:1.24", "go mod download", "go test ./...")]);
        assert_eq!(one(&[("requirements.txt", "flask\n"), ("tests/test_a.py", "")]), [said("test", "python:3.13", "pip install -r requirements.txt pytest", "python -m pytest")]);
        assert_eq!(one(&[("api/go.mod", "go 1.25\n")]), [said("api-test", "golang:1.25", "cd api; go mod download", "cd api; go test ./...")], "a repo of folders");
        assert_eq!(one(&[("requirements.txt", "flask\n")]), [], "no tests, no check");
    }

    #[test]
    fn a_workflows_jobs_come_first_and_what_cant_move_says_why() {
        let ci = r#"
on: [push, pull_request]
env: { TZ: UTC }
jobs:
  Unit Tests:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-node@v4
        with: { node-version: 20 }
      - run: npm ci
      - run: npm test
        working-directory: web
  db:
    runs-on: ubuntu-latest
    services: { postgres: { image: "postgres:17" } }
    steps: [{ run: make test }]
  mac:
    runs-on: macos-15
    steps: [{ run: make }]
  publish:
    runs-on: ubuntu-latest
    steps:
      - run: npm publish
        env: { NODE_AUTH_TOKEN: "${{ secrets.NPM }}" }
"#;
        let release = "on: { push: { tags: ['v*'] } }\njobs: { ship: { runs-on: ubuntu-latest, steps: [{ run: ./ship }] } }\n";
        let s = starter(&files(&[(".github/workflows/ci.yml", ci), (".github/workflows/release.yml", release), ("package.json", r#"{ "scripts": { "test": "x" } }"#)]), &[]);
        assert_eq!(s.checks.iter().map(line).collect::<Vec<_>>(), [said("unit-tests", "node:20", "npm ci", "(cd web; npm test; )")]);
        assert_eq!(s.checks[0].env, BTreeMap::from([("TZ".to_string(), "UTC".to_string())]));
        let why: Vec<&str> = s.left_out.iter().map(|l| l.why.as_str()).collect();
        assert!(why.len() == 3 && why[0].contains("services") && why[1].contains("macos-15") && why[2].contains("NODE_AUTH_TOKEN"), "{why:?}");
        let text = to_toml(&s.checks);
        let v: toml::Table = text.parse().unwrap();
        assert_eq!(v["checks"]["unit-tests"]["run"].as_str(), Some("set -e\n(cd web\nnpm test\n)\n"), "{text}");
        assert_eq!(v["checks"]["unit-tests"]["env"]["TZ"].as_str(), Some("UTC"));
    }
}
