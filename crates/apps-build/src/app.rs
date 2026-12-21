//! `roll.toml` `[app]`: a service's build and deploy settings kept in its tree (config as code,
//! like `railway.json`). Read from the service's root directory at each build; what it sets wins
//! over the service's settings, and every value it sets is named in the build log. The file's
//! other sections are roll code's (checks, previews, the queue) and `roll up --all`'s
//! (`[apps.<name>]`, [`crate::project`]).
//!
//! ```toml
//! [app]
//! builder = "dockerfile"          # or "auto", "functions", "buildpacks"
//! dockerfile = "docker/Dockerfile"
//! # builder_image = "heroku/builder:24"   # builder = "buildpacks": another builder
//! # run_image = "heroku/heroku:24"        # and the image its apps run on
//! install = "pnpm install --frozen-lockfile"
//! build = "pnpm build"
//! start = "node dist/server.js"
//! pre_deploy = "pnpm prisma migrate deploy"
//! health_path = "/healthz"
//! watch = ["apps/web/**", "packages/ui/**"]
//!
//! [app.run]                       # any run setting but the volume
//! min_instances = 0
//! concurrency = 50
//!
//! [app.environments.production]   # on top of the above, in that environment only
//! start = "node dist/server.js --cluster"
//!
//! [app.environments.production.run]
//! min_instances = 1
//! memory_mb = 1024
//!
//! [app.previews.run]              # preview environments (ephemeral, `pv-<id>`)
//! memory_mb = 256
//! ```
//!
//! Here the file is parsed and its shape checked (unknown keys, blocks inside blocks, a volume);
//! [`AppConfig::check_all`] also names run settings that don't exist in any block, so
//! `roll apps plan DIR` and `roll up` say what's wrong before anything is pushed. A build checks
//! only the blocks it applies (apps-control, with the values, as the API does): a typo in
//! staging's block never stops production's deploys. `docs/apps/roll.schema.json` is the same
//! shape for editors.

use crate::{Builder, Overrides};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The largest `roll.toml` read; a real one is a few hundred bytes.
pub const MAX_BYTES: u64 = 64 << 10;

/// What `[app.run]` takes: a service's run settings (apps-control's `Run`, whose tests keep the
/// two equal), but `volume` and `push` (a stream another product guards: set through the API,
/// whose gate asks for access to it, never by a file in the tree being deployed).
pub const RUN_KEYS: [&str; 55] = [
    "type", "port", "start", "pre_deploy", "teardown", "preview_seed", "release_after", "release_wait_s", "schedule", "timezone", "timeout_s", "retries", "min_instances", "max_instances", "concurrency", "cpu", "memory_mb", "health_path",
    "health_timeout_s", "suspend_after_s", "sleep_after_s", "alerts", "rollout", "h2c", "scale", "public", "drain_s", "cpu_target", "busy_cpu", "memory_target", "restart", "restart_tries", "restart_every_h", "affinity", "tcp",
    "rollback_on_crash", "schedules", "health_every_s", "health_failures", "health_command", "rebuild_on_base", "sidecars", "block_on", "slo", "metrics", "schedule_scale", "log_metrics", "skew_protection", "queue_s", "latency_target_ms", "oidc_audiences", "health_grpc", "udp", "profiling", "region",
];

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    pub builder: Option<Builder>,
    pub dockerfile: Option<String>,
    /// `builder = "buildpacks"`'s builder image, and the image the app runs on.
    pub builder_image: Option<String>,
    pub run_image: Option<String>,
    pub install: Option<String>,
    pub build: Option<String>,
    pub start: Option<String>,
    pub pre_deploy: Option<String>,
    pub health_path: Option<String>,
    /// Path patterns a push must touch to deploy.
    pub watch: Option<Vec<String>>,
    /// A single-page app.
    pub spa: Option<bool>,
    /// A static build's output directory.
    pub output: Option<String>,
    /// System packages the generated Dockerfile installs (`["ffmpeg"]`).
    pub packages: Option<Vec<String>>,
    /// Run settings ([`RUN_KEYS`], as the API's `run`).
    pub run: Option<toml::Table>,
    /// Edge settings the deployment carries (fly.toml's, vercel.json's, render.yaml's), only ever
    /// tightening what the environment's own settings let through: headers added after the
    /// environment's (never over one it sets), firewall rules judged beside the environment's
    /// (`deny`, `limit` and `challenge` only; the stricter answer wins), and a rate limit (the
    /// lower one wins). Shapes as the API's environment settings; apps-control checks them.
    pub headers: Option<Vec<toml::Table>>,
    pub firewall: Option<Vec<toml::Table>>,
    pub rate_limit: Option<toml::Table>,
    /// Per environment, the same keys again (no `environments` in them), applied last.
    pub environments: Option<std::collections::BTreeMap<String, AppConfig>>,
    /// Preview environments (ephemeral ones), the same keys again, before a named block.
    pub previews: Option<Box<AppConfig>>,
    /// Only in `[app.previews]`: what roll previews' screenshots do (`pages`, `hide`,
    /// `[[states]]`), as its `[preview]` takes them. Opaque here (roll previews checks it with
    /// code-preview's rules); builds and deploys never read it. [`screenshots`].
    pub screenshots: Option<toml::Table>,
}

