//! roll apps builds: read a source tree and decide how to build and run it.
//!
//! [`plan`] tries the providers in order: a Dockerfile, then Node, Python, Go, Rust, Ruby, PHP,
//! Java and static sites. The first one that matches wins. Other builders' files in the tree
//! (an Aptfile, nixpacks.toml, railpack.json: [`builders`]) say what the service leaves unset,
//! before roll's own guesses. The [`Plan`] it returns holds the
//! commands it detected, the port, notes that explain each decision, and a Dockerfile that builds
//! a slim runtime image with BuildKit. It only reads files: no network, no processes. The design
//! is "Builds" in docs/apps/README.md.

pub mod app;
mod builders;
pub mod buildpacks;
mod caches;
mod cargo;
mod clojure;
mod deno;
mod df;
mod docker;
mod dotnet;
pub mod edge;
mod elixir;
mod fetches;
pub mod expects;
pub mod functions;
mod generators;
mod gleam;
mod swift;
mod dart;
mod golang;
mod heredoc;
mod java;
pub mod mcp_stdio;
mod node;
pub mod otel;
pub mod profiling;
pub mod next_cache;
pub mod source_maps;
pub mod packages;
mod php;
pub mod imports;
pub mod project;
mod python;
pub mod site_configs;
pub mod templates;
mod ruby;
mod scala;
mod shell;
mod static_site;
#[cfg(test)]
mod tests;
mod tree;
mod uses;
mod version;

use serde::{Deserialize, Serialize};

pub use caches::{LAYERS_ARG, isolate_caches};
pub use fetches::check_fetches;
pub use tree::{DirTree, MapTree, SubTree, Tree};
pub use node::{WorkspaceApp, workspace_app, workspace_deps};
pub use uses::{Datastore, uses};
/// A plan's start when it serves files from `/site` (busybox httpd): a static site.
pub const STATIC_START: &str = static_site::START;

/// The BuildKit that builds the Dockerfiles roll writes, and every other build roll runs (roll
/// apps' builders, roll previews' image builder): one pin by digest, so a bump moves both, and a
/// tag moved under it never changes what builds a project's code (it runs privileged).
pub const BUILDKIT_IMAGE: &str = "moby/buildkit:v0.34.0@sha256:b059f8d7226d0b326bc871af489a5dddf65e36af4d20d14251b072974d9ee87c";

/// The port a generated image listens on. The image sets `PORT` to it.
pub const DEFAULT_PORT: u16 = 8080;

/// The `.dockerignore` a build uses when the tree has none.
pub const DOCKERIGNORE: &str = "\
.git
**/node_modules
target
**/__pycache__
.venv
.env*
.roll
";

/// What the service's build settings (or `roll.toml` `[app]`) say. Empty commands count as unset.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Overrides {
    pub builder: Builder,
    /// The Dockerfile's path in the tree when `builder` is `dockerfile` (default `Dockerfile`).
    pub dockerfile: Option<String>,
    /// The builder image when `builder` is `buildpacks` (default [`buildpacks::BUILDER`]).
    pub builder_image: Option<String>,
    /// The image a buildpacks build runs on (default: [`buildpacks::RUN_IMAGE`] with the default
    /// builder, the builder image itself with another).
    pub run_image: Option<String>,
    pub install: Option<String>,
    pub build: Option<String>,
    pub start: Option<String>,
    /// A single-page app, whatever the detection says (`None`: detected).
    pub spa: Option<bool>,
    /// The directory a static build's files are in (Netlify's publish directory, Vercel's output
    /// directory): a Node app with one is built and that directory served as a static site.
    pub output: Option<String>,
    /// System packages a generated Dockerfile installs ([`packages`]).
    pub packages: Vec<String>,
    /// The language's OpenTelemetry agent in a generated Dockerfile ([`otel`]).
    pub otel: bool,
    /// The language's continuous profiler in a generated Dockerfile ([`profiling`];
    /// `run.profiling`).
    pub profiling: bool,
    /// Names of the variables the build sees (the service's, at deploy time): each install and
    /// build step mounts them as BuildKit secrets, so they're in its environment but never in a
    /// layer, the image's history or the cache's keys. `ROLL_BUILD_ENV` (a hash of the values)
    /// is the stage's build argument, so a changed value rebuilds what read it.
    #[serde(skip)]
    pub build_env: Vec<String>,
    /// Of `build_env`, those kept as files (`files` on the variables): a name and its absolute
    /// path. Each step mounts them there (`--mount=type=secret,target=…`: an `.npmrc`, a
    /// registry's login) instead of in its environment, and still never in a layer.
    #[serde(skip)]
    pub build_files: Vec<(String, String)>,
    /// The Procfile's process this service runs (`web`, `worker`): its command is the start
    /// command when nothing above names one. None reads no Procfile.
    #[serde(skip)]
    pub process: Option<String>,
    /// Whether other builders' files (`railpack.json`, `nixpacks.toml`; [`builders`]) name its
    /// commands and provider, or only say in the plan's notes what they would change.
    #[serde(skip)]
    pub builder_files: BuilderFiles,
}

