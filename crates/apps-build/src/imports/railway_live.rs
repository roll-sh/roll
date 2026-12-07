//! A running Railway project's environment as roll.toml ([`railway_project_to_toml`]), from what
//! Railway's public GraphQL API answers about it: what `railway_to_toml` builds from one
//! service's `railway.json`, for every service, plus what Railway keeps outside the file (the
//! other services, the databases, the volumes, the domains and the variables' references). It's
//! given the variables' names and the names their references read, never a value, so no value
//! can reach roll.toml or a note.

use super::{Out, domain_arg, env_name, err, link, name_of, plain, railway_buildpacks, run_of, with_buildpacks};
use crate::project::ProjectError;
use std::collections::{BTreeMap, BTreeSet};
use toml::{Table, Value};

/// Railway's own variables and what a roll instance reads instead (docs/apps/moving-from.md,
/// "Railway", lists the same): `""` for one with nothing in its place. One whose replacement is a
/// bare name means the same there, so a reference to it is rewritten.
pub const RAILWAY_OWN: [(&str, &str); 15] = [
    ("RAILWAY_PUBLIC_DOMAIN", "ROLL_PUBLIC_URL (a URL with its scheme, not a hostname)"),
    ("RAILWAY_PRIVATE_DOMAIN", "ROLL_PRIVATE_HOST"),
    ("RAILWAY_ENVIRONMENT", "ROLL_ENVIRONMENT"),
    ("RAILWAY_ENVIRONMENT_NAME", "ROLL_ENVIRONMENT"),
    ("RAILWAY_SERVICE_NAME", "ROLL_SERVICE"),
    ("RAILWAY_SERVICE_ID", "ROLL_SERVICE_ID"),
    ("RAILWAY_PROJECT_ID", "ROLL_PROJECT"),
    ("RAILWAY_PROJECT_NAME", ""),
    ("RAILWAY_DEPLOYMENT_ID", "ROLL_DEPLOYMENT"),
    ("RAILWAY_REPLICA_ID", "ROLL_INSTANCE"),
    ("RAILWAY_REPLICA_REGION", ""),
    ("RAILWAY_GIT_COMMIT_SHA", "ROLL_GIT_COMMIT"),
    ("RAILWAY_GIT_BRANCH", "ROLL_GIT_BRANCH"),
    ("RAILWAY_GIT_AUTHOR", ""),
    ("RAILWAY_GIT_COMMIT_MESSAGE", ""),
];

/// What replaces Railway's own variable `name` (one of [`RAILWAY_OWN`]; any other `RAILWAY_*`
/// has nothing): `None` for a variable that isn't Railway's.
fn own_to(name: &str) -> Option<&'static str> {
    RAILWAY_OWN.iter().find(|(k, _)| *k == name).map(|(_, to)| *to).or_else(|| name.starts_with("RAILWAY_").then_some(""))
}

/// What to say of `name` if it's Railway's own variable (or `PORT`), which never goes in the
/// variables.
fn railway_own(name: &str) -> Option<String> {
    if name == "PORT" {
        return Some("PORT: left out of the variables: roll sets it, and the app listens on it".into());
    }
    Some(match own_to(name)? {
        "" => format!("{name}: Railway's own, left out of the variables: nothing replaces it"),
        to => format!("{name}: Railway's own, left out of the variables: read {to} instead"),
    })
}

/// The database a Railway service is, by the image it runs (Railway's database templates are
/// services of an image with a volume): `postgres`, `redis`, `mysql`, `mongo` or `rabbitmq`. Only an image
/// named as the database itself counts (`postgres-ssl`, not `postgrest` or `postgres-exporter`):
/// a database taken for a service still runs, a service taken for a database wouldn't be imported.
pub fn railway_database(image: &str) -> Option<&'static str> {
    let last = image.trim().rsplit('/').next().unwrap_or("");
    let repo = last.split(['@', ':']).next().unwrap_or("").to_ascii_lowercase();
    Some(match repo.as_str() {
        "postgres" | "postgresql" | "postgres-ssl" | "postgis" | "pgvector" | "timescaledb" | "timescaledb-ha" => "postgres",
        "redis" | "redis-stack" | "redis-stack-server" | "valkey" => "redis",
        "mysql" | "mariadb" => "mysql",
        "mongo" | "mongodb" | "mongodb-community-server" => "mongo",
        "rabbitmq" => "rabbitmq",
        _ => return None,
    })
}

