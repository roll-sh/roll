//! A `[preview]` section suggested for a repo whose `roll.toml` has none (Vercel's, Netlify's and
//! Render's framework detection at import): roll apps' detector (`apps_build::plan`) read on the
//! repo's default branch, turned into the image, `build`, `run`, port, health path and `watch` a
//! `roll.toml` service needs. Files are only read, never run (docs/previews.md, "A repo without
//! `[preview]`").

use apps_build::{Provider, Tree};
use code_preview::RollToml;
use code_preview::config::FILE;
use serde::Serialize;

/// The title (and commit message) of the change that adds a suggestion.
pub const CHANGE_TITLE: &str = "Add a preview to roll.toml";

/// What roll suggests for one of a project's repos (`GET /v1/previews/projects/{project}/suggest`).
/// Never the repo's own files: the change that adds `toml` reads `roll.toml` at `base` through roll
/// code, as the person who opens it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct RepoSuggestion {
    pub repo: String,
    /// The `[preview]` section to add, or `None`: `why` says what stopped it.
    pub toml: Option<String>,
    /// How it was detected, or why there's no suggestion.
    pub why: String,
    /// The default branch's head it was read at, with `toml`: where the change goes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
}

impl RepoSuggestion {
    pub fn none(repo: &str, why: impl Into<String>) -> RepoSuggestion {
        RepoSuggestion { repo: repo.to_string(), toml: None, why: why.into(), base: None }
    }
}

/// What to suggest for `repo` from its tree at `base` (its default branch's head). `images`:
/// the runtime builds a repo's own Dockerfile, so one is suggested as `dockerfile`.
pub fn for_tree(repo: &str, base: &str, tree: &dyn Tree, images: bool) -> RepoSuggestion {
    let existing = match tree.read(FILE) {
        None => None,
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Some(text),
            Err(_) => return RepoSuggestion::none(repo, format!("its {FILE} isn't UTF-8 text")),
        },
    };
    if let Some(text) = &existing {
        match RollToml::parse(text) {
            Ok(t) if !t.preview_services().is_empty() => return RepoSuggestion::none(repo, format!("its {FILE} has a [preview] already")),
            Ok(_) => {}
            Err(e) => return RepoSuggestion::none(repo, format!("its {FILE} doesn't parse, so nothing is added to it: {e}")),
        }
    }
    let (toml, why) = match section(tree, images) {
        Ok(s) => s,
        Err(why) => return RepoSuggestion::none(repo, why),
    };
    let content = match &existing {
        None => toml.clone(),
        Some(text) if text.trim().is_empty() => toml.clone(),
        Some(text) => format!("{}\n\n{toml}", text.trim_end()),
    };
    // What a preview would read: a suggestion that isn't a valid service is none.
    match RollToml::parse(&content) {
        Ok(t) if !t.preview_services().is_empty() => {}
        Ok(_) => return RepoSuggestion::none(repo, "the suggested section didn't read as a [preview]"),
        Err(e) => return RepoSuggestion::none(repo, format!("the suggested section doesn't parse: {e}")),
    }
    RepoSuggestion { repo: repo.to_string(), toml: Some(toml), why, base: Some(base.to_string()) }
}

/// What one detected app runs as: its image, its commands (from its own folder: `build` once per
/// revision, `run` at every start), port, health path and how it was found.
struct Fields {
    image: String,
    build: Option<String>,
    /// Whether `build` writes only inside the repo's folder (`build_keeps = "tree"`): said only
    /// for the builds this writes that way itself.
    in_tree: bool,
    run: String,
    /// What its commands need set (`env`).
    env: Vec<(&'static str, &'static str)>,
    port: u16,
    health: String,
    why: Vec<String>,
    /// Its own Dockerfile is its build (`dockerfile`, in its folder): no image or commands.
    dockerfile: bool,
}