/// The environment a build or a deployment is for.
#[derive(Clone, Copy, Debug)]
pub struct EnvScope<'a> {
    pub name: &'a str,
    /// A preview's (`[app.previews]`, and scaled to zero by default).
    pub ephemeral: bool,
}

#[derive(Deserialize)]
struct File {
    app: Option<AppConfig>,
    // Every other section is roll code's or `roll up --all`'s.
    #[serde(flatten)]
    _rest: toml::Table,
}

/// Why a `roll.toml` wasn't read: the file's fault, or the machine's (it couldn't be read).
#[derive(Debug)]
pub enum ReadError {
    Invalid(String),
    Io(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Invalid(m) | ReadError::Io(m) => f.write_str(m),
        }
    }
}

/// `[app]` of `<root>/roll.toml`, if there's one. The file must be a regular file (a pushed tree
/// can hold symlinks), and a malformed `[app]` is an error, not a silent default.
pub fn read(root: &Path) -> Result<Option<AppConfig>, ReadError> {
    let path = root.join("roll.toml");
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ReadError::Io(format!("roll.toml: {e}"))),
    };
    if !meta.is_file() {
        return Err(ReadError::Invalid("roll.toml isn't a regular file".into()));
    }
    if meta.len() > MAX_BYTES {
        return Err(ReadError::Invalid(format!("roll.toml is larger than {} KiB", MAX_BYTES >> 10)));
    }
    let text = std::fs::read(&path).map_err(|e| ReadError::Io(format!("roll.toml: {e}")))?;
    let text = String::from_utf8(text).map_err(|_| ReadError::Invalid("roll.toml isn't UTF-8".into()))?;
    parse(&text).map_err(ReadError::Invalid)
}

/// How an error names `[app.previews]`.
const PREVIEWS: &str = "[app.previews]";

