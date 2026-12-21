//! Another platform's file as roll.toml text (Render's Heroku migration, Railway's and Koyeb's
//! imports): Render's `render.yaml` (Blueprint), Fly's `fly.toml`, Railway's `railway.json` or
//! `railway.toml`, and Heroku's `app.json` with its `Procfile`, or a `Procfile` alone; and a running
//! Heroku app as its Platform API answers it ([`heroku_app_to_toml`]), running Render services
//! as Render's API does ([`render_services_to_toml`]), a running Railway project as Railway's
//! does ([`railway_project_to_toml`]), a running Fly app as Fly's Machines API does
//! ([`fly_app_to_toml`]), or a running Cloud Run service as its Admin API does
//! ([`cloudrun_service_to_toml`]). What maps onto roll.toml does
//! (services, their kind, start and pre-deploy commands, ports, health paths, instances, memory,
//! variables, Postgres and Redis as roll's own databases linked from what uses them); the rest is
//! a note saying what wasn't carried over. Reads text only, as [`crate::project::compose_to_toml`].

use crate::project::ProjectError;
use toml::{Table, Value};

mod cloudrun_live;
mod fly_live;
mod railway_live;
mod render_live;
mod site_live;
pub use cloudrun_live::{CloudRunImport, CloudRunLive, CloudRunVar, cloudrun_ingress, cloudrun_service_to_toml};
pub use fly_live::{FLY_OWN, FlyImport, FlyImported, FlyLive, FlyMachine, fly_app_to_toml};
pub use railway_live::{RAILWAY_OWN, RailwayDatabase, RailwayImport, RailwayImported, RailwayLive, RailwayRef, RailwayService, RailwayVar, RailwayVolume, railway_database, railway_project_to_toml};
pub use render_live::{RENDER_OWN, RenderDatabase, RenderImport, RenderImported, RenderLive, RenderPart, RenderService, RenderVar, render_services_to_toml};
pub use site_live::{NETLIFY_OWN, NetlifyLive, SiteImport, SiteVar, VERCEL_OWN, VarState, VercelLive, netlify_site_to_toml, vercel_project_to_toml};

fn err(m: impl Into<String>) -> ProjectError {
    ProjectError(m.into())
}

/// A name roll can use: a-z, 0-9 and -, at most 32.
fn name_of(s: &str) -> String {
    let n: String = s.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let n = n.trim_matches('-').chars().take(32).collect::<String>();
    n.trim_matches('-').to_string()
}

/// Every app and database, as roll.toml.
#[derive(Default)]
struct Out {
    apps: Table,
    databases: Table,
    notes: Vec<String>,
}

impl Out {
    /// A new service named after `name`. Two of a file's that come to one name here (`worker_1`
    /// and `worker-1`, or names alike in their first 32) are refused: one would be lost in the
    /// other, without a word.
    fn app(&mut self, name: &str) -> Result<&mut Table, ProjectError> {
        let n = name_of(name);
        if n.is_empty() {
            // Never the file's own name in an error: an agent reads errors too.
            let _ = name;
            return Err(err("a service in the file has no name roll can use (a-z, 0-9 and -)"));
        }
        if self.apps.contains_key(&n) {
            return Err(err("two of the file's services would have the same name in roll (its names are a-z, 0-9 and -, at most 32): rename one of them"));
        }
        Ok(self.apps.entry(n).or_insert_with(|| Value::Table(Table::new())).as_table_mut().expect("a table"))
    }

    fn database(&mut self, name: &str, kind: &str) -> String {
        let n = name_of(name);
        let mut t = Table::new();
        t.insert("kind".into(), Value::String(kind.into()));
        self.databases.insert(n.clone(), Value::Table(t));
        n
    }

    fn finish(self) -> Result<(String, Vec<String>), ProjectError> {
        if self.apps.is_empty() {
            return Err(err("the file names no service roll can run"));
        }
        let mut doc = Table::new();
        doc.insert("apps".into(), Value::Table(self.apps));
        if !self.databases.is_empty() {
            doc.insert("databases".into(), Value::Table(self.databases));
        }
        let text = toml::to_string(&doc).map_err(|e| err(e.to_string()))?;
        // As roll up --all reads it: checked before it's answered.
        crate::project::parse_project(&text)?;
        Ok((text, self.notes))
    }
}

fn run_of(t: &mut Table) -> &mut Table {
    t.entry("run").or_insert_with(|| Value::Table(Table::new())).as_table_mut().expect("a table")
}

/// A service its platform built with buildpacks: built with roll's (`builder = "buildpacks"`).
fn with_buildpacks(t: &mut Table) {
    let b = t.entry("build").or_insert_with(|| Value::Table(Table::new())).as_table_mut().expect("a table");
    b.insert("builder".into(), Value::String("buildpacks".into()));
}

/// Railway's buildpack builders (`HEROKU`, `PAKETO`): whose they were, as a note says it.
fn railway_buildpacks(builder: &str) -> Option<&'static str> {
    match builder.to_ascii_uppercase().as_str() {
        "HEROKU" => Some("Heroku's buildpacks"),
        "PAKETO" => Some("Paketo's buildpacks (roll's default builder is Heroku's: build.builder_image names another)"),
        _ => None,
    }
}

fn vars_of(t: &mut Table) -> &mut Table {
    t.entry("variables").or_insert_with(|| Value::Table(Table::new())).as_table_mut().expect("a table")
}

fn link(t: &mut Table, db: &str) {
    let links = t.entry("links").or_insert_with(|| Value::Array(Vec::new())).as_array_mut().expect("an array");
    if !links.iter().any(|l| l.as_str() == Some(db)) {
        links.push(Value::String(db.into()));
    }
}

fn spec(key: &str) -> Value {
    let mut t = Table::new();
    t.insert(key.into(), Value::String(if key == "generate" { "secret".into() } else { "set it when the service is made".into() }));
    Value::Table(t)
}

/// A JSON or YAML scalar as text.
fn text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// A platform's disk at `mount`, `size` GB, as the service's `run.volume` (500 GB at most), and
/// the note that says so: the volume is new and empty, and how the files move. `what` is the disk
/// as its platform says it (`its disk`, `its volume`), `old` where the files stay (`Render's
/// disk`). One that isn't a volume roll can make is the note that says how to give it one.
fn volume(t: &mut Table, service: &str, what: &str, old: &str, mount: &str, size: i64) -> String {
    let mount = mount.trim();
    if !mount.starts_with('/') || mount == "/" || mount.len() > 200 || mount.contains("..") || size < 1 {
        return format!("{service}: {what} isn't carried over (a volume has a mount path other than / and a size in GB): `roll apps set --volume <mount>:<GB> -s {service}`");
    }
    let mut v = Table::new();
    v.insert("mount".into(), Value::String(mount.into()));
    v.insert("size_gb".into(), Value::Integer(size.min(500)));
    run_of(t).insert("volume".into(), Value::Table(v));
    let mount = plain(mount);
    format!(
        "{service}: {what} ({size} GB at {mount}) is a roll volume{}, new and empty: the files on {old} don't move. Copy them over before the DNS changes: a tar of them with `roll apps cp <file>.tar :{mount}/ -s {service}` (100 MiB at a time), unpacked there in `roll apps ssh -s {service}` (`tar -xf {mount}/<file>.tar -C {mount}`); one instance writes a volume",
        if size > 500 { " of 500 GB, a volume's most" } else { "" }
    )
}