/// What other builders' files do to a plan ([`Overrides::builder_files`]). Their apt packages
/// (Aptfile's, `aptPkgs`) are installed either way: they only add.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuilderFiles {
    /// Their commands and provider are taken where the service says nothing (a new service).
    #[default]
    Apply,
    /// Not taken: a note says what each would change, and how to take them (a service made
    /// before roll read them, whose build they'd change at its next push).
    Note,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Builder {
    /// Detect: a `Dockerfile` at the root wins, else the providers decide.
    #[default]
    Auto,
    /// Build the tree's own Dockerfile.
    Dockerfile,
    /// Run a static site's functions (`netlify/functions/`, `api/`) as a small Node service
    /// ([`functions`]).
    Functions,
    /// Cloud Native Buildpacks: the builder image's buildpacks detect and build it ([`buildpacks`]).
    Buildpacks,
}

impl Builder {
    /// Its name in settings and roll.toml.
    pub fn name(self) -> &'static str {
        match self {
            Builder::Auto => "auto",
            Builder::Dockerfile => "dockerfile",
            Builder::Functions => "functions",
            Builder::Buildpacks => "buildpacks",
        }
    }
}

/// How a tree builds and runs (`Plan` in docs/apps/http-api.md).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub provider: Provider,
    pub framework: Option<String>,
    pub language_version: Option<String>,
    pub install: Option<String>,
    pub build: Option<String>,
    /// `None` when nothing says how to start the app: the service's `run.start` has to.
    pub start: Option<String>,
    pub port: u16,
    /// What builds the image: the tree's own, or the generated one.
    pub dockerfile: String,
    pub notes: Vec<String>,
    /// A single-page app: a static site with a client-side router, so a page path the server
    /// has no file for answers `index.html` (roll's proxy does it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub spa: bool,
    /// Datastores its manifests have client libraries for ([`uses`]): New service offers to
    /// make and link them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<Datastore>,
    /// The variables the repo says it needs ([`expects`]: its `.env.example`'s names), so New
    /// service asks for them before the first deploy and a deploy says which are still unset.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variables: Vec<String>,
    /// The Procfile's `release:` (Heroku's release phase): the pre-deploy command when the
    /// service sets none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    /// What the framework says a new service should set ([`suggest`]): offered when it's made,
    /// never applied to a service on its own (unlike `release`).
    #[serde(default, skip_serializing_if = "Suggest::is_empty")]
    pub suggest: Suggest,
    /// vercel.json's `crons`: paths the service calls on a schedule ([`site_configs::vercel_crons`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crons: Vec<Cron>,
    /// A static site's function directories the `functions` builder runs (`netlify/functions`,
    /// `api`): a service of their own beside it does ([`functions`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<String>,
    /// A static site's edge functions ([`edge`]): run before its files on their paths, by its
    /// functions service.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edge: Vec<edge::EdgeFn>,
    /// The OpenTelemetry agent the build added (`node`, `python`, `java`, `dotnet`; [`otel`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otel: Option<String>,
    /// The profiler the build added (`node`, `python`; [`profiling`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profiler: Option<String>,
    /// roll's Next.js adapter is in the image ([`next_cache`]): its instances share a cache.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub next_cache: bool,
    /// Its Node build writes source maps ([`source_maps`]): it starts with `--enable-source-maps`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub source_maps: bool,
}

/// An image a build starts from (`builder_image`, `run_image`, anything [`build_images`] finds
/// in a Dockerfile), checked as `source.image`'s registry is: never a registry on this host or a
/// private network (the daemon would fetch it, and say what answered), and never one of roll
/// apps' own images (`roll-apps-…`: another service's build on this node's daemon, which a build
/// without `--pull` resolves locally). The name only: a name that resolves to a private address
/// is the daemon's to refuse.
pub fn check_base(what: &str, image: &str) -> Result<(), String> {
    let image = image.trim();
    let no_digest = image.split('@').next().unwrap_or(image);
    if let Some((first, rest)) = no_digest.split_once('/')
        && !rest.is_empty()
        && (first.contains('.') || first.contains(':') || first.eq_ignore_ascii_case("localhost"))
        && url::Url::parse(&format!("http://{first}/")).map_or(true, |u| roll_net::literal_private_host(&u))
    {
        return Err(format!("{what}: {first} isn't a public registry"));
    }
    let name = no_digest.rsplit('/').next().unwrap_or(no_digest);
    if name.to_ascii_lowercase().starts_with("roll-apps-") {
        return Err(format!("{what}: {image} is one of roll apps' own images, never a base"));
    }
    Ok(())
}

