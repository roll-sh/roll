//! A running Vercel project ([`vercel_project_to_toml`]) or Netlify site
//! ([`netlify_site_to_toml`]) as roll.toml, from what each platform's REST API answers about it
//! and from the checkout the import runs in: a project's settings live on the platform, while its
//! `vercel.json`, `netlify.toml`, `_redirects`, middleware and functions live in the repository,
//! where roll's build reads them again at each deploy (`site_configs`, `edge`, `functions`). It's
//! given the variables' names only, so no value can reach roll.toml or a note.

use super::{Out, domain_notes, env_name, err, name_of, plain, run_of};
use crate::Tree;
use crate::project::ProjectError;
use serde_json::Value as Json;
use toml::{Table, Value};

/// Vercel's own variables and what to do instead (docs/apps/moving-from.md, "Vercel", lists the
/// same): `""` for one with nothing in its place.
pub const VERCEL_OWN: [(&str, &str); 14] = [
    ("VERCEL", "read ROLL_SERVICE (set in every roll instance) instead"),
    ("VERCEL_ENV", "read ROLL_ENVIRONMENT (the environment's name, so a preview isn't the word preview) instead"),
    ("VERCEL_URL", "read ROLL_PUBLIC_URL (a URL with its scheme, not a hostname) instead"),
    ("VERCEL_BRANCH_URL", "read ROLL_PUBLIC_URL instead"),
    ("VERCEL_PROJECT_PRODUCTION_URL", "read production's ROLL_PUBLIC_URL instead"),
    ("VERCEL_DEPLOYMENT_ID", "read ROLL_DEPLOYMENT instead"),
    ("VERCEL_REGION", ""),
    ("VERCEL_GIT_PROVIDER", ""),
    ("VERCEL_GIT_REPO_SLUG", ""),
    ("VERCEL_GIT_COMMIT_SHA", "read ROLL_GIT_COMMIT instead"),
    ("VERCEL_GIT_COMMIT_REF", "read ROLL_GIT_BRANCH instead"),
    ("VERCEL_GIT_COMMIT_MESSAGE", ""),
    ("VERCEL_GIT_COMMIT_AUTHOR_LOGIN", ""),
    ("VERCEL_GIT_PULL_REQUEST_ID", ""),
];

/// Netlify's own variables and what to do instead (docs/apps/moving-from.md, "Netlify", lists the
/// same): `""` for one with nothing in its place. The last ones are Netlify's build settings,
/// which roll's build reads from the tree.
pub const NETLIFY_OWN: [(&str, &str); 23] = [
    ("NETLIFY", "read ROLL_SERVICE (set in every roll instance) instead"),
    ("URL", "read ROLL_PUBLIC_URL (the environment's roll URL, never a custom domain) instead"),
    ("DEPLOY_URL", "read ROLL_PUBLIC_URL instead"),
    ("DEPLOY_PRIME_URL", "read ROLL_PUBLIC_URL instead"),
    ("CONTEXT", "read ROLL_ENVIRONMENT instead"),
    ("SITE_NAME", "read ROLL_SERVICE instead"),
    ("SITE_ID", "read ROLL_SERVICE_ID instead"),
    ("DEPLOY_ID", "read ROLL_DEPLOYMENT instead"),
    ("BUILD_ID", "read ROLL_DEPLOYMENT instead"),
    ("BRANCH", "read ROLL_GIT_BRANCH instead"),
    ("HEAD", "read ROLL_GIT_BRANCH instead"),
    ("COMMIT_REF", "read ROLL_GIT_COMMIT instead"),
    ("CACHED_COMMIT_REF", ""),
    ("PULL_REQUEST", ""),
    ("REVIEW_ID", ""),
    ("REPOSITORY_URL", "read ROLL_GIT_URL (a Git URL service's) instead"),
    ("NETLIFY_IMAGES_CDN_DOMAIN", ""),
    ("NODE_VERSION", "a build setting: roll's build reads engines.node in package.json, or .nvmrc"),
    ("NPM_FLAGS", "a build setting: build.install in roll.toml sets the install command"),
    ("YARN_FLAGS", "a build setting: build.install in roll.toml sets the install command"),
    ("PNPM_FLAGS", "a build setting: build.install in roll.toml sets the install command"),
    ("NETLIFY_USE_YARN", "a build setting: roll's build installs with the package manager whose lockfile it finds"),
    ("NETLIFY_USE_PNPM", "a build setting: roll's build installs with the package manager whose lockfile it finds"),
];

/// What became of a variable's value on the way here. Never the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VarState {
    /// Read: it goes to `--vars-out`'s file unless it's the platform's own.
    Read,
    /// The platform never answers its value (Vercel's sensitive, Netlify's secret).
    Hidden,
    /// Vercel's legacy secret (`@name`): the value is the secret's, which no API answers.
    Legacy,
    /// Set only for one branch on the platform, not the whole target.
    Branch,
    /// What the platform sets itself (Vercel's `system` variables).
    System,
}

/// A variable of the target that was read: its name and what became of its value.
pub struct SiteVar<'a> {
    pub name: &'a str,
    pub state: VarState,
}