/// The variable of a roll database's link that holds what `var` of a Railway database of `kind`
/// does (docs/apps/README.md, "roll databases"), if one does.
fn link_var(kind: &str, var: &str) -> Option<&'static str> {
    Some(match (kind, var) {
        ("postgres", "DATABASE_URL" | "DATABASE_PRIVATE_URL") => "DATABASE_URL",
        ("postgres", "PGHOST") => "PGHOST",
        ("postgres", "PGPORT") => "PGPORT",
        ("postgres", "PGUSER" | "POSTGRES_USER") => "PGUSER",
        ("postgres", "PGPASSWORD" | "POSTGRES_PASSWORD") => "PGPASSWORD",
        ("postgres", "PGDATABASE" | "POSTGRES_DB") => "PGDATABASE",
        ("redis", "REDIS_URL" | "REDIS_PRIVATE_URL") => "REDIS_URL",
        ("mongodb", "MONGO_URL" | "MONGO_PRIVATE_URL") => "MONGODB_URL",
        ("mongodb", "MONGOHOST") => "MONGODB_HOST",
        ("mongodb", "MONGOPORT") => "MONGODB_PORT",
        ("mongodb", "MONGOUSER" | "MONGO_INITDB_ROOT_USERNAME") => "MONGODB_USER",
        ("mongodb", "MONGOPASSWORD" | "MONGO_INITDB_ROOT_PASSWORD") => "MONGODB_PASSWORD",
        ("rabbitmq", "RABBITMQ_URL" | "RABBITMQ_PRIVATE_URL" | "AMQP_URL" | "AMQP_PRIVATE_URL") => "AMQP_URL",
        ("rabbitmq", "RABBITMQ_HOST" | "RABBITMQHOST") => "RABBITMQ_HOST",
        ("rabbitmq", "RABBITMQ_PORT" | "RABBITMQPORT") => "RABBITMQ_PORT",
        ("rabbitmq", "RABBITMQ_USER" | "RABBITMQ_DEFAULT_USER") => "RABBITMQ_USER",
        ("rabbitmq", "RABBITMQ_PASSWORD" | "RABBITMQ_PASS" | "RABBITMQ_DEFAULT_PASS") => "RABBITMQ_PASSWORD",
        ("rabbitmq", "RABBITMQ_VHOST" | "RABBITMQ_DEFAULT_VHOST") => "RABBITMQ_VHOST",
        _ => return None,
    })
}

/// Whether a Railway database of `kind` (as roll calls it) is a template's service here, not a
/// roll database.
fn is_template(kind: &str) -> bool {
    matches!(kind, "mongodb" | "rabbitmq")
}

/// A roll database of `kind` as a note says it, the URL its link sets, and everything it sets.
fn kind_words(kind: &str) -> (&'static str, &'static str, &'static str) {
    match kind {
        "postgres" => ("Postgres", "DATABASE_URL", "DATABASE_URL and PGHOST, PGPORT, PGUSER, PGPASSWORD, PGDATABASE"),
        "redis" => ("Redis", "REDIS_URL", "REDIS_URL"),
        "rabbitmq" => ("RabbitMQ", "AMQP_URL", "AMQP_URL and RABBITMQ_HOST, RABBITMQ_PORT, RABBITMQ_USER, RABBITMQ_PASSWORD, RABBITMQ_VHOST"),
        _ => ("MongoDB", "MONGODB_URL", "MONGODB_URL and MONGODB_HOST, MONGODB_PORT, MONGODB_USER, MONGODB_PASSWORD, MONGODB_DATABASE"),
    }
}

/// One `${{ … }}` of a variable's value: the namespace it reads (a service's name as Railway
/// shows it, `shared`, or none for the service's own) and the variable. Whoever reads the value
/// passes only what it checked: a namespace that's a service or database given here (else `""`),
/// and a variable's name (else `""`).
pub struct RailwayRef<'a> {
    pub namespace: Option<&'a str>,
    pub var: &'a str,
}