/// Every image a Dockerfile pulls to build: its `FROM`s (not its own stages or `scratch`), a
/// `COPY --from=<image>`, a `RUN --mount=…,from=<image>` and its `# syntax=` frontend, for
/// [`check_base`]. A name made of a build argument (`FROM $BASE`) is left out: it's only known
/// as the build runs, so it gets past this check.
pub fn build_images(dockerfile: &str) -> Vec<String> {
    let mut out = Vec::<String>::new();
    let mut push = |i: &str| {
        if !i.is_empty() && !i.contains('$') && !i.eq_ignore_ascii_case("scratch") && !out.iter().any(|o| o == i) {
            out.push(i.to_string());
        }
    };
    // Parser directives (as BuildKit reads them: at the top only), then its instructions one a
    // line.
    let (syntax, escape, n) = fetches::directives(dockerfile);
    if let Some(s) = syntax {
        push(s);
    }
    let body = dockerfile.lines().skip(n).collect::<Vec<_>>().join("\n");
    // Heredocs' bodies skipped as BuildKit skips them, then read as instructions too (as
    // `check_fetches` does). A heredoc BuildKit refuses leaves the second only: `check_fetches`
    // refuses the file.
    for skip in [true, false] {
        let mut stages = Vec::<String>::new();
        for line in fetches::instructions(&body, escape, skip).unwrap_or_default() {
            let mut w = line.split_whitespace();
            let Some(word) = w.next() else { continue };
            if word.eq_ignore_ascii_case("FROM") {
                let Some(image) = w.find(|t| !t.starts_with("--")) else { continue };
                if !stages.contains(&image.to_ascii_lowercase()) {
                    push(image);
                }
                if let (Some(as_), Some(name)) = (w.next(), w.next())
                    && as_.eq_ignore_ascii_case("AS")
                {
                    stages.push(name.to_ascii_lowercase());
                }
                continue;
            }
            let own = |f: &str| stages.contains(&f.to_ascii_lowercase()) || f.bytes().all(|b| b.is_ascii_digit());
            for flag in w.take_while(|t| t.starts_with("--")) {
                let (k, v) = flag.split_once('=').unwrap_or((flag, ""));
                let from = match k.to_ascii_lowercase().as_str() {
                    "--from" if word.eq_ignore_ascii_case("COPY") || word.eq_ignore_ascii_case("ADD") => Some(v.trim_matches('"')),
                    "--mount" if word.eq_ignore_ascii_case("RUN") => v.split(',').find_map(|o| o.split_once('=').filter(|(k, _)| k.trim().eq_ignore_ascii_case("from")).map(|(_, v)| v.trim_matches('"'))),
                    _ => None,
                };
                if let Some(f) = from.filter(|f| !own(f)) {
                    push(f);
                }
            }
        }
    }
    out
}

/// The images a Dockerfile builds on (its `FROM`s), for watching them move: not its own stages,
/// `scratch`, ones already pinned by digest or named with a build argument; at most 10.
pub fn base_images(dockerfile: &str) -> Vec<String> {
    let (mut stages, mut out) = (Vec::<String>::new(), Vec::<String>::new());
    let joined = dockerfile.replace("\\\r\n", " ").replace("\\\n", " ");
    for line in joined.lines() {
        let mut w = line.split_whitespace();
        if !w.next().is_some_and(|k| k.eq_ignore_ascii_case("FROM")) {
            continue;
        }
        let Some(image) = w.find(|t| !t.starts_with("--")) else { continue };
        let lower = image.to_ascii_lowercase();
        // A stage named before it is one of its own, not an image.
        let own = stages.contains(&lower);
        if let (Some(as_), Some(name)) = (w.next(), w.next())
            && as_.eq_ignore_ascii_case("AS")
        {
            stages.push(name.to_ascii_lowercase());
        }
        if own || lower == "scratch" || image.contains('@') || image.contains('$') || out.iter().any(|o| o == image) || out.len() >= 10 {
            continue;
        }
        out.push(image.to_string());
    }
    out
}

/// A path called on a schedule (vercel.json's `crons`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Cron {
    pub path: String,
    pub schedule: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Dockerfile,
    Deno,
    Node,
    Python,
    Go,
    Rust,
    Ruby,
    Php,
    Java,
    Dotnet,
    Elixir,
    /// sbt ([`scala`]).
    Scala,
    Clojure,
    Gleam,
    /// Swift's executables, Vapor's served ([`swift`]).
    Swift,
    /// Dart servers ([`dart`]).
    Dart,
    /// A root `start.sh` ([`shell`]).
    Shell,
    Static,
    /// A static site's functions ([`functions`]).
    Functions,
    /// Cloud Native Buildpacks ([`buildpacks`]).
    Buildpacks,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "couldn't tell how to build this: found no Dockerfile, package.json, deno.json, \
         requirements.txt, pyproject.toml, go.mod, Cargo.toml, Gemfile, composer.json, index.php, \
         pom.xml, build.gradle, a .csproj, mix.exs, build.sbt, project.clj, deps.edn, gleam.toml, \
         Package.swift, pubspec.yaml, index.html or start.sh at the root{0}; add a Dockerfile, set the \
         root directory, or set builder = \"buildpacks\" to build it with Cloud Native Buildpacks"
    )]
    NothingDetected(String),
    #[error("the Dockerfile path {0:?} must be a relative path inside the source, without `..`")]
    BadDockerfilePath(String),
    #[error("there's no {0} in the source (the builder is set to dockerfile)")]
    NoDockerfile(String),
    #[error("{file} isn't valid: {reason}")]
    Invalid { file: String, reason: String },
    /// Several things could be built (binaries, `cmd/` programs): the build setting has to choose.
    #[error("{0}")]
    Ambiguous(String),
    /// The packages asked for can't be installed (a name, or an image without a package manager).
    #[error("{0}")]
    Packages(String),
    #[error("{0}")]
    NoBinary(String),
}

/// Detects how `tree` builds and runs. `tree` is the service's root directory.
/// A folder of a tree that builds on its own (Railway's monorepo import, Vercel's root picker).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Candidate {
    pub root: String,
    pub provider: Provider,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub framework: Option<String>,
}