/// Render's `render.yaml` (a Blueprint): its services and databases.
pub fn render_to_toml(yaml: &str) -> Result<(String, Vec<String>), ProjectError> {
    crate::project::count_nodes(yaml)?;
    let v: serde_json::Value = serde_yaml_ng::from_str(yaml).map_err(|e| err(format!("render.yaml isn't YAML{}", e.location().map(|l| format!(" (line {})", l.line())).unwrap_or_default())))?;
    let mut out = Out::default();
    let mut dbs = std::collections::BTreeMap::new();
    for d in v["databases"].as_array().into_iter().flatten() {
        let Some(n) = d["name"].as_str() else { continue };
        dbs.insert(n.to_string(), out.database(n, "postgres"));
        out.notes.push(format!("{n}: a roll Postgres database; its link sets DATABASE_URL"));
    }
    let services = v["services"].as_array().ok_or_else(|| err("render.yaml has no services"))?;
    for s in services.iter().filter(|s| matches!(s["type"].as_str(), Some("redis" | "keyvalue"))) {
        let Some(n) = s["name"].as_str() else { continue };
        dbs.insert(n.to_string(), out.database(n, "redis"));
        out.notes.push(format!("{n}: a roll Redis database; its link sets REDIS_URL"));
    }
    for s in services {
        let (Some(kind), Some(name)) = (s["type"].as_str(), s["name"].as_str()) else { continue };
        if matches!(kind, "redis" | "keyvalue") {
            continue;
        }
        let mut notes = Vec::new();
        let t = out.app(name)?;
        t.insert("type".into(), Value::String(match kind {
            "worker" => "worker",
            "cron" => "cron",
            _ => "web",
        }.into()));
        if kind == "pserv" {
            run_of(t).insert("public".into(), Value::Boolean(false));
        }
        match s["image"]["url"].as_str() {
            Some(img) => {
                t.insert("image".into(), Value::String(img.into()));
            }
            None => {
                // Its folder in the repository (none: the file's own).
                let root = s["rootDir"].as_str().unwrap_or(".").trim_start_matches("./").trim_end_matches('/');
                t.insert("root".into(), Value::String(if root.is_empty() { ".".into() } else { root.to_string() }));
            }
        }
        if let Some(c) = s["startCommand"].as_str().or(s["dockerCommand"].as_str()) {
            t.insert("start".into(), Value::String(c.into()));
        }
        if let Some(c) = s["schedule"].as_str() {
            t.insert("schedule".into(), Value::String(c.into()));
        }
        if let Some(c) = s["preDeployCommand"].as_str() {
            run_of(t).insert("pre_deploy".into(), Value::String(c.into()));
        }
        if let Some(p) = s["healthCheckPath"].as_str() {
            run_of(t).insert("health_path".into(), Value::String(p.into()));
        }
        if let Some(n) = s["numInstances"].as_i64().filter(|n| *n >= 1) {
            run_of(t).insert("min_instances".into(), Value::Integer(n));
        }
        if let Some(b) = s["buildCommand"].as_str() {
            notes.push(format!("{name}: its build command ({b}) isn't carried over: roll detects the build (roll.toml [app] build in its root sets one)"));
        }
        for e in s["envVars"].as_array().into_iter().flatten() {
            let Some(k) = e["key"].as_str() else {
                if let Some(g) = e["fromGroup"].as_str() {
                    notes.push(format!("{name}: the env group {g} isn't carried over: the project's roll secrets hold shared values"));
                }
                continue;
            };
            if let Some(db) = e["fromDatabase"]["name"].as_str().or(e["fromService"]["name"].as_str()).and_then(|n| dbs.get(n)) {
                link(t, db);
                notes.push(format!("{name}: {k} left out: the link to {db} sets its URL"));
            } else if e.get("fromService").is_some() {
                notes.push(format!("{name}: {k} (from another service) isn't carried over: link the service, and its URL is set"));
            } else if e["generateValue"] == true {
                vars_of(t).insert(k.into(), spec("generate"));
            } else if e["sync"] == false {
                vars_of(t).insert(k.into(), spec("ask"));
            } else if let Some(val) = text(&e["value"]) {
                vars_of(t).insert(k.into(), Value::String(val));
            }
        }
        // Its disk: a volume of the same size (Render's default 10 GB) at the same path. One
        // instance writes it, and a service with a disk is always on Render.
        if let Some(d) = s.get("disk").filter(|d| d.is_object()) {
            let mount = d["mountPath"].as_str().unwrap_or("");
            let size = d["sizeGB"].as_i64().unwrap_or(10);
            notes.push(volume(t, name, "its disk", "Render's disk", mount, size));
            if run_of(t).contains_key("volume") && s["plan"] != "free" {
                run_of(t).insert("min_instances".into(), Value::Integer(1));
            }
        }
        for f in ["domains", "scaling", "autoDeploy", "buildFilter"] {
            if s.get(f).is_some() {
                notes.push(format!("{name}: {f} isn't carried over (set it in the service's settings)"));
            }
        }
        out.notes.extend(notes);
    }
    out.finish()
}

/// A size as Fly writes it (`512mb`, `1gb`, `2048`): megabytes.
fn megabytes(v: &Value) -> Option<i64> {
    match v {
        Value::Integer(n) => Some(*n),
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            if let Some(g) = s.strip_suffix("gb") {
                g.trim().parse::<f64>().ok().map(|g| (g * 1024.0) as i64)
            } else {
                s.trim_end_matches("mb").trim().parse().ok()
            }
        }
        _ => None,
    }
}

/// A volume's size as Fly writes it (`10gb`, `500mb`, `1tb`, `3`): whole gigabytes, rounded up. A
/// bare number is gigabytes.
fn fly_gb(v: &Value) -> Option<i64> {
    let gb = match v {
        Value::Integer(n) => *n as f64,
        Value::String(s) => {
            let s = s.trim().to_ascii_lowercase();
            let s = s.strip_suffix('b').unwrap_or(&s);
            let (n, per_gb) = match s.char_indices().last() {
                Some((at, 't')) => (&s[..at], 1024.0),
                Some((at, 'g')) => (&s[..at], 1.0),
                Some((at, 'm')) => (&s[..at], 1.0 / 1024.0),
                _ => (s, 1.0),
            };
            n.trim().parse::<f64>().ok()? * per_gb
        }
        _ => return None,
    };
    (gb.is_finite() && gb > 0.0).then(|| gb.ceil().min(1e6) as i64)
}