/// The `[preview]` section for `tree`, and how it was detected; `Err` says why there's none. The
/// root first, else the folders apps-build finds an app in (a monorepo's): one is a `[preview]`
/// that `cd`s into it and watches it, several are `[[preview.services]]`, each in its own `dir`
/// (at most [`code_preview::config::MAX_SERVICES`]). A JS workspace's root (pnpm-workspace.yaml,
/// package.json's `workspaces`) is the monorepo, not its app: its folders first, the root only
/// when none is an app.
pub fn section(tree: &dyn Tree, images: bool) -> Result<(String, String), String> {
    let overrides = apps_build::Overrides::default();
    let fields = |plan: &apps_build::Plan, root: Option<&str>| fields(plan, root, images);
    let at_root = match apps_build::plan(tree, &overrides) {
        Ok(plan) if !workspace_root(tree) => return Ok(one(fields(&plan, None)?, None, Vec::new())),
        Ok(plan) => Some(plan),
        Err(apps_build::Error::NothingDetected(_)) => None,
        Err(e) => return Err(format!("couldn't tell how to build it: {e}")),
    };
    let (mut found, mut first_err) = (Vec::new(), None);
    for c in apps_build::candidates(tree).into_iter().filter(|c| code_preview::config::dir_ok(&c.root)) {
        let sub = apps_build::SubTree { inner: tree, prefix: c.root.clone() };
        match apps_build::plan(&sub, &overrides).map_err(|e| format!("{}/: {e}", c.root)).and_then(|plan| fields(&plan, Some(&c.root))) {
            Ok(f) => {
                let outside = outside(tree, &c.root);
                found.push((c.root, f, outside));
            }
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
        if found.len() == code_preview::config::MAX_SERVICES {
            break;
        }
    }
    match found.len() {
        0 => match (at_root, first_err) {
            (Some(plan), _) => Ok(one(fields(&plan, None)?, None, Vec::new())),
            (None, Some(e)) => Err(e),
            (None, None) => Err("nothing roll recognises at its root or in its folders (a package.json, requirements.txt, go.mod, index.html…)".into()),
        },
        // A folder's own Dockerfile builds with its folder as the context: a service with a `dir`.
        1 if found[0].1.dockerfile => Ok(services(found)),
        1 => {
            let (root, f, outside) = found.remove(0);
            Ok(one(f, Some(&root), outside))
        }
        _ => Ok(services(found)),
    }
}

/// Whether the tree's root is a JS workspace's (its packages are in folders).
fn workspace_root(tree: &dyn Tree) -> bool {
    tree.exists("pnpm-workspace.yaml") || tree.read("package.json").and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()).is_some_and(|p| p.get("workspaces").is_some())
}

/// One `[preview]`, its commands run from `root` when the app is in a folder, which it watches
/// with what its build reads `outside` it. At the repo's root it watches everything (no `watch`).
fn one(f: Fields, root: Option<&str>, outside: Vec<String>) -> (String, String) {
    let mut toml = String::from("[preview]\n");
    let cd = |c: &str| match root {
        Some(r) => format!("cd {r} && {c}"),
        None => c.to_string(),
    };
    keys(&mut toml, &f, f.build.as_deref().map(cd).as_deref(), &cd(&f.run));
    if let Some(r) = root {
        watch(&mut toml, format!("{r}/**"), outside);
    }
    (toml, f.why.join("; "))
}

/// `[[preview.services]]`, one per folder, named after it (each name once) and watching it with
/// what its build reads outside it.
fn services(found: Vec<(String, Fields, Vec<String>)>) -> (String, String) {
    let (mut toml, mut names, mut why) = (String::new(), Vec::<String>::new(), Vec::new());
    for (root, f, outside) in found {
        let base = crate::label_part(root.rsplit('/').next().unwrap_or(&root), 17);
        let base = if base.is_empty() { "app".to_string() } else { base };
        let name = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|n| !names.contains(n)).unwrap_or(base);
        if !toml.is_empty() {
            toml.push('\n');
        }
        toml.push_str("[[preview.services]]\n");
        toml.push_str(&format!("name = {}\ndir = {}\n", quote(&name), quote(&root)));
        keys(&mut toml, &f, f.build.as_deref(), &f.run);
        watch(&mut toml, "**".into(), outside);
        why.push(format!("{name}: {}", f.why.join(", ")));
        names.push(name);
    }
    (toml, format!("{} apps in one repo, a service each: {}", names.len(), why.join("; ")))
}

/// A service's image, build, run, port, health and env lines (`build` and `run` as they're run:
/// from the app's folder).
fn keys(toml: &mut String, f: &Fields, build: Option<&str>, run: &str) {
    if f.dockerfile {
        // The image's own command starts it.
        toml.push_str(&format!("dockerfile = \"Dockerfile\"\nport = {}\nhealth = {}\n", f.port, quote(&f.health)));
        return;
    }
    toml.push_str(&format!("image = {}\n", quote(&f.image)));
    if let Some(b) = build {
        toml.push_str(&format!("build = {}\n", quote(b)));
        if f.in_tree {
            toml.push_str("build_keeps = \"tree\"\n");
        }
    }
    toml.push_str(&format!("run = {}\nport = {}\nhealth = {}\n", quote(run), f.port, quote(&f.health)));
    if !f.env.is_empty() {
        toml.push_str(&format!("env = {{ {} }}\n", f.env.iter().map(|(k, v)| format!("{k} = {}", quote(v))).collect::<Vec<_>>().join(", ")));
    }
}

