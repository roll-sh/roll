//! Which of a repo's files, and which of their lines, a flow's page ran (docs/previews.md, "Flows
//! picked by what a change's code reaches"; Meticulous replays the sessions that cover the code a
//! change touched): main's replays in Chromium collect V8's coverage of the scripts the page ran,
//! each script naming every file its source map names, and, where the map's mappings place its
//! code, which of each file's lines are in functions that ran ([`Lines`]). A change's push then
//! keeps a flows' run's result when every file it touches since its merge base is one roll can
//! see (one the project says only the browser runs, `checks.browser_paths`, changed in place) and
//! either none of the run's flows' scripts names it while some flow's does, or every place the push
//! changes it is inside a function none of the run's flows ran ([`pick`]).
//!
//! A minifier inlines one file's code into another's (a constant, a small function) with no
//! mapping back, so a file no flow's scripts name may be anyone's, and a line with no mapping may
//! be anywhere: a change is kept by its lines only inside a function body ([`functions`], parsed
//! from the merge base's own file) whose own code the maps place and none of which ran. What the
//! page sent is its code's: bounded and checked here, never followed, and no script's source is
//! kept, only file names, a digest of each file's content and its lines' states.

use std::collections::BTreeMap;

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
/// The most lines a file's [`Lines`] may say, and the longest a flow's are in all (`lines`): past
/// either, the file's (or the flow's) are left out, so its scripts' files are its whole.
pub const MAX_LINES: usize = 1 << 20;
pub const LINES_BYTES: usize = 256 << 10;
/// The largest changed file read to see where a push changed it ([`Shape`]), and the most files a
/// push's runs read so: past either, a file their flows' scripts name is their code.
pub const SHAPE_BYTES: usize = 512 << 10;
pub const MAX_SHAPES: usize = 40;

/// What a flows' run's browser said one flow ran ([`from_browser`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Ran {
    pub flow: String,
    pub covered: Covered,
    /// Its every checkpoint's coverage was read, and every file its scripts name with it. A flow
    /// whose page broke, or whose coverage couldn't be read whole, keeps none.
    pub whole: bool,
}

/// Why the run's workers turned a flow's coverage off (`shot.js`'s `why`): its run keeps none, and
/// a change's push replays it saying so; or (`WorkerUnmapped`) only its lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Off {
    /// A worker ended between two of roll's takes of its coverage.
    WorkerEnded,
    /// A worker ran before roll could attach to it (or attaching failed).
    WorkerNotAttached,
    /// A worker's script has no source map roll could read: no lines.
    WorkerUnmapped,
    /// Workers ran more scripts than roll follows.
    TooManyWorkerScripts,
}

impl Off {
    fn parse(said: &str) -> Option<Off> {
        Some(match said {
            "worker ended" => Off::WorkerEnded,
            "worker not attached" => Off::WorkerNotAttached,
            "worker unmapped" => Off::WorkerUnmapped,
            "too many worker scripts" => Off::TooManyWorkerScripts,
            _ => return None,
        })
    }

    pub fn said(self) -> &'static str {
        match self {
            Off::WorkerEnded => "a worker ended before roll could take its coverage",
            Off::WorkerNotAttached => "a worker ran before roll could attach to it",
            Off::WorkerUnmapped => "a worker's script has no source map roll could read",
            Off::TooManyWorkerScripts => "workers ran more scripts than roll follows",
        }
    }
}

/// A flow's coverage at a main head: the files the scripts it ran name (each as [`tail`] reads
/// it, sorted), the scripts of the preview's own it ran without a source map (their paths), and,
/// for each of those files whose every naming script's map places its code and carries its
/// content, its [`Lines`] (as said: `<digest>:<runs>`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Covered {
    pub sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lines: BTreeMap<String, String>,
    /// Why workers turned its coverage off ([`Off`]): with no sources, main has none of the flow
    /// (as with no row), and a change's push says why it replays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<Off>,
}