pub fn parse(text: &str) -> Result<Option<AppConfig>, String> {
    // The repo's text: where and what rule, never a value it holds (crate::project's rule).
    let f: File = toml::from_str(text).map_err(|e| format!("roll.toml: a setting roll doesn't know, or one of the wrong type{}", crate::project::line_of(text, e.span().map(|s| s.start))))?;
    let Some(app) = &f.app else { return Ok(None) };
    let mut all = vec![("[app]".to_string(), app)];
    for (name, e) in app.blocks() {
        if e.environments.is_some() || e.previews.is_some() {
            return Err(format!("roll.toml: {name} holds settings, not more blocks"));
        }
        all.push((name, e));
    }
    for (name, e) in &all {
        if let Some(p) = &e.packages {
            crate::packages::check(p).map_err(|why| format!("roll.toml {name}: {why}"))?;
        }
        // A file in the tree only tightens: an `allow` rule could let past a rule of the
        // environment's that a later one of its own would stop.
        if e.firewall.iter().flatten().any(|r| r.get("action").and_then(|a| a.as_str()) == Some("allow")) {
            return Err(format!("roll.toml {name}: firewall rules here only tighten (deny, limit or challenge); an allow rule is the environment's setting"));
        }
        if e.screenshots.is_some() && name != PREVIEWS {
            return Err(format!("roll.toml: screenshots go in [app.previews.screenshots], not {name}"));
        }
    }
    for (_, e) in all {
        if e.run.as_ref().is_some_and(|r| r.contains_key("volume")) {
            return Err("roll.toml: a volume is the service's setting, not the tree's (`roll apps set --volume`)".into());
        }
        // A file in the tree being deployed never subscribes to a stream: who sets push needs
        // access to the stream, and only the API's gate asks.
        if e.run.as_ref().is_some_and(|r| r.contains_key("push")) {
            return Err("roll.toml: push is the service's setting, not the tree's (setting it needs access to the stream)".into());
        }
        // Nor reads one's lag or a queue's depth: `scale` on a stream or queue needs read on it,
        // asked only through the API. (A gauge of the app's own, `metric`, is the tree's to say.)
        if let Some(k) = e.run.as_ref().and_then(|r| r.get("scale")).and_then(|s| s.as_table()).and_then(|s| ["stream", "group", "vhost", "queue"].into_iter().find(|k| s.contains_key(*k))) {
            return Err(format!("roll.toml: scale.{k} is the service's setting, not the tree's: set it through the API (`roll apps set`, Settings), which checks read on the stream or queue"));
        }
        // Nor reads a Redis for its scale: who names one needs read on it, and only the API's
        // gate asks.
        if e.run.as_ref().and_then(|r| r.get("scale")).and_then(|s| s.as_table()).is_some_and(|s| s.contains_key("redis")) {
            return Err("roll.toml: a scale that follows a Redis is the service's setting, not the tree's (setting it needs read on the Redis: roll apps set --scale-redis)".into());
        }
    }
    Ok(f.app)
}

/// `[app.previews.screenshots]` of `<root>/roll.toml` (roll previews, at the preview's own
/// revision), read with [`read`]'s rules.
pub fn screenshots(root: &Path) -> Result<Option<toml::Table>, ReadError> {
    Ok(read(root)?.and_then(|a| a.previews).and_then(|p| p.screenshots))
}

impl AppConfig {
    /// Every block's run settings exist (before a push: a deploy checks only what it applies).
    pub fn check_all(&self) -> Result<(), String> {
        for (name, e) in std::iter::once(("[app]".to_string(), self)).chain(self.blocks()) {
            if let Some(i) = e.run.iter().flat_map(|r| r.keys()).position(|k| !RUN_KEYS.contains(&k.as_str())) {
                return Err(format!("roll.toml {name}: run's {} isn't a run setting roll knows", crate::project::nth("setting", i)));
            }
        }
        Ok(())
    }

    /// Its environments' and previews' blocks, each with how an error names it: never by the
    /// name the file gave it (the repo's text), by its place.
    fn blocks(&self) -> impl Iterator<Item = (String, &AppConfig)> {
        let envs = self.environments.iter().flatten().enumerate().map(|(i, (_, e))| (format!("[app.environments] {}", crate::project::nth("environment", i)), e));
        envs.chain(self.previews.iter().map(|p| (PREVIEWS.to_string(), &**p)))
    }

    /// The blocks that apply in `env`, in the order they're applied, each with what its lines
    /// end with: the file's, a preview's `[app.previews]`, then the environment's own.
    pub fn layers(&self, env: Option<EnvScope<'_>>) -> Vec<(&AppConfig, String)> {
        let mut v = vec![(self, String::new())];
        if let Some(p) = self.previews.as_deref().filter(|_| env.is_some_and(|e| e.ephemeral)) {
            v.push((p, " (previews)".into()));
        }
        if let Some((name, c)) = env.and_then(|e| self.environments.as_ref()?.get(e.name).map(|c| (e.name, c))) {
            v.push((c, format!(" ({name})")));
        }
        v
    }

