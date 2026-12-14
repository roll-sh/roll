//! A `[preview]` section suggested for a repo whose `roll.toml` has none (Vercel's, Netlify's and
//! Render's framework detection at import): roll apps' detector (`apps_build::plan`) read on the
//! repo's default branch, turned into the image, `run`, port, health path and `watch` a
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

/// What to suggest for `repo` from its tree at `base` (its default branch's head).
pub fn for_tree(repo: &str, base: &str, tree: &dyn Tree) -> RepoSuggestion {
    let existing = match tree.read(FILE) {
        None => None,
        Some(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Some(text),
            Err(_) => return RepoSuggestion::none(repo, format!("its {FILE} isn't UTF-8 text")),
        },
    };
    if let Some(text) = &existing {
        match RollToml::parse(text) {
            Ok(RollToml { preview: Some(_), .. }) => return RepoSuggestion::none(repo, format!("its {FILE} has a [preview] already")),
            Ok(_) => {}
            Err(e) => return RepoSuggestion::none(repo, format!("its {FILE} doesn't parse, so nothing is added to it: {e}")),
        }
    }
    let (toml, why) = match section(tree) {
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
        Ok(RollToml { preview: Some(_), .. }) => {}
        Ok(_) => return RepoSuggestion::none(repo, "the suggested section didn't read as a [preview]"),
        Err(e) => return RepoSuggestion::none(repo, format!("the suggested section doesn't parse: {e}")),
    }
    RepoSuggestion { repo: repo.to_string(), toml: Some(toml), why, base: Some(base.to_string()) }
}

/// The `[preview]` section for `tree`, and how it was detected; `Err` says why there's none. The
/// root first, else the first folder apps-build finds an app in (a monorepo's), which the service
/// then builds in and watches.
pub fn section(tree: &dyn Tree) -> Result<(String, String), String> {
    let overrides = apps_build::Overrides::default();
    let (plan, root) = match apps_build::plan(tree, &overrides) {
        Ok(p) => (p, None),
        Err(apps_build::Error::NothingDetected(_)) => {
            let Some(c) = apps_build::candidates(tree).into_iter().next() else {
                return Err("nothing roll recognises at its root or in its folders (a package.json, requirements.txt, go.mod, index.html…)".into());
            };
            let sub = apps_build::SubTree { inner: tree, prefix: c.root.clone() };
            (apps_build::plan(&sub, &overrides).map_err(|e| format!("{}/: {e}", c.root))?, Some(c.root))
        }
        Err(e) => return Err(format!("couldn't tell how to build it: {e}")),
    };
    let what = what(&plan);
    if plan.provider == Provider::Dockerfile {
        return Err(format!(
            "it builds from its own Dockerfile{}, which [preview] doesn't build (it runs an image): a roll apps service does, and becomes each preview's service",
            root.as_deref().map(|r| format!(" in {r}/")).unwrap_or_default()
        ));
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
    let (image, serve) = if start == apps_build::STATIC_START {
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
    let mut steps: Vec<String> = Vec::new();
    if let Some(r) = &root {
        steps.push(format!("cd {r}"));
    }
    if install.as_deref().is_some_and(|i| i.starts_with("pnpm ") || i.starts_with("yarn ")) {
        steps.push("corepack enable".into());
    }
    if image != "busybox:1.37" {
        steps.extend(install.into_iter().chain(build));
    }
    steps.push(serve);
    if let Some(cmd) = &plan.suggest.pre_deploy.clone().or(plan.release.clone()) {
        why.push(format!("its migrations (`{cmd}`) go in the project's release rule"));
    }
    if !plan.variables.is_empty() {
        why.push(format!("it expects {} (the project's preview variables)", plan.variables.join(", ")));
    }
    let mut toml = String::from("[preview]\n");
    let line = |toml: &mut String, k: &str, v: &str| toml.push_str(&format!("{k} = {}\n", quote(v)));
    line(&mut toml, "image", &image);
    line(&mut toml, "run", &steps.join(" && "));
    toml.push_str(&format!("port = {}\n", plan.port));
    if let Some(h) = &plan.suggest.health_path {
        line(&mut toml, "health", h);
    }
    if let Some(r) = &root {
        toml.push_str(&format!("watch = [{}]\n", quote(&format!("{r}/**"))));
    }
    Ok((toml, why.join("; ")))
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
