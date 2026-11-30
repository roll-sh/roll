//! Running Render services as roll.toml ([`render_services_to_toml`]), from what Render's API
//! (v1) answers about them: what `render_to_toml` builds from a Blueprint, plus what a Blueprint
//! leaves to the dashboard (the instance type, the disk, the custom domains). It's given the
//! variables' names only, so no value can reach roll.toml or a note.

use super::{Out, domain_arg, env_name, err, link, name_of, plain, run_of};
use crate::project::ProjectError;
use std::collections::{BTreeMap, BTreeSet};
use toml::{Table, Value};

/// Render's own variables and what a roll instance reads instead (docs/apps/moving-from.md,
/// "Render", lists the same): `""` for one with nothing in its place.
pub const RENDER_OWN: [(&str, &str); 11] = [
    ("RENDER_EXTERNAL_URL", "ROLL_PUBLIC_URL"),
    ("RENDER_EXTERNAL_HOSTNAME", "the host in ROLL_PUBLIC_URL"),
    ("RENDER_SERVICE_NAME", "ROLL_SERVICE"),
    ("RENDER_SERVICE_ID", "ROLL_SERVICE_ID"),
    ("RENDER_INSTANCE_ID", "ROLL_INSTANCE"),
    ("RENDER_GIT_COMMIT", "ROLL_GIT_COMMIT"),
    ("RENDER_GIT_BRANCH", "ROLL_GIT_BRANCH"),
    ("RENDER_GIT_REPO_SLUG", ""),
    ("RENDER_SERVICE_TYPE", ""),
    ("IS_PULL_REQUEST", ""),
    ("RENDER", ""),
];

/// What to say of `name` if it's Render's own variable (one of [`RENDER_OWN`], any other
/// `RENDER_*`, or `PORT`), which never goes in the variables.
fn render_own(name: &str) -> Option<String> {
    if name == "PORT" {
        return Some("PORT: left out of the variables: roll sets it, and the app listens on it".into());
    }
    let to = RENDER_OWN.iter().find(|(k, _)| *k == name).map(|(_, to)| *to).or_else(|| name.starts_with("RENDER_").then_some(""))?;
    Some(match to {
        "" => format!("{name}: Render's own, left out of the variables: nothing replaces it"),
        to => format!("{name}: Render's own, left out of the variables: read {to} instead"),
    })
}

/// An instance type as a roll instance's memory (MiB) and vCPU: the named ones (a `_legacy` one
/// as the one it's named after), and a sized one by what its name says (`2c-4g`, `0.5c-512mb`).
/// `None` for one roll doesn't know (`custom`).
fn render_plan(plan: &str) -> Option<(f64, f64)> {
    let p = plan.trim().to_ascii_lowercase();
    let p = p.strip_suffix("_legacy").unwrap_or(&p);
    if let Some((cpu, mem)) = p.split_once("c-") {
        let cpu = cpu.parse::<f64>().ok()?;
        let mb = match mem.strip_suffix("mb") {
            Some(mb) => mb.parse::<f64>().ok()?,
            None => mem.strip_suffix("gb").or_else(|| mem.strip_suffix('g'))?.parse::<f64>().ok()? * 1024.0,
        };
        return (cpu.is_finite() && mb.is_finite() && cpu > 0.0 && mb > 0.0).then_some((mb, cpu));
    }
    Some(match p {
        "free" => (512.0, 0.1),
        "starter" => (512.0, 0.5),
        "starter_plus" => (1024.0, 1.0),
        "standard" => (2048.0, 1.0),
        "standard_plus" => (3072.0, 1.5),
        "pro" => (4096.0, 2.0),
        "pro_plus" => (8192.0, 4.0),
        "pro_max" => (16384.0, 4.0),
        "pro_ultra" => (32768.0, 8.0),
        _ => return None,
    })
}

/// A variable of a running Render service: its name and where its value comes from. Never the
/// value: this module can't put one in roll.toml or a note.
pub struct RenderVar<'a> {
    pub name: &'a str,
    /// The database (its Render id, one of [`RenderLive::databases`]) its value connects to.
    pub database: Option<&'a str>,
}

/// A Postgres or Key Value instance of the services' workspace.
pub struct RenderDatabase<'a> {
    /// Its Render id (`dpg-…`, `red-…`).
    pub id: &'a str,
    pub name: &'a str,
    /// `postgres` or `redis`.
    pub kind: &'a str,
    /// It's in the Render environment that was asked for, so it's named even if nothing uses it.
    pub in_environment: bool,
}

