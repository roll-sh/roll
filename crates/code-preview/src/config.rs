//! `roll.toml`: the checks a repo runs and how its previews start.
//!
//! ```toml
//! [checks.test]
//! image = "rust:1"
//! setup = "cargo fetch"  # before run; its downloads don't count as using the network (optional)
//! run = "cargo test"
//! timeout = 900          # seconds, default 600
//! paths = ["crates/**", "/Cargo.lock"] # roll CI: runs only when these change (code_control::settings)
//! needs = ["build"]      # after build; skipped when build failed
//! reuse = true           # a pass on the same inputs may stand for a run
//!
//! [checks.e2e]           # your own tests on the change's preview (docs/previews.md)
//! image = "mcr.microsoft.com/playwright:v1.49.0"
//! run = "npx playwright test"
//! preview = true         # once the preview is ready at this head, with ROLL_PREVIEW_URL
//!
//! [preview]
//! image = "node:22"
//! build = "npm ci && npm run build" # once per revision, kept and started from (optional)
//! build_keeps = "tree"   # the build writes only inside the repo's tree (optional)
//! build_env = "project"  # the build reads only the project's variables: shared by its previews (optional)
//! run = "pnpm start --port $PORT"
//! port = 3000
//! health = "/healthz"    # ready only once this answers 2xx/3xx (optional)
//! postgres = "prj_…"     # roll Postgres project to branch
//! redis = "rdb_…"        # roll Redis database to branch
//!
//! # or the repo's own Dockerfile (roll previews), built once per revision, instead of image and build:
//! # [preview]
//! # dockerfile = "Dockerfile"   # run is optional: the image's own command
//! # port = 3000
//!
//! # or several services from one repo (roll previews), each in its own folder, instead:
//! [[preview.services]]
//! name = "web"
//! dir = "apps/web"       # build and run here; watch is relative to it
//! image = "node:22"
//! run = "pnpm start"
//! port = 3000
//!
//! [[preview.services]]   # a worker: no port, no health, no host (it serves nothing)
//! name = "jobs"
//! worker = true
//! image = "node:22"
//! run = "pnpm jobs"
//!
//! [queue]                # the merge queue (code_control::settings)
//! checks = ["test"]
//! batch_size = 8
//!
//! [main]
//! auto_revert = true
//!
//! [secrets]              # roll code's landing rule for credentials (code_control::settings)
//! unstored_credentials = "block"
//! project = "shop"       # where teammates' roll secrets are: the `roll` CLI reads it
//! ```
//!
//! Parsing is strict (unknown keys are errors), and every error names the key at fault, because
//! it ends up as the summary of a failed check or preview.

use code_control::settings::{MainSettings, QueueSettings, RawCi, RawMain, RawQueue, RawSecrets};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

pub const FILE: &str = "roll.toml";
/// `roll.toml` is configuration, not content: refuse anything bigger.
const MAX_BYTES: usize = 64 << 10;
const DEFAULT_TIMEOUT_S: u64 = 600;
const MAX_TIMEOUT_S: u64 = 3600;
const DEFAULT_MEMORY_MB: u32 = 1024;
const MAX_MEMORY_MB: u32 = 16 << 10;
const MAX_CHECKS: usize = 32;
/// The most `[[preview.services]]` one repo runs.
pub const MAX_SERVICES: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct RollToml {
    pub checks: BTreeMap<String, CheckSpec>,
    /// `[preview]`: one service at the repo's root (roll code's own previews run only this).
    pub preview: Option<PreviewSpec>,
    /// `[[preview.services]]`: several services from one repo, each named and in its own `dir`
    /// (roll previews). Never with `preview`.
    pub services: Vec<PreviewSpec>,
    pub queue: QueueSettings,
    pub main: MainSettings,
    /// roll apps' `[app.previews.screenshots]`: what roll previews' screenshots of the service do
    /// (its pages, what to blank, its states), checked here, the rest of `[app]` roll apps' own.
    pub app_screenshots: Option<Screenshots>,
}

/// What a service's preview screenshots take beyond its first page, from its repo: `[preview]`'s
/// `pages`, `hide` and `[[states]]`, or roll apps' `[app.previews.screenshots]`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Screenshots {
    pub pages: Vec<String>,
    pub hide: Vec<String>,
    pub states: Vec<StateRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScreenshots {
    #[serde(default)]
    pages: Vec<String>,
    #[serde(default)]
    hide: Vec<String>,
    #[serde(default)]
    states: Vec<StateRule>,
}