/// What a flow's scripts' maps say of one file's lines: its content's [`digest`] (the map's
/// `sourcesContent`, so a line is the merge base's own line), and each line's state, from 1: `.`
/// none of the scripts' code is from it, `m` some is, in functions that never ran, `r` some is in a
/// function that ran. Said as the digest, `:`, then runs of a count and a state (`3.2m1r`), the
/// lines past the last run `.`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lines {
    pub digest: String,
    states: Vec<u8>,
}

impl Lines {
    pub fn parse(said: &str) -> Option<Lines> {
        let (digest, runs) = said.split_once(':')?;
        if digest.len() != 16 || !digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
            return None;
        }
        let mut states = Vec::new();
        let mut n = 0usize;
        for b in runs.bytes() {
            match b {
                b'0'..=b'9' => n = n.checked_mul(10)?.checked_add(usize::from(b - b'0')).filter(|n| *n <= MAX_LINES)?,
                b'.' | b'm' | b'r' if n > 0 && states.len() + n <= MAX_LINES => {
                    states.resize(states.len() + n, b);
                    n = 0;
                }
                _ => return None,
            }
        }
        (n == 0).then_some(Lines { digest: digest.to_string(), states })
    }

    /// Line `line`'s (from 1) state.
    pub fn at(&self, line: usize) -> u8 {
        line.checked_sub(1).and_then(|i| self.states.get(i)).copied().unwrap_or(b'.')
    }

    pub fn len(&self) -> usize {
        self.states.len()
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }
}

/// A file's content's digest as a flow's [`Lines`] say it: the first 16 hex digits of its SHA-256.
pub fn digest(content: &[u8]) -> String {
    use roll_crypto::sha2::Digest as _;
    hex::encode(&roll_crypto::sha2::Sha256::digest(content)[..8])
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
        #[serde(default)]
        lines: BTreeMap<String, String>,
        #[serde(default)]
        why: String,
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
            // A file's lines only as one name says them, of a file its scripts name, and all of a
            // flow's within their bound; else its scripts' files are its whole.
            let mut lines: BTreeMap<String, String> = BTreeMap::new();
            let mut twice = std::collections::BTreeSet::new();
            if s.lines.len() <= MAX_SOURCES && s.lines.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() <= LINES_BYTES {
                for (src, said) in &s.lines {
                    let (Ok(Some(t)), Some(_)) = (tail(src), Lines::parse(said)) else { continue };
                    if !sources.contains(&t) {
                        continue;
                    }
                    if lines.insert(t.clone(), said.clone()).is_some_and(|was| was != *said) {
                        twice.insert(t);
                    }
                }
            }
            lines.retain(|t, _| !twice.contains(t));
            let off = Off::parse(&s.why);
            let covered = if whole { Covered { sources: sources.into_iter().collect(), unmapped, lines, off } } else { Covered { off: off.filter(|o| *o != Off::WorkerUnmapped), ..Covered::default() } };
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

/// Where a push changed a file and where its functions are, at the change's merge base (the
/// revision main's coverage is of): what [`pick`] reads a file a run's flows' scripts name by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shape {
    /// The merge base's content's [`digest`].
    pub digest: String,
    pub regions: Vec<Region>,
    pub functions: Vec<Function>,
}

/// A place a push changed in a file, in the merge base's lines (from 1): lines it replaced or
/// deleted, or a point after line `n` (0: the file's start) it inserted at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Lines(usize, usize),
    After(usize),
}

impl Region {
    fn first(self) -> usize {
        match self {
            Region::Lines(a, _) => a,
            Region::After(n) => n + 1,
        }
    }
}

/// A function in a file: its whole (`lines`, from its first token's line to its last's; `span`,
/// in bytes) and its body's (`body`, lines, a `{ }` block or an arrow's expression).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Function {
    pub lines: (usize, usize),
    pub body: (usize, usize),
    pub span: (u32, u32),
}

impl Function {
    /// Whether `r` is inside its body, not on the lines its body starts or ends on.
    fn holds(&self, r: Region) -> bool {
        match r {
            Region::Lines(a, b) => self.body.0 < a && b < self.body.1,
            Region::After(n) => self.body.0 <= n && n < self.body.1,
        }
    }
}

