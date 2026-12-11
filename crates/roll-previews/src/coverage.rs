//! Which of a repo's files a flow's page ran (docs/previews.md, "Flows picked by what a change's
//! code reaches"; Meticulous replays the sessions that cover the code a change touched): main's
//! replays in Chromium collect V8's coverage of the scripts the page ran, and each script that ran
//! counts every file its source map names. A change's push then keeps a flows' run's result when
//! none of the files it touches since its merge base is one of those, and every one is a file roll
//! can see: one the project says only the browser runs (`github.browser_paths`), changed in place,
//! that some flow's scripts at the merge base name.
//!
//! Whole scripts, not lines: a minifier inlines one file's code into another's (a constant, a
//! small function), so a line that ran can come from a file whose own code never did, and a file
//! whose code was all inlined is named by no script at all, which is why a file no flow's scripts
//! name always replays. What the page sent is its code's: bounded and checked here, never
//! followed, and no script's source is kept.

use serde::{Deserialize, Serialize};

/// The most files a flow's scripts may name: past it, its run says nothing of it (it replays).
pub const MAX_SOURCES: usize = 4000;
/// The most scripts without a source map a flow's coverage keeps (one is enough to replay).
pub const MAX_UNMAPPED: usize = 20;
/// The longest file name kept.
pub const MAX_PATH: usize = 300;
/// The most a flows' run's coverage line may be (`$OUT.coverage.json`).
pub const LINE_MAX: usize = 4 << 20;
/// The main heads a flow's coverage is kept for (the newest), and the most a project keeps of it.
pub const HEADS_KEPT: usize = 5;
pub const PROJECT_BYTES: usize = 8 << 20;
/// The most files a change may touch for its flows to be picked by them: past it, all replay.
pub const MAX_CHANGED: usize = 2000;

/// What a flows' run's browser said one flow ran ([`from_browser`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ran {
    pub flow: String,
    pub covered: Covered,
    /// Its every checkpoint's coverage was read, and every file its scripts name with it. A flow
    /// whose page broke, or whose coverage couldn't be read whole, keeps none.
    pub whole: bool,
}

/// A flow's coverage at a main head: the files the scripts it ran name (each as [`tail`] reads
/// it, sorted), and the scripts of the preview's own it ran without a source map (their paths).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Covered {
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
}

/// What `shot.js` wrote of each flow's coverage (`{<flow>: {sources, unmapped, whole}}`), bounded
/// and checked: a flow with a file name roll can't read whole keeps nothing (it replays).
pub fn from_browser(line: &str) -> Vec<Ran> {
    #[derive(Deserialize)]
    struct Said {
        #[serde(default)]
        sources: Vec<String>,
        #[serde(default)]
        unmapped: Vec<String>,
        #[serde(default)]
        whole: bool,
    }
    if line.len() > LINE_MAX {
        return Vec::new();
    }
    let Ok(said) = serde_json::from_str::<std::collections::BTreeMap<String, Said>>(line) else { return Vec::new() };
    said.into_iter()
        .filter(|(flow, _)| crate::settings::state_name_ok(flow))
        .take(crate::flows::RUN_PAGES)
        .map(|(flow, s)| {
            let mut whole = s.whole && s.sources.len() <= MAX_SOURCES;
            let mut sources = std::collections::BTreeSet::new();
            for src in s.sources.iter().take(MAX_SOURCES) {
                match tail(src) {
                    Ok(Some(t)) => {
                        sources.insert(t);
                    }
                    Ok(None) => {}
                    Err(Unreadable) => whole = false,
                }
            }
            let unmapped: Vec<String> = s.unmapped.iter().filter(|u| crate::settings::page_path_ok(u)).take(MAX_UNMAPPED).cloned().collect();
            // A script it ran said to have no map that roll can't name still has none.
            if unmapped.len() < s.unmapped.len().min(MAX_UNMAPPED) {
                whole = false;
            }
            let covered = if whole { Covered { sources: sources.into_iter().collect(), unmapped } } else { Covered::default() };
            Ran { flow, covered, whole }
        })
        .collect()
}

/// A source map's name for a file roll can't read ([`tail`]).
#[derive(Debug, PartialEq, Eq)]
pub struct Unreadable;