/// The folders under the tree's root, up to three levels down, that plan as an app that runs or
/// serves something (a start command, a framework, its own Dockerfile: a library package or a
/// plain folder of HTML is left out), dependencies and build output skipped; at most 20,
/// shallowest first.
pub fn candidates(tree: &dyn Tree) -> Vec<Candidate> {
    const SKIP: [&str; 16] = ["node_modules", ".git", "vendor", "target", "dist", "build", "out", ".next", "coverage", "test", "tests", "__tests__", "fixtures", "docs", ".github", "tmp"];
    let mut out = Vec::new();
    let mut level: Vec<String> = vec![String::new()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for dir in &level {
            for name in tree.list(dir).into_iter().filter_map(|n| n.strip_suffix('/').map(str::to_string)) {
                if SKIP.contains(&name.as_str()) || name.starts_with('.') {
                    continue;
                }
                let path = if dir.is_empty() { name } else { format!("{dir}/{name}") };
                let sub = SubTree { inner: tree, prefix: path.clone() };
                if let Ok(p) = detect(&sub, &Overrides::default(), None)
                    && (p.provider == Provider::Dockerfile || p.framework.is_some() || (p.provider != Provider::Static && p.start.is_some()))
                {
                    out.push(Candidate { root: path.clone(), provider: p.provider, framework: p.framework });
                    if out.len() == 20 {
                        return out;
                    }
                    // An app's own folders aren't apps of their own.
                    continue;
                }
                next.push(path);
            }
        }
        level = next;
    }
    out
}

/// Next.js's deployment id (`deploymentId`), set at a Next build: its pages then name it on
/// their requests (`?dpl=` on assets, `x-deployment-id` on its own fetches), which roll's skew
/// protection follows, and Next reloads a page whose build is no longer the one answering.
pub const NEXT_DEPLOYMENT_ID: &str = "NEXT_DEPLOYMENT_ID";