/// Where `new` differs from `old`, in `old`'s lines (a Myers line diff): everywhere when they're
/// too different to compare.
pub fn regions(old: &str, new: &str) -> Vec<Region> {
    if !code_store::apart::comparable(old.as_bytes(), new.as_bytes()) {
        return vec![Region::Lines(1, old.lines().count())];
    }
    let patch = diffy::create_patch(old, new);
    let mut out = Vec::new();
    for h in patch.hunks() {
        let r = h.old_range();
        // Old lines before the hunk's first.
        let mut o = if r.is_empty() { r.start() } else { r.start() - 1 };
        let mut at: Option<Region> = None;
        for l in h.lines() {
            match l {
                diffy::Line::Context(_) => {
                    out.extend(at.take());
                    o += 1;
                }
                diffy::Line::Delete(_) => {
                    o += 1;
                    at = Some(match at {
                        Some(Region::Lines(a, _)) => Region::Lines(a, o),
                        _ => Region::Lines(o, o),
                    });
                }
                diffy::Line::Insert(_) => {
                    at = at.or(Some(Region::After(o)));
                }
            }
        }
        out.extend(at);
    }
    out
}

/// The functions of a JavaScript or TypeScript file (by its extension: `.js`, `.mjs`, `.cjs`,
/// `.jsx`, `.ts`, `.mts`, `.cts`, `.tsx`), or none where roll can't place them: another kind of
/// file, one that doesn't parse whole, or one with a line break a bundler may count differently
/// (a lone CR, U+2028, U+2029).
pub fn functions(path: &str, source: &str) -> Option<Vec<Function>> {
    use oxc_ast_visit::Visit;
    use oxc_span::GetSpan;
    let ext = path.rsplit_once('.').map(|(_, e)| e)?;
    if !["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"].contains(&ext) || source.len() > SHAPE_BYTES {
        return None;
    }
    if source.contains(['\u{2028}', '\u{2029}']) || source.bytes().enumerate().any(|(i, b)| b == b'\r' && source.as_bytes().get(i + 1) != Some(&b'\n')) {
        return None;
    }
    let ty = oxc_span::SourceType::from_path(path).ok()?;
    let alloc = oxc_allocator::Allocator::default();
    let parsed = oxc_parser::Parser::new(&alloc, source, ty).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return None;
    }
    let starts: Vec<u32> = std::iter::once(0).chain(source.bytes().enumerate().filter(|(_, b)| *b == b'\n').map(|(i, _)| i as u32 + 1)).collect();
    struct Found {
        starts: Vec<u32>,
        out: Vec<Function>,
    }
    impl Found {
        fn line(&self, at: u32) -> usize {
            self.starts.partition_point(|s| *s <= at)
        }
        fn add(&mut self, whole: oxc_span::Span, body: oxc_span::Span) {
            let end = |s: oxc_span::Span| s.end.saturating_sub(1).max(s.start);
            self.out.push(Function { lines: (self.line(whole.start), self.line(end(whole))), body: (self.line(body.start), self.line(end(body))), span: (whole.start, whole.end) });
        }
    }
    impl<'a> Visit<'a> for Found {
        fn visit_function(&mut self, it: &oxc_ast::ast::Function<'a>, flags: oxc_syntax::scope::ScopeFlags) {
            if let Some(body) = &it.body {
                self.add(it.span, body.span);
            }
            oxc_ast_visit::walk::walk_function(self, it, flags);
        }
        fn visit_arrow_function_expression(&mut self, it: &oxc_ast::ast::ArrowFunctionExpression<'a>) {
            self.add(it.span, it.body.span());
            oxc_ast_visit::walk::walk_arrow_function_expression(self, it);
        }
    }
    let mut found = Found { starts, out: Vec::new() };
    found.visit_program(&parsed.program);
    Some(found.out)
}