/// Fly's `fly.toml`: its app (each of its processes a service), build, env, port and machines.
pub fn fly_to_toml(text: &str) -> Result<(String, Vec<String>), ProjectError> {
    let f: Table = text.parse().map_err(|e: toml::de::Error| err(format!("fly.toml isn't TOML{}", crate::project::line_of(text, e.span().map(|s| s.start)))))?;
    let app = f.get("app").and_then(Value::as_str).map(name_of).filter(|n| !n.is_empty()).unwrap_or_else(|| "web".into());
    let mut out = Out::default();
    let http = f.get("http_service").and_then(Value::as_table);
    let port = http.and_then(|h| h.get("internal_port")).or_else(|| f.get("services").and_then(Value::as_array).and_then(|s| s.first()).and_then(|s| s.get("internal_port"))).and_then(Value::as_integer);
    let web_procs: Vec<String> = http.and_then(|h| h.get("processes")).and_then(Value::as_array).map(|a| a.iter().filter_map(|p| p.as_str().map(str::to_string)).collect()).unwrap_or_else(|| vec!["app".into()]);
    let processes: Vec<(String, Option<String>)> = match f.get("processes").and_then(Value::as_table) {
        Some(p) if !p.is_empty() => p.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string))).collect(),
        _ => vec![("app".into(), None)],
    };
    let single = processes.len() == 1;
    for (proc_name, cmd) in &processes {
        let name = if single { app.clone() } else { format!("{app}-{}", name_of(proc_name)) };
        let web = web_procs.contains(proc_name);
        let mut notes = Vec::new();
        let t = out.app(&name)?;
        t.insert("type".into(), Value::String(if web { "web" } else { "worker" }.into()));
        match f.get("build").and_then(|b| b.get("image")).and_then(Value::as_str) {
            Some(img) => t.insert("image".into(), Value::String(img.into())),
            None => t.insert("root".into(), Value::String(".".into())),
        };
        if f.get("build").is_some_and(|b| b.get("image").is_none() && (b.get("builder").is_some() || b.get("buildpacks").is_some())) {
            with_buildpacks(t);
        }
        if let Some(c) = cmd {
            t.insert("start".into(), Value::String(c.clone()));
        }
        if let (true, Some(p)) = (web, port) {
            t.insert("port".into(), Value::Integer(p));
        }
        if let Some(env) = f.get("env").and_then(Value::as_table) {
            for (k, v) in env {
                let val = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                vars_of(t).insert(k.clone(), Value::String(val));
            }
        }
        if let Some(c) = f.get("deploy").and_then(|d| d.get("release_command")).and_then(Value::as_str) {
            run_of(t).insert("pre_deploy".into(), Value::String(c.into()));
        }
        // Its `[metrics]` (one, or one per process): scraped as Fly does.
        let metrics = match f.get("metrics") {
            Some(Value::Array(a)) => a.iter().find(|m| m.get("processes").and_then(Value::as_array).is_none_or(|p| p.iter().any(|x| x.as_str() == Some(proc_name)))),
            other => other,
        };
        if let Some(m) = metrics.and_then(Value::as_table) {
            let mut s = Table::new();
            if let Some(p) = m.get("port").and_then(Value::as_integer) {
                s.insert("port".into(), Value::Integer(p));
            }
            if let Some(p) = m.get("path").and_then(Value::as_str) {
                s.insert("path".into(), Value::String(p.into()));
            }
            run_of(t).insert("metrics".into(), Value::Table(s));
        }
        if web && let Some(n) = http.and_then(|h| h.get("min_machines_running")).and_then(Value::as_integer) {
            run_of(t).insert("min_instances".into(), Value::Integer(n));
        }
        // Its `[mounts]` (one, or one per process): a volume of the same size at the same path.
        let mounts: Vec<&Table> = match f.get("mounts") {
            Some(Value::Array(a)) => a.iter().filter_map(Value::as_table).collect(),
            Some(Value::Table(m)) => vec![m],
            _ => Vec::new(),
        };
        let mine: Vec<&&Table> = mounts.iter().filter(|m| m.get("processes").and_then(Value::as_array).is_none_or(|p| p.iter().any(|x| x.as_str() == Some(proc_name)))).collect();
        if let Some(m) = mine.first() {
            let mount = m.get("destination").and_then(Value::as_str).unwrap_or("");
            // Fly's default is 1 GB.
            let size = m.get("initial_size").map_or(Some(1), fly_gb);
            let what = format!("its mount {}", plain(m.get("source").and_then(Value::as_str).unwrap_or("")));
            notes.push(volume(t, &name, what.trim_end(), "Fly's volume", mount, size.unwrap_or(0)));
            if mine.len() > 1 {
                notes.push(format!("{name}: {} mounts in fly.toml: a roll service has one volume, so only the first is carried over", mine.len()));
            }
        }
        if let Some(vm) = f.get("vm").and_then(Value::as_array).and_then(|v| v.first()).or_else(|| f.get("vm")) {
            if let Some(mb) = vm.get("memory").and_then(megabytes).or_else(|| vm.get("memory_mb").and_then(Value::as_integer)) {
                run_of(t).insert("memory_mb".into(), Value::Integer(mb));
            }
            if let Some(c) = vm.get("cpus").and_then(Value::as_integer) {
                run_of(t).insert("cpu".into(), Value::Float(c as f64));
            }
        }
        out.notes.extend(notes);
    }
    // Fly runs the release command once a deploy, before any group's machines move: the other
    // groups go live after the web one's (theirs, the same command, isn't run again).
    let release = f.get("deploy").and_then(|d| d.get("release_command")).is_some();
    if let Some(leader) = processes.iter().find(|(p, _)| web_procs.contains(p)).map(|(p, _)| format!("{app}-{}", name_of(p))).filter(|_| release && !single) {
        for (p, _) in processes.iter().filter(|(p, _)| !web_procs.contains(p)) {
            if let Some(t) = out.apps.get_mut(&format!("{app}-{}", name_of(p))).and_then(Value::as_table_mut) {
                run_of(t).insert("release_after".into(), Value::String(leader.clone()));
            }
        }
    }
    if let Some(b) = f.get("build").filter(|b| b.get("image").is_none() && (b.get("builder").is_some() || b.get("buildpacks").is_some())) {
        let named: Vec<String> = b.get("builder").into_iter().chain(b.get("buildpacks").and_then(Value::as_array).into_iter().flatten()).filter_map(Value::as_str).map(plain).take(10).collect();
        out.notes.push(format!("{app}: Fly built it with buildpacks ({}): build.builder = \"buildpacks\", with roll's default builder (Heroku's; build.builder_image and build.run_image name others)", named.join(", ")));
    }
    if f.get("build").and_then(|b| b.get("dockerfile")).is_some() {
        out.notes.push(format!("{app}: its Dockerfile is used as roll finds it (build.dockerfile in its root's roll.toml names another)"));
    }
    for (k, what) in [("statics", "static files: a static site is its own service"), ("checks", "health checks: run.health_path")] {
        if f.get(k).is_some() {
            out.notes.push(format!("{app}: {k} isn't carried over ({what})"));
        }
    }
    out.finish()
}