/// `pages`, `hide` and `states` within roll previews' rules, or what's wrong, under `at`.
fn screenshot_rules(at: &str, pages: &[String], hide: &[String], states: &[StateRule]) -> Result<(), String> {
    if pages.len() > 10 || pages.iter().any(|x| !page_path_ok(x) || x == "/") {
        return Err(format!("{FILE} {at}: pages are at most 10 paths besides / (each starting with /, no spaces, quotes or #)"));
    }
    let selector_ok = |s: &str| !s.trim().is_empty() && s.len() <= 200 && !s.contains(['{', '}', '<', ';', '\\']) && !s.contains("/*") && !s.chars().any(char::is_control);
    if hide.len() > 20 || !hide.iter().all(|s| selector_ok(s)) {
        return Err(format!("{FILE} {at}: hide is at most 20 CSS selectors"));
    }
    let bad_state = states.iter().enumerate().any(|(i, s)| {
        !state_name_ok(&s.name) || states[..i].iter().any(|o| o.name == s.name) || !page_path_ok(&s.page) || s.steps.is_empty() || s.steps.len() > MAX_STEPS || !s.steps.iter().all(step_ok)
    });
    if states.len() > MAX_STATES || bad_state {
        return Err(format!(
            "{FILE} {at}: states are at most {MAX_STATES}, each a name (a-z, 0-9, -), a page (a path) and 1 to {MAX_STEPS} steps: click or type on a selector, choose a list's option (1 to {MAX_OPTION}), press one of {}, or wait up to 5000 ms",
            STEP_KEYS.join(", ")
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq)]
pub struct CheckSpec {
    pub image: String,
    /// Run before `run`, in the same container (`setup = "pnpm install --frozen-lockfile"`): the
    /// check fails when it does. What it reads counts as `run`'s does; its network use doesn't,
    /// because what it installs is pinned by files it reads (docs/code/proofs.md).
    pub setup: Option<String>,
    pub run: String,
    pub timeout: Duration,
    pub memory_mb: u32,
    pub cpus: f64,
    pub env: BTreeMap<String, String>,
    /// A roll secrets environment (`development`, `staging:/api`) of the repo's workspace project
    /// whose values the check gets (docs/secrets.md); never a protected one.
    pub secrets: Option<String>,
    /// Every run cold (`fresh = true`): the tree copied in, nothing of the repo's blessed state
    /// seen or kept (docs/code/ci.md).
    pub fresh: bool,
    /// `preview = true`: it runs on the change's preview (roll previews), once that is ready at
    /// the head it checks, with `ROLL_PREVIEW_URL` and, for the repo's own code, a key for that
    /// one run (docs/previews.md, "Your own tests on the preview"). Only a change has a preview:
    /// roll CI settles it as skipped anywhere else (`code_control::ci::on_preview`).
    pub preview: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PreviewSpec {
    /// The service's name in a roll preview environment (docs/previews.md, "Services"); the
    /// repo's name when not set (`[[preview.services]]` always set it).
    pub name: Option<String>,
    /// The folder of the repo its `build` and `run` run in, and its `watch` is relative to
    /// (`[[preview.services]]`'s `dir`): checked to be a plain relative path here, and a real
    /// directory of the tree (no link on the way) where the tree is ([`dir_in`]). None: the root.
    pub dir: Option<String>,
    pub image: String,
    /// The repo's own Dockerfile, relative to `dir` (the repo's root without one), built once per
    /// revision into the image its starts run from, instead of `image` and `build`
    /// (docs/previews.md, "A repo's own Dockerfile"). With it `image` is empty, and `run` may be:
    /// the image's own command. Checked to be a plain relative path here, and a regular file of
    /// the tree (no link on the way) where the tree is ([`dockerfile_in`]).
    pub dockerfile: Option<String>,
    /// Run once per revision before `run` (install, build), its result kept as an image a start
    /// runs `run` from (docs/previews.md, "Services"). None: `run` does everything at each start.
    pub build: Option<String>,
    /// `build_keeps = "tree"`: the repo says its `build` writes only inside the repo's tree
    /// (nothing installed in the image's own directories), so the tree is all a start needs of
    /// it. A runtime that keeps only the tree (Fargate) keeps a build only then; one that keeps
    /// the whole filesystem (Docker) doesn't read it.
    pub build_in_tree: bool,
    /// `build_env = "project"`: the repo says its `build` reads only the project's variables,
    /// never a preview's own (its branches' URLs, its host, its secrets environment), so one
    /// build of a revision can be every preview's of the project (docs/previews.md, "Builds
    /// shared across previews"). Read by roll previews' runtime; nothing else keeps a build.
    pub build_for_project: bool,
    pub run: String,
    /// Where its app listens. 0 for a [`PreviewSpec::worker`], which listens nowhere.
    pub port: u16,
    /// `worker = true`: a background process beside the preview's web services (a queue's
    /// consumer, a scheduler). It serves nothing, so it has no `port`, no `health` and no host or
    /// URL; it's started and slept with the web services (docs/previews.md, "Workers").
    pub worker: bool,
    /// A path the service answers 2xx/3xx on once it works: a preview is ready only then.
    pub health: Option<String>,
    /// A page loaded before a push keeps reaching the push that served it (roll previews' skew
    /// protection, as roll apps' `run.skew_protection`).
    pub skew_protection: bool,
    /// roll Postgres project (`prj_…`) whose `main` each preview branches.
    pub postgres: Option<String>,
    /// roll Redis database (`rdb_…`) each preview branches.
    pub redis: Option<String>,
    /// Give every change a preview (they cost nothing until visited). `false`: only on request.
    pub auto: bool,
    pub memory_mb: u32,
    pub cpus: f64,
    pub env: BTreeMap<String, String>,
    /// Page states its screenshots reach (`[[preview.states]]`), as roll previews' `checks.states`.
    pub states: Vec<StateRule>,
    /// More of its own pages its screenshots take (`pages = ["/pricing"]`), and selectors blanked
    /// in them (`hide = [".clock"]`), as roll previews' `checks.pages` and `checks.hide`.
    pub pages: Vec<String>,
    pub hide: Vec<String>,
    /// The paths whose change rebuilds this service in a preview (`watch = ["web/**"]`,
    /// gitignore-style, as `paths` reads them): a push touching none of them keeps the build it
    /// runs (Railway's watch paths, Render's build filters). Empty: every push rebuilds it.
    pub watch: Vec<String>,
}

impl PreviewSpec {
    /// `build` then `run` in one command, for a start that keeps no build (Fargate without them, roll code's
    /// own previews): `run` alone without `build`.
    pub fn build_then_run(&self) -> String {
        build_then_run(self.build.as_deref(), &self.run)
    }
}

impl RollToml {
    /// The services a roll preview runs from this repo: `[[preview.services]]`, or the one
    /// `[preview]` describes.
    pub fn preview_services(&self) -> Vec<&PreviewSpec> {
        self.preview.iter().chain(&self.services).collect()
    }
}

/// `cmd` run inside `dir` of the tree (`[[preview.services]]`' `dir`), on lines of its own as
/// [`build_then_run`] does. `dir` is one [`dir_ok`] kept: nothing in it needs quoting but itself.
pub fn in_dir(dir: Option<&str>, cmd: &str) -> String {
    match dir {
        Some(d) => format!("cd '{d}' && {{ {cmd}\n}}"),
        None => cmd.to_string(),
    }
}

/// Whether `d` is a `dir` roll keeps: a relative path inside the repo of 1 to 200 characters,
/// each part of `A-Za-z0-9._-`, never `.` or `..`, no leading, trailing or doubled `/`.
pub fn dir_ok(d: &str) -> bool {
    (1..=200).contains(&d.len()) && d.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
}

/// `dir` of the materialized tree at `root`, every part of the way a real directory (read with
/// `symlink_metadata`, as `roll.toml` is): a pushed tree is hostile, and a link would take the
/// service's commands out of it. The error says which part, for the service's start.
pub fn dir_in(root: &Path, dir: &str) -> Result<std::path::PathBuf, String> {
    if !dir_ok(dir) {
        return Err(format!("dir {dir:?} isn't a folder inside the repo"));
    }
    let mut at = root.to_path_buf();
    for part in dir.split('/') {
        at.push(part);
        let shown = at.strip_prefix(root).map(|p| p.display().to_string()).unwrap_or_default();
        match std::fs::symlink_metadata(&at) {
            Err(_) => return Err(format!("dir {dir:?}: {shown} isn't in the tree at this revision")),
            Ok(m) if m.file_type().is_symlink() => return Err(format!("dir {dir:?}: {shown} is a link (a service's dir is a real folder of the repo)")),
            Ok(m) if !m.is_dir() => return Err(format!("dir {dir:?}: {shown} isn't a folder")),
            Ok(_) => {}
        }
    }
    Ok(at)
}

/// The largest Dockerfile roll reads.
pub const DOCKERFILE_MAX: u64 = 1 << 20;

/// A service's `dockerfile` in the materialized tree at `root`: the file under `dir` (the root
/// without one), every part of the way a real folder and the file a regular one, read with
/// `symlink_metadata` as [`dir_in`] reads `dir`. A pushed tree is hostile: a link would make the
/// build read a file outside its tree. Its path and its text; the error says which part.
pub fn dockerfile_in(root: &Path, dir: Option<&str>, file: &str) -> Result<(std::path::PathBuf, String), String> {
    if !dir_ok(file) {
        return Err(format!("dockerfile {file:?} isn't a file inside the repo"));
    }
    let mut at = match dir {
        Some(d) => dir_in(root, d)?,
        None => root.to_path_buf(),
    };
    let parts: Vec<&str> = file.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        at.push(part);
        let shown = at.strip_prefix(root).map(|p| p.display().to_string()).unwrap_or_default();
        let last = i + 1 == parts.len();
        match std::fs::symlink_metadata(&at) {
            Err(_) => return Err(format!("dockerfile {file:?}: {shown} isn't in the tree at this revision")),
            Ok(m) if m.file_type().is_symlink() => return Err(format!("dockerfile {file:?}: {shown} is a link (a service's Dockerfile is a real file of the repo)")),
            Ok(m) if last && !m.is_file() => return Err(format!("dockerfile {file:?}: {shown} isn't a file")),
            Ok(m) if last && m.len() > DOCKERFILE_MAX => return Err(format!("dockerfile {file:?}: {shown} is larger than {} KiB", DOCKERFILE_MAX >> 10)),
            Ok(m) if !last && !m.is_dir() => return Err(format!("dockerfile {file:?}: {shown} isn't a folder")),
            Ok(_) => {}
        }
    }
    let text = std::fs::read_to_string(&at).map_err(|_| format!("dockerfile {file:?} isn't UTF-8 text"))?;
    Ok((at, text))
}

/// `build` then `run` (only when `build` succeeds) as one `sh -c` command, each on lines of its
/// own so a trailing comment in either ends there.
pub fn build_then_run(build: Option<&str>, run: &str) -> String {
    match build {
        Some(b) => format!("{{ {b}\n}} && {{ {run}\n}}"),
        None => run.to_string(),
    }
}

/// The most `watch` patterns a service lists.
pub const MAX_WATCH: usize = 50;

/// Whether `p` is a `watch` pattern roll keeps: 1 to 200 characters, no control characters, and
/// no negation (narrow the list instead).
pub fn watch_pattern_ok(p: &str) -> bool {
    (1..=200).contains(&p.len()) && !p.starts_with('!') && !p.chars().any(char::is_control)
}

/// Whether `p` is a page path the screenshot may visit: absolute, on the service's own origin.
pub fn page_path_ok(p: &str) -> bool {
    p.starts_with('/') && !p.starts_with("//") && p.len() <= 200 && p.bytes().all(|b| b.is_ascii_graphic() && !b"\\#\"'<>`".contains(&b))
}

/// A page state (roll previews' `checks.states`, or a repo's `[[preview.states]]`): `page` of the first service's, then its steps.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateRule {
    pub name: String,
    pub page: String,
    pub steps: Vec<Step>,
}

/// One step towards a state, on the page's own elements: `{"click": selector}`, `{"type":
/// [selector, text]}`, `{"choose": [selector, n]}` (a list's nth option, from 1), `{"press":
/// key}`, `{"wait": ms}`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Click(String),
    Type(String, String),
    Choose(String, u32),
    Press(String),
    Wait(u32),
}