    /// A line for each value this block sets (`roll.toml sets build: pnpm build`), `scope` after it.
    pub fn lines(&self, scope: &str) -> Vec<String> {
        let mut said = Vec::new();
        let mut set = |what: &str, value: &str| said.push(format!("roll.toml sets {what}: {value}{scope}"));
        if let Some(b) = self.builder {
            set("builder", b.name());
        }
        for (what, v) in [("dockerfile", &self.dockerfile), ("builder_image", &self.builder_image), ("run_image", &self.run_image), ("install", &self.install), ("build", &self.build), ("start", &self.start), ("pre_deploy", &self.pre_deploy), ("health_path", &self.health_path)] {
            if let Some(v) = v {
                set(what, v);
            }
        }
        if let Some(w) = &self.watch {
            set("watch", &w.join(", "));
        }
        if let Some(v) = self.spa {
            set("spa", &v.to_string());
        }
        if let Some(p) = &self.packages {
            set("packages", &p.join(", "));
        }
        for (k, v) in self.run.iter().flatten() {
            set(&format!("run.{k}"), &v.to_string());
        }
        for (what, n) in [("headers", self.headers.as_ref().map(Vec::len)), ("firewall", self.firewall.as_ref().map(Vec::len))] {
            if let Some(n) = n {
                set(what, &format!("{n} rule(s), on top of the environment's"));
            }
        }
        if let Some(r) = &self.rate_limit {
            set("rate_limit", &format!("{} a minute, or the environment's if lower", r.get("per_minute").map(|v| v.to_string()).unwrap_or_default()));
        }
        said
    }

    /// The paths a push must touch to deploy to `env`: its block's `watch`, else the file's.
    pub fn watch_for(&self, env: &str) -> Option<Vec<String>> {
        self.environments.as_ref().and_then(|m| m.get(env)).and_then(|c| c.watch.clone()).or_else(|| self.watch.clone())
    }