/// Railway's `railway.json` or `railway.toml` (config as code): one service's build and deploy.
pub fn railway_to_toml(text: &str) -> Result<(String, Vec<String>), ProjectError> {
    let v: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            let t: Table = text.parse().map_err(|e: toml::de::Error| err(format!("railway.json isn't JSON (nor railway.toml TOML){}", crate::project::line_of(text, e.span().map(|s| s.start)))))?;
            serde_json::to_value(t).map_err(|e| err(e.to_string()))?
        }
    };
    let mut out = Out::default();
    let mut notes = Vec::new();
    let d = &v["deploy"];
    let t = out.app("web")?;
    t.insert("root".into(), Value::String(".".into()));
    if let Some(c) = d["startCommand"].as_str() {
        t.insert("start".into(), Value::String(c.into()));
    }
    if let Some(s) = d["cronSchedule"].as_str() {
        t.insert("type".into(), Value::String("cron".into()));
        t.insert("schedule".into(), Value::String(s.into()));
    }
    let pre = match &d["preDeployCommand"] {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(a) => Some(a.iter().filter_map(|c| c.as_str()).collect::<Vec<_>>().join(" && ")).filter(|s| !s.is_empty()),
        _ => None,
    };
    if let Some(c) = pre {
        run_of(t).insert("pre_deploy".into(), Value::String(c));
    }
    if let Some(p) = d["healthcheckPath"].as_str() {
        run_of(t).insert("health_path".into(), Value::String(p.into()));
    }
    if let Some(n) = d["numReplicas"].as_i64().filter(|n| *n >= 1) {
        run_of(t).insert("min_instances".into(), Value::Integer(n));
    }
    if d["sleepApplication"] == true {
        run_of(t).insert("min_instances".into(), Value::Integer(0));
    }
    if let Some(p) = d["restartPolicyType"].as_str() {
        let r = match p.to_ascii_uppercase().as_str() {
            "NEVER" => "never",
            "ON_FAILURE" => "on_failure",
            _ => "always",
        };
        run_of(t).insert("restart".into(), Value::String(r.into()));
    }
    if let Some(b) = v["build"]["buildCommand"].as_str() {
        notes.push(format!("web: its build command ({b}) isn't carried over: roll detects the build (roll.toml [app] build in its root sets one)"));
    }
    if let Some(whose) = v["build"]["builder"].as_str().and_then(railway_buildpacks) {
        with_buildpacks(t);
        notes.push(format!("web: Railway built it with {whose}: build.builder = \"buildpacks\""));
    }
    notes.push("web: named web; rename it in the file if the project has more than one".into());
    out.notes.extend(notes);
    out.finish()
}

/// A Heroku add-on by its plan (`heroku-postgresql:essential-0`): Postgres and Redis are roll's
/// own databases (the one it became comes back), any other a note.
fn heroku_addon(out: &mut Out, plan: &str) -> Option<String> {
    if plan.starts_with("heroku-postgresql") {
        out.notes.push("heroku-postgresql: a roll Postgres database, db; its link sets DATABASE_URL".into());
        Some(out.database("db", "postgres"))
    } else if plan.starts_with("heroku-redis") || plan.starts_with("rediscloud") {
        out.notes.push(format!("{plan}: a roll Redis database, redis; its link sets REDIS_URL"));
        Some(out.database("redis", "redis"))
    } else {
        if !plan.is_empty() {
            out.notes.push(format!("{plan}: an add-on roll doesn't have; set its variables yourself"));
        }
        None
    }
}

/// A Heroku process's service: the app's name alone for its only process, else `<app>-<process>`
/// (the app's name cut so the process still shows in roll's 32), or the process's with no app name.
fn heroku_service(base: Option<&str>, kind: &str, single: bool) -> String {
    let kind = name_of(kind);
    match base {
        Some(b) if single => b.to_string(),
        Some(b) => {
            let room = 31usize.saturating_sub(kind.len());
            format!("{}-{kind}", b.chars().take(room).collect::<String>().trim_end_matches('-'))
        }
        None => kind,
    }
}