/// A source map's name for a file as a path's tail, matched against a repo's paths by
/// [`same_file`]: its scheme and bundler namespace (`webpack://app/`), query, leading `./`, `../`
/// and `/` gone. `Ok(None)`: not a file of the repo's (a bundler's runtime, a virtual module, a
/// dependency under `node_modules`); `Err`: one roll can't read (too long, control characters),
/// which makes the flow's coverage say nothing.
pub fn tail(source: &str) -> Result<Option<String>, Unreadable> {
    // Rollup's virtual modules start with a NUL.
    if source.starts_with('\0') || source.is_empty() {
        return Ok(None);
    }
    if source.len() > MAX_PATH * 2 || source.chars().any(char::is_control) {
        return Err(Unreadable);
    }
    let s = source.split(['?', '#']).next().unwrap_or("").replace('\\', "/");
    let s = match s.find("://") {
        // `webpack://<namespace>/<path>`, `file:///<path>`, `<scheme>://<host>/<path>`.
        Some(i) if s[..i].bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)) => s[i + 3..].split_once('/').map_or("", |(_, p)| p).to_string(),
        _ => s,
    };
    if s.starts_with("webpack/") || s.starts_with("(webpack)") || s.starts_with("vite/") || s.contains("node_modules/") || s.starts_with("node_modules") {
        return Ok(None);
    }
    let mut parts: Vec<&str> = Vec::new();
    for p in s.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let t = parts.join("/");
    if t.is_empty() {
        return Ok(None);
    }
    if t.len() > MAX_PATH {
        return Err(Unreadable);
    }
    Ok(Some(t))
}

/// Whether repo path `path` may be the file a source map names as `tail`: the same, or one ends
/// with the other at a `/` (a map's names are relative to where the service builds, or absolute
/// where it built: `/app/src/x.ts`).
pub fn same_file(path: &str, tail: &str) -> bool {
    path == tail || path.strip_suffix(tail).is_some_and(|p| p.ends_with('/')) || tail.strip_suffix(path).is_some_and(|p| p.ends_with('/'))
}

/// What of a path coverage can't see, whatever the browser ran: what runs or builds, what styles
/// apply everywhere, what the data is.
pub fn unseen_kind(path: &str) -> Option<&'static str> {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let ext = name.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    let dirs: Vec<String> = path.split('/').rev().skip(1).map(str::to_ascii_lowercase).collect();
    const LOCKS: [&str; 15] = ["package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb", "deno.lock", "cargo.lock", "gemfile.lock", "poetry.lock", "pipfile.lock", "composer.lock", "go.sum", "uv.lock", "mix.lock"];
    if name == "roll.toml" {
        return Some("what runs (roll.toml)");
    }
    if LOCKS.contains(&name.as_str()) {
        return Some("a lockfile");
    }
    if ["package.json", "deno.json", "deno.jsonc", "pnpm-workspace.yaml", ".npmrc", ".nvmrc", ".node-version"].contains(&name.as_str()) {
        return Some("what the build installs");
    }
    if ext == "sql" || dirs.iter().any(|d| d == "migrations" || d == "migrate") {
        return Some("a migration");
    }
    if ["css", "scss", "sass", "less", "styl", "stylus", "pcss", "postcss"].contains(&ext) {
        return Some("a stylesheet");
    }
    if ["vue", "svelte", "astro"].contains(&ext) {
        return Some("a component with styles of its own");
    }
    if ["html", "htm"].contains(&ext) {
        return Some("a page template");
    }
    let config = name.starts_with("dockerfile")
        || name.ends_with(".dockerfile")
        || name.starts_with("docker-compose")
        || name.starts_with("compose.")
        || name == "procfile"
        || name.starts_with(".env")
        || name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || name.contains(".config.")
        || (name.starts_with('.') && name.ends_with("rc"))
        || name.starts_with(".babelrc")
        || name.starts_with(".swcrc")
        || name.starts_with(".postcssrc");
    config.then_some("build or run configuration")
}