/// A changed file's [`Shape`]: `base` the merge base's content, `revisions` the others' it must be
/// read against (the push's, and the one whose result it would keep). None: one isn't text, or
/// roll can't place its functions.
pub fn shape(path: &str, base: &[u8], revisions: &[&[u8]]) -> Option<Shape> {
    let old = std::str::from_utf8(base).ok()?;
    let functions = functions(path, old)?;
    let mut changed = Vec::new();
    for new in revisions {
        changed.extend(regions(old, std::str::from_utf8(new).ok()?));
    }
    Some(Shape { digest: digest(base), regions: changed, functions })
}

/// Why a flows' run is replayed at a change's push rather than kept ([`pick`]), in plain words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Why {
    /// roll code didn't say what the change touches.
    PathsUnknown,
    TooMany(usize),
    /// Main has no coverage of this flow's steps at the change's merge base.
    NoCoverage(String),
    /// Main's replay of this flow's steps there kept none: its workers turned it off.
    Off(String, Off),
    /// The flow ran a script of the preview's own without a source map.
    NoSourceMap(String, String),
    /// The change touches a file coverage can't see ([`unseen_kind`]).
    Kind(String, &'static str),
    /// The change adds, deletes or renames a file: the build may find it (a glob, a route).
    Added(String),
    /// Outside `checks.browser_paths`: its server may run it.
    NotBrowser(String),
    /// One of the run's flows ran a script that names it.
    Reaches(String, String),
    /// No flow's scripts at the merge base name it.
    Unseen(String),
    /// One of the run's flows' scripts names it, and the push changes it (at this line) outside
    /// every function whose own code the maps place and none of the run's flows ran.
    Loose(String, usize),
}

impl Why {
    pub fn said(&self) -> String {
        match self {
            Why::PathsUnknown => "roll code didn't say which files the change touches".into(),
            Why::TooMany(n) => format!("the change touches {n} files"),
            Why::NoCoverage(f) => format!("its flow {f} has no coverage from main's replay of the same steps at the change's merge base"),
            Why::Off(f, off) => format!("its flow {f} has no coverage from main's replay of the same steps at the change's merge base: {}", off.said()),
            Why::NoSourceMap(f, u) => format!("its flow {f} ran {u} on main, which has no source map, so roll can't see whose code it is"),
            Why::Kind(p, what) => format!("the change touches {p}, {what}, which the browser's coverage can't see"),
            Why::Added(p) => format!("the change adds, deletes or renames {p}"),
            Why::NotBrowser(p) => format!("the change touches {p}, which isn't in checks.browser_paths, so the service's server may run it"),
            Why::Reaches(p, f) => format!("the change touches {p}, which its flow {f} runs"),
            Why::Unseen(p) => format!("the change touches {p}, which no flow's scripts named on main, so roll can't tell whose code it is"),
            Why::Loose(p, n) => format!("the change touches {p} at line {n}, outside any function of it that roll saw on main and none of its flows ran"),
        }
    }
}

/// The files of `files` [`pick`] would read by their lines: those one of the run's flows' scripts
/// name that it can see otherwise (in `browser`, changed in place, of no [`unseen_kind`]), at most
/// [`MAX_SHAPES`].
pub fn wanted(run: &[(&str, Option<&Covered>)], files: &[(String, bool)], browser: &[code_control::review::pattern::Pattern]) -> Vec<String> {
    files
        .iter()
        .filter(|(path, in_place)| *in_place && unseen_kind(path).is_none() && code_control::review::pattern::any_match(browser, path))
        .filter(|(path, _)| run.iter().any(|(_, c)| c.is_some_and(|c| c.sources.iter().any(|t| same_file(path, t)))))
        .map(|(path, _)| path.clone())
        .take(MAX_SHAPES)
        .collect()
}