/// Heroku's `app.json` and `Procfile`: a service per process (`release` its pre-deploy), its
/// variables (`generator: secret`, a required one with no value asked for), and Heroku Postgres
/// and Redis as roll's databases, linked from every service.
pub fn heroku_to_toml(app_json: &str, procfile: Option<&str>) -> Result<(String, Vec<String>), ProjectError> {
    let v: serde_json::Value = serde_json::from_str(app_json).map_err(|e| err(format!("app.json isn't JSON (line {})", e.line())))?;
    let mut out = Out::default();
    let mut dbs = Vec::new();
    for a in v["addons"].as_array().into_iter().flatten() {
        let plan = a.as_str().or(a["plan"].as_str()).unwrap_or("");
        dbs.extend(heroku_addon(&mut out, plan));
    }
    let mut procs = crate::procfile_lines(procfile.unwrap_or(""));
    let unread = crate::procfile_unread(procfile.unwrap_or(""));
    if !unread.is_empty() {
        let lines = unread.iter().take(8).map(usize::to_string).collect::<Vec<_>>().join(", ");
        let more = if unread.len() > 8 { format!(" and {} more", unread.len() - 8) } else { String::new() };
        out.notes.push(format!("Procfile line {lines}{more} isn't carried over: a process is `name: command`, its name of letters, digits, _ and -"));
    }
    let release = procs.iter().position(|(k, _)| k == "release").map(|i| procs.remove(i).1);
    if procs.is_empty() {
        if release.is_some() {
            out.notes.push("the Procfile names no process but release: a web service is made with no start command (roll runs what the build detects), and release runs before its deploys".into());
        }
        procs.push(("web".into(), String::new()));
    }
    // Heroku's release phase runs once per app: roll runs it before its web service's deploys.
    if let Some(r) = release.as_ref().filter(|_| !procs.iter().any(|(k, _)| k == "web")) {
        out.notes.push(format!("release ({r}) isn't carried over: the Procfile has no web process to run it before; set run.pre_deploy on the service that should"));
    }
    let base = v["name"].as_str().map(name_of).filter(|n| !n.is_empty());
    let single = procs.len() == 1;
    let postdeploy = v["scripts"]["postdeploy"].as_str().or(v["scripts"]["postdeploy"]["command"].as_str()).map(str::trim).filter(|c| !c.is_empty());
    let mut seeded = false;
    // Its buildpacks (`[{"url": "heroku/nodejs"}]`): named in a note. Heroku builds every app with
    // buildpacks, so they aren't a choice to carry over: roll's detection builds faster and smaller,
    // and its error offers `builder = "buildpacks"` when it can't.
    let buildpacks: Option<Vec<String>> = v["buildpacks"].as_array().map(|a| a.iter().filter_map(|b| b["url"].as_str().or(b.as_str())).map(plain).take(10).collect());
    for (kind, cmd) in &procs {
        let name = heroku_service(base.as_deref(), kind, single);
        let t = out.app(&name)?;
        t.insert("root".into(), Value::String(".".into()));
        t.insert("type".into(), Value::String(if kind == "web" { "web" } else { "worker" }.into()));
        if !cmd.is_empty() {
            t.insert("start".into(), Value::String(cmd.clone()));
        }
        if kind == "web" && let Some(r) = &release {
            run_of(t).insert("pre_deploy".into(), Value::String(r.clone()));
        }
        // A review app's `postdeploy` (a string, or `{"command": …}`) runs once after its first
        // deploy: a preview's seed, on the web service (or the only one).
        if (kind == "web" || single) && let Some(c) = postdeploy {
            run_of(t).insert("preview_seed".into(), Value::String(c.into()));
            seeded = true;
        }
        // The release phase runs once before any process type moves: the others go live after
        // web's release.
        if kind != "web" && release.is_some() && procs.iter().any(|(k, _)| k == "web") {
            run_of(t).insert("release_after".into(), Value::String(heroku_service(base.as_deref(), "web", single)));
        }
        if let Some(q) = v["formation"][kind.as_str()]["quantity"].as_i64().filter(|q| *q >= 1) {
            run_of(t).insert("min_instances".into(), Value::Integer(q));
        }
        for db in &dbs {
            link(t, db);
        }
        for (k, e) in v["env"].as_object().into_iter().flatten() {
            if ["DATABASE_URL", "REDIS_URL"].contains(&k.as_str()) && !dbs.is_empty() {
                continue;
            }
            let val = match e {
                serde_json::Value::Object(o) if o.get("generator").and_then(|g| g.as_str()) == Some("secret") => spec("generate"),
                serde_json::Value::Object(o) => match o.get("value").and_then(text) {
                    Some(val) => Value::String(val),
                    None if o.get("required") != Some(&serde_json::Value::Bool(false)) => spec("ask"),
                    None => continue,
                },
                other => match text(other) {
                    Some(val) => Value::String(val),
                    None => continue,
                },
            };
            vars_of(t).insert(k.clone(), val);
        }
    }
    if postdeploy.is_some() && !seeded {
        out.notes.push("scripts.postdeploy isn't carried over: no web process (or single one) to run it as a preview's seed (run.preview_seed)".into());
    }
    if let Some(names) = buildpacks {
        let named = if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) };
        out.notes.push(format!("app.json's buildpacks{named}: roll detects the build; when it can't, build.builder = \"buildpacks\" builds it with Heroku's Cloud Native Buildpacks builder (a classic buildpack it doesn't hold isn't run)"));
    }
    out.finish()
}

/// A `Procfile` with no `app.json` beside it (Heroku's, and what Nixpacks, Railpack and Render
/// read): a service per process, named by its process, `release` the web one's pre-deploy, as
/// [`heroku_to_toml`] reads the one beside an `app.json`.
pub fn procfile_to_toml(procfile: &str) -> Result<(String, Vec<String>), ProjectError> {
    if crate::procfile_lines(procfile).is_empty() {
        return Err(err("the Procfile names no process (its lines are `name: command`)"));
    }
    heroku_to_toml("{}", Some(procfile))
}

/// Heroku's own variables and what a roll instance reads instead (docs/apps/moving-from.md,
/// "Heroku", lists the same): `""` for one with nothing in its place.
pub const HEROKU_OWN: [(&str, &str); 10] = [
    ("HEROKU_APP_NAME", "ROLL_SERVICE"),
    ("HEROKU_APP_ID", "ROLL_SERVICE_ID"),
    ("HEROKU_APP_DEFAULT_DOMAIN_NAME", "ROLL_PUBLIC_URL (a URL with its scheme, not a hostname)"),
    ("DYNO", "ROLL_INSTANCE"),
    ("HEROKU_SLUG_COMMIT", "ROLL_GIT_COMMIT"),
    ("HEROKU_BUILD_COMMIT", "ROLL_GIT_COMMIT"),
    ("HEROKU_RELEASE_VERSION", "ROLL_DEPLOYMENT (an id, not a counter like v42)"),
    ("HEROKU_RELEASE_CREATED_AT", ""),
    ("HEROKU_BRANCH", "ROLL_GIT_BRANCH"),
    ("HEROKU_PR_NUMBER", ""),
];

/// What to say of `name` if it's Heroku's own variable (one of [`HEROKU_OWN`], any other
/// `HEROKU_*`, or `PORT`), which never goes in the variables.
fn heroku_own(name: &str) -> Option<String> {
    if name == "PORT" {
        return Some("PORT: left out of the variables: roll sets it, as Heroku does".into());
    }
    let to = HEROKU_OWN.iter().find(|(k, _)| *k == name).map(|(_, to)| *to).or_else(|| name.starts_with("HEROKU_").then_some(""))?;
    Some(match to {
        "" => format!("{name}: Heroku's own, left out of the variables: nothing replaces it"),
        to => format!("{name}: Heroku's own, left out of the variables: read {to} instead"),
    })
}

/// A dyno size as a roll instance's memory (MiB) and vCPU: the Cedar sizes by name, a Fir size
/// by what its name says (`dyno-2c-4gb`). `None` for one roll doesn't know.
fn dyno_size(size: &str) -> Option<(f64, f64)> {
    let s = size.trim().to_ascii_lowercase();
    if let Some(rest) = s.strip_prefix("dyno-") {
        let (cpu, gb) = rest.split_once("c-")?;
        let (cpu, gb) = (cpu.parse::<f64>().ok()?, gb.strip_suffix("gb")?.parse::<f64>().ok()?);
        return (cpu.is_finite() && gb.is_finite() && cpu > 0.0 && gb > 0.0).then_some((gb * 1024.0, cpu));
    }
    Some(match s.as_str() {
        "free" | "hobby" | "eco" | "basic" | "standard-1x" => (512.0, 0.5),
        "standard-2x" | "private-s" | "shield-s" => (1024.0, 1.0),
        "performance-m" | "private-m" | "shield-m" => (2560.0, 2.0),
        "performance-l" | "private-l" | "shield-l" => (14336.0, 8.0),
        "performance-l-ram" | "private-l-ram" | "shield-l-ram" => (30720.0, 4.0),
        "performance-xl" | "private-xl" | "shield-xl" => (63488.0, 8.0),
        "performance-2xl" | "private-2xl" | "shield-2xl" => (129024.0, 16.0),
        _ => return None,
    })
}

