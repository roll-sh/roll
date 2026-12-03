//! A running Fly app as roll.toml ([`fly_app_to_toml`]), from what Fly's Machines API answers
//! about it: what `fly_to_toml` builds from `fly.toml`, read from the machines that run instead
//! (each process group a service, with its guest, machine count, services and checks, mounts,
//! schedule and restart policy), plus what fly.toml doesn't hold (the volumes' sizes, the
//! certificates, the secrets' names). It's given the variables' and the secrets' names only,
//! never a value, so no value can reach roll.toml or a note.

use super::{Out, domain_notes, env_name, err, name_of, plain, run_of, volume};
use crate::project::ProjectError;
use std::collections::BTreeMap;
use toml::{Table, Value};

/// Fly's own variables (and Fly's machine metadata kept in `config.env`) and what a roll instance
/// reads instead (docs/apps/moving-from.md, "Fly.io", lists the same): `""` for one with nothing
/// in its place.
pub const FLY_OWN: [(&str, &str); 10] = [
    ("FLY_APP_NAME", "ROLL_SERVICE"),
    ("FLY_MACHINE_ID", "ROLL_INSTANCE"),
    ("FLY_ALLOC_ID", "ROLL_INSTANCE"),
    ("FLY_PROCESS_GROUP", "ROLL_SERVICE"),
    ("FLY_IMAGE_REF", "ROLL_DEPLOYMENT"),
    ("FLY_PRIVATE_IP", "ROLL_PRIVATE_HOST"),
    ("FLY_REGION", ""),
    ("PRIMARY_REGION", ""),
    ("FLY_PUBLIC_IP", ""),
    ("FLY_VM_MEMORY_MB", ""),
];

/// What to say of `name` if it's Fly's own variable (one of [`FLY_OWN`], any other `FLY_*`, or
/// `PORT`), which never goes in the variables.
fn fly_own(name: &str) -> Option<String> {
    if name == "PORT" {
        return Some("PORT: left out of the variables: roll sets it, and the app listens on it".into());
    }
    let to = FLY_OWN.iter().find(|(k, _)| *k == name).map(|(_, to)| *to).or_else(|| name.starts_with("FLY_").then_some(""))?;
    Some(match to {
        "" => format!("{name}: Fly's own, left out of the variables: nothing replaces it"),
        to => format!("{name}: Fly's own, left out of the variables: read {to} instead"),
    })
}

/// A machine of the app.
pub struct FlyMachine<'a> {
    /// The machine, as `GET /apps/{app}/machines` lists it, with its `config.env` taken out.
    pub machine: &'a serde_json::Value,
    /// The names in its `config.env`.
    pub env: &'a [&'a str],
}

/// A running Fly app, as Fly's Machines API (v1) answers.
pub struct FlyLive<'a> {
    /// The app's name, as it was asked for.
    pub app: &'a str,
    pub machines: &'a [FlyMachine<'a>],
    /// `GET /apps/{app}/volumes`.
    pub volumes: &'a [serde_json::Value],
    /// `GET /apps/{app}/certificates`, each one's `hostname`; `None` when Fly didn't list them.
    pub certificates: Option<&'a [serde_json::Value]>,
    /// `GET /apps/{app}/secrets`, their names; `None` when Fly didn't list them.
    pub secrets: Option<&'a [&'a str]>,
    /// fly.toml's `[deploy] release_command` here, if there's one: no machine says it.
    pub release_command: Option<&'a str>,
}

/// One service of a [`FlyImport`].
pub struct FlyImported {
    /// Its name in roll.toml.
    pub name: String,
    /// The machine (an index into [`FlyLive::machines`]) whose `config.env` are its variables.
    pub machine: usize,
    /// Its variables that stay out of the `.env` file: Fly's own and names a `.env` file can't
    /// hold. Each has a note saying why.
    pub left_out: Vec<String>,
}

/// What [`fly_app_to_toml`] makes of a running app.
pub struct FlyImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// The services it declares, the web ones first.
    pub services: Vec<FlyImported>,
}

/// A Go duration as Fly's API writes one (`15s`, `1m30s`, `500ms`), in seconds.
fn seconds(v: &serde_json::Value) -> Option<f64> {
    let s = v.as_str()?.trim();
    let (mut total, mut rest) = (0.0, s);
    while !rest.is_empty() {
        let n = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).filter(|n| *n > 0)?;
        let value: f64 = rest[..n].parse().ok()?;
        rest = &rest[n..];
        let unit = rest.find(|c: char| c.is_ascii_digit() || c == '.').unwrap_or(rest.len());
        total += value
            * match &rest[..unit] {
                "h" => 3600.0,
                "m" => 60.0,
                "s" => 1.0,
                "ms" => 1e-3,
                "us" | "µs" => 1e-6,
                "ns" => 1e-9,
                _ => return None,
            };
        rest = &rest[unit..];
    }
    (!s.is_empty() && total.is_finite()).then_some(total)
}

