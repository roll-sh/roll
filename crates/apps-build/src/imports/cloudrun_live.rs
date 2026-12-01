//! A running Cloud Run service as roll.toml ([`cloudrun_service_to_toml`]), from what the Cloud
//! Run Admin API (v2) answers about it: its container (image or source build, port, command,
//! limits, probes), its revision template's scaling, concurrency, timeout and session affinity,
//! plus its access (ingress and who may invoke it) and its domain mappings (v1). It's given the
//! variables' names only, never a value, so no value can reach roll.toml or a note.

use super::{Out, domain_notes, env_name, err, name_of, plain, run_of};
use crate::project::ProjectError;
use serde_json::Value as Json;
use std::collections::BTreeSet;
use toml::Value;

/// A plain variable of the service's container: its name, and whether its value names a Cloud
/// SQL instance's socket (`/cloudsql/…`). Never the value.
pub struct CloudRunVar<'a> {
    pub name: &'a str,
    pub cloud_sql: bool,
}

/// A running Cloud Run service, as the Admin API answers.
pub struct CloudRunLive<'a> {
    /// `GET /v2/projects/{p}/locations/{r}/services/{s}`, with every variable's `value` taken out
    /// (`valueSource`, a Secret Manager secret's name, stays).
    pub service: &'a Json,
    /// The plain variables of its container that serves ([`cloudrun_ingress`]).
    pub vars: &'a [CloudRunVar<'a>],
    /// `GET …/services/{s}:getIamPolicy`; `None` when it couldn't be read.
    pub iam: Option<&'a Json>,
    /// The hosts of the domain mappings that route to it (v1 `domainmappings`); `None` when they
    /// couldn't be read.
    pub domains: Option<&'a [&'a str]>,
    pub project: &'a str,
    pub region: &'a str,
}

/// What [`cloudrun_service_to_toml`] makes of a running service.
pub struct CloudRunImport {
    pub toml: String,
    pub notes: Vec<String>,
    /// Its name in roll.toml.
    pub name: String,
    /// Its variables that stay out of the `.env` file: a Cloud SQL socket's, and names a `.env`
    /// file can't hold. Each has a note saying why.
    pub left_out: Vec<String>,
}

/// The container of `containers` that serves requests: the one with a port (a service with
/// sidecars names exactly one), else the first.
pub fn cloudrun_ingress(containers: &[Json]) -> usize {
    containers.iter().position(|c| c["ports"].as_array().is_some_and(|p| !p.is_empty())).unwrap_or(0)
}

/// A Duration as JSON writes one (`300s`, `3.5s`), in whole seconds, rounded up.
fn seconds(v: &Json) -> Option<i64> {
    let s: f64 = v.as_str()?.trim().strip_suffix('s')?.parse().ok()?;
    (s.is_finite() && s >= 0.0).then(|| s.ceil().min(1e9) as i64)
}

/// A Kubernetes quantity of CPU (`1`, `2`, `1000m`) in vCPU.
fn cpu_of(v: &Json) -> Option<f64> {
    let s = v.as_str()?.trim();
    let n = match s.strip_suffix('m') {
        Some(m) => m.parse::<f64>().ok()? / 1000.0,
        None => s.parse::<f64>().ok()?,
    };
    (n.is_finite() && n > 0.0).then_some(n)
}

/// A Kubernetes quantity of memory (`512Mi`, `2Gi`, `1G`, bytes) in MiB.
fn memory_of(v: &Json) -> Option<f64> {
    let s = v.as_str()?.trim();
    let at = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let n: f64 = s[..at].parse().ok()?;
    let per = match &s[at..] {
        "" => 1.0 / 1048576.0,
        "Ki" => 1.0 / 1024.0,
        "Mi" => 1.0,
        "Gi" => 1024.0,
        "Ti" => 1048576.0,
        "k" | "K" => 1e3 / 1048576.0,
        "M" => 1e6 / 1048576.0,
        "G" => 1e9 / 1048576.0,
        "T" => 1e12 / 1048576.0,
        _ => return None,
    };
    let mb = n * per;
    (mb.is_finite() && mb > 0.0).then_some(mb)
}