pub fn plan(tree: &dyn Tree, overrides: &Overrides) -> Result<Plan, Error> {
    // A Procfile (Heroku's; Nixpacks and Railpack read it too) names the start command when
    // the service doesn't, unless the tree's own Dockerfile has its CMD.
    // A static site stays one (its files served, nothing running) whatever a Procfile says.
    let procfile = procfile(tree);
    // The builder image's buildpacks decide everything a provider would.
    if overrides.builder == Builder::Buildpacks {
        return buildpacks::plan(tree, &overrides.trimmed(), &procfile);
    }
    let own_dockerfile = overrides.builder == Builder::Dockerfile || tree.read("Dockerfile").is_some();
    // Other builders' files: what they say where the service says nothing, over roll's guesses.
    let mut files = match (own_dockerfile, overrides.builder) {
        (true, _) => builders::unread(tree, "the tree's own Dockerfile"),
        (_, Builder::Functions) => builders::unread(tree, "the functions builder"),
        _ => builders::read(tree),
    };
    let set = overrides.trimmed();
    let apply = overrides.builder_files == BuilderFiles::Apply;
    let named_provider = if apply { files.provider } else { None };
    // Without them first: their `"..."` is what roll detects, and a static site stays one.
    let detected = detect(tree, &set, named_provider);
    if let (false, Some((file, provider)), Ok(p)) = (apply, files.provider, &detected)
        && p.provider != provider
    {
        files.notes.push(format!("{file} would build it as {}, not {}: {}", builders::provider_name(provider), builders::provider_name(p.provider), builders::NOT_TAKEN));
    }
    let from_procfile = match (&overrides.process, &set.start, &detected) {
        (Some(process), None, Ok(p)) if !own_dockerfile && p.provider != Provider::Static => procfile.get(process.as_str()).map(|cmd| (process.clone(), cmd.clone())),
        _ => None,
    };
    let taken = files.fill(&set, detected.as_ref().ok(), from_procfile.as_ref().map(|(process, _)| process.as_str()), apply);
    let file_packages = set.packages.is_empty() && !taken.packages.is_empty();
    let mut o = taken.overrides;
    if let Some((_, cmd)) = &from_procfile {
        o.start = Some(cmd.clone());
    }
    let mut p = if taken.commands.is_empty() && from_procfile.is_none() { detected? } else { detect(tree, &o, named_provider)? };
    // Each says where it came from: a file's command isn't one the service set.
    let named = |notes: &mut Vec<String>, what: &str, cmd: &str, said: String| {
        let set = format!("{what} is set in the service: {cmd}");
        match notes.iter_mut().find(|n| **n == set) {
            Some(n) => *n = said,
            None => notes.push(said),
        }
    };
    for (slot, file) in &taken.commands {
        let cmd = match slot {
            builders::Slot::Install => &p.install,
            builders::Slot::Build => &p.build,
            builders::Slot::Start => &p.start,
        }
        .clone()
        .unwrap_or_default();
        named(&mut p.notes, slot.name(), &cmd, format!("{} from {file}: {cmd}", slot.name()));
    }
    if let Some((process, cmd)) = &from_procfile {
        named(&mut p.notes, "start", cmd, format!("start: the Procfile's {process}: {cmd}"));
    }
    p.notes.append(&mut files.notes);
    // Heroku's release phase runs once per app: for its web service, not its workers or crons.
    if !own_dockerfile
        && p.provider != Provider::Static
        && overrides.process.as_deref() == Some("web")
        && let Some(cmd) = procfile.get("release")
    {
        p.release = Some(cmd.clone());
        p.notes.push(format!("pre-deploy: the Procfile's release: {cmd}"));
    }
    // A service runs one of the Procfile's processes: the others are said, not dropped silently.
    // A service that names its own start command reads no Procfile, so it says nothing of one.
    let reads_procfile = overrides.start.as_deref().is_none_or(|s| s.trim().is_empty());
    if !own_dockerfile
        && p.provider != Provider::Static
        && reads_procfile
        && let Some(process) = overrides.process.as_deref()
    {
        p.notes.extend(left_out(&procfile, process));
    }
    // What its framework's migrations and health route say a new service should set.
    if !own_dockerfile && p.provider != Provider::Static && overrides.process.as_deref().is_none_or(|w| w == "web") {
        p.suggest = suggest(tree, p.provider);
        if p.release.is_some() {
            p.suggest.pre_deploy = None;
        }
        if let Some(cmd) = &p.suggest.pre_deploy {
            p.notes.push(format!("its migrations: suggested as the pre-deploy command ({cmd})"));
        }
        if let Some(h) = &p.suggest.health_path {
            p.notes.push(format!("its health route: suggested as the health check ({h})"));
        }
    }
    // A runtime past (or near) its end of life: said, so a deploy isn't quietly unpatched.
    if let Some(v) = p.language_version.clone() {
        let today = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64 / 86_400).unwrap_or(0);
        if let Some(n) = version::end_of_life_note(p.provider, &v, today) {
            p.notes.push(n);
        }
    }
    // A static site's functions (Netlify's, Vercel's `api/`) never run: said, not dropped silently.
    if p.start.as_deref() == Some(static_site::START) {
        for (dir, what, route) in [("netlify/functions", "Netlify Functions", "/.netlify/functions/*"), ("api", "Vercel functions", "/api/*")] {
            let n = tree.list(dir).iter().filter(|f| [".js", ".mjs", ".cjs", ".ts", ".mts", ".py", ".go"].iter().any(|e| f.ends_with(e)) || f.ends_with('/')).count();
            if n > 0 {
                p.notes.push(format!("{dir}/ has {n} {what}, which a static site doesn't run: Run its functions makes a service of them, with {route} routed to it"));
                if functions::DIRS.iter().any(|(d, _)| *d == dir) {
                    p.functions.push(dir.to_string());
                }
            }
        }
    }
    // Its edge functions: run before its files once its functions service is (Run its functions).
    if p.start.as_deref() == Some(static_site::START) {
        let (found, notes) = edge::find(tree);
        p.notes.extend(notes);
        for f in &found {
            p.notes.push(format!("{}: an edge function on {}, run before the files by its functions service (Run its functions)", f.file, f.paths.join(", ")));
        }
        if !found.is_empty() {
            p.functions.push("edge".into());
        }
        p.edge = found;
    } else if !own_dockerfile && p.start.is_some() && overrides.builder != Builder::Functions {
        // Middleware for any web service (Vercel's Routing Middleware, Netlify's edge functions on
        // a server's routes): the same files, run before the service by its functions service.
        // Next.js runs its own middleware.ts; a server's own module of that name isn't one.
        let (mut found, notes) = edge::find(tree);
        let next = p.framework.as_deref() == Some("next");
        found.retain(|f| {
            let keep = f.kind != edge::EdgeKind::Vercel || (!next && edge::vercel_middleware(tree, &f.file));
            if !keep && !next {
                p.notes.push(format!("{}: not Vercel's middleware (no config.matcher, no next/server or @vercel import): left to the app", f.file));
            }
            keep
        });
        p.notes.extend(notes);
        for f in &found {
            p.notes.push(format!("{}: an edge function on {}, run before the service by its functions service (Run its functions)", f.file, f.paths.join(", ")));
        }
        if !found.is_empty() {
            p.functions.push("edge".into());
        }
        p.edge = found;
    }
    // Vercel's crons, whatever builds it (a Next.js app's usually).
    if let Some(text) = tree.read("vercel.json").and_then(|b| String::from_utf8(b).ok()) {
        for c in site_configs::vercel_crons(&text) {
            p.notes.push(format!("vercel.json's cron: {} calls {}", c.schedule, c.path));
            p.crons.push(c);
        }
    }
    for (store, why) in uses(tree) {
        p.uses.push(store);
        p.notes.push(format!("{why}: it uses {}", store.label()));
    }
    if let Some((file, names)) = expects::expected(tree) {
        p.notes.push(format!("{file} names {} variable(s) it expects", names.len()));
        p.variables = names;
    }
    if overrides.otel {
        if own_dockerfile {
            p.notes.push("otel: no agent added to the tree's own Dockerfile (start one of its own; roll's OTEL_* variables point it at roll)".into());
        } else {
            match otel::add(&p.dockerfile, p.provider) {
                Ok((df, kind)) => {
                    p.dockerfile = df;
                    p.otel = Some(kind.to_string());
                    p.notes.push(format!("otel: the {kind} OpenTelemetry agent, started while traces are on"));
                }
                Err(why) => p.notes.push(why),
            }
        }
    }
    if overrides.profiling {
        if own_dockerfile {
            p.notes.push("profiling: no profiler added to the tree's own Dockerfile (one that pushes pprof to ROLL_PROFILE_URL still sends to roll)".into());
        } else {
            match profiling::add(&p.dockerfile, p.provider) {
                Ok((df, kind)) => {
                    p.dockerfile = df;
                    p.profiler = Some(kind.to_string());
                    p.notes.push(format!("profiling: the {kind} profiler, started with the instances"));
                }
                Err(why) => p.notes.push(why),
            }
        }
    }
    // A Node server built with source maps: its stacks name the source's lines.
    if p.provider == Provider::Node && p.start.as_deref() != Some(static_site::START) {
        let pkg: serde_json::Value = tree.read("package.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if let Some(why) = source_maps::emitted(tree, &pkg) {
            p.source_maps = true;
            p.notes.push(format!("{why}: it starts with --enable-source-maps, so its stacks name the source's lines"));
        }
    }
    // A Next server's caches shared by its instances (not a static export, not its own Dockerfile).
    if p.provider == Provider::Node && p.framework.as_deref() == Some("next") && !own_dockerfile {
        let pkg: serde_json::Value = tree.read("package.json").and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        match next_cache::adapters(&pkg) {
            Ok(()) => {
                p.dockerfile = next_cache::add(&p.dockerfile);
                p.next_cache = true;
                p.notes.push("next: roll's adapter shares its ISR, fetch and \"use cache\" entries between instances and across sleep".into());
            }
            Err(why) => p.notes.push(why),
        }
    }
    if !o.packages.is_empty() {
        let from: Vec<&str> = taken.packages.iter().map(|(file, _)| *file).collect();
        // Set in the service, packages nothing can install are an error; a file's are said.
        let installed = if own_dockerfile {
            p.notes.push("packages: not added to the tree's own Dockerfile (it installs what it needs)".into());
            false
        } else if p.provider == Provider::Static {
            if !file_packages {
                return Err(Error::Packages("packages: a static site runs no container to install them in".into()));
            }
            p.notes.push(format!("packages from {} aren't installed: a static site runs no container to install them in", from.join(", ")));
            false
        } else {
            match packages::add(&p.dockerfile, &o.packages) {
                Ok(df) => {
                    p.dockerfile = df;
                    p.notes.push(format!("packages: {}", o.packages.join(", ")));
                    true
                }
                Err(why) if file_packages => {
                    p.notes.push(format!("packages from {} aren't installed: {why}", from.join(", ")));
                    false
                }
                Err(why) => return Err(Error::Packages(why)),
            }
        };
        if installed {
            for (file, names) in &taken.packages {
                p.notes.push(format!("packages from {file}: {}", names.join(", ")));
            }
        }
    }
    Ok(p)
}