/// A command's words (`init.cmd`) as one shell line: a word with anything a shell reads is quoted.
fn shell_line(words: &[serde_json::Value]) -> Option<String> {
    let words: Vec<&str> = words.iter().map(|w| w.as_str()).collect::<Option<_>>()?;
    let quoted: Vec<String> = words
        .iter()
        .map(|w| if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b)) { w.to_string() } else { format!("'{}'", w.replace('\'', r"'\''")) })
        .collect();
    let line = quoted.join(" ");
    (!line.is_empty() && line.len() <= 2000 && !line.contains('\0')).then_some(line)
}

/// A process group's machines, as one service reads them.
struct Group<'a> {
    name: &'a str,
    /// Indexes into [`FlyLive::machines`].
    machines: Vec<usize>,
}

/// A running Fly app as roll.toml, built as [`super::fly_to_toml`] builds one from `fly.toml`: a
/// service per process group (the app's name alone for one group, `<app>-<group>` for several),
/// web where its machines answer on a port, a worker otherwise, a cron service when they run on
/// a schedule. Each has its command, its image when it isn't one Fly built, its guest's memory and
/// CPU, its machine count as instances (with Fly's autostop, `min_machines_running` and the count
/// as the most), its port and HTTP check, its first mount as a volume of the volume's size, its
/// metrics and its restart policy. Notes say the rest: the regions, each certificate (with the
/// command that adds it), the secrets by name, and Fly's own variables.
pub fn fly_app_to_toml(f: &FlyLive<'_>) -> Result<FlyImport, ProjectError> {
    let app = name_of(f.app);
    if app.is_empty() {
        return Err(err(format!("{:?} has no name roll can use (a-z, 0-9 and -)", plain(f.app))));
    }
    // Its machines by process group. Fly's own (a release command's, a console's) aren't the app's.
    let mut groups: Vec<Group<'_>> = Vec::new();
    for (i, m) in f.machines.iter().enumerate() {
        let name = m.machine["config"]["metadata"]["fly_process_group"].as_str().filter(|g| !g.is_empty()).unwrap_or("app");
        if name.starts_with("fly_app_") || matches!(m.machine["state"].as_str(), Some("destroyed" | "destroying")) {
            continue;
        }
        match groups.iter_mut().find(|g| g.name == name) {
            Some(g) => g.machines.push(i),
            None => groups.push(Group { name, machines: vec![i] }),
        }
    }
    if groups.is_empty() {
        return Err(err(format!("Fly lists no machines for {}: deploy it there first, or import its fly.toml (`roll apps import fly.toml`)", plain(f.app))));
    }
    // The newest machine of a group says its config (they're one release's after a deploy).
    let newest = |g: &Group<'_>| *g.machines.iter().max_by_key(|i| f.machines[**i].machine["updated_at"].as_str().unwrap_or("")).expect("a group has a machine");
    let answers = |i: usize| f.machines[i].machine["config"]["services"].as_array().is_some_and(|s| s.iter().any(|s| s["ports"].as_array().is_some_and(|p| !p.is_empty())));
    // The web ones first, then by name: the first web one takes the release command and domains.
    groups.sort_by(|a, b| (!answers(newest(a)), a.name).cmp(&(!answers(newest(b)), b.name)));
    let single = groups.len() == 1;
    let mut out = Out::default();
    let mut services = Vec::new();
    for g in &groups {
        let name = if single { app.clone() } else { format!("{app}-{}", name_of(g.name)) };
        let rep = newest(g);
        let c = &f.machines[rep].machine["config"];
        let mut notes = Vec::new();
        let t = out.app(&name)?;
        // What it is: cron on a schedule, web when it answers on a port, else a worker.
        let schedule = c["schedule"].as_str().and_then(|s| {
            Some(match s {
                "hourly" => "0 * * * *",
                "daily" => "0 0 * * *",
                "weekly" => "0 0 * * 0",
                "monthly" => "0 0 1 * *",
                _ => return None,
            })
        });
        let web = schedule.is_none() && answers(rep);
        let kind = if schedule.is_some() { "cron" } else if web { "web" } else { "worker" };
        t.insert("type".into(), Value::String(kind.into()));
        if let Some(cron) = schedule {
            t.insert("schedule".into(), Value::String(cron.into()));
            notes.push(format!("{name}: Fly starts it {} at a time of its choosing: roll runs it at `{cron}` (UTC); schedule sets another", plain(c["schedule"].as_str().unwrap_or(""))));
        } else if let Some(s) = c["schedule"].as_str() {
            notes.push(format!("{name}: its schedule on Fly ({}) isn't one roll knows: set type = \"cron\" and a schedule", plain(s)));
        }
        // What runs: an image Fly built is its registry's, which roll can't pull: the checkout's.
        match c["image"].as_str().map(str::trim).filter(|i| !i.is_empty()) {
            Some(img) if !img.starts_with("registry.fly.io/") => {
                t.insert("image".into(), Value::String(img.into()));
            }
            img => {
                t.insert("root".into(), Value::String(".".into()));
                if let Some(img) = img {
                    notes.push(format!("{name}: Fly runs an image it built ({}), which only Fly's registry has: roll builds this checkout (its Dockerfile, or what roll detects); deploy the commit Fly's was built from", plain(img)));
                }
            }
        }
        if let Some(cmd) = c["init"]["cmd"].as_array().filter(|c| !c.is_empty()) {
            match shell_line(cmd) {
                Some(line) => {
                    t.insert("start".into(), Value::String(line));
                }
                None => notes.push(format!("{name}: its command on Fly isn't one roll.toml takes: set start")),
            }
        }
        if c["init"]["entrypoint"].as_array().is_some_and(|e| !e.is_empty()) {
            notes.push(format!("{name}: its entrypoint on Fly isn't carried over: roll runs the image's (start replaces its command)"));
        }
        // Its port, from the service that answers HTTP (else the first), and its check.
        let svcs: Vec<&serde_json::Value> = c["services"].as_array().into_iter().flatten().filter(|s| s["ports"].as_array().is_some_and(|p| !p.is_empty())).collect();
        let http = |s: &&serde_json::Value| s["ports"].as_array().into_iter().flatten().any(|p| p["handlers"].as_array().is_some_and(|h| h.iter().any(|h| h == "http")));
        let svc = svcs.iter().find(|s| http(s)).or(svcs.first()).copied();
        if let Some(s) = svc {
            if let Some(p) = s["internal_port"].as_i64().filter(|p| (1..=65535).contains(p)) {
                t.insert("port".into(), Value::Integer(p));
            }
            match s["protocol"].as_str() {
                Some("udp") => {
                    run_of(t).insert("udp".into(), Value::Boolean(true));
                }
                _ if !http(&s) => {
                    run_of(t).insert("tcp".into(), Value::Boolean(true));
                }
                _ => {}
            }
            let ports: Vec<String> = svcs.iter().filter_map(|s| s["internal_port"].as_i64()).map(|p| p.to_string()).collect();
            if svcs.len() > 1 {
                notes.push(format!("{name}: {} services on Fly (internal ports {}): a roll service answers on one, its port", svcs.len(), ports.join(", ")));
            }
        }
        // An HTTP check (the service's, else the machine's own) is its health path.
        let check = svc.and_then(|s| s["checks"].as_array()).into_iter().flatten().chain(c["checks"].as_object().into_iter().flat_map(|m| m.values())).find(|k| k["type"] == "http" && k["path"].as_str().is_some_and(|p| p.starts_with('/')));
        if let Some(k) = check {
            let path = k["path"].as_str().unwrap_or("/");
            if web && path.len() <= 200 && path.bytes().all(|b| b.is_ascii_graphic()) {
                run_of(t).insert("health_path".into(), Value::String(path.into()));
                if let Some(s) = seconds(&k["interval"]) {
                    run_of(t).insert("health_every_s".into(), Value::Integer((s.round() as i64).clamp(2, 300)));
                }
            } else {
                notes.push(format!("{name}: its HTTP check ({}) isn't carried over: a web service's run.health_path, or a worker's run.health_command", plain(path)));
            }
        }
        // How many: Fly runs a machine count per region; with autostop they're started on demand,
        // `min_machines_running` kept, which is how a roll service with min_instances behaves.
        let count = g.machines.len() as i64;
        let mut here: BTreeMap<String, usize> = BTreeMap::new();
        for i in &g.machines {
            let r = plain(f.machines[*i].machine["region"].as_str().unwrap_or("?"));
            *here.entry(r).or_default() += 1;
        }
        let autostop = svc.is_some_and(|s| !matches!(&s["autostop"], serde_json::Value::Bool(false) | serde_json::Value::Null) && s["autostop"] != "off");
        let mounts: Vec<&serde_json::Value> = c["mounts"].as_array().into_iter().flatten().collect();
        if kind != "cron" {
            let (min, most) = match (web && autostop, !mounts.is_empty()) {
                (true, _) => (svc.and_then(|s| s["min_machines_running"].as_i64()).unwrap_or(0), count),
                // One instance writes a volume: one is kept, as Fly keeps its machine.
                (false, true) => (1, 1),
                (false, false) => (count, count),
            };
            let min = min.clamp(0, 100);
            if min >= 1 || web {
                run_of(t).insert("min_instances".into(), Value::Integer(if web { min } else { min.max(1) }));
            }
            // Over a new service's most (3), or under it with autostop: the most is Fly's count.
            if (most > 3 || (web && autostop)) && mounts.is_empty() {
                run_of(t).insert("max_instances".into(), Value::Integer(most.clamp(min.max(1), 100)));
            }
            if count > 100 {
                notes.push(format!("{name}: {count} machines on Fly: 100 instances is a roll service's most"));
            }
        }
        if count > 1 {
            let per: Vec<String> = here.iter().map(|(r, n)| format!("{n} in {r}")).collect();
            notes.push(format!("{name}: {count} machines on Fly ({}): roll runs its instances in one region", per.join(", ")));
        }
        // Its guest: the largest of its machines', as memory and CPU.
        let guests: Vec<&serde_json::Value> = g.machines.iter().map(|i| &f.machines[*i].machine["config"]["guest"]).collect();
        let mb = guests.iter().filter_map(|g| g["memory_mb"].as_f64()).fold(0.0, f64::max);
        let cpus = guests.iter().filter_map(|g| g["cpus"].as_f64()).fold(0.0, f64::max);
        if mb > 0.0 && cpus > 0.0 {
            let (m, cpu) = (mb.clamp(256.0, 16384.0), cpus.clamp(0.25, 8.0));
            run_of(t).insert("memory_mb".into(), Value::Integer(m as i64));
            run_of(t).insert("cpu".into(), Value::Float(cpu));
            if m < mb || cpu < cpus {
                notes.push(format!("{name}: a {cpus} CPU, {} MB machine is more than a roll instance takes (16384 MB, 8 vCPU): set to the most", mb as i64));
            }
            if guests.iter().any(|x| x["memory_mb"] != guests[0]["memory_mb"] || x["cpus"] != guests[0]["cpus"]) {
                notes.push(format!("{name}: its machines aren't all one size on Fly: it has the largest's memory and CPU"));
            }
        }
        if guests.iter().any(|g| g["gpus"].as_i64().unwrap_or(0) > 0 || g["gpu_kind"].as_str().is_some_and(|k| !k.is_empty())) {
            notes.push(format!("{name}: its GPUs on Fly aren't carried over: a roll instance has none"));
        }
        // Its first mount: a volume of the same size (the volume's, as Fly lists it) at its path.
        if let Some(m) = mounts.first() {
            let size = f.volumes.iter().find(|v| v["id"].as_str().is_some_and(|id| Some(id) == m["volume"].as_str())).and_then(|v| v["size_gb"].as_i64()).or(m["size_gb"].as_i64());
            let what = format!("its volume {}", plain(m["name"].as_str().unwrap_or("")));
            notes.push(volume(t, &name, what.trim_end(), "Fly's volume", m["path"].as_str().unwrap_or(""), size.unwrap_or(0)));
            if mounts.len() > 1 {
                notes.push(format!("{name}: {} mounts on Fly: a roll service has one volume, so only the first is carried over", mounts.len()));
            }
            if count > 1 {
                notes.push(format!("{name}: each of its {count} machines on Fly has a volume of its own: a roll service has one, which one instance writes (run.volume.shared lets every instance mount it)"));
            }
        }
        if let Some(m) = c["metrics"].as_object() {
            let mut s = Table::new();
            if let Some(p) = m.get("port").and_then(|p| p.as_i64()) {
                s.insert("port".into(), Value::Integer(p));
            }
            if let Some(p) = m.get("path").and_then(|p| p.as_str()) {
                s.insert("path".into(), Value::String(p.into()));
            }
            run_of(t).insert("metrics".into(), Value::Table(s));
        }
        // A worker that isn't always started again (a web service always is).
        match (kind, c["restart"]["policy"].as_str()) {
            ("worker", Some("no")) => {
                run_of(t).insert("restart".into(), Value::String("never".into()));
            }
            ("worker", Some("on-failure")) => {
                run_of(t).insert("restart".into(), Value::String("on_failure".into()));
                if let Some(n) = c["restart"]["max_retries"].as_i64().filter(|n| *n >= 1) {
                    run_of(t).insert("restart_tries".into(), Value::Integer(n.min(100)));
                }
            }
            _ => {}
        }
        if let Some(s) = seconds(&c["stop_config"]["timeout"]).map(|s| s.round() as i64).filter(|s| (1..=300).contains(s) && *s != 30) {
            run_of(t).insert("drain_s".into(), Value::Integer(s));
        }
        if c["statics"].as_array().is_some_and(|s| !s.is_empty()) {
            notes.push(format!("{name}: its statics on Fly aren't carried over: a static site is a service of its own"));
        }
        if c["files"].as_array().is_some_and(|s| !s.is_empty()) {
            notes.push(format!("{name}: its files on Fly aren't carried over: keep each as a file with `roll apps vars --as-file NAME=<path> -s {name}`"));
        }
        // Its variables, by name: Fly's own stay out.
        let mut left_out = Vec::new();
        let mut unreadable = 0;
        for k in f.machines[rep].env {
            if !env_name(k) {
                unreadable += 1;
                left_out.push(k.to_string());
            } else if let Some(note) = fly_own(k) {
                notes.push(format!("{name}: {note}"));
                left_out.push(k.to_string());
            }
        }
        if unreadable > 0 {
            notes.push(format!("{name}: {unreadable} variable(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
        }
        out.notes.extend(notes);
        services.push(FlyImported { name, machine: rep, left_out });
    }
    let web = groups.first().filter(|g| answers(newest(g))).map(|_| services[0].name.clone());
    // The release command runs in a machine of its own, gone afterwards: fly.toml's.
    match (f.release_command, &web) {
        (Some(r), Some(w)) => {
            let t = out.apps.get_mut(w).and_then(Value::as_table_mut).expect("the web service");
            run_of(t).insert("pre_deploy".into(), Value::String(r.into()));
            // Once a deploy, before any group moves: the other groups go live after web's release.
            for s in services.iter().filter(|s| s.name != *w) {
                if let Some(t) = out.apps.get_mut(&s.name).and_then(Value::as_table_mut) {
                    run_of(t).insert("release_after".into(), Value::String(w.clone()));
                }
            }
        }
        (Some(r), None) => out.notes.push(format!("its release_command ({}) isn't carried over: the app has no web process to run it before; set run.pre_deploy on the service that should", plain(r))),
        (None, _) => out.notes.push("a release_command runs on Fly in a machine of its own, gone afterwards, so it isn't read here: with fly.toml here, its [deploy] release_command is the web service's run.pre_deploy".into()),
    }
    match f.certificates {
        Some(certs) => {
            let hosts: Vec<(&str, &str)> = certs.iter().filter_map(|c| Some((c["hostname"].as_str()?, ""))).collect();
            out.notes.extend(domain_notes(web.as_deref().unwrap_or("<service>"), &hosts));
        }
        None => out.notes.push(format!("Fly didn't list the app's certificates: `fly certs list -a {app}` lists its custom domains, each one a `roll domains add <host> -s <service>`")),
    }
    let all: Vec<&str> = services.iter().map(|s| s.name.as_str()).collect();
    match f.secrets {
        Some(names) if !names.is_empty() => {
            let shown: Vec<&str> = names.iter().copied().filter(|n| env_name(n)).collect();
            out.notes.push(format!(
                "{}: Fly's secrets, by name: Fly never answers a value. Put each in a .env file from where you keep them (or `fly ssh console -C printenv` on a machine) and set them with `roll apps vars --from-file <file> -s <service>` ({})",
                shown.join(", "),
                all.join(", ")
            ));
            if shown.contains(&"DATABASE_URL") {
                out.notes.push("DATABASE_URL: a Fly Postgres attach sets it: a roll Postgres database linked from the service sets it on roll ([databases.<name>] and links), and `roll apps data copy --from-url` moves its rows".into());
            }
        }
        Some(_) => {}
        None => out.notes.push(format!("Fly didn't list the app's secrets: `fly secrets list -a {app}` names them; set each with `roll apps vars`")),
    }
    out.notes.push("what Fly sets when a machine starts isn't among its variables: roll sets PORT too, and code that reads FLY_APP_NAME, FLY_MACHINE_ID, FLY_PROCESS_GROUP or FLY_IMAGE_REF reads ROLL_SERVICE, ROLL_INSTANCE, ROLL_SERVICE or ROLL_DEPLOYMENT instead".into());
    let (toml, notes) = out.finish()?;
    Ok(FlyImport { toml, notes, services })
}