/// The most states, and steps in each.
pub const MAX_STATES: usize = 3;
pub const MAX_STEPS: usize = 10;
/// The furthest option a `choose` step names.
pub const MAX_OPTION: u32 = 500;
/// The keys a `press` step may name.
pub const STEP_KEYS: [&str; 9] = ["Enter", "Escape", "Tab", "ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Space", "Backspace"];

/// A state's name: 1–40 of a-z, 0-9 and `-`.
pub fn state_name_ok(n: &str) -> bool {
    (1..=40).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A `state:<name>` page entry's name.
pub fn state_entry(e: &str) -> Option<&str> {
    e.strip_prefix("state:").filter(|n| state_name_ok(n))
}

/// Whether a step is one roll knows, bounded (checked when set, and again before a run).
pub fn step_ok(s: &Step) -> bool {
    let text = |t: &str| t.len() <= 200 && !t.chars().any(char::is_control);
    let selector = |t: &str| !t.trim().is_empty() && text(t);
    match s {
        Step::Click(sel) => selector(sel),
        Step::Type(sel, t) => selector(sel) && text(t),
        Step::Choose(sel, n) => selector(sel) && (1..=MAX_OPTION).contains(n),
        Step::Press(k) => STEP_KEYS.contains(&k.as_str()),
        Step::Wait(ms) => *ms <= 5000,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    #[serde(default)]
    checks: BTreeMap<String, RawCheck>,
    preview: Option<RawPreview>,
    queue: Option<RawQueue>,
    main: Option<RawMain>,
    /// roll code's landing settings for credentials (`code_control::settings::secrets`), and roll
    /// secrets' suggestion for teammates (project, environment, path, branches), which the `roll`
    /// CLI reads (`roll-cli/src/secrets/repo.rs`).
    secrets: Option<RawSecrets>,
    /// roll apps' section (`apps_control::config`): read there; here only its
    /// `previews.screenshots`, roll previews'.
    app: Option<toml::Table>,
    /// roll CI's decisions (`code_control::settings::ci`).
    ci: Option<RawCi>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCheck {
    image: String,
    setup: Option<String>,
    run: String,
    timeout: Option<u64>,
    memory: Option<u32>,
    cpus: Option<f64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    secrets: Option<String>,
    fresh: Option<bool>,
    preview: Option<bool>,
    /// roll CI's keys, checked by `code_control::settings::ci` (read from the default branch).
    #[serde(rename = "paths")]
    _paths: Option<toml::Value>,
    #[serde(rename = "needs")]
    _needs: Option<toml::Value>,
    #[serde(rename = "reuse")]
    _reuse: Option<toml::Value>,
}

/// `[preview]`, and each of its `[[preview.services]]` (the same keys, plus `dir`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPreview {
    name: Option<String>,
    dir: Option<String>,
    image: Option<String>,
    dockerfile: Option<String>,
    build: Option<String>,
    build_keeps: Option<String>,
    build_env: Option<String>,
    run: Option<String>,
    port: Option<u16>,
    worker: Option<bool>,
    /// Never a key: a service's host is roll's to name. Read only to say so (and why a worker
    /// has none), rather than as an unknown key.
    host: Option<toml::Value>,
    health: Option<String>,
    skew_protection: Option<bool>,
    postgres: Option<String>,
    redis: Option<String>,
    auto: Option<bool>,
    memory: Option<u32>,
    cpus: Option<f64>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Page states the preview's screenshots reach (roll previews): versioned with the code
    /// whose selectors they name.
    #[serde(default)]
    states: Vec<StateRule>,
    #[serde(default)]
    pages: Vec<String>,
    #[serde(default)]
    hide: Vec<String>,
    #[serde(default)]
    watch: Vec<String>,
    services: Option<Vec<RawPreview>>,
}

impl RawPreview {
    /// Whether it sets any key of a service (beside `services`).
    fn sets_a_service_key(&self) -> bool {
        self.name.is_some()
            || self.dir.is_some()
            || self.image.is_some()
            || self.dockerfile.is_some()
            || self.build.is_some()
            || self.build_keeps.is_some()
            || self.build_env.is_some()
            || self.run.is_some()
            || self.port.is_some()
            || self.worker.is_some()
            || self.host.is_some()
            || self.health.is_some()
            || self.skew_protection.is_some()
            || self.memory.is_some()
            || self.cpus.is_some()
            || !self.env.is_empty()
            || !self.states.is_empty()
            || !self.pages.is_empty()
            || !self.hide.is_empty()
            || !self.watch.is_empty()
    }
}

impl RollToml {
    /// `Ok(None)` when the tree has no `roll.toml`.
    pub fn load(dir: &Path) -> Result<Option<RollToml>, String> {
        let path = dir.join(FILE);
        match std::fs::symlink_metadata(&path) {
            Err(_) => return Ok(None),
            Ok(m) if !m.is_file() => return Err(format!("{FILE} must be a regular file")),
            Ok(m) if m.len() as usize > MAX_BYTES => return Err(format!("{FILE} is larger than {} KiB", MAX_BYTES >> 10)),
            Ok(_) => {}
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{FILE}: {e}"))?;
        Self::parse(&text).map(Some)
    }

    /// The same from a tree in the store, before anything is checked out, read the one way roll
    /// reads it everywhere (`code_control::Code::roll_toml_at`: the settings and CI's decisions
    /// read it the same). The outer error is the store's (roll's); the inner one is the tree's
    /// `roll.toml`.
    pub async fn load_at(tree: &code_control::Tree<'_>) -> anyhow::Result<Result<Option<RollToml>, String>> {
        Ok(match tree.code.roll_toml_at(tree.repo, &tree.cs).await? {
            code_control::ci::RollTomlAt::None => Ok(None),
            code_control::ci::RollTomlAt::Text(text) => Self::parse(&text).map(Some),
            code_control::ci::RollTomlAt::Unreadable(why) => Err(why),
        })
    }

    pub fn parse(text: &str) -> Result<RollToml, String> {
        if text.len() > MAX_BYTES {
            return Err(format!("{FILE} is larger than {} KiB", MAX_BYTES >> 10));
        }
        let raw: RawFile = toml::from_str(text).map_err(|e| format!("{FILE}: {}", e.to_string().trim()))?;
        if raw.checks.len() > MAX_CHECKS {
            return Err(format!("{FILE}: at most {MAX_CHECKS} checks"));
        }
        let mut checks = BTreeMap::new();
        for (name, c) in raw.checks {
            let at = format!("[checks.{name}]");
            if name.is_empty() || name.len() > 100 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) {
                return Err(format!("{FILE}: check name {name:?} must be 1-100 of [A-Za-z0-9._-]"));
            }
            let timeout = c.timeout.unwrap_or(DEFAULT_TIMEOUT_S);
            if !(1..=MAX_TIMEOUT_S).contains(&timeout) {
                return Err(format!("{FILE} {at}: timeout must be 1-{MAX_TIMEOUT_S} seconds"));
            }
            checks.insert(
                name,
                CheckSpec {
                    image: image(&at, c.image)?,
                    run: run(&at, c.run)?,
                    timeout: Duration::from_secs(timeout),
                    memory_mb: memory(&at, c.memory)?,
                    cpus: cpus(&at, c.cpus)?,
                    env: env(&at, c.env)?,
                    secrets: secrets(&at, c.secrets)?,
                    setup: c.setup.filter(|s| !s.trim().is_empty()),
                    fresh: c.fresh.unwrap_or(false),
                    preview: c.preview.unwrap_or(false),
                },
            );
        }
        let (preview, services) = match raw.preview {
            None => (None, Vec::new()),
            Some(mut p) => match p.services.take() {
                Some(_) if p.sets_a_service_key() => {
                    return Err(format!("{FILE}: [preview] is one service and [[preview.services]] several: write one or the other, each service's keys in its own [[preview.services]]"));
                }
                Some(_) if p.postgres.is_some() || p.redis.is_some() || p.auto.is_some() => {
                    return Err(format!("{FILE} [preview]: postgres, redis and auto are roll code's own previews' (one [preview]), not [[preview.services]]'"));
                }
                Some(list) => {
                    if list.is_empty() || list.len() > MAX_SERVICES {
                        return Err(format!("{FILE}: [[preview.services]] is 1 to {MAX_SERVICES} services"));
                    }
                    let mut out: Vec<PreviewSpec> = Vec::new();
                    for (i, s) in list.into_iter().enumerate() {
                        let at = match &s.name {
                            Some(n) => format!("[[preview.services]] {n:?}"),
                            None => format!("[[preview.services]] #{}", i + 1),
                        };
                        if s.services.is_some() || s.postgres.is_some() || s.redis.is_some() || s.auto.is_some() {
                            return Err(format!("{FILE} {at}: services, postgres, redis and auto aren't a service's keys"));
                        }
                        let Some(name) = s.name.clone() else { return Err(format!("{FILE} {at}: name is required (each service is named)")) };
                        if out.iter().any(|o| o.name.as_deref() == Some(name.as_str())) {
                            return Err(format!("{FILE} {at}: two services are named {name:?} (each name once)"));
                        }
                        if let Some(d) = &s.dir
                            && !dir_ok(d.trim_end_matches('/'))
                        {
                            return Err(format!("{FILE} {at}: dir is a folder inside the repo (apps/web): no leading /, no . or .., of A-Za-z0-9._-"));
                        }
                        out.push(preview_spec(&at, s)?);
                    }
                    (None, out)
                }
                None => {
                    if p.dir.is_some() {
                        return Err(format!("{FILE} [preview]: dir is a [[preview.services]] key ([preview] runs at the repo's root)"));
                    }
                    (Some(preview_spec("[preview]", p)?), Vec::new())
                }
            },
        };
        let queue = match raw.queue {
            None => QueueSettings::default(),
            Some(q) => code_control::settings::queue(q)?,
        };
        if let Some(names) = &queue.checks
            && let Some(missing) = names.iter().find(|n| !checks.contains_key(*n))
        {
            return Err(format!("{FILE} [queue]: checks names {missing:?}, which isn't a [checks.{missing}] table"));
        }
        let main = raw.main.map(code_control::settings::main).transpose()?.unwrap_or_default();
        raw.secrets.map(code_control::settings::secrets).transpose()?;
        let tables: toml::Table = toml::from_str(text).map_err(|e| format!("{FILE}: {}", e.to_string().trim()))?;
        let check_tables = tables.get("checks").and_then(|c| c.as_table()).cloned().unwrap_or_default();
        code_control::settings::ci(&check_tables, raw.ci)?;
        // roll apps' `[app.previews.screenshots]`, the rest of `[app]` left to roll apps.
        let app_screenshots = match raw.app.as_ref().and_then(|a| a.get("previews")).and_then(|p| p.get("screenshots")) {
            None => None,
            Some(v) => {
                let at = "[app.previews.screenshots]";
                let s: RawScreenshots = v.clone().try_into().map_err(|e| format!("{FILE} {at}: {e}"))?;
                screenshot_rules(at, &s.pages, &s.hide, &s.states)?;
                Some(Screenshots { pages: s.pages, hide: s.hide, states: s.states })
            }
        };
        Ok(RollToml { checks, preview, services, queue, main, app_screenshots })
    }
}

/// A service's keys (`[preview]`, or one of `[[preview.services]]`, `at`) checked.
fn preview_spec(at: &str, p: RawPreview) -> Result<PreviewSpec, String> {
    let worker = p.worker.unwrap_or(false);
    if worker {
        // A worker serves nothing: each key that only means something for what's served says so.
        let nothing_served = "a worker serves nothing (worker = true: no port, no health, no host or URL)";
        let set = [
            ("port", p.port.is_some(), "nothing listens for the preview's visitors"),
            ("health", p.health.is_some(), "there's no path to ask: it counts as up while its command runs"),
            ("host", p.host.is_some(), "it gets no host and no URL"),
            ("skew_protection", p.skew_protection.is_some(), "no page is loaded from it"),
            ("pages", !p.pages.is_empty(), "it has no pages to screenshot"),
            ("hide", !p.hide.is_empty(), "it has no pages to screenshot"),
            ("states", !p.states.is_empty(), "it has no pages to screenshot"),
        ];
        if let Some((key, _, why)) = set.iter().find(|(_, is_set, _)| *is_set) {
            return Err(format!("{FILE} {at}: {key} isn't a worker's key: {nothing_served}, so {why}. Drop {key}, or drop worker = true for a web service"));
        }
    } else if p.host.is_some() {
        return Err(format!("{FILE} {at}: host isn't a key: roll names a service's host (<name>-<preview>.<domain>)"));
    }
    // A worker listens nowhere: its port is none, where every other service needs one.
    let port_or_none = if worker { Some(0) } else { p.port };
    // The repo's own Dockerfile instead of an image to run `build` and `run` in: one or the other.
    let (img, cmd, port) = match (&p.dockerfile, p.image, p.run, port_or_none) {
        (Some(_), Some(_), ..) => {
            return Err(format!("{FILE} {at}: dockerfile and image are one or the other (dockerfile builds the service's image from the repo's own Dockerfile; image names one to run build and run in)"));
        }
        (Some(_), None, ..) if p.build.is_some() || p.build_keeps.is_some() || p.build_env.is_some() => {
            return Err(format!("{FILE} {at}: build, build_keeps and build_env go with image (a Dockerfile's own steps are its build)"));
        }
        (Some(_), None, _, None) => return Err(format!("{FILE} {at}: port is required (the port the Dockerfile's app listens on)")),
        (Some(d), None, cmd, Some(port)) => {
            if !dir_ok(d) {
                return Err(format!("{FILE} {at}: dockerfile is a file inside the service's folder (Dockerfile, docker/web.Dockerfile): no leading /, no . or .., of A-Za-z0-9._-"));
            }
            // No `run`: the image's own command.
            (String::new(), cmd.map(|c| run(at, c)).transpose()?.unwrap_or_default(), port)
        }
        (None, Some(img), Some(cmd), Some(port)) => (image(at, img)?, run(at, cmd)?, port),
        (None, ..) if worker => return Err(format!("{FILE} {at}: image and run are required (or dockerfile, for the repo's own Dockerfile)")),
        (None, ..) => return Err(format!("{FILE} {at}: image, run and port are required (or dockerfile and port, for the repo's own Dockerfile)")),
    };
    if port == 0 && !worker {
        return Err(format!("{FILE} {at}: port must be 1-65535"));
    }
    if let Some(id) = &p.postgres
        && !valid_id(id, "prj_")
    {
        return Err(format!("{FILE} {at}: postgres must be a roll Postgres project id (prj_…)"));
    }
    if let Some(id) = &p.redis
        && !valid_id(id, "rdb_")
    {
        return Err(format!("{FILE} {at}: redis must be a roll Redis database id (rdb_…)"));
    }
    if p.name.as_deref().is_some_and(|n| !service_name_ok(n)) {
        return Err(format!("{FILE} {at}: name is 1-20 characters of a-z, 0-9 and -"));
    }
    screenshot_rules(at, &p.pages, &p.hide, &p.states)?;
    if p.watch.len() > MAX_WATCH || !p.watch.iter().all(|w| watch_pattern_ok(w)) {
        return Err(format!("{FILE} {at}: watch is at most {MAX_WATCH} path patterns (gitignore-style, no !negation)"));
    }
    Ok(PreviewSpec {
        name: p.name,
        dir: p.dir.map(|d| d.trim_end_matches('/').to_string()),
        image: img,
        dockerfile: p.dockerfile,
        build_in_tree: match (p.build_keeps.as_deref(), p.build.is_some()) {
            (None, _) => false,
            (Some("tree"), true) => true,
            (Some("tree"), false) => return Err(format!("{FILE} {at}: build_keeps says what build leaves, and there's no build")),
            (Some(other), _) => return Err(format!("{FILE} {at}: build_keeps is \"tree\" (the build writes only inside the repo's tree), not {other:?}")),
        },
        build_for_project: match (p.build_env.as_deref(), p.build.is_some()) {
            (None, _) => false,
            (Some("project"), true) => true,
            (Some("project"), false) => return Err(format!("{FILE} {at}: build_env says what build reads, and there's no build")),
            (Some(other), _) => return Err(format!("{FILE} {at}: build_env is \"project\" (the build reads only the project's variables), not {other:?}")),
        },
        build: p.build.map(|b| command(at, "build", b)).transpose()?,
        run: cmd,
        port,
        worker,
        health: match p.health {
            Some(h) if h.starts_with('/') && h.len() <= 200 && !h.contains(|c: char| c.is_control() || c.is_whitespace()) => Some(h),
            Some(_) => return Err(format!("{FILE} {at}: health is a path starting with / (at most 200 characters, no spaces)")),
            None => None,
        },
        skew_protection: p.skew_protection.unwrap_or(false),
        postgres: p.postgres,
        redis: p.redis,
        auto: p.auto.unwrap_or(true),
        memory_mb: memory(at, p.memory)?,
        cpus: cpus(at, p.cpus)?,
        env: env(at, p.env)?,
        states: p.states,
        pages: p.pages,
        hide: p.hide,
        watch: p.watch,
    })
}

/// A service's name: a label of its preview's hosts (`<service>-<slug>`) and its
/// `ROLL_PREVIEW_URL_<NAME>`, 1-20 of a-z, 0-9 and `-`, not starting or ending with `-`.
pub fn service_name_ok(n: &str) -> bool {
    (1..=20).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !n.starts_with('-') && !n.ends_with('-')
}

fn valid_id(id: &str, prefix: &str) -> bool {
    id.len() <= 64 && id.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// Whether `image` names one of roll's own images on a node rather than a tenant's: a bare name
/// (no registry, no namespace: the shape of a Docker Hub official image) starting with `roll-`,
/// which is how roll names what it builds and keeps there (`roll-previews-build-…`, another
/// preview's kept build; `roll-apps-…`). No registry serves such a name.
pub fn rolls_own_image(image: &str) -> bool {
    let name = image.trim().to_ascii_lowercase();
    let name = ["docker.io/", "index.docker.io/", "registry-1.docker.io/"].iter().find_map(|r| name.strip_prefix(r)).unwrap_or(&name);
    let name = name.strip_prefix("library/").unwrap_or(name);
    !name.contains('/') && name.starts_with("roll-")
}

fn image(at: &str, image: String) -> Result<String, String> {
    let image = image.trim().to_string();
    if rolls_own_image(&image) {
        return Err(format!("{FILE} {at}: image {image:?} is one of roll's own names on a node (roll-…), never an image to run"));
    }
    // An image reference: registry/name:tag@digest. No whitespace, and never an option.
    if image.is_empty()
        || image.len() > 255
        || image.starts_with('-')
        || !image.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
    {
        return Err(format!("{FILE} {at}: image {image:?} isn't a valid image reference"));
    }
    Ok(image)
}

fn run(at: &str, run: String) -> Result<String, String> {
    command(at, "run", run)
}

fn command(at: &str, key: &str, cmd: String) -> Result<String, String> {
    if cmd.trim().is_empty() {
        return Err(format!("{FILE} {at}: {key} must be a shell command"));
    }
    if cmd.len() > 8192 {
        return Err(format!("{FILE} {at}: {key} is longer than 8 KiB"));
    }
    Ok(cmd)
}

fn memory(at: &str, mb: Option<u32>) -> Result<u32, String> {
    let mb = mb.unwrap_or(DEFAULT_MEMORY_MB);
    if !(64..=MAX_MEMORY_MB).contains(&mb) {
        return Err(format!("{FILE} {at}: memory must be 64-{MAX_MEMORY_MB} (MiB)"));
    }
    Ok(mb)
}

fn cpus(at: &str, cpus: Option<f64>) -> Result<f64, String> {
    let cpus = cpus.unwrap_or(1.0);
    if !(0.1..=16.0).contains(&cpus) {
        return Err(format!("{FILE} {at}: cpus must be 0.1-16"));
    }
    Ok(cpus)
}

/// `env` or `env:/folder`: an environment's slug and a folder path.
fn secrets(at: &str, s: Option<String>) -> Result<Option<String>, String> {
    let Some(s) = s else { return Ok(None) };
    let (env, path) = s.split_once(':').unwrap_or((&s, "/"));
    let slug = (1..=32).contains(&env.len()) && env.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    let folder = path.starts_with('/') && path.len() <= 600 && path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_-".contains(&b));
    if !slug || !folder {
        return Err(format!("{FILE} {at}: secrets is an environment (development) or an environment and folder (staging:/api)"));
    }
    Ok(Some(s))
}

fn env(at: &str, env: BTreeMap<String, String>) -> Result<BTreeMap<String, String>, String> {
    for (k, v) in &env {
        let mut bytes = k.bytes();
        let valid = bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid || k.len() > 128 {
            return Err(format!("{FILE} {at}: env name {k:?} must match [A-Za-z_][A-Za-z0-9_]*"));
        }
        if k.starts_with("ROLL_") {
            return Err(format!("{FILE} {at}: env name {k} is reserved (ROLL_*)"));
        }
        if v.contains('\0') || v.len() > 8192 {
            return Err(format!("{FILE} {at}: env {k} has an invalid value"));
        }
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_example() {
        let t = RollToml::parse(
            r##"
            [checks.test]
            image = "rust:1"
            run = "cargo test"

            [checks.lint]
            image = "ghcr.io/acme/lint@sha256:abc"
            run = "lint ."
            timeout = 120
            memory = 512
            cpus = 0.5
            env = { RUST_LOG = "debug" }

            [preview]
            image = "node:22"
            build = "pnpm i && pnpm build"
            run = "pnpm start --port $PORT"
            port = 3000
            postgres = "prj_abc123"
            redis = "rdb_def456"

            pages = ["/pricing"]
            hide = [".clock"]
            watch = ["web/**", "package.json"]

            [[preview.states]]
            name = "cart"
            page = "/"
            steps = [{ click = "#open-cart" }, { type = ["#coupon", "SAVE10"] }, { choose = ["#size", 2] }, { press = "Enter" }, { wait = 300 }]
            "##,
        )
        .unwrap();
        assert_eq!(t.checks.len(), 2);
        let test = &t.checks["test"];
        assert_eq!((test.timeout, test.memory_mb, test.cpus), (Duration::from_secs(600), 1024, 1.0));
        let lint = &t.checks["lint"];
        assert_eq!((lint.timeout.as_secs(), lint.memory_mb, lint.env["RUST_LOG"].as_str()), (120, 512, "debug"));
        let p = t.preview.unwrap();
        assert_eq!((p.port, p.postgres.as_deref(), p.redis.as_deref(), p.auto), (3000, Some("prj_abc123"), Some("rdb_def456"), true));
        assert_eq!((p.pages.as_slice(), p.hide.as_slice(), p.states.len()), (&["/pricing".to_string()][..], &[".clock".to_string()][..], 1));
        assert_eq!(p.states[0].steps, [Step::Click("#open-cart".into()), Step::Type("#coupon".into(), "SAVE10".into()), Step::Choose("#size".into(), 2), Step::Press("Enter".into()), Step::Wait(300)]);
        assert!(!super::step_ok(&Step::Choose("#size".into(), 0)) && !super::step_ok(&Step::Choose("#size".into(), 501)), "options count from 1, 500 at most");
        assert_eq!(p.watch, ["web/**", "package.json"]);
        assert_eq!(p.build_then_run(), "{ pnpm i && pnpm build\n} && { pnpm start --port $PORT\n}", "a start that keeps no image builds first");
        // `build_keeps = "tree"` is the repo's word that its build stays in its tree: only that
        // value, and only beside a build.
        assert!(!p.build_in_tree);
        let keeps = |keys: &str| RollToml::parse(&format!("[preview]\nimage = \"node:22\"\nrun = \"npm start\"\nport = 3000\n{keys}")).map(|t| t.preview.unwrap().build_in_tree);
        assert_eq!(keeps("build = \"npm ci\"\nbuild_keeps = \"tree\"\n"), Ok(true));
        assert!(keeps("build = \"npm ci\"\nbuild_keeps = \"image\"\n").unwrap_err().contains("build_keeps is \"tree\""));
        assert!(keeps("build_keeps = \"tree\"\n").unwrap_err().contains("there's no build"));
        // `build_env = "project"` is its word that the build reads only the project's variables:
        // the same rules.
        assert!(!p.build_for_project);
        let reads = |keys: &str| RollToml::parse(&format!("[preview]\nimage = \"node:22\"\nrun = \"npm start\"\nport = 3000\n{keys}")).map(|t| t.preview.unwrap().build_for_project);
        assert_eq!(reads("build = \"npm ci\"\nbuild_env = \"project\"\n"), Ok(true));
        assert!(reads("build = \"npm ci\"\nbuild_env = \"preview\"\n").unwrap_err().contains("build_env is \"project\""));
        assert!(reads("build_env = \"project\"\n").unwrap_err().contains("there's no build"));
        assert!(super::watch_pattern_ok("web/**") && !super::watch_pattern_ok("!web/**") && !super::watch_pattern_ok(""));
    }

    /// `[preview]` is one service and `[[preview.services]]` several: both at once, a name used
    /// twice, a service with no name or more than the cap are config errors that say so; a list
    /// within those rules reads as its services, each `dir` kept.
    #[test]
    fn preview_and_preview_services_together_is_a_config_error() {
        let service = |name: &str| format!("[[preview.services]]\nname = \"{name}\"\ndir = \"apps/{name}/\"\nimage = \"node:22\"\nrun = \"node app.js\"\nport = 3000\n");
        let both = format!("[preview]\nimage = \"node:22\"\nrun = \"node app.js\"\nport = 3000\n\n{}", service("api"));
        assert!(RollToml::parse(&both).unwrap_err().contains("[preview] is one service and [[preview.services]] several"));
        let twice = format!("{}{}", service("web"), service("web"));
        assert!(RollToml::parse(&twice).unwrap_err().contains("two services are named \"web\""));
        let unnamed = "[[preview.services]]\nimage = \"node:22\"\nrun = \"node app.js\"\nport = 3000\n";
        assert!(RollToml::parse(unnamed).unwrap_err().contains("#1: name is required"));
        let many: String = (0..=MAX_SERVICES).map(|i| service(&format!("s{i}"))).collect();
        assert!(RollToml::parse(&many).unwrap_err().contains("1 to 8 services"));
        let t = RollToml::parse(&format!("{}{}", service("web"), service("api"))).unwrap();
        let read: Vec<(Option<&str>, Option<&str>)> = t.preview_services().iter().map(|p| (p.name.as_deref(), p.dir.as_deref())).collect();
        assert_eq!(read, [(Some("web"), Some("apps/web")), (Some("api"), Some("apps/api"))]);
    }

    /// `dockerfile` is the repo's own Dockerfile instead of `image` and `build`: with either it's a
    /// config error that says which, as a path out of the service's folder and a missing `port`
    /// are; alone it reads as a service with no image, whose `run` is optional. In the tree the
    /// file is a real one: a link on the way (out of the tree or not) is refused, naming it.
    #[test]
    fn dockerfile_with_image_or_build_is_a_config_error() {
        let with = |keys: &str| RollToml::parse(&format!("[preview]\ndockerfile = \"Dockerfile\"\n{keys}")).map(|t| t.preview.unwrap());
        assert!(with("image = \"node:22\"\nport = 3000\n").unwrap_err().contains("dockerfile and image are one or the other"));
        assert!(with("build = \"npm ci\"\nport = 3000\n").unwrap_err().contains("build, build_keeps and build_env go with image"));
        // Another preview's kept build on the node is never an `image` either.
        let kept = RollToml::parse("[preview]\nimage = \"roll-previews-build-pv1-web:cs1\"\nrun = \"x\"\nport = 3000\n").unwrap_err();
        assert!(kept.contains("one of roll's own names"), "{kept}");
        assert!(rolls_own_image("docker.io/library/roll-apps-web:d1") && !rolls_own_image("ghcr.io/acme/roll-web:1") && !rolls_own_image("node:22"));
        assert!(with("run = \"node app.js\"\n").unwrap_err().contains("port is required"));
        for out in ["../Dockerfile", "/etc/passwd", "a//b", "./Dockerfile"] {
            let e = RollToml::parse(&format!("[preview]\ndockerfile = \"{out}\"\nport = 3000\n")).unwrap_err();
            assert!(e.contains("dockerfile is a file inside the service's folder"), "{out}: {e}");
        }
        let p = with("port = 3000\n").unwrap();
        assert_eq!((p.dockerfile.as_deref(), p.image.as_str(), p.run.as_str(), p.build.as_deref()), (Some("Dockerfile"), "", "", None), "the image's own command");
        assert_eq!(with("port = 3000\nrun = \"node app.js\"\n").unwrap().run, "node app.js");
        assert!(RollToml::parse("[preview]\nport = 3000\n").unwrap_err().contains("image, run and port are required"), "neither is still an error");

        let tree = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tree.path().join("apps/web/docker")).unwrap();
        std::fs::write(tree.path().join("apps/web/docker/web.Dockerfile"), "FROM busybox:1.37\n").unwrap();
        let (at, text) = dockerfile_in(tree.path(), Some("apps/web"), "docker/web.Dockerfile").unwrap();
        assert_eq!((at, text.as_str()), (tree.path().join("apps/web/docker/web.Dockerfile"), "FROM busybox:1.37\n"));
        assert!(dockerfile_in(tree.path(), Some("apps/web"), "Dockerfile").unwrap_err().contains("apps/web/Dockerfile isn't in the tree"));
        assert!(dockerfile_in(tree.path(), Some("apps/web"), "docker").unwrap_err().contains("apps/web/docker isn't a file"));
        std::os::unix::fs::symlink("/etc/hostname", tree.path().join("apps/web/Dockerfile")).unwrap();
        std::os::unix::fs::symlink("docker", tree.path().join("apps/web/linked")).unwrap();
        assert!(dockerfile_in(tree.path(), Some("apps/web"), "Dockerfile").unwrap_err().contains("apps/web/Dockerfile is a link"));
        assert!(dockerfile_in(tree.path(), Some("apps/web"), "linked/web.Dockerfile").unwrap_err().contains("apps/web/linked is a link"));
    }

    /// `worker = true` is a background process that serves nothing: `port`, `health`, `host` and
    /// the keys of a served page beside it are each a config error that says why, and a worker
    /// still needs something to run. Within the rules it reads as a service with no port, beside
    /// the web services or alone in its repo (the project's other repos may hold the web one).
    #[test]
    fn a_worker_with_a_port_a_health_path_or_a_host_is_a_config_error() {
        let worker = |keys: &str| RollToml::parse(&format!("[[preview.services]]\nname = \"jobs\"\nworker = true\nimage = \"node:22\"\nrun = \"node jobs.js\"\n{keys}")).map(|t| t.services[0].clone());
        for (keys, key, why) in [
            ("port = 3000\n", "port", "nothing listens for the preview's visitors"),
            ("health = \"/healthz\"\n", "health", "it counts as up while its command runs"),
            ("host = \"jobs.example.com\"\n", "host", "it gets no host and no URL"),
            ("skew_protection = true\n", "skew_protection", "no page is loaded from it"),
            ("pages = [\"/pricing\"]\n", "pages", "it has no pages to screenshot"),
        ] {
            let e = worker(keys).unwrap_err();
            assert!(e.contains(&format!("[[preview.services]] \"jobs\": {key} isn't a worker's key: a worker serves nothing")) && e.contains(why) && e.contains(&format!("Drop {key}, or drop worker = true")), "{key}: {e}");
        }
        let jobs = worker("build = \"npm ci\"\nbuild_keeps = \"tree\"\nmemory = 256\n").unwrap();
        assert_eq!((jobs.worker, jobs.port, jobs.health.as_deref(), jobs.run.as_str(), jobs.build.as_deref(), jobs.build_in_tree, jobs.memory_mb), (true, 0, None, "node jobs.js", Some("npm ci"), true, 256), "builds as any service does");
        // Its own Dockerfile needs no port either; with neither an image nor a Dockerfile there's
        // nothing to run.
        let own = RollToml::parse("[preview]\nworker = true\ndockerfile = \"Dockerfile\"\n").unwrap().preview.unwrap();
        assert_eq!((own.worker, own.port, own.dockerfile.as_deref()), (true, 0, Some("Dockerfile")));
        assert!(RollToml::parse("[preview]\nworker = true\nimage = \"node:22\"\n").unwrap_err().contains("image and run are required (or dockerfile"));
        // A web service is unchanged: it still needs its port, and `host` is never a key.
        assert!(RollToml::parse("[preview]\nworker = false\nimage = \"node:22\"\nrun = \"x\"\n").unwrap_err().contains("image, run and port are required"));
        assert!(RollToml::parse("[preview]\nimage = \"node:22\"\nrun = \"x\"\nport = 3000\nhost = \"a.example\"\n").unwrap_err().contains("host isn't a key: roll names a service's host"));
        let both = RollToml::parse("[[preview.services]]\nname = \"web\"\nimage = \"node:22\"\nrun = \"x\"\nport = 3000\n\n[[preview.services]]\nname = \"jobs\"\nworker = true\nimage = \"node:22\"\nrun = \"y\"\n").unwrap();
        assert_eq!(both.preview_services().iter().map(|p| (p.name.as_deref().unwrap(), p.worker, p.port)).collect::<Vec<_>>(), [("web", false, 3000), ("jobs", true, 0)]);
    }

    #[test]
    fn refuses_huge_files() {
        let big = format!("# {}", "x".repeat(MAX_BYTES));
        assert!(RollToml::parse(&big).unwrap_err().contains("larger"));
    }
}