/// The provider's own name (`node`, `python`), as the plan's JSON has it.
fn provider_name(p: Provider) -> String {
    serde_json::to_value(p).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

/// `prefer` is the provider another builder's file names ([`builders`]) and the file: it builds
/// the tree when it can, whichever provider comes first in the order.
fn detect(tree: &dyn Tree, overrides: &Overrides, prefer: Option<(&'static str, Provider)>) -> Result<Plan, Error> {
    let o = overrides.trimmed();
    if o.builder == Builder::Functions {
        return functions::plan(tree, &o);
    }
    if o.builder == Builder::Dockerfile || tree.read("Dockerfile").is_some() {
        return docker::plan(tree, &o);
    }
    type Detect = fn(&dyn Tree, &Overrides) -> Result<Option<Draft>, Error>;
    // Each with the provider a file can name it by.
    const PROVIDERS: [(Option<Provider>, Detect); 18] = [
        // Before Node: a Deno project's deno.json decides, a package.json beside it notwithstanding.
        (Some(Provider::Deno), deno::detect),
        // A Hugo or Zola site's config decides too (a theme's package.json is its CSS tooling).
        (None, generators::detect),
        (Some(Provider::Node), node::detect),
        (Some(Provider::Python), python::detect),
        (Some(Provider::Go), golang::detect),
        (Some(Provider::Rust), cargo::detect),
        (Some(Provider::Ruby), ruby::detect),
        (Some(Provider::Php), php::detect),
        (Some(Provider::Java), java::detect),
        (Some(Provider::Dotnet), dotnet::detect),
        (Some(Provider::Elixir), elixir::detect),
        (Some(Provider::Scala), scala::detect),
        (Some(Provider::Clojure), clojure::detect),
        (Some(Provider::Gleam), gleam::detect),
        (Some(Provider::Swift), swift::detect),
        (Some(Provider::Dart), dart::detect),
        // A static site first: one with a dev-only start.sh beside its index.html stays served
        // as files (no instance), as it was before start.sh was built.
        (Some(Provider::Static), static_site::detect),
        // Last: a start.sh runs when nothing else says how to build the tree.
        (Some(Provider::Shell), shell::detect),
    ];
    let finish = |draft: Draft| {
        let mut p = draft.finish(&o);
        // Served as files (busybox httpd) and routed in the browser: a single-page app.
        match o.spa {
            Some(v) => {
                p.spa = v;
                p.notes.push(format!("spa is set in the service: {}", if v { "a page path with no file answers index.html" } else { "unknown paths are 404s" }));
            }
            None => {
                if p.start.as_deref() == Some(static_site::START)
                    && let Some(router) = node::client_router(tree)
                {
                    p.spa = true;
                    p.notes.push(format!("{router} in dependencies: a single-page app, so a page path with no file answers index.html"));
                }
            }
        }
        p
    };
    // The provider a file names, when it can build the tree. It's only said when it decided:
    // when a provider before it would have built the tree instead.
    let mut unmet = None;
    if let Some((file, want)) = prefer
        && let Some(at) = PROVIDERS.iter().position(|(p, _)| *p == Some(want))
    {
        match (PROVIDERS[at].1)(tree, &o) {
            Ok(Some(draft)) => {
                let before = PROVIDERS[..at].iter().find_map(|(_, detect)| detect(tree, &o).ok().flatten().map(|d| d.provider));
                let mut p = finish(draft);
                if let Some(other) = before.filter(|other| *other != p.provider) {
                    p.notes.push(format!("provider from {file}: {} (roll's own detection says {})", provider_name(want), provider_name(other)));
                }
                return Ok(p);
            }
            // Its own detection decides, and says what's wrong with the tree if anything is.
            _ => unmet = Some(format!("{file} names the provider {}, but nothing at the root builds as it: roll's own detection decides", provider_name(want))),
        }
    }
    for (_, detect) in PROVIDERS {
        if let Some(draft) = detect(tree, &o)? {
            let mut p = finish(draft);
            p.notes.extend(unmet);
            return Ok(p);
        }
    }
    Err(Error::NothingDetected(found(tree)))
}

/// What the root holds that roll doesn't build yet, said with the error: `" (found mix.exs:
/// Elixir)"`, or nothing.
fn found(tree: &dyn Tree) -> String {
    const KNOWN: [(&str, &str); 4] = [
        ("stack.yaml", "Haskell"),
        ("CMakeLists.txt", "C or C++ (CMake)"),
        ("Makefile", "make"),
        ("dune-project", "OCaml"),
    ];
    let mut seen: Vec<String> = KNOWN.iter().filter(|(f, _)| tree.exists(f)).map(|(f, what)| format!("{f}: {what}")).collect();
    if let Some(sln) = tree.list("").into_iter().find(|f| f.ends_with(".sln")) {
        seen.push(format!("{sln}: a .NET solution (set the root directory to its project)"));
    }
    let mut said = if seen.is_empty() { String::new() } else { format!(" (found {}, which roll doesn't build itself)", seen.join("; ")) };
    if let Some(why) = buildpacks::hint(tree) {
        said.push_str(&format!(" ({why}: builder = \"buildpacks\" may build it)"));
    }
    said
}

impl Overrides {
    fn trimmed(&self) -> Overrides {
        let clean = |s: &Option<String>| {
            s.as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        Overrides {
            builder: self.builder,
            dockerfile: clean(&self.dockerfile),
            builder_image: clean(&self.builder_image),
            run_image: clean(&self.run_image),
            install: clean(&self.install),
            build: clean(&self.build),
            start: clean(&self.start),
            spa: self.spa,
            output: clean(&self.output).map(|d| d.trim_start_matches("./").trim_end_matches('/').to_string()),
            packages: self.packages.clone(),
            otel: self.otel,
            profiling: self.profiling,
            build_env: self.build_env.clone(),
            build_files: self.build_files.clone(),
            process: self.process.clone(),
            builder_files: self.builder_files,
        }
    }
}

/// The commands a provider's Dockerfile runs, after the overrides.
pub(crate) struct Commands<'a> {
    pub install: Option<&'a str>,
    pub build: Option<&'a str>,
    pub start: Option<&'a str>,
    /// The install was set in the service, so it may read any file: copy the whole source first.
    pub custom_install: bool,
    /// [`Overrides::build_env`].
    pub env: &'a [String],
    /// [`Overrides::build_files`].
    pub files: &'a [(String, String)],
}

type Render = Box<dyn FnOnce(&Commands<'_>) -> String>;

/// What a provider detected, before the overrides replace any of its commands.
pub(crate) struct Draft {
    pub provider: Provider,
    pub framework: Option<&'static str>,
    pub language_version: Option<String>,
    pub install: Option<String>,
    pub build: Option<String>,
    pub start: Option<String>,
    pub notes: Vec<String>,
    pub render: Render,
}

impl Draft {
    fn finish(self, o: &Overrides) -> Plan {
        let mut notes = self.notes;
        let mut pick = |what: &str, set: &Option<String>, detected: Option<String>| match set {
            Some(cmd) => {
                notes.push(format!("{what} is set in the service: {cmd}"));
                Some(cmd.clone())
            }
            None => detected,
        };
        let install = pick("install", &o.install, self.install);
        let build = pick("build", &o.build, self.build);
        let start = pick("start", &o.start, self.start);
        let dockerfile = (self.render)(&Commands {
            install: install.as_deref(),
            build: build.as_deref(),
            start: start.as_deref(),
            custom_install: o.install.is_some(),
            env: &o.build_env,
            files: &o.build_files,
        });
        Plan {
            provider: self.provider,
            framework: self.framework.map(String::from),
            language_version: self.language_version,
            install,
            build,
            start,
            port: DEFAULT_PORT,
            dockerfile,
            notes,
            spa: false,
            uses: Vec::new(),
            variables: Vec::new(),
            release: None,
            suggest: Suggest::default(),
            crons: Vec::new(),
            functions: Vec::new(),
            edge: Vec::new(),
            otel: None,
            profiler: None,
            next_cache: false,
            source_maps: false,
        }
    }
}

/// The tree's Procfile, by process.
fn procfile(tree: &dyn Tree) -> std::collections::BTreeMap<String, String> {
    text(tree, "Procfile").map(|t| procfile_lines(&t).into_iter().collect()).unwrap_or_default()
}

/// A Procfile's processes in its own order: `name: command` lines (`#` comments; names of
/// letters, digits, `_` and `-`).
pub(crate) fn procfile_lines(text: &str) -> Vec<(String, String)> {
    text.lines().filter_map(procfile_line).collect()
}

fn procfile_line(l: &str) -> Option<(String, String)> {
    let l = l.trim();
    let (name, cmd) = l.split_once(':')?;
    let (name, cmd) = (name.trim(), cmd.trim());
    let ok = !l.starts_with('#') && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') && !cmd.is_empty();
    ok.then(|| (name.to_string(), cmd.to_string()))
}

/// The lines of a Procfile [`procfile_lines`] leaves out that aren't blank or a comment, by
/// number from 1: a name it can't take, or no command.
pub(crate) fn procfile_unread(text: &str) -> Vec<usize> {
    let said = |l: &str| !l.trim().is_empty() && !l.trim().starts_with('#');
    text.lines().enumerate().filter(|(_, l)| said(l) && procfile_line(l).is_none()).map(|(i, _)| i + 1).collect()
}

/// What to say of the Procfile's processes that a service running `process` leaves out: the
/// other processes (each needs a service of its own), and a `release:` that only a web service
/// runs.
fn left_out(procfile: &std::collections::BTreeMap<String, String>, process: &str) -> Vec<String> {
    const SHOWN: usize = 8;
    let mut notes = Vec::new();
    let others: Vec<&str> = procfile.keys().map(String::as_str).filter(|k| *k != process && *k != "release").collect();
    if !others.is_empty() {
        let mut names = others.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", ");
        if others.len() > SHOWN {
            names.push_str(&format!(" and {} more", others.len() - SHOWN));
        }
        let verb = if others.len() == 1 { "isn't" } else { "aren't" };
        notes.push(format!(
            "the Procfile's {names} {verb} run by this service: make a service for each with its command as the start command, or run `roll apps import` for a roll.toml with a service per process"
        ));
    }
    if process != "web" && procfile.contains_key("release") {
        notes.push("the Procfile's release isn't run by this service (a web service runs it before its deploys): set a pre-deploy command to run it here".into());
    }
    notes
}

/// A file as text (lossy: providers only look for markers in it).
pub(crate) fn text(tree: &dyn Tree, path: &str) -> Option<String> {
    tree.read(path)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

pub(crate) fn invalid(file: &str, reason: impl std::fmt::Display) -> Error {
    Error::Invalid {
        file: file.to_string(),
        reason: reason.to_string().trim().to_string(),
    }
}

/// `dir/path`, or `path` at the root.
pub(crate) fn join(dir: &str, path: &str) -> String {
    if dir.is_empty() {
        path.to_string()
    } else {
        format!("{dir}/{path}")
    }
}

/// A new service's settings its framework suggests (`fly launch`'s release command, Render's
/// Pre-Deploy Command): migrations before each deploy, and the health route the app declares.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Suggest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pre_deploy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
}

impl Suggest {
    pub fn is_empty(&self) -> bool {
        self.pre_deploy.is_none() && self.health_path.is_none()
    }
}

/// Rails' `db:prepare` with `db/migrate`, Django's `migrate`, Laravel's `migrate --force` with
/// `database/migrations`, Prisma's `migrate deploy` with `prisma/migrations`; Rails' and
/// Laravel's `/up` when their routes declare it.
fn suggest(tree: &dyn Tree, provider: Provider) -> Suggest {
    let has = |f: &str, word: &str| text(tree, f).is_some_and(|t| t.contains(word));
    let mut s = Suggest::default();
    match provider {
        Provider::Ruby if has("Gemfile", "rails") && tree.exists("db/migrate") => {
            s.pre_deploy = Some(if tree.exists("bin/rails") { "bin/rails db:prepare" } else { "bundle exec rails db:prepare" }.into());
            if has("config/routes.rb", "rails/health#show") {
                s.health_path = Some("/up".into());
            }
        }
        Provider::Python if tree.exists("manage.py") => s.pre_deploy = Some("python manage.py migrate --noinput".into()),
        Provider::Php if tree.exists("artisan") => {
            if tree.exists("database/migrations") {
                s.pre_deploy = Some("php artisan migrate --force".into());
            }
            if has("bootstrap/app.php", "health: '/up'") {
                s.health_path = Some("/up".into());
            }
        }
        Provider::Node if has("package.json", "\"prisma\"") && tree.exists("prisma/migrations") => s.pre_deploy = Some("npx prisma migrate deploy".into()),
        _ => {}
    }
    s
}