/// Where corepack's package managers and their commands go, inside the tree (a preview's tree is
/// at `/app`): `corepack enable` alone would put `pnpm` and `yarn` in the image's `/usr/local/bin`,
/// which a runtime that keeps only the tree doesn't have at the start.
const COREPACK_HOME: &str = "/app/.corepack";
const COREPACK_PATH: &str = "export PATH=/app/.corepack/bin:$PATH";
/// A virtual environment in the app's folder, first on the path: `pip install` alone would write
/// to the image's site-packages.
const VENV_PATH: &str = "export PATH=$PWD/.venv/bin:$PATH";

/// A folder app's `watch`: its folder (`own`) and what its build reads `outside` it. None when
/// that's more than a service may list, or a path is longer than a pattern may be: every push
/// rebuilds it then, rather than one keeping a build that read a path it doesn't watch.
fn watch(toml: &mut String, own: String, outside: Vec<String>) {
    let all: Vec<String> = std::iter::once(own).chain(outside).collect();
    if all.len() <= code_preview::config::MAX_WATCH && all.iter().all(|w| code_preview::config::watch_pattern_ok(w)) {
        toml.push_str(&format!("watch = [{}]\n", all.iter().map(|w| quote(w)).collect::<Vec<_>>().join(", ")));
    }
}

/// The root's files a JS build reads, watched by a folder app when its folder isn't a workspace
/// package (one is, it reads what [`apps_build::workspace_deps`] says).
const ROOT_FILES: [&str; 9] = ["package.json", "pnpm-workspace.yaml", "pnpm-lock.yaml", "package-lock.json", "yarn.lock", "bun.lock", "bun.lockb", "turbo.json", "nx.json"];

/// What the build of the app in folder `dir` reads outside it, as `watch` patterns anchored at the
/// repo's root (`/pnpm-lock.yaml`, `/packages/ui/**`): a workspace package's the workspace packages
/// it depends on and the root's manifests and lockfile (`workspace_deps`, as roll apps watches
/// one); any other folder's the root's manifests and lockfiles there are. Never the workspace's
/// whole globs: `apps/*` would rebuild every app on every app's push.
fn outside(tree: &dyn Tree, dir: &str) -> Vec<String> {
    let deps = apps_build::workspace_deps(tree, dir);
    let paths = if deps.is_empty() { ROOT_FILES.iter().filter(|f| tree.exists(f)).map(|f| f.to_string()).collect() } else { deps };
    paths.into_iter().map(|p| format!("/{p}")).collect()
}