/// A variable of a running Railway service: its name and what its value reads. Never the value:
/// this module can't put one in roll.toml or a note.
pub struct RailwayVar<'a> {
    pub name: &'a str,
    /// The references in its value (unrendered), in the order they're written.
    pub refs: &'a [RailwayRef<'a>],
    /// The value is one reference and nothing else.
    pub whole: bool,
    /// The database (its name, one of [`RailwayLive::databases`]) whose private host the value
    /// names as text, with no reference.
    pub connects: Option<&'a str>,
}

/// A volume mounted in a service.
pub struct RailwayVolume<'a> {
    pub mount: &'a str,
    pub size_mb: i64,
}

/// A service of the environment that is a database ([`railway_database`] says so).
pub struct RailwayDatabase<'a> {
    /// Its name as Railway shows it, which references name it by.
    pub name: &'a str,
    /// `postgres`, `redis`, `mysql`, `mongo` or `rabbitmq`.
    pub kind: &'a str,
}

/// One running service that isn't a database.
pub struct RailwayService<'a> {
    /// Its instance in the environment, as `environment.serviceInstances` answers it.
    pub instance: &'a serde_json::Value,
    pub volumes: &'a [RailwayVolume<'a>],
    /// Its variables, shared ones it references filled in.
    pub vars: &'a [RailwayVar<'a>],
    /// The project's shared variables its own reference, by name.
    pub shared: &'a [&'a str],
}

/// A Railway project's environment, as Railway's API answers.
pub struct RailwayLive<'a> {
    pub services: &'a [RailwayService<'a>],
    pub databases: &'a [RailwayDatabase<'a>],
}

/// One service of a [`RailwayImport`].
pub struct RailwayImported {
    /// Its name in roll.toml.
    pub name: String,
    /// Its variables that stay out of the `.env` file: a link's own, Railway's own, ones whose
    /// references roll has nothing for, and names a `.env` file can't hold. Each has a note.
    pub left_out: Vec<String>,
    /// The variables whose references are written as roll's: for each, what replaces each of its
    /// references, in order (`${{ DATABASE_URL }}`).
    pub rewrites: BTreeMap<String, Vec<String>>,
}

/// What [`railway_project_to_toml`] makes of a running project.
pub struct RailwayImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// The services it declares, in the order they were given.
    pub services: Vec<RailwayImported>,
}

/// `${{ name }}`, a reference as roll writes one.
fn reference(name: &str) -> String {
    format!("${{{{ {name} }}}}")
}

/// What a reference becomes on roll: the text that replaces it, and what to say when that isn't
/// the same reference under the same name.
struct Resolved {
    text: String,
    change: Option<String>,
}

/// Where a reference's namespaces lead.
struct Names<'a> {
    /// A Railway database that's a roll database here (or a MongoDB or RabbitMQ template service):
    /// its roll name and kind (`postgres`, `redis`, `mongodb`, `rabbitmq`).
    dbs: BTreeMap<&'a str, (String, &'static str)>,
    /// A Railway database roll has none for (MySQL), by what it is.
    unmoved: BTreeMap<&'a str, &'static str>,
    /// A service, by its name on Railway: its name in roll.toml.
    services: BTreeMap<&'a str, &'a str>,
}