/// One running service.
pub struct RenderService<'a> {
    /// The service, as `GET /services` lists it.
    pub service: &'a serde_json::Value,
    /// Its custom domains (`GET /services/{id}/custom-domains`, each `customDomain`).
    pub domains: &'a [serde_json::Value],
    /// Its variables: its own, then its env groups'.
    pub vars: &'a [RenderVar<'a>],
    /// The env groups linked to it, by name.
    pub groups: &'a [&'a str],
    /// Its secret files and its env groups', by name.
    pub secret_files: &'a [&'a str],
}

/// Running Render services, as Render's API (v1) answers.
pub struct RenderLive<'a> {
    pub services: &'a [RenderService<'a>],
    pub databases: &'a [RenderDatabase<'a>],
}

/// One service of a [`RenderImport`].
pub struct RenderImported {
    /// Its name in roll.toml.
    pub name: String,
    /// Its variables that stay out of the `.env` file: a Render database's connection, Render's
    /// own, and names a `.env` file can't hold. Each has a note saying why.
    pub left_out: Vec<String>,
}

/// What [`render_services_to_toml`] makes of running services.
pub struct RenderImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// The services it declares, in the order they were given.
    pub services: Vec<RenderImported>,
}

/// Running Render services as roll.toml, built as [`super::render_to_toml`] builds one from a
/// Blueprint: a service each (web, private, worker, cron; a static site a web service), its start
/// and pre-deploy commands or its image, its health path and schedule, and the Postgres and Key
/// Value instances its variables connect to as roll's databases, linked. What only the running
/// service says is here too: its instance type as memory and CPU, its instances and autoscaling,
/// and its disk as a volume. Everything else is a note: the build command, each custom domain
/// (with the command that adds it), secret files, and the variables that are a database's
/// connection or Render's own.
pub fn render_services_to_toml(r: &RenderLive<'_>) -> Result<RenderImport, ProjectError> {
    let mut out = Out::default();
    let mut names: Vec<String> = Vec::new();
    for s in r.services {
        let shown = s.service["name"].as_str().unwrap_or("");
        let n = name_of(shown);
        if n.is_empty() {
            return Err(err(format!("{:?} has no name roll can use (a-z, 0-9 and -)", plain(shown))));
        }
        if names.contains(&n) {
            return Err(err(format!("two of the Render services read as {n} in roll.toml (a name is a-z, 0-9 and -, at most 32): import them one at a time with --service, and rename one")));
        }
        names.push(n);
    }
    if names.is_empty() {
        return Err(err("Render listed no service to import"));
    }
    // The databases a service's variables connect to, by their Render id: roll's own.
    let mut dbs: BTreeMap<&str, String> = BTreeMap::new();
    for d in r.databases {
        let (what, kind, sets, moves) = match d.kind {
            "postgres" => ("Postgres", "postgres", "DATABASE_URL", "move its rows with roll apps data copy --from-url (the old database's external URL on stdin)"),
            _ => ("Key Value", "redis", "REDIS_URL", "its keys don't move"),
        };
        let shown = plain(d.name);
        if !r.services.iter().any(|s| s.vars.iter().any(|v| v.database == Some(d.id))) {
            if d.in_environment {
                out.notes.push(format!("{shown}: a {what} instance of the Render environment that none of these services' variables connect to: not declared (a [databases.<name>] with kind = \"{kind}\" declares one)"));
            }
            continue;
        }
        let mut n = name_of(d.name);
        if n.is_empty() {
            n = kind.to_string();
        }
        if names.contains(&n) || out.databases.contains_key(&n) {
            // A service has its name: a link would name either.
            n = format!("{}-{}", n.chars().take(29).collect::<String>().trim_end_matches('-'), if kind == "postgres" { "db" } else { "kv" });
            if names.contains(&n) || out.databases.contains_key(&n) {
                return Err(err(format!("{shown}: the {what} instance's name is taken in roll.toml, and so is {n}: rename it on Render, or import the services one at a time")));
            }
        }
        out.database(&n, kind);
        out.notes.push(format!("{shown}: a roll {} database{}; its link sets {sets}. It's new and empty: {moves}", if kind == "postgres" { "Postgres" } else { "Redis" }, if n == shown { String::new() } else { format!(", {n}") }));
        dbs.insert(d.id, n);
    }
    let mut services = Vec::new();
    let mut regions = BTreeSet::new();
    let mut repos: Vec<(String, String)> = Vec::new();
    for (s, name) in r.services.iter().zip(&names) {
        let (v, d) = (s.service, &s.service["serviceDetails"]);
        let specific = &d["envSpecificDetails"];
        let kind = v["type"].as_str().unwrap_or("");
        let roll_type = match kind {
            "web_service" | "private_service" | "static_site" => "web",
            "background_worker" => "worker",
            "cron_job" => "cron",
            other => return Err(err(format!("{name}: a Render service of type {:?} isn't one roll knows (web_service, private_service, background_worker, cron_job, static_site)", plain(other)))),
        };
        let mut notes = Vec::new();
        let mut left_out = BTreeSet::new();
        let t = out.app(name)?;
        t.insert("type".into(), Value::String(roll_type.into()));
        if kind == "private_service" {
            run_of(t).insert("public".into(), Value::Boolean(false));
        }
        // What runs: a prebuilt image, or its folder in the repository (none: the checkout's own).
        let runtime = d["runtime"].as_str().or(d["env"].as_str()).unwrap_or("");
        let root = v["rootDir"].as_str().unwrap_or("").trim().trim_start_matches("./").trim_end_matches('/');
        let root = match root {
            "" | "." => ".",
            r if r.starts_with('/') || r.split('/').any(|c| c == "..") => {
                notes.push(format!("{name}: its root directory on Render isn't a folder inside the repository: set root"));
                "."
            }
            r => r,
        };
        match v["imagePath"].as_str().map(str::trim).filter(|i| runtime == "image" && !i.is_empty()) {
            Some(image) => {
                t.insert("image".into(), Value::String(image.into()));
                if v["registryCredential"].is_object() || specific["registryCredential"].is_object() {
                    notes.push(format!("{name}: Render pulls its image with a registry credential: give roll the login (`roll apps registry -s {name} --username <user>`, the password on stdin)"));
                }
            }
            None => {
                t.insert("root".into(), Value::String(root.into()));
            }
        }
        let command = |c: &serde_json::Value| c.as_str().map(str::trim).filter(|c| !c.is_empty() && c.len() <= 2000 && !c.contains('\0')).map(str::to_string);
        if let Some(c) = command(&specific["startCommand"]).or_else(|| command(&specific["dockerCommand"])) {
            t.insert("start".into(), Value::String(c));
        }
        if let Some(c) = command(&specific["preDeployCommand"]) {
            run_of(t).insert("pre_deploy".into(), Value::String(c));
        }
        if kind == "static_site" {
            notes.push(format!(
                "{name}: a static site: its build command ({}) and publish directory ({}) aren't carried over: roll detects a static build (`build` and `output` in its root's roll.toml [app] set them); its redirect and header rules weren't read",
                plain(d["buildCommand"].as_str().unwrap_or("none")),
                plain(d["publishPath"].as_str().unwrap_or("none"))
            ));
        } else if runtime == "docker" {
            // Its Dockerfile, when it isn't the one roll finds in the root.
            let path = specific["dockerfilePath"].as_str().unwrap_or("").trim().trim_start_matches("./");
            let path = path.strip_prefix(root).and_then(|p| p.strip_prefix('/')).unwrap_or(path);
            if !path.is_empty() && path != "Dockerfile" {
                if path.starts_with('/') || path.split('/').any(|c| c == "..") || path.len() > 200 {
                    notes.push(format!("{name}: its Dockerfile on Render isn't inside its root: set build.dockerfile"));
                } else {
                    let mut build = Table::new();
                    build.insert("dockerfile".into(), Value::String(path.into()));
                    t.insert("build".into(), Value::Table(build));
                }
            }
            let context = specific["dockerContext"].as_str().unwrap_or("").trim().trim_start_matches("./").trim_end_matches('/');
            if !["", ".", root].contains(&context) {
                notes.push(format!("{name}: its Docker build context on Render ({}) isn't its root ({root}): roll builds in the root", plain(context)));
            }
        } else if let Some(b) = command(&specific["buildCommand"]) {
            notes.push(format!("{name}: its build command ({}) isn't carried over: roll detects the build (roll.toml [app] build in its root sets one)", plain(&b)));
        }
        if let Some(c) = d["schedule"].as_str().map(str::trim).filter(|c| roll_type == "cron" && !c.is_empty()) {
            t.insert("schedule".into(), Value::String(c.into()));
        }
        if let Some(p) = d["healthCheckPath"].as_str().filter(|p| kind == "web_service" && !p.is_empty()) {
            if p.starts_with('/') && p.len() <= 200 && p.bytes().all(|b| b.is_ascii_graphic()) {
                run_of(t).insert("health_path".into(), Value::String(p.into()));
            } else {
                notes.push(format!("{name}: its health check path isn't one roll takes (a path starting with /): set run.health_path"));
            }
        }
        if let Some(s) = d["maxShutdownDelaySeconds"].as_i64().filter(|s| (1..=300).contains(s) && *s != 30) {
            run_of(t).insert("drain_s".into(), Value::Integer(s));
        }
        // Its instance type as memory and CPU (a static site has none).
        let plan = d["plan"].as_str().unwrap_or("");
        match render_plan(plan) {
            Some((mb, cpu)) => {
                let (m, c) = (mb.clamp(256.0, 16384.0), cpu.clamp(0.25, 8.0));
                run_of(t).insert("memory_mb".into(), Value::Integer(m as i64));
                run_of(t).insert("cpu".into(), Value::Float(c));
                if m < mb || c < cpu {
                    notes.push(format!("{name}: a {} instance ({} MB, {cpu} vCPU) is more than a roll instance takes (16384 MB, 8 vCPU): set to the most", plain(plan), mb as i64));
                }
            }
            None if !plan.is_empty() => notes.push(format!("{name}: a {} instance is a size roll doesn't know: it has a new service's memory and CPU (run.memory_mb and run.cpu set them)", plain(plan))),
            None => {}
        }
        // Its disk: a volume of the same size at the same path, which one instance writes.
        let disk = d["disk"].as_object();
        if let Some(disk) = disk {
            let mount = disk.get("mountPath").and_then(|m| m.as_str()).unwrap_or("").trim();
            let size = disk.get("sizeGB").and_then(|s| s.as_i64()).unwrap_or(0);
            if !mount.starts_with('/') || mount == "/" || mount.len() > 200 || mount.contains("..") || size < 1 {
                notes.push(format!("{name}: its disk isn't carried over (a volume has a mount path other than / and a size in GB): `roll apps set --volume <mount>:<GB> -s {name}`"));
            } else {
                let mut volume = Table::new();
                volume.insert("mount".into(), Value::String(mount.into()));
                volume.insert("size_gb".into(), Value::Integer(size.min(500)));
                run_of(t).insert("volume".into(), Value::Table(volume));
                notes.push(format!(
                    "{name}: its disk ({size} GB at {}) is a roll volume{}, new and empty: the files on Render's disk don't move (copy them over before the DNS changes); one instance writes a volume",
                    plain(mount),
                    if size > 500 { " of 500 GB, a volume's most" } else { "" }
                ));
            }
        }
        // How many run: autoscaling's range and targets, else the count set by hand. A free
        // instance sleeps when idle, as a roll service with no instances kept does.
        let auto = &d["autoscaling"];
        if matches!(kind, "web_service" | "private_service" | "background_worker") && disk.is_none() {
            if auto["enabled"] == true {
                let min = auto["min"].as_i64().unwrap_or(1).clamp(1, 100);
                let most = auto["max"].as_i64().unwrap_or(min);
                run_of(t).insert("min_instances".into(), Value::Integer(min));
                run_of(t).insert("max_instances".into(), Value::Integer(most.clamp(min, 100)));
                if most > 100 {
                    notes.push(format!("{name}: autoscaling up to {most} on Render: 100 instances is a roll service's most"));
                }
                for (key, criterion) in [("cpu_target", "cpu"), ("memory_target", "memory")] {
                    let c = &auto["criteria"][criterion];
                    let Some(percent) = c["percentage"].as_i64().filter(|_| c["enabled"] == true) else { continue };
                    if roll_type == "web" {
                        run_of(t).insert(key.into(), Value::Integer(percent.clamp(10, 100)));
                    } else {
                        notes.push(format!("{name}: autoscaling on {criterion} isn't carried over: a roll worker runs min_instances, or follows its work (run.scale)"));
                    }
                }
            } else {
                match d["numInstances"].as_i64() {
                    Some(n) if n >= 1 && plan != "free" => {
                        let n = n.min(100);
                        run_of(t).insert("min_instances".into(), Value::Integer(n));
                        // Over a new service's most (3), the most moves with it.
                        if n > 3 {
                            run_of(t).insert("max_instances".into(), Value::Integer(n));
                        }
                    }
                    _ => {}
                }
            }
        }
        if v["suspended"] == "suspended" {
            notes.push(format!("{name}: suspended on Render, so it isn't running there; `roll up --all` makes and deploys it (take it out of roll.toml to leave it stopped)"));
        }
        // Its variables, by name: a database's connection is the link's to set, and Render's own
        // have roll's in their place.
        let mut unreadable = 0;
        for var in s.vars {
            let k = var.name;
            if !env_name(k) {
                unreadable += 1;
                left_out.insert(k.to_string());
            } else if let Some(db) = var.database.and_then(|id| dbs.get(id)) {
                link(t, db);
                if left_out.insert(k.to_string()) {
                    notes.push(format!("{name}: {k} left out of the variables: the link to {db} sets its URL"));
                }
            } else if !left_out.contains(k) && let Some(note) = render_own(k) {
                notes.push(format!("{name}: {note}"));
                left_out.insert(k.to_string());
            }
        }
        if unreadable > 0 {
            notes.push(format!("{name}: {unreadable} variable(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
        }
        if !s.secret_files.is_empty() {
            let files: Vec<String> = s.secret_files.iter().map(|f| plain(f)).collect();
            notes.push(format!("{name}: its secret files ({}) aren't carried over: keep each as a file with `roll apps vars --as-file NAME=/etc/secrets/<file> -s {name}`", files.join(", ")));
        }
        // Each custom domain, with the command that adds it: a name and its www pair (Render adds
        // both, one redirecting to the other) in one.
        let hosts: Vec<(&str, &str)> = s.domains.iter().filter_map(|d| Some((d["name"].as_str()?, d["redirectForName"].as_str().unwrap_or("")))).collect();
        let pair = |a: &str, b: &str| a.strip_prefix("www.") == Some(b) || b.strip_prefix("www.") == Some(a);
        for (host, redirects_to) in &hosts {
            // The redirecting half of a pair is added with its other half.
            if !redirects_to.is_empty() && pair(host, redirects_to) && hosts.iter().any(|(h, to)| h == redirects_to && to.is_empty()) {
                continue;
            }
            let Some(arg) = domain_arg(host) else {
                notes.push(format!("{name}: a custom domain with a name roll can't read isn't carried over"));
                continue;
            };
            let www = hosts.iter().any(|(h, to)| to == host && pair(h, host));
            notes.push(format!("{host}: not carried over: `roll domains add {arg}{} -s {name}`, then change its DNS records to what that prints", if www { " --www" } else { "" }));
        }
        let paths = |k: &str| v["buildFilter"][k].as_array().is_some_and(|p| !p.is_empty());
        if paths("paths") || paths("ignoredPaths") {
            notes.push(format!("{name}: its build filter isn't carried over: `watch` in its root's roll.toml [app] names the paths a push must touch to deploy"));
        }
        if d["ipAllowList"].as_array().is_some_and(|l| l.iter().any(|b| !matches!(b["cidrBlock"].as_str(), Some("0.0.0.0/0" | "::/0")))) {
            notes.push(format!("{name}: its IP allow list on Render isn't carried over: on roll it answers every address until you set its own rules"));
        }
        if let Some(region) = d["region"].as_str().filter(|r| !r.is_empty()) {
            regions.insert(plain(region));
        }
        if let Some(repo) = v["repo"].as_str().filter(|r| !r.is_empty() && runtime != "image") {
            repos.push((name.clone(), plain(repo)));
        }
        out.notes.extend(notes);
        services.push(RenderImported { name: name.clone(), left_out: left_out.into_iter().collect() });
    }
    // An env group's variables are among those of each service it's linked to.
    let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (s, name) in r.services.iter().zip(&names) {
        for g in s.groups {
            groups.entry(*g).or_default().push(name.as_str());
        }
    }
    for (g, of) in groups {
        out.notes.push(match of.as_slice() {
            [one] => format!("{}: an env group of {one}: its variables are among {one}'s", plain(g)),
            many => format!("{}: an env group that {} share: its variables are among each one's (to keep one copy, put them in the project's roll secrets instead: every service of the project gets those)", plain(g), many.join(", ")),
        });
    }
    // roll.toml's roots are folders of one checkout: services of several repositories aren't.
    let distinct: BTreeSet<&str> = repos.iter().map(|(_, r)| r.as_str()).collect();
    if distinct.len() > 1 {
        for (name, repo) in &repos {
            out.notes.push(format!("{name}: deploys {repo} on Render: these services come from more than one repository, so run `roll up` for it in that one's checkout (or give it `git` in place of root)"));
        }
    }
    if !regions.is_empty() {
        out.notes.push(format!("Render's region ({}) isn't carried over", regions.into_iter().collect::<Vec<_>>().join(", ")));
    }
    out.notes.push("what Render sets when an instance starts isn't among its variables: roll sets PORT too, and code that reads RENDER_EXTERNAL_URL, RENDER_SERVICE_NAME, RENDER_INSTANCE_ID or RENDER_GIT_COMMIT reads ROLL_PUBLIC_URL, ROLL_SERVICE, ROLL_INSTANCE or ROLL_GIT_COMMIT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(RenderImport { toml, notes, services })
}