/// Text from Heroku's answers as a note prints it: no control characters, at most 200.
fn plain(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// A custom domain's name as the argument of the `roll domains add` a note prints: a name as DNS
/// writes one (`*` for a wildcard), quoted where a shell would read it as a pattern. `None` for
/// one that isn't.
fn domain_arg(host: &str) -> Option<String> {
    let ok = !host.is_empty() && host.len() <= 253 && host.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.*".contains(&b)) && !host.starts_with('-');
    ok.then(|| if host.contains('*') { format!("'{host}'") } else { host.to_string() })
}

/// A note per custom domain of `service`, each with the `roll domains add` that adds it. `hosts`
/// are each name and the name it redirects to (`""`: none): a name and its www pair, one
/// redirecting to the other, is one command with `--www`.
fn domain_notes(service: &str, hosts: &[(&str, &str)]) -> Vec<String> {
    let pair = |a: &str, b: &str| a.strip_prefix("www.") == Some(b) || b.strip_prefix("www.") == Some(a);
    let mut notes = Vec::new();
    for (host, redirects_to) in hosts {
        // The redirecting half of a pair is added with its other half.
        if !redirects_to.is_empty() && pair(host, redirects_to) && hosts.iter().any(|(h, to)| h == redirects_to && to.is_empty()) {
            continue;
        }
        let Some(arg) = domain_arg(host) else {
            notes.push(format!("{service}: a custom domain with a name roll can't read isn't carried over"));
            continue;
        };
        let www = hosts.iter().any(|(h, to)| to == host && pair(h, host));
        notes.push(format!("{host}: not carried over: `roll domains add {arg}{} -s {service}`, then change its DNS records to what that prints", if www { " --www" } else { "" }));
    }
    notes
}

/// A variable's name as a shell and a `.env` file take it.
fn env_name(k: &str) -> bool {
    let mut b = k.bytes();
    matches!(b.next(), Some(c) if c == b'_' || c.is_ascii_alphabetic()) && b.all(|c| c == b'_' || c.is_ascii_alphanumeric())
}

/// A running Heroku app, as its Platform API (v3) answers each of these.
pub struct HerokuApp<'a> {
    /// `GET /apps/{app}`.
    pub app: &'a serde_json::Value,
    /// `GET /apps/{app}/formation`.
    pub formation: &'a serde_json::Value,
    /// `GET /apps/{app}/addons`.
    pub addons: &'a serde_json::Value,
    /// `GET /apps/{app}/domains`.
    pub domains: &'a serde_json::Value,
    /// Its config vars' names when they were read. Never a value: this module can't put one in
    /// roll.toml or a note.
    pub config_vars: Option<&'a [String]>,
    /// The Procfile in the checkout, read only for a `release:` the formation doesn't list.
    pub procfile: Option<&'a str>,
    /// `GET /apps/{app}/buildpack-installations`, when it could be read.
    pub buildpacks: Option<&'a serde_json::Value>,
    /// Its latest release's version and its slug's commit.
    pub release: Option<(i64, Option<&'a str>)>,
}

/// What [`heroku_app_to_toml`] makes of a running app.
pub struct HerokuImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// The services it declares, the web one first.
    pub services: Vec<String>,
    /// The config vars that stay out of the variables: an add-on's, Heroku's own, and names a
    /// `.env` file can't hold. Each has a note saying why.
    pub left_out: Vec<String>,
}