impl Names<'_> {
    /// What `f` becomes in a service that links `linked` (each roll database's kind). `Err` says
    /// why the variable can't keep it.
    fn resolve(&self, f: &RailwayRef<'_>, linked: &BTreeMap<&str, &str>) -> Result<Resolved, String> {
        let var = f.var;
        if !env_name(var) {
            return Err("its value has a reference roll can't read: set it yourself".into());
        }
        let Some(ns) = f.namespace else {
            // Another of the service's own variables, or one Railway sets.
            return match own_to(var) {
                None => Ok(Resolved { text: reference(var), change: None }),
                Some(to) if env_name(to) => Ok(Resolved { text: reference(to), change: Some(format!("{var} is {to}")) }),
                Some("") => Err(format!("it reads Railway's own {var}, which nothing replaces")),
                Some(to) => Err(format!("it reads Railway's own {var}: set it yourself from {to}")),
            };
        };
        if ns == "shared" {
            return Err(format!("it reads the shared variable {var}, which Railway didn't answer: set it yourself"));
        }
        if let Some((db, kind)) = self.dbs.get(ns) {
            let (what, _, all) = kind_words(kind);
            if linked.values().filter(|k| *k == kind).count() > 1 {
                return Err(format!("this service links more than one {what} database, and each link's variables take its database's name as a prefix: set it yourself"));
            }
            return match link_var(kind, var) {
                Some(to) => Ok(Resolved { text: reference(to), change: Some(format!("{}.{var} is {to}, which the link to {db} sets", plain(ns))) }),
                None => Err(format!("it reads {}'s {var}, which the link to {db} has nothing for (it sets {all}): set it yourself", plain(ns))),
            };
        }
        if let Some(what) = self.unmoved.get(ns) {
            return Err(format!("it reads {}, a {what} database that isn't moved: set it to where the database is", plain(ns)));
        }
        let Some(service) = self.services.get(ns) else {
            return Err("it reads a service this environment doesn't have: set it yourself".into());
        };
        // Another service's: its own variables, its port and its private host are read on roll too.
        match (var, own_to(var)) {
            ("RAILWAY_PRIVATE_DOMAIN", _) => Ok(Resolved { text: reference(&format!("{service}.ROLL_PRIVATE_HOST")), change: Some(format!("{}.{var} is {service}.ROLL_PRIVATE_HOST", plain(ns))) }),
            ("RAILWAY_PUBLIC_DOMAIN", _) => Err(format!("it reads {}'s public domain: set it yourself from `{}` (a URL with its scheme, not a hostname)", plain(ns), reference(&format!("{service}.ROLL_PUBLIC_URL")))),
            (_, Some(_)) => Err(format!("it reads Railway's own {var} of {}, which nothing replaces", plain(ns))),
            (_, None) => Ok(Resolved { text: reference(&format!("{service}.{var}")), change: (*service != ns).then(|| format!("{} is {service} here", plain(ns))) }),
        }
    }
}