/// A running Vercel project, as Vercel's REST API answers each of these.
pub struct VercelLive<'a> {
    /// `GET /v9/projects/{idOrName}`.
    pub project: &'a Json,
    /// `GET /v9/projects/{id}/domains`'s `domains`.
    pub domains: &'a [Json],
    /// `GET /v10/projects/{id}/env`'s variables of `target`.
    pub vars: &'a [SiteVar<'a>],
    /// `production`, `preview` or `development`: the one whose variables were read.
    pub target: &'a str,
    /// The directory the import runs in: the repository's checkout, if it is one.
    pub checkout: Option<&'a dyn Tree>,
}

/// A running Netlify site, as Netlify's REST API answers each of these.
pub struct NetlifyLive<'a> {
    /// `GET /sites/{site_id}`.
    pub site: &'a Json,
    /// `GET /accounts/{account_id}/env?site_id=`'s variables, for `target`.
    pub vars: &'a [SiteVar<'a>],
    pub target: &'a str,
    pub checkout: Option<&'a dyn Tree>,
}

/// What a Vercel project or a Netlify site becomes: one service.
pub struct SiteImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// The service's name in roll.toml.
    pub name: String,
    /// The variables that were read but stay out of the `.env` file: the platform's own, `PORT`,
    /// and names a `.env` file can't hold. Each has a note saying why.
    pub left_out: Vec<String>,
}

/// How a project runs on roll, as far as its settings and its package say.
enum Shape {
    /// A framework roll builds and runs as a server (Next.js): a web service with no output dir.
    Server(String),
    /// Files a build writes, served as a static site from the output directory.
    Static,
    /// Either, as roll's build detects from the tree (Astro, Angular, a framework roll doesn't
    /// know by name).
    Detect(String),
}

/// Vercel's framework presets roll builds as a server, with their names.
const VERCEL_SERVERS: [(&str, &str); 21] = [
    ("nextjs", "Next.js"),
    ("remix", "Remix"),
    ("react-router", "React Router"),
    ("nuxtjs", "Nuxt"),
    ("sveltekit", "SvelteKit"),
    ("sveltekit-1", "SvelteKit"),
    ("solidstart", "SolidStart"),
    ("solidstart-1", "SolidStart"),
    ("redwoodjs", "RedwoodJS"),
    ("blitzjs", "Blitz"),
    ("hydrogen", "Hydrogen"),
    ("express", "Express"),
    ("hono", "Hono"),
    ("fastify", "Fastify"),
    ("koa", "Koa"),
    ("nestjs", "NestJS"),
    ("nitro", "Nitro"),
    ("h3", "h3"),
    ("elysia", "Elysia"),
    ("fastapi", "FastAPI"),
    ("flask", "Flask"),
];

/// Vercel's framework presets whose build writes files only.
const VERCEL_STATIC: [&str; 27] = [
    "vite", "create-react-app", "gatsby", "hugo", "jekyll", "eleventy", "docusaurus", "docusaurus-2", "vitepress", "vuepress", "hexo", "zola", "gridsome", "vue", "svelte", "preact", "ember", "storybook", "parcel",
    "brunch", "middleman", "polymer", "scully", "stencil", "ionic-react", "ionic-angular", "umijs",
];

/// The server framework the package in `tree` depends on, by its name, if it has one.
fn server_dep(tree: &dyn Tree) -> Option<&'static str> {
    let pkg: Json = serde_json::from_slice(&tree.read("package.json")?).ok()?;
    let has = |d: &str| ["dependencies", "devDependencies"].iter().any(|k| pkg[k].get(d).is_some());
    if has("next") {
        Some("Next.js")
    } else if has("nuxt") {
        Some("Nuxt")
    } else if has("@remix-run/node") || has("@remix-run/dev") {
        Some("Remix")
    } else if has("@sveltejs/kit") && !has("@sveltejs/adapter-static") {
        Some("SvelteKit")
    } else {
        None
    }
}

/// What roll's build needs said for a server framework a platform's adapter ran.
fn adapter_note(name: &str, tree: Option<&dyn Tree>) -> Option<String> {
    let pkg: Json = serde_json::from_slice(&tree?.read("package.json")?).ok()?;
    let has = |d: &str| ["dependencies", "devDependencies"].iter().any(|k| pkg[k].get(d).is_some());
    if has("@sveltejs/kit") && !has("@sveltejs/adapter-node") && !has("@sveltejs/adapter-static") {
        return Some(format!("{name}: SvelteKit runs on roll with @sveltejs/adapter-node (`node build`): switch to it from the platform's adapter"));
    }
    if has("astro") && !has("@astrojs/node") && (has("@astrojs/vercel") || has("@astrojs/netlify")) {
        return Some(format!("{name}: Astro with the platform's adapter: roll builds it as a static site in dist, or as a server with @astrojs/node (switch to it for server rendering)"));
    }
    None
}

/// A command from a platform's settings, as roll.toml takes one.
fn command(v: &Json) -> Option<String> {
    v.as_str().map(str::trim).filter(|c| !c.is_empty() && c.len() <= 2000 && !c.contains('\0')).map(str::to_string)
}