/// Whether a change's push may keep a flows' run's result (`Ok`: none of its code is in the
/// change), from the coverage main's replays at the change's merge base left: `run`, each of the
/// run's flows' (none: main has no coverage of its steps there); `seen`, every flow's of the
/// service there; `files`, what the change touches since its merge base, each with whether it was
/// changed in place (not added, deleted or renamed); `browser`, the paths only its browser runs
/// (`checks.browser_paths.<service>`); `shapes`, the [`Shape`] of each file of [`wanted`] roll
/// could read. Every file must be one roll can see: in `browser`, changed in place, of no
/// [`unseen_kind`]. Then either no flow of the run's scripts name it and some flow's do (it's a
/// file the service's pages bundle, whose code is in another run's scripts rather than inlined
/// into this one's), or every place the push changes it is inside a function none of the run's
/// flows ran ([`inert`]).
pub fn pick(run: &[(&str, Option<&Covered>)], seen: &[&Covered], files: Option<&[(String, bool)]>, browser: &[code_control::review::pattern::Pattern], shapes: &BTreeMap<String, Shape>) -> Result<(), Why> {
    let files = files.ok_or(Why::PathsUnknown)?;
    if files.len() > MAX_CHANGED {
        return Err(Why::TooMany(files.len()));
    }
    let mut covered = Vec::with_capacity(run.len());
    for (flow, c) in run {
        let c = c.ok_or_else(|| Why::NoCoverage(flow.to_string()))?;
        if let (Some(off), true) = (c.off, c.sources.is_empty()) {
            return Err(Why::Off(flow.to_string(), off));
        }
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
            match shapes.get(path) {
                Some(shape) => inert(path, shape, &covered, seen)?,
                None => return Err(Why::Reaches(path.clone(), flow.to_string())),
            }
            continue;
        }
        if !seen.iter().any(|c| names(c, path)) {
            return Err(Why::Unseen(path.clone()));
        }
    }
    Ok(())
}