/// Why a flows' run is replayed at a change's push rather than kept ([`pick`]), in plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// roll code didn't say what the change touches.
    PathsUnknown,
    TooMany(usize),
    /// Main has no coverage of this flow's steps at the change's merge base.
    NoCoverage(String),
    /// The flow ran a script of the preview's own without a source map.
    NoSourceMap(String, String),
    /// The change touches a file coverage can't see ([`unseen_kind`]).
    Kind(String, &'static str),
    /// The change adds, deletes or renames a file: the build may find it (a glob, a route).
    Added(String),
    /// Outside `github.browser_paths`: its server may run it.
    NotBrowser(String),
    /// One of the run's flows ran a script that names it.
    Reaches(String, String),
    /// No flow's scripts at the merge base name it.
    Unseen(String),
}

impl Why {
    pub fn said(&self) -> String {
        match self {
            Why::PathsUnknown => "roll code didn't say which files the change touches".into(),
            Why::TooMany(n) => format!("the change touches {n} files"),
            Why::NoCoverage(f) => format!("its flow {f} has no coverage from main's replay of the same steps at the change's merge base"),
            Why::NoSourceMap(f, u) => format!("its flow {f} ran {u} on main, which has no source map, so roll can't see whose code it is"),
            Why::Kind(p, what) => format!("the change touches {p}, {what}, which the browser's coverage can't see"),
            Why::Added(p) => format!("the change adds, deletes or renames {p}"),
            Why::NotBrowser(p) => format!("the change touches {p}, which isn't in github.browser_paths, so the service's server may run it"),
            Why::Reaches(p, f) => format!("the change touches {p}, which its flow {f} runs"),
            Why::Unseen(p) => format!("the change touches {p}, which no flow's scripts named on main, so roll can't tell whose code it is"),
        }
    }
}