/// A running Heroku app as roll.toml, built as [`heroku_to_toml`] builds one from `app.json`:
/// a service per formation type (its command the start command, its dyno size roll's memory and
/// CPU, its quantity the instances), `release` the web one's pre-deploy, Heroku Postgres and Redis
/// as roll's databases linked from every service, and a note for each thing that isn't carried
/// over: other add-ons, custom domains (with the command that adds each), the stack and region,
/// and the variables that are an add-on's or Heroku's own.
pub fn heroku_app_to_toml(h: &HerokuApp<'_>) -> Result<HerokuImport, ProjectError> {
    let mut out = Out::default();
    let app = h.app["name"].as_str().map(name_of).filter(|n| !n.is_empty());
    let shown = app.clone().unwrap_or_else(|| "the app".into());
    // What each add-on set, by name: never among the variables.
    let mut left_out = std::collections::BTreeSet::new();
    let mut dbs = Vec::new();
    for a in h.addons.as_array().into_iter().flatten() {
        let plan = plain(a["plan"]["name"].as_str().or(a["addon_service"]["name"].as_str()).unwrap_or(""));
        let vars: Vec<String> = a["config_vars"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).filter(|v| env_name(v)).map(str::to_string).collect();
        // The database it becomes and the variable its link sets; a second of a kind isn't declared.
        let kind = if plan.starts_with("heroku-postgresql") { Some(("db", "DATABASE_URL")) } else if plan.starts_with("heroku-redis") || plan.starts_with("rediscloud") { Some(("redis", "REDIS_URL")) } else { None };
        let second = kind.is_some_and(|(db, _)| out.databases.contains_key(db));
        if second {
            out.notes.push(format!("{plan} ({}): a second add-on of its kind, not declared: add a [databases.<name>] for it and link it (its link's variables take the database's name as a prefix)", plain(a["name"].as_str().unwrap_or("another"))));
        } else {
            dbs.extend(heroku_addon(&mut out, &plan));
        }
        if !vars.is_empty() {
            out.notes.push(match kind {
                Some(_) if second => format!("{}: {plan}'s, left out of the variables: the link to the database you declare for it sets its own", vars.join(", ")),
                Some((db, sets)) => format!("{}: {plan}'s, left out of the variables: the link to {db} sets {sets}", vars.join(", ")),
                None => format!("{}: {plan}'s, left out of the variables: they're the add-on's own and stop working when it's removed (set your own from its provider)", vars.join(", ")),
            });
        }
        left_out.extend(vars);
    }
    // The formation: its types, and the release phase (the formation's, else the Procfile's).
    let mut procs = Vec::new();
    let mut release = None;
    for f in h.formation.as_array().into_iter().flatten() {
        let Some(kind) = f["type"].as_str().filter(|k| !name_of(k).is_empty()) else { continue };
        let cmd = f["command"].as_str().unwrap_or("").trim().to_string();
        if kind == "release" {
            release = Some(cmd).filter(|c| !c.is_empty());
        } else {
            procs.push((kind.to_string(), cmd, f["quantity"].as_i64().unwrap_or(1), f["size"].as_str().or(f["dyno_size"]["name"].as_str()).unwrap_or("").to_string()));
        }
    }
    if release.is_none() {
        release = crate::procfile_lines(h.procfile.unwrap_or("")).into_iter().find(|(k, _)| k == "release").map(|(_, c)| c);
    }
    if procs.is_empty() {
        return Err(err("the Heroku app has no process types (its formation is empty): deploy it there first, or import its Procfile (`roll apps import Procfile`)"));
    }
    // The web one first: its service runs the release phase, and takes the domains.
    procs.sort_by_key(|(k, ..)| k != "web");
    let web = procs.iter().any(|(k, ..)| k == "web");
    if let Some(r) = release.as_ref().filter(|_| !web) {
        out.notes.push(format!("release ({}) isn't carried over: the app has no web process to run it before; set run.pre_deploy on the service that should", plain(r)));
    }
    let single = procs.len() == 1;
    let mut services = Vec::new();
    for (kind, cmd, quantity, size) in &procs {
        let name = heroku_service(app.as_deref(), kind, single);
        let mut notes = Vec::new();
        let t = out.app(&name)?;
        t.insert("root".into(), Value::String(".".into()));
        t.insert("type".into(), Value::String(if kind == "web" { "web" } else { "worker" }.into()));
        if !cmd.is_empty() {
            t.insert("start".into(), Value::String(cmd.clone()));
        }
        if kind == "web" && let Some(r) = &release {
            run_of(t).insert("pre_deploy".into(), Value::String(r.clone()));
        }
        if kind != "web" && web && release.is_some() {
            run_of(t).insert("release_after".into(), Value::String(heroku_service(app.as_deref(), "web", single)));
        }
        // An Eco dyno sleeps when idle, as a roll service with no instances kept does.
        let sleeps = matches!(size.to_ascii_lowercase().as_str(), "eco" | "free");
        match *quantity {
            q if q >= 1 && !sleeps => {
                let q = q.min(100);
                run_of(t).insert("min_instances".into(), Value::Integer(q));
                // Over a new service's most (3), the most moves with it.
                if q > 3 {
                    run_of(t).insert("max_instances".into(), Value::Integer(q));
                }
                if *quantity > 100 {
                    notes.push(format!("{name}: {quantity} dynos on Heroku: 100 instances is a roll service's most"));
                }
            }
            q if q <= 0 => notes.push(format!("{name}: scaled to 0 on Heroku, so it isn't running there; `roll up --all` makes and deploys it (take it out of roll.toml to leave it stopped)")),
            _ => {}
        }
        match dyno_size(size) {
            Some((mb, cpu)) => {
                let (m, c) = (mb.clamp(256.0, 16384.0), cpu.clamp(0.25, 8.0));
                run_of(t).insert("memory_mb".into(), Value::Integer(m as i64));
                run_of(t).insert("cpu".into(), Value::Float(c));
                if m < mb || c < cpu {
                    notes.push(format!("{name}: a {} dyno ({} MB, {cpu} vCPU) is more than a roll instance takes (16384 MB, 8 vCPU): set to the most", plain(size), mb as i64));
                }
            }
            None if !size.is_empty() => notes.push(format!("{name}: a {} dyno is a size roll doesn't know: it has a new service's memory and CPU (run.memory_mb and run.cpu set them)", plain(size))),
            None => {}
        }
        for db in &dbs {
            link(t, db);
        }
        out.notes.extend(notes);
        services.push(name);
    }
    for d in h.domains.as_array().into_iter().flatten().filter(|d| d["kind"] == "custom") {
        // It goes in a command to paste.
        let Some((host, arg)) = d["hostname"].as_str().and_then(|h| Some((h, domain_arg(h)?))) else {
            out.notes.push("a custom domain with a name roll can't read isn't carried over".into());
            continue;
        };
        let to = if web { services[0].as_str() } else { "<service>" };
        out.notes.push(format!("{host}: not carried over: `roll domains add {arg} -s {to}`, then change its DNS records to what that prints"));
    }
    if let (Some(stack), region) = (h.app["stack"]["name"].as_str(), h.app["region"]["name"].as_str()) {
        out.notes.push(match stack {
            "container" => format!("{shown}: built from heroku.yml's Dockerfile on Heroku: roll builds the Dockerfile it finds in the root (roll.toml [app] build.dockerfile names another); heroku.yml's release and run commands aren't read"),
            _ => {
                let names: Vec<String> = h.buildpacks.and_then(|b| b.as_array()).into_iter().flatten().filter_map(|b| b["buildpack"]["name"].as_str().or(b["buildpack"]["url"].as_str())).map(plain).take(10).collect();
                let named = if names.is_empty() { String::new() } else { format!(" ({})", names.join(", ")) };
                format!("{shown}: built with buildpacks{named} on the {} stack: roll detects the build; when it can't, build.builder = \"buildpacks\" builds it with Heroku's Cloud Native Buildpacks builder", plain(stack))
            }
        });
        if let Some(r) = region {
            out.notes.push(format!("{shown}: Heroku's region ({}) isn't carried over", plain(r)));
        }
    }
    if let Some((version, commit)) = h.release {
        // A commit id only: it's printed.
        match commit.filter(|c| (7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit())) {
            Some(c) => out.notes.push(format!("{shown}: Heroku runs release v{version}, built from commit {c}: deploy that commit to move what runs")),
            None => out.notes.push(format!("{shown}: Heroku runs release v{version}")),
        }
    }
    if let Some(names) = h.config_vars {
        let mut unreadable = 0;
        for k in names {
            if !env_name(k) {
                unreadable += 1;
                left_out.insert(k.clone());
            } else if !left_out.contains(k) && let Some(note) = heroku_own(k) {
                out.notes.push(note);
                left_out.insert(k.clone());
            }
        }
        if unreadable > 0 {
            out.notes.push(format!("{unreadable} config var(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
        }
    }
    out.notes.push("what Heroku sets when a dyno starts isn't among its config vars: roll sets PORT too, and code that reads DYNO, HEROKU_APP_NAME, HEROKU_SLUG_COMMIT or HEROKU_RELEASE_VERSION reads ROLL_INSTANCE, ROLL_SERVICE, ROLL_GIT_COMMIT or ROLL_DEPLOYMENT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(HerokuImport { toml, notes, services, left_out: left_out.into_iter().collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_fly_railway_and_heroku_files_read_as_roll_toml() {
        let (t, notes) = render_to_toml(
            "services:\n  - type: web\n    name: api\n    runtime: node\n    rootDir: ./server\n    buildCommand: npm ci\n    startCommand: node index.js\n    healthCheckPath: /health\n    disk:\n      name: data\n      mountPath: /var/data\n      sizeGB: 5\n    envVars:\n      - key: DATABASE_URL\n        fromDatabase: { name: main, property: connectionString }\n      - key: SECRET\n        generateValue: true\n      - key: STRIPE_KEY\n        sync: false\n      - key: MODE\n        value: prod\n  - type: worker\n    name: jobs\n    image: { url: ghcr.io/acme/jobs:1 }\n  - type: keyvalue\n    name: cache\ndatabases:\n  - name: main\n",
        )
        .unwrap();
        let f = crate::project::parse_project(&t).unwrap();
        let api = &f.apps["api"];
        assert_eq!((api.root.as_deref(), api.start.as_deref(), api.links.clone()), (Some("server"), Some("node index.js"), vec!["main".to_string()]));
        assert!(t.contains("generate = \"secret\"") && t.contains("MODE = \"prod\"") && !t.contains("DATABASE_URL"), "{t}");
        assert_eq!(f.apps["jobs"].image.as_deref(), Some("ghcr.io/acme/jobs:1"));
        assert!(t.contains("[databases.cache]") && notes.iter().any(|n| n.contains("build command")), "{t} {notes:?}");
        // A disk is a volume of its size at its path, kept running; how its files move is a note.
        let run = api.run.as_ref().unwrap();
        assert_eq!((run["volume"]["mount"].as_str(), run["volume"]["size_gb"].as_integer(), run["min_instances"].as_integer()), (Some("/var/data"), Some(5), Some(1)), "{t}");
        assert!(notes.iter().any(|n| n.contains("api: its disk (5 GB at /var/data)") && n.contains("roll apps cp")), "{notes:?}");
        let (t, notes) = fly_to_toml("app = \"Shop\"\n[env]\nLOG = \"info\"\n[http_service]\ninternal_port = 3000\nmin_machines_running = 1\n[processes]\napp = \"node server.js\"\nworker = \"node worker.js\"\n[[vm]]\nmemory = \"1gb\"\n[mounts]\nsource = \"data\"\ndestination = \"/data\"\ninitial_size = \"10gb\"\nprocesses = [\"app\"]\n[metrics]\nport = 9091\npath = \"/metrics\"\n[deploy]\nrelease_command = \"bin/migrate\"\n").unwrap();
        let f = crate::project::parse_project(&t).unwrap();
        assert_eq!((f.apps["shop-app"].port, f.apps["shop-worker"].kind.as_deref()), (Some(3000), Some("worker")), "{t}");
        // The release command runs once a deploy: the worker goes live after the web group's.
        assert_eq!(f.apps["shop-worker"].run.as_ref().and_then(|r| r.get("release_after")).and_then(|v| v.as_str()), Some("shop-app"), "{t}");
        assert!(t.contains("memory_mb = 1024") && t.contains("port = 9091"), "its [metrics] is scraped: {t}");
        // Its mount is the process's volume, of its initial size; the other process has none.
        let run = f.apps["shop-app"].run.as_ref().unwrap();
        assert_eq!((run["volume"]["mount"].as_str(), run["volume"]["size_gb"].as_integer(), f.apps["shop-worker"].run.as_ref().and_then(|r| r.get("volume"))), (Some("/data"), Some(10), None), "{t}");
        assert!(notes.iter().any(|n| n.contains("shop-app: its mount data (10 GB at /data)") && n.contains("Fly's volume don't move")), "{notes:?}");
        let (t, _) = railway_to_toml(r#"{"deploy": {"startCommand": "npm start", "healthcheckPath": "/up", "numReplicas": 2, "preDeployCommand": ["npm run migrate"]}}"#).unwrap();
        assert!(t.contains("pre_deploy = \"npm run migrate\"") && t.contains("min_instances = 2") && t.contains("health_path = \"/up\""), "{t}");
        let (t, notes) = heroku_to_toml(r#"{"name": "blog", "env": {"SECRET_KEY_BASE": {"generator": "secret"}, "SMTP_HOST": {"description": "your mail server", "required": true}, "RACK_ENV": "production"}, "addons": ["heroku-postgresql:essential-0", "papertrail"], "scripts": {"postdeploy": "rails db:seed"}}"#, Some("web: bundle exec puma\nworker: bundle exec sidekiq\nrelease: rails db:migrate\n")).unwrap();
        let f = crate::project::parse_project(&t).unwrap();
        assert_eq!((f.apps["blog-web"].links.clone(), f.apps["blog-worker"].start.as_deref()), (vec!["db".to_string()], Some("bundle exec sidekiq")), "{t}");
        assert!(t.contains("pre_deploy = \"rails db:migrate\"") && t.contains("ask = ") && notes.iter().any(|n| n.contains("papertrail")), "{t} {notes:?}");
        // The release phase runs once, before any process type moves: the worker after web's.
        assert_eq!(f.apps["blog-worker"].run.as_ref().and_then(|r| r.get("release_after")).and_then(|v| v.as_str()), Some("blog-web"), "{t}");
        // A review app's postdeploy is the web service's preview seed.
        assert!(t.matches("preview_seed = \"rails db:seed\"").count() == 1 && f.apps["blog-web"].run.as_ref().is_some_and(|r| r.contains_key("preview_seed")), "{t}");
        // A Procfile alone: a service per process, named by it, the release phase the web one's.
        let (t, notes) = procfile_to_toml("# a comment\nweb: gunicorn app:app\nworker: celery -A app worker\nclock: python clock.py\nrelease: python manage.py migrate\n").unwrap();
        let f = crate::project::parse_project(&t).unwrap();
        assert_eq!(f.apps.keys().map(String::as_str).collect::<Vec<_>>(), ["clock", "web", "worker"], "{t}");
        assert_eq!((f.apps["web"].kind.as_deref(), f.apps["web"].start.as_deref(), f.apps["clock"].kind.as_deref(), f.apps["clock"].start.as_deref()), (Some("web"), Some("gunicorn app:app"), Some("worker"), Some("python clock.py")), "{t}");
        assert!(t.matches("pre_deploy = \"python manage.py migrate\"").count() == 1 && notes.is_empty(), "{t} {notes:?}");
        let (t, notes) = procfile_to_toml("worker: node jobs.js\nrelease: node migrate.js\n").unwrap();
        assert!(!t.contains("pre_deploy") && notes.iter().any(|n| n.contains("release (node migrate.js) isn't carried over")), "{t} {notes:?}");
        assert!(procfile_to_toml("# nothing yet\n").is_err());
        // Nothing goes missing without a word: two processes that would share a name here are
        // refused, and a line that isn't read or a Procfile with only a release phase is noted.
        let e = procfile_to_toml("web: node web.js\nworker_1: node a.js\nworker-1: node b.js\n").unwrap_err().to_string();
        assert!(e.contains("same name in roll") && e.contains("rename one") && !e.contains("worker"), "never the file's own names: {e}");
        let (t, notes) = procfile_to_toml("Worker.x: node jobs.js\nrelease: node migrate.js\n").unwrap();
        assert!(t.contains("pre_deploy = \"node migrate.js\"") && !t.contains("start") && notes.iter().any(|n| n.contains("Procfile line 1 isn't carried over")) && notes.iter().any(|n| n.contains("no process but release")), "{t} {notes:?}");
    }
}