/// What `plan` (of the app at `root`, or the repo's root) runs as.
fn fields(plan: &apps_build::Plan, root: Option<&str>, images: bool) -> Result<Fields, String> {
    let root = root.map(str::to_string);
    let what = what(plan);
    if plan.provider == Provider::Dockerfile {
        let at = root.as_deref().map(|r| format!(" in {r}/")).unwrap_or_default();
        if !images {
            return Err(format!("it builds from its own Dockerfile{at}, which this runtime can't build (it runs images): a roll apps service does, and becomes each preview's service"));
        }
        // Built once per revision into the image its starts run, on the port it exposes (roll
        // apps' reading of its EXPOSE, else $PORT's default).
        let why = vec![format!("its own Dockerfile{at}, built once per revision and started with the image's own command"), format!("it listens on {} (the Dockerfile's EXPOSE, else $PORT)", plan.port)];
        return Ok(Fields { image: String::new(), build: None, in_tree: false, run: String::new(), env: Vec::new(), port: plan.port, health: "/".into(), why, dockerfile: true });
    }
    let Some(start) = plan.start.clone().filter(|s| !s.trim().is_empty()) else {
        return Err(format!("{what}, but nothing says how to start it (a start script or command)"));
    };
    let Some(built_in) = apps_build::base_images(&plan.dockerfile).into_iter().next() else {
        return Err(format!("{what}, but no image to run it in"));
    };
    let install = plan.install.clone().filter(|s| !s.trim().is_empty());
    let build = plan.build.clone().filter(|s| !s.trim().is_empty());
    let mut why = vec![format!("{what}{}", root.as_deref().map(|r| format!(" in {r}/")).unwrap_or_default())];
    let is_static = start == apps_build::STATIC_START;
    let (image, serve) = if is_static {
        let dir = static_dir(&plan.dockerfile).unwrap_or_else(|| ".".into());
        let under = |d: &str| if d == "." { String::new() } else { format!("{d}/") };
        if install.is_none() && build.is_none() {
            // Its files as they are: busybox's httpd, as roll apps serves them.
            let at = format!("/app/{}{}", root.as_deref().map(under).unwrap_or_default(), under(&dir));
            ("busybox:1.37".to_string(), format!("httpd -f -v -p $PORT -h {}", at.trim_end_matches('/')))
        } else {
            let serve = match plan.framework.as_deref() {
                Some("vite") | Some("sveltekit") => "node_modules/.bin/vite preview --host 0.0.0.0 --port $PORT --strictPort".to_string(),
                Some("astro") => "node_modules/.bin/astro preview --host 0.0.0.0 --port $PORT".to_string(),
                _ => {
                    why.push("its built files are served by `serve`, fetched from npm when it starts".into());
                    format!("npx --yes serve@14 -s {dir} -l tcp://0.0.0.0:$PORT")
                }
            };
            (node_image(&built_in, install.as_deref()), serve)
        }
    } else {
        (node_image(&built_in, install.as_deref()), start)
    };
    why.push(format!("built and started in {image}"));
    // Installed and built once per revision (kept), started from that at every start. Written to
    // stay in the repo's folder where this knows how, and said so (`build_keeps = "tree"`), so the
    // build is kept on a runtime that keeps only the tree too: Node's package managers install
    // into `node_modules` (pnpm and yarn through corepack's commands put in the tree, on the path
    // at the build and the start, as scripts that call them need), and pip into a virtual
    // environment in the folder. Anything else is left as its tools run it, unsaid.
    let starts_with = |c: &Option<String>, with: &[&str]| c.as_deref().is_some_and(|c| with.iter().any(|w| c.starts_with(w)));
    let corepack = starts_with(&install, &["pnpm ", "yarn "]);
    let venv = starts_with(&install, &["pip install"]) && !is_static;
    let node = plan.provider == Provider::Node || starts_with(&install, &["npm ", "pnpm ", "yarn ", "bun "]);
    let mut steps: Vec<String> = Vec::new();
    let (mut env, mut serve) = (Vec::new(), serve);
    if image != "busybox:1.37" {
        if corepack {
            steps.extend([format!("mkdir -p {COREPACK_HOME}/bin"), COREPACK_PATH.to_string(), format!("corepack enable --install-directory {COREPACK_HOME}/bin")]);
            env.push(("COREPACK_HOME", COREPACK_HOME));
            serve = format!("{COREPACK_PATH} && {serve}");
        } else if venv {
            steps.extend(["python -m venv .venv".to_string(), VENV_PATH.to_string()]);
            serve = format!("{VENV_PATH} && {serve}");
        }
        steps.extend(install.into_iter().chain(build));
    }
    let build = (!steps.is_empty()).then(|| steps.join(" && "));
    let in_tree = build.is_some() && (node || venv);
    if build.is_some() && !in_tree {
        why.push("its build may install outside the repo's folder, so it's kept only where the whole image is (build_keeps = \"tree\" once it doesn't)".into());
    }
    if let Some(cmd) = &plan.suggest.pre_deploy.clone().or(plan.release.clone()) {
        why.push(format!("its migrations (`{cmd}`) go in the project's release rule"));
    }
    if !plan.variables.is_empty() {
        why.push(format!("it expects {} (the project's preview variables)", plan.variables.join(", ")));
    }
    // Ready once the app answers, never while its first start still installs: its framework's own
    // path, else its root page.
    let health = plan.suggest.health_path.clone().unwrap_or_else(|| "/".into());
    Ok(Fields { image, build, in_tree, run: serve, env, port: plan.port, health, why, dockerfile: false })
}

/// What apps-build found, said for a person: "a Next.js app (node)".
fn what(plan: &apps_build::Plan) -> String {
    let provider = serde_json::to_value(plan.provider).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    match plan.framework.as_deref() {
        Some(f) => format!("{f} ({provider})"),
        None => format!("a {provider} app"),
    }
}

/// The image a Node app's commands run in: bun's own for bun, else the one its build starts from.
fn node_image(built_in: &str, install: Option<&str>) -> String {
    if install.is_some_and(|i| i.starts_with("bun ")) { "oven/bun:1".into() } else { built_in.to_string() }
}

/// The directory a static site's files are served from, as its Dockerfile copies it to the site's
/// root (`COPY --from=build /app/dist /site`, `COPY public /site`).
fn static_dir(dockerfile: &str) -> Option<String> {
    dockerfile.lines().find_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        (w.first().is_some_and(|c| c.eq_ignore_ascii_case("COPY")) && w.len() >= 3 && w[w.len() - 1] == "/site").then(|| {
            let from = w[w.len() - 2];
            let d = from.strip_prefix("/app/").unwrap_or(from).trim_end_matches('/');
            if d.is_empty() { ".".to_string() } else { d.to_string() }
        })
    })
}

/// A TOML basic string (JSON's escapes are TOML's).
fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}