/// Whether a change's push may keep a flows' run's result (`Ok`: none of its code is in the
/// change), from the coverage main's replays at the change's merge base left: `run`, each of the
/// run's flows' (none: main has no coverage of its steps there); `seen`, every flow's of the
/// service there; `files`, what the change touches since its merge base, each with whether it was
/// changed in place (not added, deleted or renamed); `browser`, the paths only its browser runs
/// (`github.browser_paths.<service>`). A file a flow's script names is that flow's code, whichever
/// line of it ran; every other file must be one roll can see: in `browser`, changed in place, of no
/// [`unseen_kind`], and named by some flow's scripts, so it's a file the service's pages bundle
/// rather than one whose code went into another's (or the server's) where coverage can't follow.
pub fn pick(run: &[(&str, Option<&Covered>)], seen: &[&Covered], files: Option<&[(String, bool)]>, browser: &[code_control::review::pattern::Pattern]) -> Result<(), Why> {
    let files = files.ok_or(Why::PathsUnknown)?;
    if files.len() > MAX_CHANGED {
        return Err(Why::TooMany(files.len()));
    }
    let mut covered = Vec::with_capacity(run.len());
    for (flow, c) in run {
        let c = c.ok_or_else(|| Why::NoCoverage(flow.to_string()))?;
        if let Some(u) = c.unmapped.first() {
            return Err(Why::NoSourceMap(flow.to_string(), u.clone()));
        }
        covered.push((*flow, c));
    }
    let names = |c: &Covered, path: &str| c.sources.iter().any(|t| same_file(path, t));
    for (path, in_place) in files {
        if let Some(what) = unseen_kind(path) {
            return Err(Why::Kind(path.clone(), what));
        }
        if !in_place {
            return Err(Why::Added(path.clone()));
        }
        if !code_control::review::pattern::any_match(browser, path) {
            return Err(Why::NotBrowser(path.clone()));
        }
        if let Some((flow, _)) = covered.iter().find(|(_, c)| names(c, path)) {
            return Err(Why::Reaches(path.clone(), flow.to_string()));
        }
        if !seen.iter().any(|c| names(c, path)) {
            return Err(Why::Unseen(path.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A source map's names, whichever bundler wrote them, are read as the tails of repo paths:
    /// webpack's namespace and loaders' queries go, Vite's `../../` and an absolute build path
    /// are tails, and what isn't the repo's (a runtime, `node_modules`, a virtual module) is none.
    #[test]
    fn a_source_maps_names_read_as_repo_paths() {
        let t = |s: &str| tail(s).unwrap();
        assert_eq!(t("webpack://shop/./src/pages/Cart.tsx"), Some("src/pages/Cart.tsx".into()));
        assert_eq!(t("webpack:///./src/x.vue?vue&type=script"), Some("src/x.vue".into()));
        assert_eq!(t("../../src/main.tsx"), Some("src/main.tsx".into()));
        assert_eq!(t("/app/web/src/a/../b.ts"), Some("app/web/src/b.ts".into()));
        assert_eq!(t("file:///app/src/b.ts"), Some("app/src/b.ts".into()));
        for none in ["webpack/runtime/define property getters", "webpack://shop/webpack/bootstrap", "../node_modules/react/index.js", "\0vite/preload-helper", "vite/modulepreload-polyfill"] {
            assert_eq!(t(none), None, "{none}");
        }
        assert!(tail(&"a/".repeat(400)).is_err() && tail("src/\u{1b}x.ts").is_err());
        assert!(same_file("web/src/main.tsx", "src/main.tsx") && same_file("src/b.ts", "app/src/b.ts"));
        assert!(!same_file("server/main.tsx", "src/main.tsx") && !same_file("xsrc/main.tsx", "src/main.tsx"));
        // A flow whose page named a file roll can't read keeps no coverage.
        let ran = from_browser(r#"{"checkout": {"sources": ["src/a.ts", "src/\u001bb.ts"], "whole": true}, "login": {"sources": ["src/l.ts"], "unmapped": ["/x.js"], "whole": true}}"#);
        assert_eq!(ran.iter().map(|r| (r.flow.as_str(), r.whole)).collect::<Vec<_>>(), [("checkout", false), ("login", true)]);
        assert_eq!(ran[1].covered, Covered { sources: vec!["src/l.ts".into()], unmapped: vec!["/x.js".into()] });
    }

    /// A push keeps a run only when every file it touches is one roll can see and none is its
    /// flows': each other case replays, saying why.
    #[test]
    fn a_run_is_kept_only_when_the_change_touches_none_of_its_code_and_nothing_unseen() {
        let browser: Vec<_> = ["src/**"].iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
        let checkout = Covered { sources: vec!["src/main.tsx".into(), "src/cart.ts".into()], unmapped: vec![] };
        let admin = Covered { sources: vec!["src/main.tsx".into(), "src/admin.ts".into()], unmapped: vec![] };
        let seen = [&checkout, &admin];
        let files = |f: &[(&str, bool)]| f.iter().map(|(p, m)| (p.to_string(), *m)).collect::<Vec<_>>();
        let pick = |run: &[(&str, Option<&Covered>)], f: &[(&str, bool)]| pick(run, &seen, Some(&files(f)), &browser);
        let run = [("checkout", Some(&checkout))];
        assert_eq!(pick(&run, &[("src/admin.ts", true)]), Ok(()));
        assert_eq!(pick(&run, &[("src/admin.ts", true), ("src/cart.ts", true)]), Err(Why::Reaches("src/cart.ts".into(), "checkout".into())));
        assert_eq!(pick(&run, &[("src/settings.ts", true)]), Err(Why::Unseen("src/settings.ts".into())));
        assert_eq!(pick(&run, &[("src/admin2.ts", false)]), Err(Why::Added("src/admin2.ts".into())));
        assert_eq!(pick(&run, &[("api/orders.ts", true)]), Err(Why::NotBrowser("api/orders.ts".into())));
        assert_eq!(pick(&run, &[("src/admin.css", true)]), Err(Why::Kind("src/admin.css".into(), "a stylesheet")));
        assert_eq!(pick(&run, &[("pnpm-lock.yaml", true)]), Err(Why::Kind("pnpm-lock.yaml".into(), "a lockfile")));
        assert_eq!(pick(&run, &[("roll.toml", true)]).map_err(|w| w.said()), Err("the change touches roll.toml, what runs (roll.toml), which the browser's coverage can't see".into()));
        assert_eq!(pick(&[("checkout", None)], &[("src/admin.ts", true)]), Err(Why::NoCoverage("checkout".into())));
        let bare = Covered { sources: vec![], unmapped: vec!["/app.js".into()] };
        assert_eq!(pick(&[("checkout", Some(&bare))], &[("src/admin.ts", true)]), Err(Why::NoSourceMap("checkout".into(), "/app.js".into())));
        assert_eq!(super::pick(&run, &seen, None, &browser), Err(Why::PathsUnknown));
        assert_eq!(super::pick(&run, &seen, Some(&files(&[("src/admin.ts", true)])), &[]), Err(Why::NotBrowser("src/admin.ts".into())));
    }
}