/// Whether every place `shape` says a push changed `path` is inside a function none of `run`'s
/// flows ran: a function of at least three lines whose body holds it (not on its first or last
/// line, which it may share with code outside it); whose own lines (inside it, in no function of
/// its) have some code the maps place, so its code is where they say, not inlined away; and none
/// of whose lines inside it ran. Each flow of the run whose scripts name the file must say its
/// lines, of the merge base's very content (its digest); every flow's at the merge base say
/// where the maps place code.
fn inert(path: &str, shape: &Shape, run: &[(&str, &Covered)], seen: &[&Covered]) -> Result<(), Why> {
    // Each of a coverage's line states of this file, as long as every name of it says them.
    let of = |c: &Covered| -> Option<Vec<Lines>> {
        let mut all = Vec::new();
        for t in c.sources.iter().filter(|t| same_file(path, t)) {
            let l = Lines::parse(c.lines.get(t)?)?;
            if l.digest == shape.digest {
                all.push(l);
            }
        }
        (!all.is_empty()).then_some(all)
    };
    let mut ran: BTreeMap<usize, &str> = BTreeMap::new();
    for (flow, c) in run {
        if !c.sources.iter().any(|t| same_file(path, t)) {
            continue;
        }
        let Some(lines) = of(c) else { return Err(Why::Reaches(path.to_string(), flow.to_string())) };
        for l in &lines {
            for n in 1..=l.len() {
                if l.at(n) == b'r' {
                    ran.entry(n).or_insert(flow);
                }
            }
        }
    }
    let placed: Vec<Lines> = seen.iter().filter_map(|c| of(c)).flatten().collect();
    let mapped = |n: usize| placed.iter().any(|l| l.at(n) != b'.');
    for &region in &shape.regions {
        let mut holders: Vec<&Function> = shape.functions.iter().filter(|f| f.holds(region)).collect();
        // Innermost first.
        holders.sort_by_key(|f| std::cmp::Reverse(f.span.0));
        let never_ran = |f: &Function| {
            let inside = f.lines.0 + 1..f.lines.1;
            let nested: Vec<&Function> = shape.functions.iter().filter(|g| g.span != f.span && f.span.0 <= g.span.0 && g.span.1 <= f.span.1).collect();
            let own = |n: &usize| !nested.iter().any(|g| (g.lines.0..=g.lines.1).contains(n));
            f.lines.1 >= f.lines.0 + 2 && !inside.clone().any(|n| ran.contains_key(&n)) && inside.filter(own).any(mapped)
        };
        if holders.iter().any(|f| never_ran(f)) {
            continue;
        }
        let near = holders.first().map_or(region.first()..region.first() + 1, |f| f.lines.0..f.lines.1 + 1);
        return Err(match ran.range(near).next() {
            Some((_, flow)) => Why::Reaches(path.to_string(), flow.to_string()),
            None => Why::Loose(path.to_string(), region.first()),
        });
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
        assert_eq!(ran[1].covered, Covered { sources: vec!["src/l.ts".into()], unmapped: vec!["/x.js".into()], ..Default::default() });
    }

    /// A push keeps a run only when every file it touches is one roll can see and none is its
    /// flows': each other case replays, saying why.
    #[test]
    fn a_run_is_kept_only_when_the_change_touches_none_of_its_code_and_nothing_unseen() {
        let browser: Vec<_> = ["src/**"].iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
        let checkout = Covered { sources: vec!["src/main.tsx".into(), "src/cart.ts".into()], ..Default::default() };
        let admin = Covered { sources: vec!["src/main.tsx".into(), "src/admin.ts".into()], ..Default::default() };
        let seen = [&checkout, &admin];
        let files = |f: &[(&str, bool)]| f.iter().map(|(p, m)| (p.to_string(), *m)).collect::<Vec<_>>();
        let none = BTreeMap::new();
        let pick = |run: &[(&str, Option<&Covered>)], f: &[(&str, bool)]| pick(run, &seen, Some(&files(f)), &browser, &none);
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
        let bare = Covered { sources: vec![], unmapped: vec!["/app.js".into()], ..Default::default() };
        assert_eq!(pick(&[("checkout", Some(&bare))], &[("src/admin.ts", true)]), Err(Why::NoSourceMap("checkout".into(), "/app.js".into())));
        assert_eq!(super::pick(&run, &seen, None, &browser, &none), Err(Why::PathsUnknown));
        assert_eq!(super::pick(&run, &seen, Some(&files(&[("src/admin.ts", true)])), &[], &none), Err(Why::NotBrowser("src/admin.ts".into())));
    }

    /// A cart page's component, as the merge base has it: its click handler never ran in the
    /// flow, nor did `Admin`, and `LIMIT` was inlined away by the minifier (no mapping).
    const CART: &str = "import { api } from \"./api\";\n\nexport function Cart() {\n  const items = useItems();\n  return <ul onClick={() => {\n    track(\"click\");\n    api.post(\"/clicked\");\n  }}>{items.length}</ul>;\n}\n\nexport function Admin() {\n  const users = useUsers();\n  return <p>Don't {users.length} /x/</p>;\n}\n\nexport const LIMIT = 5;\n";

    /// What a flow's scripts' maps say, a push's changes read in the merge base's lines, and where
    /// a file's functions are: the lines' states round a file's line count, a replaced, deleted or
    /// inserted line is placed where it was, and functions (arrows in JSX too) are found by
    /// parsing, never in a file whose lines a bundler may count otherwise.
    #[test]
    fn a_files_lines_and_a_pushs_changes_are_read_where_they_are() {
        let d = digest(CART.as_bytes());
        let l = Lines::parse(&format!("{d}:1r1.3r2m2r1.4m")).unwrap();
        assert_eq!((l.at(1), l.at(2), l.at(6), l.at(9), l.at(14), l.at(15), l.at(0)), (b'r', b'.', b'm', b'r', b'm', b'.', b'.'));
        for bad in ["0123:1r", &format!("{d}:0r"), &format!("{d}:3x"), &format!("{d}:1r2"), &format!("{d}:2000000m")] {
            assert_eq!(Lines::parse(bad), None, "{bad}");
        }
        let old = "a\nb\nc\nd\n";
        assert_eq!(regions(old, "a\nB\nc\nd\n"), [Region::Lines(2, 2)]);
        assert_eq!(regions(old, "a\nc\nd\n"), [Region::Lines(2, 2)]);
        assert_eq!(regions(old, "a\nb\nx\ny\nc\nd\n"), [Region::After(2)]);
        assert_eq!(regions(old, "z\na\nb\nc\nD\nE\n"), [Region::After(0), Region::Lines(4, 4)]);
        let f = functions("src/cart.tsx", CART).unwrap();
        let lines: Vec<_> = f.iter().map(|f| (f.lines, f.body)).collect();
        assert_eq!(lines, [((3, 9), (3, 9)), ((5, 8), (5, 8)), ((11, 14), (11, 14))]);
        assert_eq!(functions("src/cart.css", CART), None);
        assert_eq!(functions("src/cart.tsx", &CART.replace("\n\nexport function Admin", "\r\rexport function Admin")), None);
        assert_eq!(functions("src/cart.tsx", "export function (\n"), None);
        // A flow's lines are kept only for a file its scripts name, said once.
        let said = format!(r#"{{"checkout": {{"sources": ["webpack://shop/./src/cart.tsx"], "lines": {{"webpack://shop/./src/cart.tsx": "{d}:2m", "src/other.ts": "{d}:1r", "./src/cart.tsx": "{d}:1r"}}, "whole": true}}, "home": {{"sources": ["src/cart.tsx"], "lines": {{"src/cart.tsx": "{d}:2m"}}, "whole": true}}}}"#);
        let ran = from_browser(&said);
        assert_eq!((ran[0].covered.lines.len(), ran[1].covered.lines.get("src/cart.tsx")), (0, Some(&format!("{d}:2m"))));
    }

    /// A service with one run (its every flow) keeps it at a push that changes only the inside of
    /// functions none of its flows ran (a click handler never clicked, a page never visited), and
    /// replays it at one that changes a function that ran, a line outside every function (a
    /// constant the minifier may have inlined anywhere), or a file whose lines main's maps said of
    /// other content.
    #[test]
    fn a_single_run_service_keeps_its_run_when_the_push_changes_only_functions_its_flows_never_ran() {
        let browser: Vec<_> = ["src/**"].iter().filter_map(|p| code_control::review::pattern::Pattern::new(p)).collect();
        let d = digest(CART.as_bytes());
        let checkout = Covered { sources: vec!["src/main.tsx".into(), "src/cart.tsx".into()], lines: [("src/cart.tsx".to_string(), format!("{d}:1r1.3r2m2r1.4m"))].into(), ..Default::default() };
        let run = [("checkout", Some(&checkout))];
        let push = |new: &str, c: &Covered| {
            let shape = shape("src/cart.tsx", CART.as_bytes(), &[new.as_bytes()]).unwrap();
            pick(&[("checkout", Some(c))], &[c], Some(&[("src/cart.tsx".to_string(), true)]), &browser, &[("src/cart.tsx".to_string(), shape)].into())
        };
        assert_eq!(push(&CART.replace("useUsers()", "useUsers(1)"), &checkout), Ok(()), "a page never visited");
        assert_eq!(push(&CART.replace("\"/clicked\"", "\"/clicked/again\""), &checkout), Ok(()), "a handler never clicked");
        assert_eq!(push(&CART.replace("useItems()", "useItems(1)"), &checkout), Err(Why::Reaches("src/cart.tsx".into(), "checkout".into())));
        assert_eq!(push(&CART.replace("LIMIT = 5", "LIMIT = 6"), &checkout), Err(Why::Loose("src/cart.tsx".into(), 16)));
        assert_eq!(push(&CART.replace("}\n\nexport function Admin", "}\nboot();\nexport function Admin"), &checkout), Err(Why::Loose("src/cart.tsx".into(), 10)));
        let other = Covered { lines: [("src/cart.tsx".to_string(), format!("{}:1r1.3r2m2r1.4m", digest(b"x")))].into(), ..checkout.clone() };
        assert_eq!(push(&CART.replace("useUsers()", "useUsers(1)"), &other), Err(Why::Reaches("src/cart.tsx".into(), "checkout".into())));
        // Without its lines (no shape read), a file the run's scripts name is its code.
        assert_eq!(super::pick(&run, &[&checkout], Some(&[("src/cart.tsx".to_string(), true)]), &browser, &BTreeMap::new()), Err(Why::Reaches("src/cart.tsx".into(), "checkout".into())));
    }
}