/// A directory from a platform's settings, inside the repository (`./web/` is `web`); `""` for
/// the root, `None` for one that isn't inside it.
fn dir_of(v: &str) -> Option<String> {
    let d = v.trim().trim_start_matches("./").trim_end_matches('/');
    match d {
        "" | "." => Some(String::new()),
        d => crate::tree::plain(d).then(|| d.to_string()),
    }
}

/// `tree`'s directory `dir` (`""`: the tree itself).
fn sub<'a>(tree: &'a dyn Tree, dir: &str) -> Box<dyn Tree + 'a> {
    struct Whole<'a>(&'a dyn Tree);
    impl Tree for Whole<'_> {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            self.0.read(path)
        }
        fn exists(&self, path: &str) -> bool {
            self.0.exists(path)
        }
        fn list(&self, dir: &str) -> Vec<String> {
            self.0.list(dir)
        }
    }
    if dir.is_empty() { Box::new(Whole(tree)) } else { Box::new(crate::SubTree { inner: tree, prefix: dir.to_string() }) }
}

fn text_of(tree: &dyn Tree, path: &str) -> Option<String> {
    tree.read(path).and_then(|b| String::from_utf8(b).ok())
}

/// What one platform's variables say, as notes: the platform's own and `PORT` (left out, and
/// answered), and each one whose value wasn't read. `own` is [`VERCEL_OWN`] or [`NETLIFY_OWN`].
fn var_notes(platform: &str, service: &str, target: &str, vars: &[SiteVar<'_>], own: &[(&str, &str)], hidden: &str, out: &mut Out) -> Vec<String> {
    let mut left_out = Vec::new();
    let mut unreadable = 0;
    let mut by_hand = Vec::new();
    for v in vars {
        let k = v.name;
        if !env_name(k) {
            if v.state == VarState::Read {
                unreadable += 1;
                left_out.push(k.to_string());
            }
            continue;
        }
        match v.state {
            VarState::Hidden => by_hand.push(format!("{k} ({hidden})")),
            VarState::Legacy => by_hand.push(format!("{k} (a legacy Vercel secret, @…, whose value no API answers)")),
            VarState::Branch => out.notes.push(format!("{service}: {k} is set for one branch only on {platform}, not for {target} as a whole: it isn't in the file")),
            VarState::System | VarState::Read => {
                let note = if k == "PORT" {
                    Some(format!("{service}: PORT: left out of the variables: roll sets it, and the app listens on it"))
                } else {
                    own.iter().find(|(n, _)| *n == k).map(|(_, to)| match *to {
                        "" => format!("{service}: {k}: {platform}'s own, left out of the variables: nothing replaces it"),
                        to => format!("{service}: {k}: {platform}'s own, left out of the variables: {to}"),
                    })
                };
                match (note, v.state) {
                    (Some(n), _) => {
                        out.notes.push(n);
                        left_out.push(k.to_string());
                    }
                    (None, VarState::System) => {
                        out.notes.push(format!("{service}: {k}: set by {platform} itself, left out of the variables"));
                        left_out.push(k.to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    if !by_hand.is_empty() {
        let (they, each) = if by_hand.len() == 1 { ("it isn't", "add it") } else { ("they aren't", "add each") };
        out.notes.push(format!("{service}: {platform} doesn't answer the value of {}: {they} in the file; {each} to it by hand before `roll apps vars --from-file`", by_hand.join(", ")));
    }
    if unreadable > 0 {
        out.notes.push(format!("{service}: {unreadable} variable(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
    }
    left_out
}

/// The app's entry: its root, build settings and output directory as `shape` says.
fn app_entry(out: &mut Out, name: &str, root: &str, shape: &Shape, install: Option<String>, build: Option<String>, output: Option<&str>) -> Result<(), ProjectError> {
    let t = out.app(name)?;
    t.insert("type".into(), Value::String("web".into()));
    t.insert("root".into(), Value::String(if root.is_empty() { ".".into() } else { root.into() }));
    let mut b = Table::new();
    if let Some(c) = install {
        b.insert("install".into(), Value::String(c));
    }
    if let Some(c) = build {
        b.insert("build".into(), Value::String(c));
    }
    if let (Shape::Static, Some(d)) = (shape, output.filter(|d| !d.is_empty())) {
        b.insert("output".into(), Value::String(d.into()));
    }
    if !b.is_empty() {
        t.insert("build".into(), Value::Table(b));
    }
    Ok(())
}

/// The notes on `shape`: what roll runs, and what the platform's output directory becomes.
fn shape_notes(name: &str, shape: &Shape, output: Option<&str>, notes: &mut Vec<String>) {
    match shape {
        Shape::Server(fw) => {
            notes.push(format!("{name}: {fw}: a web service that runs its server (roll builds and starts it)"));
            if let Some(d) = output.filter(|d| !d.is_empty()) {
                notes.push(format!("{name}: its output directory ({}) isn't carried over: a server isn't served from one", plain(d)));
            }
        }
        Shape::Static => notes.push(match output.filter(|d| !d.is_empty()) {
            Some(d) => format!("{name}: a static site: its build's files in {} are served (build.output)", plain(d)),
            None => format!("{name}: a static site: roll's build detects where its files are (build.output sets it)"),
        }),
        Shape::Detect(fw) => notes.push(format!("{name}: {}: roll's build detects whether it's a server or a static site from the tree{}", plain(fw), match output.filter(|d| !d.is_empty()) {
            Some(d) => format!(" (its output directory, {}, isn't carried over: build.output makes it a static site in that directory)", plain(d)),
            None => String::new(),
        })),
    }
}

/// A running Vercel project as roll.toml: one web service with its root directory, install and
/// build commands, and output directory (a static site's), the crons Vercel runs that the
/// checkout's vercel.json doesn't declare as `run.schedules` calling the same paths, and a note
/// for everything else: each domain with the command that adds it, the framework, Node version
/// and region, vercel.json's rules, middleware and functions, and the variables that are Vercel's
/// own or whose values Vercel doesn't answer.
pub fn vercel_project_to_toml(v: &VercelLive<'_>) -> Result<SiteImport, ProjectError> {
    let p = v.project;
    let shown = plain(p["name"].as_str().unwrap_or(""));
    let name = name_of(&shown);
    if name.is_empty() {
        return Err(err(format!("{shown:?} has no name roll can use (a-z, 0-9 and -)")));
    }
    let mut out = Out::default();
    let mut notes = Vec::new();
    let root = match p["rootDirectory"].as_str().map(dir_of) {
        None => String::new(),
        Some(Some(r)) => r,
        Some(None) => {
            notes.push(format!("{name}: its root directory on Vercel isn't a folder inside the repository: set root"));
            String::new()
        }
    };
    let tree = v.checkout.map(|t| sub(t, &root));
    let tree = tree.as_deref().filter(|t| t.exists("package.json") || t.exists("vercel.json"));
    let framework = p["framework"].as_str().filter(|f| !f.is_empty());
    let shape = match framework {
        Some(f) => match VERCEL_SERVERS.iter().find(|(k, _)| *k == f) {
            Some((_, label)) => Shape::Server(label.to_string()),
            None if VERCEL_STATIC.contains(&f) => Shape::Static,
            None => Shape::Detect(f.to_string()),
        },
        // "Other": what the package depends on, else files.
        None => match tree.and_then(server_dep) {
            Some(fw) => Shape::Server(fw.into()),
            None => Shape::Static,
        },
    };
    let output = p["outputDirectory"].as_str().filter(|d| !d.trim().is_empty());
    let output_dir = match output.map(dir_of) {
        Some(Some(d)) => Some(d),
        Some(None) => {
            notes.push(format!("{name}: its output directory on Vercel isn't a folder inside its root: set build.output"));
            None
        }
        None => None,
    };
    app_entry(&mut out, &name, &root, &shape, command(&p["installCommand"]), command(&p["buildCommand"]), output_dir.as_deref())?;
    shape_notes(&name, &shape, output_dir.as_deref(), &mut notes);
    notes.extend(adapter_note(&name, tree));
    if let Some(c) = command(&p["devCommand"]) {
        notes.push(format!("{name}: its development command ({}) runs here with the environment's variables as `roll apps dev -s {name} -- {}`", plain(&c), plain(&c)));
    }
    if let Some(n) = p["nodeVersion"].as_str().filter(|n| !n.is_empty()) {
        notes.push(format!("{name}: Node {} on Vercel isn't carried over: roll's build reads engines.node in package.json, or .nvmrc", plain(n)));
    }
    let regions: Vec<String> = p["resourceConfig"]["functionDefaultRegions"].as_array().into_iter().flatten().filter_map(Json::as_str).chain(p["serverlessFunctionRegion"].as_str()).map(plain).collect();
    if let Some(r) = regions.first() {
        notes.push(format!("{name}: its functions' region on Vercel ({r}) isn't carried over: roll runs in one region"));
    }
    if p["commandForIgnoringBuildStep"].as_str().is_some_and(|c| !c.trim().is_empty()) {
        notes.push(format!("{name}: its ignored build step isn't carried over: `watch` in its root's roll.toml [app] names the paths a push must touch to deploy"));
    }
    if !p["passwordProtection"].is_null() || !p["ssoProtection"].is_null() || p["trustedIps"].is_object() {
        notes.push(format!("{name}: its deployment protection on Vercel isn't carried over: on roll it answers everyone until you set its environment's access rules"));
    }
    // The checkout: vercel.json (its rules and crons come with every build), middleware, api/.
    let vercel_json = tree.and_then(|t| text_of(t, "vercel.json"));
    let file_crons = vercel_json.as_deref().map(crate::site_configs::vercel_crons).unwrap_or_default();
    match tree {
        None => notes.push(format!("{name}: no package.json or vercel.json in {} here: run the import in the project's checkout to read its vercel.json, middleware and functions", if root.is_empty() { "this directory".into() } else { root.clone() })),
        Some(t) => {
            if let Some(text) = &vercel_json {
                let rules = crate::site_configs::from_vercel(text);
                if !rules.redirects.is_empty() || !rules.headers.is_empty() || !rules.site.is_empty() {
                    notes.push(match shape {
                        Shape::Server(_) => format!("{name}: vercel.json's redirects, rewrites and headers apply to a static site on roll: {name} is a server, so they belong in the framework's own config"),
                        _ => format!("{name}: vercel.json's redirects, rewrites and headers apply at each build, as on Vercel"),
                    });
                }
                notes.extend(rules.skipped.iter().map(|s| format!("{name}: {} isn't carried over", plain(s))));
                if !file_crons.is_empty() {
                    notes.push(format!("{name}: vercel.json's crons ({}) become schedules that call the same paths at each build", file_crons.iter().map(|c| format!("{} {}", plain(&c.schedule), plain(&c.path))).collect::<Vec<_>>().join(", ")));
                }
                if let Ok(j) = serde_json::from_str::<Json>(text) {
                    for k in ["functions", "regions", "images"].iter().filter(|k| j.get(**k).is_some()) {
                        notes.push(format!("{name}: vercel.json's {k} isn't carried over"));
                    }
                }
            }
            let middleware = ["middleware.ts", "middleware.js", "src/middleware.ts", "src/middleware.js"].into_iter().find(|f| t.exists(f));
            if let Some(f) = middleware {
                notes.push(match &shape {
                    Shape::Server(fw) if fw == "Next.js" => format!("{name}: {f}: Next.js's middleware, which Next runs in its server on roll (not at the edge)"),
                    _ => format!("{name}: {f}: Vercel's edge middleware, an edge function on roll that its functions service runs (`roll apps functions -s {name}`)"),
                });
            }
            if !matches!(shape, Shape::Server(_)) && crate::functions::dirs(t).contains(&"api") {
                notes.push(format!("{name}: its functions in api/ run as a service of their own beside the site: `roll apps functions -s {name}` after its first deploy"));
            }
        }
    }
    // Crons from Vercel's settings that the checkout's vercel.json doesn't declare (it isn't here,
    // or it's another revision's): schedules in roll.toml.
    let crons = &p["crons"];
    let defs = crons["definitions"].as_array().cloned().unwrap_or_default();
    if !defs.is_empty() {
        if crons["disabledAt"].is_number() {
            notes.push(format!("{name}: its crons are turned off on Vercel: not carried over"));
        } else {
            let read = crate::site_configs::vercel_crons(&serde_json::json!({ "crons": defs }).to_string());
            if read.len() < defs.len() {
                notes.push(format!("{name}: {} of Vercel's crons have a path or schedule roll doesn't take: not carried over", defs.len() - read.len()));
            }
            let mut schedules = Vec::new();
            for c in read.iter().filter(|c| !file_crons.iter().any(|f| f.path == c.path)) {
                let mut s = Table::new();
                s.insert("name".into(), Value::String(format!("vercel-cron-{}", schedules.len() + 1)));
                s.insert("schedule".into(), Value::String(c.schedule.clone()));
                s.insert("path".into(), Value::String(c.path.clone()));
                notes.push(format!("{name}: Vercel's cron {} calls {}: a schedule of the service (run.schedules)", plain(&c.schedule), plain(&c.path)));
                schedules.push(Value::Table(s));
            }
            if !schedules.is_empty() {
                let t = out.apps.get_mut(&name).and_then(Value::as_table_mut).expect("made above");
                run_of(t).insert("schedules".into(), Value::Array(schedules));
                if !v.vars.iter().any(|x| x.name == "CRON_SECRET") {
                    notes.push(format!("{name}: roll calls a cron's path as Vercel does: with `Authorization: Bearer $CRON_SECRET` when the environment has a CRON_SECRET"));
                }
            }
        }
    }
    // Domains: Vercel's own name stays there; a branch's is a preview's.
    let mut hosts: Vec<(&str, &str)> = Vec::new();
    for d in v.domains {
        let Some(host) = d["name"].as_str() else { continue };
        if host.ends_with(".vercel.app") {
            notes.push(format!("{}: Vercel's own name, which doesn't move: the service answers on its roll URL", plain(host)));
        } else if let Some(b) = d["gitBranch"].as_str().filter(|b| !b.is_empty()) {
            notes.push(format!("{}: serves the branch {} on Vercel: not carried over (a roll environment that follows the branch can take it)", plain(host), plain(b)));
        } else {
            hosts.push((host, d["redirect"].as_str().unwrap_or("")));
        }
    }
    notes.extend(domain_notes(&name, &hosts));
    out.notes.extend(notes);
    let left_out = var_notes("Vercel", &name, v.target, v.vars, &VERCEL_OWN, "sensitive on Vercel", &mut out);
    out.notes.push("what Vercel sets when it builds and runs isn't among the project's variables: code that reads VERCEL_URL, VERCEL_ENV or VERCEL_GIT_COMMIT_SHA reads ROLL_PUBLIC_URL, ROLL_ENVIRONMENT or ROLL_GIT_COMMIT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(SiteImport { toml, notes, name, left_out })
}

/// A running Netlify site as roll.toml: one web service with its base directory, build command
/// and publish directory (a static site's), each read from the checkout's netlify.toml first, as
/// Netlify reads it over the site's settings; and a note for everything else: each domain with the
/// command that adds it, the functions and edge functions, netlify.toml's and `_redirects`' rules,
/// build plugins and contexts, and the variables that are Netlify's own or whose values Netlify
/// doesn't answer.
pub fn netlify_site_to_toml(v: &NetlifyLive<'_>) -> Result<SiteImport, ProjectError> {
    let s = v.site;
    let bs = &s["build_settings"];
    let shown = plain(s["name"].as_str().unwrap_or(""));
    let name = name_of(&shown);
    if name.is_empty() {
        return Err(err(format!("{shown:?} has no name roll can use (a-z, 0-9 and -)")));
    }
    let mut out = Out::default();
    let mut notes = Vec::new();
    let root = match bs["base"].as_str().map(dir_of) {
        None => String::new(),
        Some(Some(r)) => r,
        Some(None) => {
            notes.push(format!("{name}: its base directory on Netlify isn't a folder inside the repository: set root"));
            String::new()
        }
    };
    let tree = v.checkout.map(|t| sub(t, &root));
    // netlify.toml in the base directory, else at the repository's root, as Netlify looks.
    let file_text = tree.as_deref().and_then(|t| text_of(t, "netlify.toml")).or_else(|| v.checkout.and_then(|t| text_of(t, "netlify.toml")));
    let file: Option<Table> = match file_text.as_deref().map(str::parse::<Table>) {
        Some(Ok(f)) => Some(f),
        Some(Err(_)) => {
            notes.push(format!("{name}: netlify.toml doesn't parse: only the site's settings were read"));
            None
        }
        None => None,
    };
    let tree = tree.as_deref().filter(|t| t.exists("package.json") || t.exists("netlify.toml") || file.is_some());
    let fb = file.as_ref().and_then(|f| f.get("build")).and_then(Value::as_table);
    let file_str = |k: &str| fb.and_then(|b| b.get(k)).and_then(Value::as_str).map(str::to_string);
    // The file's settings win over the site's, as on Netlify.
    let build = match (file_str("command").map(Json::String).as_ref().and_then(command), command(&bs["cmd"])) {
        (Some(f), Some(site)) if f != site => {
            notes.push(format!("{name}: netlify.toml's build command wins over the site's setting, as on Netlify ({})", plain(&f)));
            Some(f)
        }
        (f, site) => f.or(site),
    };
    if let Some(b) = file_str("base").and_then(|b| dir_of(&b)).filter(|b| *b != root) {
        notes.push(format!("{name}: netlify.toml's base ({}) isn't the site's ({}): root follows the site's; change root if the file's is the one Netlify builds", if b.is_empty() { "." } else { &b }, if root.is_empty() { "." } else { &root }));
    }
    // The publish directory is the base's (the API may answer it with the base in front).
    let publish_raw = file_str("publish").or_else(|| bs["dir"].as_str().map(str::to_string)).filter(|d| !d.trim().is_empty());
    let publish = match publish_raw.as_deref().map(|d| d.trim().trim_start_matches("./")) {
        None => None,
        Some(d) => {
            let d = if !root.is_empty() { d.strip_prefix(&format!("{root}/")).unwrap_or(d) } else { d };
            match dir_of(d) {
                Some(d) => Some(d),
                None => {
                    notes.push(format!("{name}: its publish directory isn't a folder inside its base: set build.output"));
                    None
                }
            }
        }
    };
    let plugins: Vec<String> = file.as_ref().and_then(|f| f.get("plugins")).and_then(Value::as_array).into_iter().flatten().filter_map(|p| p.get("package").and_then(Value::as_str)).map(plain).collect();
    let next = plugins.iter().any(|p| p == "@netlify/plugin-nextjs") || publish.as_deref() == Some(".next");
    let shape = match (next, tree.and_then(server_dep)) {
        (true, _) => Shape::Server("Next.js".into()),
        (false, Some(fw)) => Shape::Server(fw.into()),
        (false, None) => Shape::Static,
    };
    app_entry(&mut out, &name, &root, &shape, None, build, publish.as_deref())?;
    shape_notes(&name, &shape, publish.as_deref(), &mut notes);
    notes.extend(adapter_note(&name, tree));
    for p in plugins.iter().filter(|p| p.as_str() != "@netlify/plugin-nextjs") {
        notes.push(format!("{name}: the build plugin {p} isn't run on roll"));
    }
    if let Some(contexts) = file.as_ref().and_then(|f| f.get("context")).and_then(Value::as_table).filter(|c| !c.is_empty()) {
        notes.push(format!("{name}: netlify.toml's [context] settings ({}) aren't carried over: roll.toml's [app.environments.<name>] holds an environment's own", contexts.keys().map(|k| plain(k)).collect::<Vec<_>>().join(", ")));
    }
    if bs["stop_builds"] == true {
        notes.push(format!("{name}: builds are stopped on Netlify: roll builds each deploy"));
    }
    if let Some(r) = s["functions_region"].as_str().filter(|r| !r.is_empty()) {
        notes.push(format!("{name}: its functions' region on Netlify ({}) isn't carried over: roll runs in one region", plain(r)));
    }
    // Functions: roll runs a static site's from netlify/functions/ (or api/).
    let functions_dir = file.as_ref().and_then(|f| f.get("functions")).and_then(|f| f.get("directory")).and_then(Value::as_str).map(str::to_string).or_else(|| file_str("functions")).or_else(|| bs["functions_dir"].as_str().map(str::to_string)).filter(|d| !d.trim().is_empty());
    let functions_dir = functions_dir.as_deref().map(|d| d.trim().trim_start_matches("./").trim_end_matches('/'));
    let functions_dir = functions_dir.map(|d| if root.is_empty() { d } else { d.strip_prefix(&format!("{root}/")).unwrap_or(d) });
    match (functions_dir, tree) {
        (Some(d), _) if d != "netlify/functions" => notes.push(format!("{name}: its functions are in {} on Netlify: roll runs a static site's functions from netlify/functions/ (move them there, then `roll apps functions -s {name}`)", plain(d))),
        (Some(_), None) => notes.push(format!("{name}: its functions in netlify/functions/ run as a service of their own beside the site: `roll apps functions -s {name}` after its first deploy")),
        (_, Some(t)) if crate::functions::dirs(t).contains(&"netlify/functions") => notes.push(format!("{name}: its functions in netlify/functions/ run as a service of their own beside the site: `roll apps functions -s {name}` after its first deploy")),
        _ => {}
    }
    // Scheduled functions: a schedule that calls the function's path.
    for (f, cfg) in file.as_ref().and_then(|f| f.get("functions")).and_then(Value::as_table).into_iter().flatten() {
        if let Some(when) = cfg.get("schedule").and_then(Value::as_str) {
            notes.push(format!("{name}: the scheduled function {} ({}) isn't carried over: once its functions run, `roll apps jobs --schedule {} --at '{}' --path /.netlify/functions/{} -s {name}` calls it", plain(f), plain(when), name_of(f), plain(when), plain(f)));
        }
    }
    match tree {
        None => notes.push(format!("{name}: no package.json or netlify.toml in {} here: run the import in the site's checkout to read its netlify.toml, _redirects, functions and edge functions", if root.is_empty() { "this directory".into() } else { root.clone() })),
        Some(t) => {
            if let Some(text) = &file_text {
                let rules = crate::site_configs::from_netlify(text);
                if !rules.redirects.is_empty() || !rules.headers.is_empty() {
                    notes.push(match shape {
                        Shape::Server(_) => format!("{name}: netlify.toml's redirects and headers apply to a static site on roll: {name} is a server, so they belong in the framework's own config"),
                        _ => format!("{name}: netlify.toml's redirects and headers apply at each build, as on Netlify"),
                    });
                }
                notes.extend(rules.skipped.iter().map(|s| format!("{name}: {} isn't carried over", plain(s))));
            }
            // _redirects and _headers: read from the built site, as Netlify reads them.
            let publish_dir = publish.clone().unwrap_or_default();
            for file in ["_redirects", "_headers"] {
                let candidates = [if publish_dir.is_empty() { file.to_string() } else { format!("{publish_dir}/{file}") }, format!("public/{file}"), format!("static/{file}"), file.to_string()];
                if let Some(at) = candidates.iter().find(|c| t.read(c).is_some()) {
                    notes.push(match shape {
                        Shape::Server(_) => format!("{name}: {at}: a static site's rules on roll: {name} is a server, so they don't apply"),
                        _ => format!("{name}: {at}: roll reads {file} from the built site, as Netlify does"),
                    });
                }
            }
            let (edge, _) = crate::edge::find(t);
            for f in edge.iter().filter(|f| f.kind == crate::edge::EdgeKind::Netlify) {
                notes.push(format!("{name}: {}: a Netlify edge function on {}, which its functions service runs on roll (`roll apps functions -s {name}`)", plain(&f.file), f.paths.iter().map(|p| plain(p)).collect::<Vec<_>>().join(", ")));
            }
        }
    }
    notes.push(format!("{name}: Netlify Forms, Identity, Blobs and split tests have no equivalent on roll: their data stays on Netlify"));
    // Domains: the custom one and its aliases (a www pair is one command); Netlify's own stays.
    if let Some(u) = s["url"].as_str().or(s["ssl_url"].as_str()).and_then(|u| u.split("://").nth(1)).filter(|h| h.ends_with(".netlify.app")) {
        notes.push(format!("{}: Netlify's own name, which doesn't move: the service answers on its roll URL", plain(u.trim_end_matches('/'))));
    }
    let custom = s["custom_domain"].as_str().filter(|d| !d.is_empty());
    let mut hosts: Vec<(&str, &str)> = custom.map(|c| (c, "")).into_iter().collect();
    for a in s["domain_aliases"].as_array().into_iter().flatten().filter_map(Json::as_str) {
        // Netlify redirects a primary domain's www pair to it.
        let to = custom.filter(|c| a.strip_prefix("www.") == Some(*c) || c.strip_prefix("www.") == Some(a)).unwrap_or("");
        hosts.push((a, to));
    }
    notes.extend(domain_notes(&name, &hosts));
    out.notes.extend(notes);
    let left_out = var_notes("Netlify", &name, v.target, v.vars, &NETLIFY_OWN, "secret on Netlify", &mut out);
    out.notes.push("what Netlify sets when it builds and runs isn't among the site's variables: code that reads URL, DEPLOY_URL or CONTEXT reads ROLL_PUBLIC_URL or ROLL_ENVIRONMENT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(SiteImport { toml, notes, name, left_out })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map<const N: usize>(files: [(&str, &str); N]) -> crate::MapTree {
        crate::MapTree(files.iter().map(|(p, c)| (p.to_string(), c.to_string())).collect())
    }

    #[test]
    fn a_vercel_project_and_a_netlify_site_read_as_one_service() {
        let tree = map([("web/package.json", r#"{"dependencies": {"next": "15"}}"#), ("web/vercel.json", r#"{"crons": [{"path": "/api/nightly", "schedule": "0 3 * * *"}]}"#), ("web/middleware.ts", "export const config = { matcher: '/' }")]);
        let project = json!({ "name": "Shop", "framework": "nextjs", "rootDirectory": "web", "buildCommand": "next build", "installCommand": "pnpm install", "outputDirectory": ".next", "nodeVersion": "22.x",
            "crons": { "enabledAt": 1, "disabledAt": null, "definitions": [{ "host": "shop.vercel.app", "path": "/api/nightly", "schedule": "0 3 * * *" }, { "host": "shop.vercel.app", "path": "/api/hourly", "schedule": "0 * * * *" }] } });
        let domains = [json!({ "name": "shop.example", "redirect": null }), json!({ "name": "www.shop.example", "redirect": "shop.example" }), json!({ "name": "shop.vercel.app" })];
        let vars = [SiteVar { name: "VERCEL_URL", state: VarState::System }, SiteVar { name: "API_KEY", state: VarState::Hidden }, SiteVar { name: "MODE", state: VarState::Read }];
        let r = vercel_project_to_toml(&VercelLive { project: &project, domains: &domains, vars: &vars, target: "production", checkout: Some(&tree) }).unwrap();
        let f = crate::project::parse_project(&r.toml).unwrap();
        let web = &f.apps["shop"];
        assert_eq!((web.root.as_deref(), web.kind.as_deref()), (Some("web"), Some("web")), "{}", r.toml);
        let b = web.build.as_ref().unwrap();
        assert_eq!((b["build"].as_str(), b["install"].as_str(), b.get("output")), (Some("next build"), Some("pnpm install"), None), "a server has no output dir: {}", r.toml);
        // The cron vercel.json declares comes with each build; the other is a schedule here.
        let s = web.run.as_ref().unwrap()["schedules"].as_array().unwrap();
        assert_eq!((s.len(), s[0]["path"].as_str(), s[0]["name"].as_str()), (1, Some("/api/hourly"), Some("vercel-cron-1")), "{}", r.toml);
        let has = |n: &[&str]| r.notes.iter().any(|x| n.iter().all(|h| x.contains(h)));
        assert!(has(&["roll domains add shop.example --www -s shop"]) && !has(&["add www.shop.example"]) && has(&["shop.vercel.app", "doesn't move"]), "{:?}", r.notes);
        assert!(has(&["middleware.ts", "Next.js's middleware"]) && has(&["Node 22.x"]) && has(&["API_KEY (sensitive on Vercel)"]) && has(&["VERCEL_URL", "ROLL_PUBLIC_URL"]), "{:?}", r.notes);
        assert_eq!(r.left_out, ["VERCEL_URL"]);

        let tree = map([("netlify.toml", "[build]\ncommand = \"npm run build\"\npublish = \"dist\"\n[[redirects]]\nfrom = \"/old\"\nto = \"/new\"\n"), ("package.json", r#"{"dependencies": {"vite": "6"}}"#), ("netlify/functions/hello.mjs", "export default () => new Response('hi')"), ("public/_redirects", "/a /b 301\n")]);
        let site = json!({ "name": "docs-site", "url": "https://docs-site.netlify.app", "custom_domain": "docs.example", "domain_aliases": ["www.docs.example"], "build_settings": { "cmd": "make", "dir": "out", "functions_dir": "netlify/functions" } });
        let vars = [SiteVar { name: "CONTEXT", state: VarState::Read }, SiteVar { name: "TOKEN", state: VarState::Hidden }];
        let r = netlify_site_to_toml(&NetlifyLive { site: &site, vars: &vars, target: "production", checkout: Some(&tree) }).unwrap();
        let f = crate::project::parse_project(&r.toml).unwrap();
        let b = f.apps["docs-site"].build.as_ref().unwrap();
        assert_eq!((b["build"].as_str(), b["output"].as_str()), (Some("npm run build"), Some("dist")), "netlify.toml wins: {}", r.toml);
        let has = |n: &[&str]| r.notes.iter().any(|x| n.iter().all(|h| x.contains(h)));
        assert!(has(&["roll domains add docs.example --www -s docs-site"]) && has(&["roll apps functions -s docs-site"]) && has(&["public/_redirects"]) && has(&["netlify.toml's redirects and headers apply"]), "{:?}", r.notes);
        assert!(has(&["CONTEXT", "ROLL_ENVIRONMENT"]) && has(&["TOKEN (secret on Netlify)"]) && r.left_out == ["CONTEXT"], "{:?}", r.notes);
    }
}