    /// What a build of this tree in `env` detects with: `base` with the file's build settings on
    /// top, and the lines saying what it set (run settings too: a deploy applies them).
    pub fn overrides(&self, base: &Overrides, env: Option<EnvScope<'_>>) -> (Overrides, Vec<String>) {
        let (mut o, mut said) = (base.clone(), Vec::new());
        for (c, scope) in self.layers(env) {
            if let Some(b) = c.builder {
                o.builder = b;
            }
            for (from, to) in [(&c.dockerfile, &mut o.dockerfile), (&c.builder_image, &mut o.builder_image), (&c.run_image, &mut o.run_image), (&c.install, &mut o.install), (&c.build, &mut o.build), (&c.start, &mut o.start)] {
                if from.is_some() {
                    to.clone_from(from);
                }
            }
            if c.spa.is_some() {
                o.spa = c.spa;
            }
            if let Some(p) = &c.packages {
                o.packages.clone_from(p);
            }
            said.extend(c.lines(&scope));
        }
        (o, said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn its_shape_is_checked_and_its_build_settings_planned_with() {
        assert!(parse("[app]\nbuidl = \"x\"\n").is_err(), "a typo isn't ignored");
        let typo = parse("[app.environments.staging.run]\nmin_instaces = 1\n").unwrap().unwrap();
        let e = typo.check_all().unwrap_err();
        assert!(e.contains("[app.environments] environment 1 (in name order): run's setting 1") && !e.contains("min_instaces"), "nor in run, before a push, named by its place: {e}");
        assert!(parse("[app.run]\nvolume = { mount = \"/data\", size_gb = 9 }\n").is_err(), "a push can't move a volume");
        let push = "[app.environments.production.run]\npush = [{ stream = \"st_aaaaaaaaaaaa\", topic = \"t\", group = \"g\", path = \"/e\" }]\n";
        assert!(parse(push).unwrap_err().to_string().contains("push is the service's setting"), "nor subscribe to a stream");
        let scale = "[app.run]\nscale = { vhost = \"vh_a\", queue = \"jobs\", per_instance = 10 }\n";
        assert!(parse(scale).unwrap_err().contains("scale.vhost is the service's setting"), "nor read a queue");
        assert!(parse("[app.run]\nscale = { metric = \"jobs_waiting\", per_instance = 10 }\n").is_ok(), "its own gauge is the tree's");
        let redis = "[app.run]\nscale = { redis = \"rd_jobs\", sidekiq = \"default\" }\n";
        assert!(parse(redis).unwrap_err().to_string().contains("--scale-redis"), "nor follow a Redis");
        assert!(parse("[app.environments.production.environments.x]\nstart = \"a\"\n").is_err());
        assert_eq!(parse("[checks.test]\nrun = \"npm test\"\n[apps.web]\nroot = \"web\"\n").unwrap(), None, "roll code's and roll up --all's sections are theirs");
        let app = parse("[app]\nbuild = \"pnpm build\"\n[app.run]\nconcurrency = 20\n[app.environments.production]\nstart = \"node a.js\"\n").unwrap().unwrap();
        let (o, said) = app.overrides(&Overrides::default(), Some(EnvScope { name: "production", ephemeral: false }));
        assert_eq!((o.build.as_deref(), o.start.as_deref()), (Some("pnpm build"), Some("node a.js")));
        assert_eq!(said, ["roll.toml sets build: pnpm build", "roll.toml sets run.concurrency: 20", "roll.toml sets start: node a.js (production)"]);
        let (staging, _) = app.overrides(&Overrides::default(), Some(EnvScope { name: "staging", ephemeral: false }));
        assert_eq!(staging.start, None, "another environment doesn't get production's block");
        // roll previews' screenshots: in the previews block only, opaque to the build.
        let shots = "[app.previews.screenshots]\npages = [\"/pricing\"]\n[[app.previews.screenshots.states]]\nname = \"cart\"\npage = \"/\"\nsteps = [{ click = \"#open-cart\" }]\n";
        let app = parse(shots).unwrap().unwrap();
        let s = app.previews.as_ref().unwrap().screenshots.as_ref().unwrap();
        assert_eq!((s["pages"].as_array().map(Vec::len), s["states"].as_array().map(Vec::len)), (Some(1), Some(1)));
        assert!(app.overrides(&Overrides::default(), Some(EnvScope { name: "pv-1", ephemeral: true })).1.is_empty(), "nothing a build says");
        assert!(parse("[app.screenshots]\npages = [\"/\"]\n").is_err());
    }

    #[test]
    fn the_editors_schema_has_the_files_keys() {
        let schema: serde_json::Value = serde_json::from_str(include_str!("../../../docs/apps/roll.schema.json")).unwrap();
        let keys = |v: &serde_json::Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();
        // Every field set, so every key serializes: a new field doesn't build until it's named here.
        let s = Some(String::new());
        let all = AppConfig {
            builder: Some(Builder::Auto),
            dockerfile: s.clone(),
            builder_image: s.clone(),
            run_image: s.clone(),
            install: s.clone(),
            build: s.clone(),
            start: s.clone(),
            pre_deploy: s.clone(),
            health_path: s.clone(),
            watch: Some(vec![]),
            spa: Some(true),
            output: s.clone(),
            packages: Some(vec![]),
            run: Some(toml::Table::new()),
            headers: Some(vec![]),
            firewall: Some(vec![]),
            rate_limit: Some(toml::Table::new()),
            environments: Some(Default::default()),
            previews: Some(Box::default()),
            screenshots: Some(toml::Table::new()),
        };
        let defs = &schema["definitions"];
        let mut fields = keys(&serde_json::to_value(&all).unwrap());
        assert!(fields.remove("screenshots") && defs["previews"]["properties"]["screenshots"].is_object(), "screenshots are the previews block's alone");
        assert_eq!(fields, keys(&defs["app"]["properties"]));
        let mut settings = keys(&defs["app"]["properties"]);
        settings.remove("environments");
        settings.remove("previews");
        assert_eq!(settings, keys(&defs["settings"]["properties"]));
        assert_eq!(keys(&defs["run"]["properties"]), RUN_KEYS.iter().map(|k| k.to_string()).collect());
    }
}