/// A Railway project's environment as roll.toml, built as [`super::railway_to_toml`] builds one
/// service from `railway.json`: a service each (a cron schedule a cron service; a domain, a
/// health check or another service's reference a web service; else a worker), its start and
/// pre-deploy commands, its image or its root directory and Dockerfile, its health path, replicas
/// and restart policy, its volume, and the Postgres and Redis services its variables read as
/// roll's databases, linked, and a MongoDB (RabbitMQ) service as the `mongodb` (`rabbitmq`)
/// template's service, linked.
/// Everything else is a note: the build command, each domain (with the command that adds one),
/// MySQL services, and the variables that are a link's to
/// set, Railway's own, or read something roll has nothing for. A reference roll has a
/// counterpart for is kept, written as roll's ([`RailwayImported::rewrites`]).
pub fn railway_project_to_toml(r: &RailwayLive<'_>) -> Result<RailwayImport, ProjectError> {
    let mut out = Out::default();
    let mut names: Vec<String> = Vec::new();
    for s in r.services {
        let shown = s.instance["serviceName"].as_str().unwrap_or("");
        let n = name_of(shown);
        if n.is_empty() {
            return Err(err(format!("{:?} has no name roll can use (a-z, 0-9 and -)", plain(shown))));
        }
        if names.contains(&n) {
            return Err(err(format!("two of the Railway services read as {n} in roll.toml (a name is a-z, 0-9 and -, at most 32): rename one of them on Railway")));
        }
        names.push(n);
    }
    if names.is_empty() {
        return Err(err(if r.databases.is_empty() { "the Railway environment has no service to import" } else { "the Railway environment has databases only, and no service to import" }));
    }
    let mut known = Names { dbs: BTreeMap::new(), unmoved: BTreeMap::new(), services: BTreeMap::new() };
    for (s, name) in r.services.iter().zip(&names) {
        known.services.insert(s.instance["serviceName"].as_str().unwrap_or(""), name.as_str());
    }
    // The databases a service's variables read, by their Railway name: roll's own.
    for d in r.databases {
        let shown = plain(d.name);
        let (kind, moves) = match d.kind {
            "postgres" => ("postgres", "move its rows with pg_dump and pg_restore"),
            "redis" => ("redis", "its keys don't move"),
            "mongo" => ("mongodb", "move its documents with mongodump and mongorestore"),
            "rabbitmq" => ("rabbitmq", "load its definitions with rabbitmqctl import_definitions; messages don't move, so drain its queues first"),
            _ => {
                known.unmoved.insert(d.name, "MySQL");
                out.notes.push(format!("{shown}: a MySQL database on Railway. It isn't declared and its data doesn't move: keep it where it is, or declare an app with template = \"mysql\" and set the variables that read it"));
                continue;
            }
        };
        let (what, sets, _) = kind_words(kind);
        if !r.services.iter().any(|s| s.vars.iter().any(|v| v.connects == Some(d.name) || v.refs.iter().any(|f| f.namespace == Some(d.name)))) {
            let declare = if is_template(kind) { format!("an [apps.<name>] with template = \"{kind}\"") } else { format!("a [databases.<name>] with kind = \"{kind}\"") };
            out.notes.push(format!("{shown}: a {what} database of the Railway environment that none of these services' variables read: not declared ({declare} declares one)"));
            continue;
        }
        let mut n = name_of(d.name);
        if n.is_empty() {
            n = kind.to_string();
        }
        let taken = |n: &String, out: &Out| names.contains(n) || out.databases.contains_key(n) || out.apps.contains_key(n);
        if taken(&n, &out) {
            // A service has its name: a link would name either.
            n = format!("{}-{}", n.chars().take(29).collect::<String>().trim_end_matches('-'), match kind {
                "redis" => "kv",
                "rabbitmq" => "mq",
                _ => "db",
            });
            if taken(&n, &out) {
                return Err(err(format!("{shown}: the {what} database's name is taken in roll.toml, and so is {n}: rename it on Railway")));
            }
        }
        let made = if is_template(kind) {
            out.app(&n)?.insert("template".into(), Value::String(kind.into()));
            format!("service of the {kind} template (private, on a volume)")
        } else {
            out.database(&n, kind);
            "database".to_string()
        };
        out.notes.push(format!("{shown}: a roll {what} {made}{}; its link sets {sets}. It's new and empty: {moves}", if n == shown { String::new() } else { format!(", {n}") }));
        known.dbs.insert(d.name, (n, kind));
    }
    let mut services = Vec::new();
    let mut regions = BTreeSet::new();
    let mut repos: Vec<(String, String)> = Vec::new();
    let mut shared: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (i, (s, name)) in r.services.iter().zip(&names).enumerate() {
        let v = s.instance;
        let shown = v["serviceName"].as_str().unwrap_or("");
        let mut notes = Vec::new();
        let mut left_out = BTreeSet::new();
        let mut rewrites = BTreeMap::new();
        let hosts = |of: &str| -> Vec<&str> { v["domains"][of].as_array().into_iter().flatten().filter_map(|d| d["domain"].as_str()).filter(|d| !d.is_empty()).collect() };
        let (custom, railway) = (hosts("customDomains"), hosts("serviceDomains"));
        let health = v["healthcheckPath"].as_str().map(str::trim).filter(|p| !p.is_empty());
        let schedule = v["cronSchedule"].as_str().map(str::trim).filter(|c| !c.is_empty());
        let read_by_others = r.services.iter().enumerate().any(|(j, o)| j != i && o.vars.iter().any(|x| x.refs.iter().any(|f| f.namespace == Some(shown))));
        // Railway has one kind of service: what it does says which of roll's it is.
        let has_domain = !custom.is_empty() || !railway.is_empty();
        let roll_type = match schedule {
            Some(_) => "cron",
            None if has_domain || health.is_some() || read_by_others => "web",
            None => "worker",
        };
        let t = out.app(name)?;
        t.insert("type".into(), Value::String(roll_type.into()));
        if roll_type == "web" && !has_domain {
            run_of(t).insert("public".into(), Value::Boolean(false));
            notes.push(format!("{name}: no domain on Railway, so it answers the project's private network only (run.public = false)"));
        }
        if roll_type == "worker" {
            notes.push(format!("{name}: no domain or health check on Railway, and no other service's variable reads it: a worker here (if it serves the private network, make it type = \"web\" with run.public = false)"));
        }
        // What runs: an image, or its folder in the repository (none: the checkout's own).
        let root = v["rootDirectory"].as_str().unwrap_or("").trim().trim_start_matches("./").trim_matches('/');
        let root = match root {
            "" | "." => ".",
            r if r.split('/').any(|c| c == "..") => {
                notes.push(format!("{name}: its root directory on Railway isn't a folder inside the repository: set root"));
                "."
            }
            r => r,
        };
        let image = v["source"]["image"].as_str().map(str::trim).filter(|i| !i.is_empty() && i.len() <= 500);
        match image {
            Some(image) => {
                t.insert("image".into(), Value::String(image.into()));
            }
            None => {
                t.insert("root".into(), Value::String(root.into()));
            }
        }
        let command = |c: &str| Some(c.trim()).filter(|c| !c.is_empty() && c.len() <= 2000 && !c.contains('\0')).map(str::to_string);
        if let Some(c) = v["startCommand"].as_str().and_then(command) {
            t.insert("start".into(), Value::String(c));
        }
        // One command, or a list of them run in order.
        let pre = match &v["preDeployCommand"] {
            serde_json::Value::String(c) => command(c),
            serde_json::Value::Array(a) => command(&a.iter().filter_map(|c| c.as_str()).map(str::trim).filter(|c| !c.is_empty()).collect::<Vec<_>>().join(" && ")),
            _ => None,
        };
        if let Some(c) = pre {
            run_of(t).insert("pre_deploy".into(), Value::String(c));
        }
        if image.is_none() {
            // Its Dockerfile, when it isn't the one roll finds in the root.
            let path = v["dockerfilePath"].as_str().unwrap_or("").trim().trim_start_matches("./").trim_start_matches('/');
            let path = path.strip_prefix(root).and_then(|p| p.strip_prefix('/')).unwrap_or(path);
            if !path.is_empty() && path != "Dockerfile" {
                if path.split('/').any(|c| c == "..") || path.len() > 200 {
                    notes.push(format!("{name}: its Dockerfile on Railway isn't inside its root: set build.dockerfile"));
                } else {
                    let mut build = Table::new();
                    build.insert("dockerfile".into(), Value::String(path.into()));
                    t.insert("build".into(), Value::Table(build));
                }
            }
            if let Some(whose) = v["builder"].as_str().and_then(railway_buildpacks) {
                with_buildpacks(t);
                notes.push(format!("{name}: Railway built it with {whose}: build.builder = \"buildpacks\""));
            }
            if let Some(b) = v["buildCommand"].as_str().and_then(command) {
                notes.push(format!("{name}: its build command ({}) isn't carried over: roll detects the build (roll.toml [app] build in its root sets one)", plain(&b)));
            }
            if v["watchPatterns"].as_array().is_some_and(|p| !p.is_empty()) {
                notes.push(format!("{name}: its watch paths aren't carried over: `watch` in its root's roll.toml [app] names the paths a push must touch to deploy"));
            }
            if let Some(file) = v["railwayConfigFile"].as_str().map(str::trim).filter(|f| !f.is_empty()) {
                notes.push(format!("{name}: Railway reads its settings from {} in the repository too, and what that file sets wins there: check them against these", plain(file)));
            }
        }
        if let Some(c) = schedule {
            t.insert("schedule".into(), Value::String(c.into()));
        }
        if let Some(p) = health.filter(|_| roll_type == "web") {
            if p.starts_with('/') && p.len() <= 200 && p.bytes().all(|b| b.is_ascii_graphic()) {
                run_of(t).insert("health_path".into(), Value::String(p.into()));
                if let Some(s) = v["healthcheckTimeout"].as_i64().filter(|s| (1..=900).contains(s) && *s != 60) {
                    run_of(t).insert("health_timeout_s".into(), Value::Integer(s));
                }
            } else {
                notes.push(format!("{name}: its health check path isn't one roll takes (a path starting with /): set run.health_path"));
            }
        }
        if let Some(s) = v["drainingSeconds"].as_i64().filter(|s| (1..=300).contains(s) && *s != 30) {
            run_of(t).insert("drain_s".into(), Value::Integer(s));
        }
        // The port its domain sends requests to.
        let port = ["customDomains", "serviceDomains"].iter().flat_map(|of| v["domains"][*of].as_array().into_iter().flatten()).find_map(|d| d["targetPort"].as_i64()).filter(|p| (1..=65535).contains(p));
        if let Some(p) = port.filter(|_| roll_type == "web") {
            t.insert("port".into(), Value::Integer(p));
        }
        // Its volume: one of the same size at the same path, which one instance writes.
        let volume = s.volumes.first();
        if let Some(vol) = volume {
            notes.push(super::volume(t, name, "its volume", "Railway's volume", vol.mount, (vol.size_mb.max(0) + 1023) / 1024));
            if s.volumes.len() > 1 {
                notes.push(format!("{name}: {} volumes on Railway: a roll service has one, so only the first is carried over", s.volumes.len()));
            }
        }
        // How many run. A Railway service stays up unless it's set to sleep, which is how a roll
        // service with no instances kept behaves. One with a volume runs as one on Railway too,
        // always on: a new roll service would sleep when idle.
        if roll_type != "cron" && v["sleepApplication"] != true {
            let replicas = v["numReplicas"].as_i64().unwrap_or(1);
            if volume.is_some() {
                run_of(t).insert("min_instances".into(), Value::Integer(1));
                notes.push(format!("{name}: it has a volume, so it runs as one instance that's always on, as on Railway (run.min_instances = 1)"));
            } else if replicas >= 1 {
                let n = replicas.min(100);
                run_of(t).insert("min_instances".into(), Value::Integer(n));
                // Over a new service's most (3), the most moves with it.
                if n > 3 {
                    run_of(t).insert("max_instances".into(), Value::Integer(n));
                }
                if replicas > 100 {
                    notes.push(format!("{name}: {replicas} replicas on Railway: 100 instances is a roll service's most"));
                }
            }
        }
        // Its restart policy is a worker's on roll (a web service starts on its requests).
        match (v["restartPolicyType"].as_str().unwrap_or(""), roll_type) {
            ("ON_FAILURE", "worker") => {
                run_of(t).insert("restart".into(), Value::String("on_failure".into()));
                if let Some(tries) = v["restartPolicyMaxRetries"].as_i64().filter(|n| *n >= 1) {
                    run_of(t).insert("restart_tries".into(), Value::Integer(tries.min(100)));
                }
            }
            ("NEVER", "worker") => {
                run_of(t).insert("restart".into(), Value::String("never".into()));
            }
            ("NEVER", "web") => notes.push(format!("{name}: its restart policy (never) isn't carried over: a roll web service starts on its requests")),
            _ => {}
        }
        // Its variables, by name. The databases it reads are linked first, whatever becomes of
        // each variable.
        let mut linked: BTreeMap<&str, &str> = BTreeMap::new();
        for var in s.vars {
            for ns in var.connects.into_iter().chain(var.refs.iter().filter_map(|f| f.namespace)) {
                if let Some((db, kind)) = known.dbs.get(ns) {
                    link(t, db);
                    linked.insert(db.as_str(), *kind);
                }
            }
        }
        let mut unreadable = 0;
        for var in s.vars {
            let k = var.name;
            if !env_name(k) {
                unreadable += 1;
                left_out.insert(k.to_string());
            } else if let Some(note) = railway_own(k) {
                notes.push(format!("{name}: {note}"));
                left_out.insert(k.to_string());
            } else if let Some(ns) = var.connects {
                // The database's address as text: the old database's, whatever its name.
                notes.push(match (known.dbs.get(ns), known.unmoved.get(ns)) {
                    (Some((db, kind)), _) if link_var(kind, k) == Some(k) => format!("{name}: {k} left out of the variables: the link to {db} sets it"),
                    (Some((db, kind)), _) => {
                        let (_, sets, _) = kind_words(kind);
                        format!("{name}: {k} left out of the variables: its value is the address of {} on Railway, and the link to {db} sets {sets} (to keep the name, give {k} the value `{}`)", plain(ns), reference(sets))
                    }
                    (None, Some(what)) => format!("{name}: {k} left out of the variables: its value is the address of {} on Railway, a {what} database that isn't moved: set it to where the database is", plain(ns)),
                    (None, None) => format!("{name}: {k} left out of the variables: its value is the address of a database on Railway"),
                });
                left_out.insert(k.to_string());
            } else if !var.refs.is_empty() {
                match var.refs.iter().map(|f| known.resolve(f, &linked)).collect::<Result<Vec<Resolved>, String>>() {
                    Err(why) => {
                        notes.push(format!("{name}: {k} left out of the variables: {why}"));
                        left_out.insert(k.to_string());
                    }
                    // The link's own variable under its own name: the link's to set.
                    Ok(list) if var.whole && list.len() == 1 && list[0].text == reference(k) && var.refs[0].namespace.is_some_and(|ns| known.dbs.contains_key(ns)) => {
                        let db = var.refs[0].namespace.and_then(|ns| known.dbs.get(ns)).map(|(db, _)| db.as_str()).unwrap_or("the database");
                        notes.push(format!("{name}: {k} left out of the variables: the link to {db} sets it"));
                        left_out.insert(k.to_string());
                    }
                    Ok(list) => {
                        let changes: BTreeSet<&str> = list.iter().filter_map(|x| x.change.as_deref()).collect();
                        if !changes.is_empty() {
                            notes.push(format!("{name}: {k} is kept, its references written as roll's: {}", changes.into_iter().collect::<Vec<_>>().join("; ")));
                        }
                        rewrites.insert(k.to_string(), list.into_iter().map(|x| x.text).collect());
                    }
                }
            }
        }
        if unreadable > 0 {
            notes.push(format!("{name}: {unreadable} variable(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
        }
        // Each custom domain, with the command that adds it. Railway's own name stays Railway's.
        for host in &custom {
            match domain_arg(host) {
                Some(arg) => notes.push(format!("{host}: not carried over: `roll domains add {arg} -s {name}`, then change its DNS records to what that prints")),
                None => notes.push(format!("{name}: a custom domain with a name roll can't read isn't carried over")),
            }
        }
        for host in railway.iter().filter(|h| domain_arg(h).is_some()) {
            notes.push(format!("{host}: Railway's own name for {name}, which doesn't move: the service gets a roll URL, and `roll domains add <hostname> -s {name}` gives it a name of yours"));
        }
        if let Some(region) = v["region"].as_str().filter(|r| !r.is_empty()) {
            regions.insert(plain(region));
        }
        if let Some(repo) = v["source"]["repo"].as_str().filter(|r| !r.is_empty() && image.is_none()) {
            repos.push((name.clone(), plain(repo)));
        }
        for g in s.shared.iter().filter(|g| env_name(g)) {
            shared.entry(*g).or_default().push(name.as_str());
        }
        out.notes.extend(notes);
        services.push(RailwayImported { name: name.clone(), left_out: left_out.into_iter().collect(), rewrites });
    }
    // A shared variable's value is in the file of each service that references it.
    for (g, of) in shared {
        out.notes.push(match of.as_slice() {
            [one] => format!("{g}: a shared variable of the Railway project that {one} references: its value is among {one}'s variables"),
            many => format!("{g}: a shared variable of the Railway project that {} reference: its value is among each one's variables (to keep one copy, put it in the project's roll secrets instead: every service of the project gets those)", many.join(", ")),
        });
    }
    // roll.toml's roots are folders of one checkout: services of several repositories aren't.
    let distinct: BTreeSet<&str> = repos.iter().map(|(_, r)| r.as_str()).collect();
    if distinct.len() > 1 {
        for (name, repo) in &repos {
            out.notes.push(format!("{name}: deploys {repo} on Railway: these services come from more than one repository, so run `roll up` for it in that one's checkout (or give it `git` in place of root)"));
        }
    }
    if !regions.is_empty() {
        out.notes.push(format!("Railway's region ({}) isn't carried over", regions.into_iter().collect::<Vec<_>>().join(", ")));
    }
    out.notes.push("Railway's API doesn't answer a sealed variable's value: set each sealed variable yourself (it's missing from the variables, or its value there isn't the real one)".into());
    out.notes.push("what Railway sets when a replica starts isn't among its variables: roll sets PORT too, and code that reads RAILWAY_PUBLIC_DOMAIN, RAILWAY_SERVICE_NAME, RAILWAY_REPLICA_ID or RAILWAY_GIT_COMMIT_SHA reads ROLL_PUBLIC_URL, ROLL_SERVICE, ROLL_INSTANCE or ROLL_GIT_COMMIT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(RailwayImport { toml, notes, services })
}