/// A command's words as one shell line: a word with anything a shell reads is quoted.
fn shell_line(words: &[&Json]) -> Option<String> {
    let words: Vec<&str> = words.iter().map(|w| w.as_str()).collect::<Option<_>>()?;
    let quoted: Vec<String> = words
        .iter()
        .map(|w| if !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@%+,".contains(&b)) { w.to_string() } else { format!("'{}'", w.replace('\'', r"'\''")) })
        .collect();
    let line = quoted.join(" ");
    (!line.is_empty() && line.len() <= 2000 && !line.contains('\0')).then_some(line)
}

/// Whether `image` is one Cloud Run built from source (`gcloud run deploy --source`, a function):
/// it's in Artifact Registry's repository for those, and only this project can pull it.
fn source_built(image: &str) -> bool {
    image.contains(".pkg.dev/") && ["/cloud-run-source-deploy/", "/gcf-artifacts/"].iter().any(|r| image.contains(r))
}

/// Whether `image` is in Google's registries (Artifact Registry, Container Registry), which only
/// the project's own accounts pull from unless it's made public.
fn google_registry(image: &str) -> bool {
    let host = image.split('/').next().unwrap_or("");
    host.ends_with(".pkg.dev") || host == "gcr.io" || host.ends_with(".gcr.io")
}

/// A running Cloud Run service as one web service: `image` its container's image, or `root` when
/// Cloud Run built it from source; `port` its container port (when not 8080, which roll's PORT is
/// too); `start` its command and args; `run.cpu` and `run.memory_mb` its limits;
/// `run.min_instances` and `run.max_instances` its scaling; `run.concurrency` its requests per
/// instance; `run.timeout_s` its request timeout; `run.affinity` its session affinity; `run.h2c`
/// an `h2c` port; the startup and liveness probes as the health check. Everything else is a note:
/// Secret Manager variables and mounts by name, Cloud SQL connections, access (ingress and IAM),
/// each domain mapping with its `roll domains add`, the service account, the VPC, sidecars, the
/// region.
pub fn cloudrun_service_to_toml(c: &CloudRunLive<'_>) -> Result<CloudRunImport, ProjectError> {
    let s = c.service;
    let full = s["name"].as_str().unwrap_or("");
    let shown = full.rsplit('/').next().unwrap_or(full);
    let name = name_of(shown);
    if name.is_empty() {
        return Err(err(format!("{:?} has no name roll can use (a-z, 0-9 and -)", plain(shown))));
    }
    let tpl = &s["template"];
    let containers = tpl["containers"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if containers.is_empty() {
        return Err(err(format!("{name}: Cloud Run answered no container for it")));
    }
    let main = &containers[cloudrun_ingress(containers)];
    let mut out = Out::default();
    let mut notes = Vec::new();
    let mut left_out = BTreeSet::new();
    let t = out.app(&name)?;
    t.insert("type".into(), Value::String("web".into()));
    // What runs: its image, or this checkout when Cloud Run built the image from source.
    let image = main["image"].as_str().map(str::trim).unwrap_or("");
    let function = s["buildConfig"]["functionTarget"].as_str().or(main["buildInfo"]["functionTarget"].as_str()).filter(|f| !f.is_empty());
    if image.is_empty() || source_built(image) || s["buildConfig"].is_object() {
        t.insert("root".into(), Value::String(".".into()));
        notes.push(match function {
            Some(f) => format!("{name}: Cloud Run built it from source as a function ({}): roll builds this checkout, so start the function's framework (its `start`) with that target", plain(f)),
            None => format!("{name}: Cloud Run built its image from source (gcloud run deploy --source): roll builds this checkout instead (run `roll up` in the one it was deployed from)"),
        });
    } else {
        t.insert("image".into(), Value::String(image.into()));
        if google_registry(image) {
            notes.push(format!("{name}: its image is in Google's registry ({}), which only the project's accounts pull from: give roll a login that may (`roll apps registry -s {name} --username _json_key`, a service account key with Artifact Registry Reader on stdin), or push the image where roll pulls it", plain(image.split('/').next().unwrap_or(""))));
        }
    }
    // Its port: what Cloud Run sends requests to, and PORT. roll's PORT is 8080 too unless set.
    let port = &main["ports"][0];
    if let Some(p) = port["containerPort"].as_i64().filter(|p| *p != 8080) {
        match u16::try_from(p) {
            Ok(p) if p > 0 => {
                t.insert("port".into(), Value::Integer(p.into()));
            }
            _ => notes.push(format!("{name}: its container port isn't one roll takes: set port")),
        }
    }
    if port["name"] == "h2c" {
        run_of(t).insert("h2c".into(), Value::Boolean(true));
    }
    // Its command and args: Cloud Run's command replaces the image's entrypoint, its args the
    // image's CMD. roll's start is one line in place of both, so args alone can't be said.
    let words = |k: &str| main[k].as_array().map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_default();
    let (command, args) = (words("command"), words("args"));
    if !command.is_empty() {
        let line = shell_line(&command.iter().chain(&args).copied().collect::<Vec<_>>());
        match line {
            Some(l) => {
                t.insert("start".into(), Value::String(l));
            }
            None => notes.push(format!("{name}: its command isn't one line roll can run: set start")),
        }
    } else if !args.is_empty() {
        let line = shell_line(&args).map(|l| plain(&l)).unwrap_or_default();
        notes.push(format!("{name}: on Cloud Run its args ({line}) replace the image's CMD, after its entrypoint: roll runs the image's own command, so set start to the whole command line"));
    }
    if main["workingDir"].as_str().is_some_and(|w| !w.is_empty()) {
        notes.push(format!("{name}: its working directory on Cloud Run isn't carried over: roll starts in the image's (WORKDIR)"));
    }
    // Its limits as a roll instance's size.
    let limits = &main["resources"]["limits"];
    if let Some(cpu) = cpu_of(&limits["cpu"]) {
        let c = cpu.clamp(0.25, 8.0);
        run_of(t).insert("cpu".into(), Value::Float(c));
        if c != cpu {
            notes.push(format!("{name}: {cpu} vCPU on Cloud Run is outside what a roll instance takes (0.25–8): it has {c}"));
        }
    }
    if let Some(mb) = memory_of(&limits["memory"]) {
        let m = mb.round().clamp(256.0, 16384.0);
        run_of(t).insert("memory_mb".into(), Value::Integer(m as i64));
        if m != mb.round() {
            notes.push(format!("{name}: {} MiB on Cloud Run is outside what a roll instance takes (256–16384 MB): it has {m}", mb.round()));
        }
    }
    if limits.get("nvidia.com/gpu").is_some() {
        notes.push(format!("{name}: it has a GPU on Cloud Run: roll's instances have none"));
    }
    if main["resources"]["cpuIdle"] == false {
        notes.push(format!("{name}: its CPU is always allocated on Cloud Run (instance-based billing), for work after a response: on roll an instance with nothing in flight may sleep. run.busy_cpu keeps a busy one awake, and run.min_instances keeps some up"));
    }
    // How many run: the revision's range, and the service's floor or manual count over it.
    let scaling = &tpl["scaling"];
    let mut min = scaling["minInstanceCount"].as_i64();
    let mut max = scaling["maxInstanceCount"].as_i64();
    let service_scaling = &s["scaling"];
    if service_scaling["scalingMode"] == "MANUAL" {
        if let Some(n) = service_scaling["manualInstanceCount"].as_i64() {
            (min, max) = (Some(n), Some(n.max(1)));
            notes.push(format!("{name}: scaled by hand on Cloud Run ({n} instances): on roll it keeps that many (run.min_instances and run.max_instances)"));
        }
    } else if let Some(floor) = service_scaling["minInstanceCount"].as_i64().filter(|f| *f > min.unwrap_or(0)) {
        min = Some(floor);
    }
    if let Some(m) = max {
        if m > 100 {
            notes.push(format!("{name}: up to {m} instances on Cloud Run: 100 is a roll service's most"));
        }
        max = Some(m.clamp(1, 100));
    }
    if let Some(m) = min.filter(|m| *m > 0) {
        let m = m.min(100);
        run_of(t).insert("min_instances".into(), Value::Integer(m));
        // A floor over the most a new service gets (3) raises the most with it.
        max = Some(max.unwrap_or(3).max(m));
    }
    if let Some(m) = max {
        run_of(t).insert("max_instances".into(), Value::Integer(m));
    }
    // Requests at once per instance (Cloud Run's default is 80; roll's 50).
    if let Some(n) = tpl["maxInstanceRequestConcurrency"].as_i64().filter(|n| *n > 0) {
        run_of(t).insert("concurrency".into(), Value::Integer(n.min(1000)));
    }
    if let Some(timeout) = seconds(&tpl["timeout"]).filter(|t| *t != 300) {
        run_of(t).insert("timeout_s".into(), Value::Integer(timeout.clamp(1, 3600)));
    }
    if tpl["sessionAffinity"] == true {
        run_of(t).insert("affinity".into(), Value::Boolean(true));
    }
    // The probes as the health check: the path a startup or liveness probe asks for, the startup
    // probe's whole span as the time to come up, the liveness probe's period and threshold.
    let (startup, liveness) = (&main["startupProbe"], &main["livenessProbe"]);
    let path_of = |p: &Json| p["httpGet"]["path"].as_str().map(|p| if p.is_empty() { "/" } else { p }).map(str::to_string);
    if let (Some(a), Some(b)) = (path_of(startup), path_of(liveness))
        && a != b
    {
        notes.push(format!("{name}: its startup probe asks for {} and its liveness probe for {}: roll checks one path, the startup probe's", plain(&a), plain(&b)));
    }
    if let Some(p) = path_of(startup).or_else(|| path_of(liveness)) {
        if p.starts_with('/') && p.len() <= 200 && p.bytes().all(|b| b.is_ascii_graphic()) {
            run_of(t).insert("health_path".into(), Value::String(p));
        } else {
            notes.push(format!("{name}: its probe's path isn't one roll takes (a path starting with /): set run.health_path"));
        }
    } else if let Some(g) = [startup, liveness].into_iter().find(|p| p["grpc"].is_object()) {
        let service = g["grpc"]["service"].as_str().filter(|s| !s.is_empty()).unwrap_or(".");
        if port["name"] == "h2c" && service.len() <= 200 && service.bytes().all(|b| b.is_ascii_graphic()) {
            run_of(t).insert("health_grpc".into(), Value::String(service.into()));
        } else {
            notes.push(format!("{name}: its gRPC probe isn't carried over: roll's gRPC health check (run.health_grpc) needs run.h2c"));
        }
    }
    if startup.is_object() {
        let n = |k: &str, default: i64| startup[k].as_i64().unwrap_or(default).max(0);
        let span = n("initialDelaySeconds", 0) + n("periodSeconds", 10) * n("failureThreshold", 3).max(1);
        run_of(t).insert("health_timeout_s".into(), Value::Integer(span.clamp(1, 900)));
    }
    if liveness.is_object() {
        if let Some(p) = liveness["periodSeconds"].as_i64().filter(|p| *p != 10) {
            run_of(t).insert("health_every_s".into(), Value::Integer(p.clamp(2, 300)));
        }
        if let Some(f) = liveness["failureThreshold"].as_i64().filter(|f| *f != 3) {
            run_of(t).insert("health_failures".into(), Value::Integer(f.clamp(1, 10)));
        }
    }
    // Who reaches it: ingress, and who IAM lets invoke it.
    match s["ingress"].as_str().unwrap_or("INGRESS_TRAFFIC_ALL") {
        "INGRESS_TRAFFIC_ALL" | "" => {}
        "INGRESS_TRAFFIC_INTERNAL_ONLY" => {
            run_of(t).insert("public".into(), Value::Boolean(false));
            notes.push(format!("{name}: its ingress is internal on Cloud Run (its VPC and project only): on roll it answers only on the project's private network (run.public = false)"));
        }
        "INGRESS_TRAFFIC_INTERNAL_LOAD_BALANCER" => notes.push(format!("{name}: on Cloud Run it takes requests only from its VPC and a Google load balancer: on roll it answers on its own URLs and custom domains, and the load balancer's rules (Cloud Armor, IAP) aren't carried over")),
        other => notes.push(format!("{name}: its ingress on Cloud Run ({}) isn't carried over: on roll it answers on its URLs", plain(other))),
    }
    let public = s["invokerIamDisabled"] == true
        || c.iam.is_some_and(|p| p["bindings"].as_array().into_iter().flatten().any(|b| b["role"] == "roles/run.invoker" && b["members"].as_array().is_some_and(|m| m.iter().any(|m| m == "allUsers"))));
    match c.iam {
        _ if public => {}
        None => notes.push(format!("{name}: who may invoke it on Cloud Run wasn't read (its IAM policy): a roll web service answers everyone at its URLs (run.public = false, or `roll apps env --signed-in -s {name}`, keeps it closed)")),
        Some(_) => notes.push(format!(
            "{name}: on Cloud Run only callers IAM lets invoke it reach it (no allUsers invoker), and a roll web service answers everyone at its URLs: if only your services call it, set run.public = false (the project's private network); for people, `roll apps env --sso google:@<your domain> -s {name}` or `--signed-in`"
        )),
    }
    // Its variables, by name: a Cloud SQL socket's left out (roll has none). Cloud Run's own
    // (PORT, K_SERVICE, K_REVISION) are never a service's: it refuses them.
    let mut unreadable = 0;
    for v in c.vars {
        if !env_name(v.name) {
            unreadable += 1;
            left_out.insert(v.name.to_string());
        } else if v.cloud_sql {
            left_out.insert(v.name.to_string());
            notes.push(format!("{name}: {} names a Cloud SQL socket (/cloudsql/…), which roll doesn't have, so it's left out of the variables: once the database is a roll one, its link sets DATABASE_URL (and PGHOST…); set {} from those", v.name, v.name));
        }
    }
    if unreadable > 0 {
        notes.push(format!("{name}: {unreadable} variable(s) with names a .env file can't hold (not A-Z, a-z, 0-9 and _) are left out of the variables"));
    }
    // Secret Manager: by name only, never read.
    let secret_of = |r: &Json| {
        let secret = r["secret"].as_str().unwrap_or("");
        let id = plain(secret.rsplit('/').next().unwrap_or(secret));
        (id, plain(r["version"].as_str().filter(|v| !v.is_empty()).unwrap_or("latest")))
    };
    for e in main["env"].as_array().into_iter().flatten() {
        let r = &e["valueSource"]["secretKeyRef"];
        let (Some(k), true) = (e["name"].as_str(), r.is_object()) else { continue };
        let (id, version) = secret_of(r);
        let k = plain(k);
        notes.push(format!(
            "{name}: {k} is the Secret Manager secret {id} (version {version}) on Cloud Run, not read here: put it in roll secrets (`roll secrets import --from gcp --source {}/{id}` reads its latest version), or `roll apps vars {k}=<value> -s {name}`",
            plain(c.project)
        ));
    }
    // The revision's volumes, by what each one is.
    let volumes = tpl["volumes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let mount_of = |v: &str| containers.iter().flat_map(|c| c["volumeMounts"].as_array().into_iter().flatten()).find(|m| m["name"] == v).and_then(|m| m["mountPath"].as_str()).map(plain).unwrap_or_else(|| "?".into());
    let mut sql: Vec<String> = volumes.iter().flat_map(|v| v["cloudSqlInstance"]["instances"].as_array().into_iter().flatten()).filter_map(|i| i.as_str()).map(plain).collect();
    // A service made through the v1 API says them in an annotation.
    if let Some(a) = tpl["annotations"]["run.googleapis.com/cloudsql-instances"].as_str() {
        sql.extend(a.split(',').map(str::trim).filter(|i| !i.is_empty()).map(plain));
    }
    sql.sort();
    sql.dedup();
    for i in &sql {
        let db = name_of(i.rsplit(':').next().unwrap_or(i));
        notes.push(format!(
            "{name}: it connects to the Cloud SQL instance {i}: for a Postgres one, declare `[databases.{db}]` with kind = \"postgres\" and add \"{db}\" to {name}'s links (the link sets DATABASE_URL), then move its rows with `roll apps data copy --from-url -s {name}` (its public IP's URL on stdin)"
        ));
    }
    for v in volumes {
        let vname = v["name"].as_str().unwrap_or("");
        let at = mount_of(vname);
        if v["secret"].is_object() {
            let (id, _) = secret_of(&v["secret"]);
            let files: Vec<String> = v["secret"]["items"].as_array().into_iter().flatten().filter_map(|i| i["path"].as_str()).map(plain).collect();
            let file = files.first().cloned().unwrap_or_else(|| id.clone());
            notes.push(format!("{name}: the Secret Manager secret {id} is mounted at {at} on Cloud Run, not read here: keep it as a file with `roll apps vars --as-file NAME={at}/{file} -s {name}`"));
        } else if v["gcs"].is_object() {
            notes.push(format!("{name}: the Cloud Storage bucket {} is mounted at {at} on Cloud Run: roll doesn't mount buckets, so read it with a client (roll storage speaks S3)", plain(v["gcs"]["bucket"].as_str().unwrap_or("?"))));
        } else if v["nfs"].is_object() {
            notes.push(format!("{name}: an NFS share is mounted at {at} on Cloud Run: not carried over (run.volume is a roll volume, which one instance writes)"));
        } else if v["emptyDir"].is_object() {
            notes.push(format!("{name}: its in-memory volume at {at} isn't carried over: a roll instance's own filesystem is writable"));
        }
    }
    // The other containers: sidecars.
    for (i, other) in containers.iter().enumerate().filter(|(i, _)| *i != cloudrun_ingress(containers)) {
        let what = other["name"].as_str().map(plain).unwrap_or_else(|| format!("#{}", i + 1));
        notes.push(format!("{name}: its sidecar container {what} ({}) isn't carried over: run.sidecars runs one beside each instance", plain(other["image"].as_str().unwrap_or("?"))));
    }
    // What it runs as and reaches.
    if let Some(sa) = tpl["serviceAccount"].as_str().filter(|sa| !sa.is_empty()) {
        notes.push(format!(
            "{name}: it runs as the service account {} on Cloud Run, whose credentials Google's client libraries take from the metadata server, which roll doesn't have: let it in through workload identity federation instead (run.oidc_audiences gives it roll's OIDC tokens, which a Google workload identity pool can trust), so it holds no key",
            plain(sa)
        ));
    }
    if tpl["vpcAccess"].is_object() && (tpl["vpcAccess"]["connector"].is_string() || tpl["vpcAccess"]["networkInterfaces"].as_array().is_some_and(|n| !n.is_empty())) {
        notes.push(format!("{name}: it reaches a VPC network on Cloud Run: a roll instance reaches the internet and the project's private network only, so what it calls there needs an address roll reaches"));
    }
    // Revisions: roll serves one deployment.
    let traffic = s["traffic"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if traffic.iter().filter(|t| t["percent"].as_i64().unwrap_or(0) > 0).count() > 1 {
        notes.push(format!("{name}: its traffic is split between revisions on Cloud Run: roll serves one deployment (run.rollout moves to a new one a share at a time)"));
    }
    // Its names: each domain mapping, with the command that adds it; the run.app URL stays.
    match c.domains {
        Some(hosts) => {
            let hosts: Vec<(&str, &str)> = hosts.iter().map(|h| (*h, "")).collect();
            notes.extend(domain_notes(&name, &hosts));
        }
        None => notes.push(format!("{name}: Cloud Run's domain mappings weren't read here: add each of its custom domains with `roll domains add <host> -s {name}`")),
    }
    if let Some(uri) = s["uri"].as_str().filter(|u| !u.is_empty()) {
        notes.push(format!("{name}: its run.app URL ({}) doesn't move: roll gives it a URL of its own", plain(uri)));
    }
    notes.push(format!("Cloud Run's region ({}) isn't carried over", plain(c.region)));
    notes.push("what Cloud Run sets in an instance isn't among its variables: roll sets PORT too, and code that reads K_SERVICE or K_REVISION reads ROLL_SERVICE or ROLL_DEPLOYMENT instead".into());
    out.notes.extend(notes);
    let (toml, notes) = out.finish()?;
    Ok(CloudRunImport { toml, notes, name, left_out: left_out.into_iter().collect() })
}
