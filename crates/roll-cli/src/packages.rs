//! `roll packages …` (docs/packages/README.md): an owner's packages in roll's OCI registry, their
//! versions and tags, deleting and restoring, visibility, the repo they follow, retention, and
//! `login`, which logs docker (or podman) in to the registry with a token narrowed to packages.
//! Everything goes through `/v1/packages` (docs/packages/http-api.md); pushing and pulling are
//! the registry clients' own.

use crate::{Api, s};
use anyhow::{Context, bail};
use clap::{Subcommand, ValueEnum};
use reqwest::Method;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Packages {
    /// An owner's packages (the trash with --deleted).
    #[command(alias = "ls")]
    List {
        /// The owner (a person's handle or an org's name).
        owner: String,
        /// In the name or description.
        #[arg(long)]
        search: Option<String>,
        /// container, helm, wasm or artifact.
        #[arg(long)]
        kind: Option<String>,
        /// public or private.
        #[arg(long)]
        visibility: Option<String>,
        /// updated (default), name or pulls.
        #[arg(long)]
        sort: Option<String>,
        /// The trash instead (its managers').
        #[arg(long)]
        deleted: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// A package: its image, latest version, platforms, repo, retention and pull command.
    Show { package: String },
    /// A package's versions, newest push first.
    Versions {
        package: String,
        /// Only versions with no tag (retention's candidates).
        #[arg(long, conflicts_with = "tagged")]
        untagged: bool,
        /// Only tagged versions.
        #[arg(long)]
        tagged: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// A package's tags.
    Tags {
        package: String,
        #[arg(long, default_value_t = 200)]
        limit: usize,
    },
    /// Delete `<owner>/<name>` (to the trash for 7 days; type its name to go ahead), one tag
    /// (`<owner>/<name>:<tag>`) or one version and its tags (`<owner>/<name>@sha256:…`).
    #[command(alias = "rm")]
    Delete {
        target: String,
        /// Don't ask.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Bring a package back from the trash.
    Restore { package: String },
    /// public, private, or repo (follow the linked repo's visibility).
    Visibility { package: String, visibility: Visibility },
    /// Link a package to a repo of the same owner (`<repo>` or `<owner>/<repo>`), or --unlink it.
    Link {
        package: String,
        #[arg(required_unless_present = "unlink")]
        repo: Option<String>,
        /// Unlink it (it stops following the repo and is private).
        #[arg(long, conflicts_with = "repo")]
        unlink: bool,
    },
    /// Delete untagged versions after N days, or keep them (`off`).
    Retention {
        package: String,
        /// Days (1–3650), or `off`.
        #[arg(long = "untagged-days")]
        untagged_days: String,
    },
    /// Log docker (podman when docker isn't here) in to roll's registry with your token, narrowed
    /// to packages when it's a roll token.
    Login {
        /// The registry's user name (the token decides who you are; registry clients need one).
        #[arg(long, default_value = "roll")]
        username: String,
        /// Print the registry and the narrowed token instead of running docker.
        #[arg(long)]
        print: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Visibility {
    Public,
    Private,
    Repo,
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

/// `<owner>/<name>` → the control API's path to it (the name one percent-encoded segment).
fn path_of(package: &str) -> anyhow::Result<String> {
    let (owner, name) = package.trim().trim_matches('/').split_once('/').filter(|(o, n)| !o.is_empty() && !n.is_empty()).with_context(|| format!("{package:?}: name a package as <owner>/<name>"))?;
    Ok(format!("/v1/packages/owners/{}/packages/{}", enc(owner), enc(name)))
}

/// What a delete names: the whole package, a tag of it, or a version.
enum Target {
    Package(String),
    Tag(String, String),
    Version(String, String),
}

fn target(t: &str) -> Target {
    if let Some((p, d)) = t.split_once('@') {
        return Target::Version(p.to_string(), d.to_string());
    }
    // A tag follows the last `/` (a port is in a host, never in a package's name).
    match t.rsplit_once(':') {
        Some((p, tag)) if !tag.contains('/') && p.contains('/') => Target::Tag(p.to_string(), tag.to_string()),
        _ => Target::Package(t.to_string()),
    }
}

/// Unix milliseconds as a UTC date and time.
fn when(v: &Value) -> String {
    v.as_i64().and_then(chrono::DateTime::from_timestamp_millis).map_or_else(|| "-".into(), |t| t.format("%Y-%m-%d %H:%M").to_string())
}

fn bytes(v: &Value) -> String {
    let n = v.as_f64().unwrap_or(0.0);
    match n {
        n if n >= 1e9 => format!("{:.1} GB", n / 1e9),
        n if n >= 1e6 => format!("{:.1} MB", n / 1e6),
        n if n >= 1e3 => format!("{:.1} kB", n / 1e3),
        n => format!("{n} B"),
    }
}

fn short(d: &Value) -> String {
    s(d).trim_start_matches("sha256:").chars().take(12).collect()
}

/// Every page of `path` (with `?…&`) up to `limit` rows, by `X-Roll-Next-After`.
async fn pages(api: &Api, path: &str, limit: usize) -> anyhow::Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let per = (limit - rows.len()).clamp(1, 200);
        let mut p = format!("{path}limit={per}");
        if let Some(a) = &after {
            p.push_str(&format!("&after={}", enc(a)));
        }
        let (page, next) = api.get_page(&p).await?;
        rows.extend(page.as_array().cloned().unwrap_or_default());
        match next {
            Some(n) if rows.len() < limit => after = Some(n),
            _ => break,
        }
    }
    rows.truncate(limit);
    Ok(rows)
}

fn print_json(v: &Value) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

fn print_package(p: &Value) {
    println!("{}  {}  {}{}", s(&p["image"]), s(&p["kind"]), s(&p["visibility"]), if p["follows_repo"] == true { " (follows its repo)" } else { "" });
    if let Some(d) = p["description"].as_str() {
        println!("{d}");
    }
    match &p["latest"] {
        Value::Null => println!("latest: nothing tagged yet"),
        l => println!("latest: {} {} ({})", s(&l["tag"]), short(&l["digest"]), when(&l["pushed_at"])),
    }
    let platforms: Vec<String> = p["platforms"].as_array().into_iter().flatten().map(|x| format!("{}/{}{}", s(&x["os"]), s(&x["architecture"]), x["variant"].as_str().map(|v| format!("/{v}")).unwrap_or_default())).collect();
    if !platforms.is_empty() {
        println!("platforms: {}", platforms.join(", "));
    }
    println!("{} tags, {} versions, {}, {} pulls ({} in 30 days)", p["tags"], p["versions"], bytes(&p["size_bytes"]), p["pulls"], p["pulls_30d"]);
    if let Some(r) = p["repo"]["full_name"].as_str() {
        println!("repo: {r}");
    }
    if let Some(d) = p["retention"]["untagged_days"].as_i64() {
        println!("retention: untagged versions go after {d} days");
    }
    if p["deleted_at"].is_i64() {
        println!("in the trash until {} (roll packages restore {})", when(&p["purge_at"]), s(&p["full_name"]));
    }
    if let Some(c) = p["pull_command"].as_str() {
        println!("\n  {c}");
    }
}

pub async fn run(api: &Api, as_json: bool, cmd: Packages) -> anyhow::Result<()> {
    match cmd {
        Packages::List { owner, search, kind, visibility, sort, deleted, limit } => {
            let mut q = String::new();
            for (k, v) in [("q", search), ("kind", kind), ("visibility", visibility), ("sort", sort)] {
                if let Some(v) = v {
                    q.push_str(&format!("{k}={}&", enc(&v)));
                }
            }
            if deleted {
                q.push_str("deleted=true&");
            }
            let rows = pages(api, &format!("/v1/packages/owners/{}/packages?{q}", enc(&owner)), limit.max(1)).await?;
            if as_json {
                return print_json(&Value::Array(rows));
            }
            if rows.is_empty() {
                println!("{}", if deleted { "nothing in the trash" } else { "no packages you can see" });
            }
            for p in &rows {
                let latest = p["latest"]["tag"].as_str().unwrap_or("-");
                let tail = if deleted { format!("purged {}", when(&p["purge_at"])) } else { format!("updated {}", when(&p["updated_at"])) };
                println!("{:<40} {:<10} {:<8} {:<16} {tail}", s(&p["full_name"]), s(&p["kind"]), s(&p["visibility"]), latest);
            }
        }
        Packages::Show { package } => {
            let p = api.get(&path_of(&package)?).await?;
            if as_json {
                return print_json(&p);
            }
            print_package(&p);
        }
        Packages::Versions { package, untagged, tagged, limit } => {
            let filter = match (tagged, untagged) {
                (true, _) => "tagged=true&",
                (_, true) => "tagged=false&",
                _ => "",
            };
            let rows = pages(api, &format!("{}/versions?{filter}", path_of(&package)?), limit.max(1)).await?;
            if as_json {
                return print_json(&Value::Array(rows));
            }
            for v in &rows {
                let tags: Vec<&str> = v["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let tags = if tags.is_empty() { "(untagged)".to_string() } else { tags.join(",") };
                println!("{}  {:<9} {:>9}  {}  {:<24} by {}", short(&v["digest"]), s(&v["kind"]), bytes(&v["size_bytes"]), when(&v["pushed_at"]), tags, s(&v["pushed_by"]["name"]));
            }
        }
        Packages::Tags { package, limit } => {
            let rows = pages(api, &format!("{}/tags?", path_of(&package)?), limit.max(1)).await?;
            if as_json {
                return print_json(&Value::Array(rows));
            }
            for t in &rows {
                println!("{:<32} {}  {}  by {}", s(&t["tag"]), short(&t["digest"]), when(&t["updated_at"]), s(&t["updated_by"]["name"]));
            }
        }
        Packages::Delete { target: t, yes } => match target(&t) {
            Target::Tag(p, tag) => {
                api.call(Method::DELETE, &format!("{}/tags/{}", path_of(&p)?, enc(&tag)), None).await?;
                println!("untagged {p}:{tag} (its version stays; roll packages delete {p}@<digest> deletes it)");
            }
            Target::Version(p, digest) => {
                crate::apps::confirm(yes, &short(&json!(digest)), &format!("version {digest} of {p} and its tags"))?;
                api.call(Method::DELETE, &format!("{}/versions/{}", path_of(&p)?, enc(&digest)), None).await?;
                println!("deleted {p}@{digest}");
            }
            Target::Package(p) => {
                let path = path_of(&p)?;
                crate::apps::confirm(yes, p.trim_matches('/'), &format!("{p} and every version of it (the trash keeps it 7 days)"))?;
                api.call(Method::DELETE, &path, None).await?;
                println!("{p} is in the trash for 7 days: roll packages restore {p}");
            }
        },
        Packages::Restore { package } => {
            let p = api.post(&format!("{}/restore", path_of(&package)?), json!({})).await?;
            if as_json {
                return print_json(&p);
            }
            println!("restored {}", s(&p["full_name"]));
        }
        Packages::Visibility { package, visibility } => {
            let body = match visibility {
                Visibility::Public => json!({ "visibility": "public", "follows_repo": false }),
                Visibility::Private => json!({ "visibility": "private", "follows_repo": false }),
                Visibility::Repo => json!({ "follows_repo": true }),
            };
            let p = api.call(Method::PATCH, &path_of(&package)?, Some(body)).await?;
            if as_json {
                return print_json(&p);
            }
            println!("{} is {}{}", s(&p["full_name"]), s(&p["visibility"]), if p["follows_repo"] == true { format!(", following {}", s(&p["repo"]["full_name"])) } else { String::new() });
        }
        Packages::Link { package, repo, unlink } => {
            let body = if unlink { json!({ "repo": null }) } else { json!({ "repo": repo }) };
            let p = api.call(Method::PATCH, &path_of(&package)?, Some(body)).await?;
            if as_json {
                return print_json(&p);
            }
            match p["repo"]["full_name"].as_str() {
                Some(r) => println!("{} is linked to {r} (roll packages visibility {} repo follows its visibility)", s(&p["full_name"]), s(&p["full_name"])),
                None => println!("{} is linked to no repo, and {}", s(&p["full_name"]), s(&p["visibility"])),
            }
        }
        Packages::Retention { package, untagged_days } => {
            let days = match untagged_days.trim() {
                "off" | "none" | "keep" => Value::Null,
                n => json!(n.parse::<u32>().ok().filter(|d| (1..=3650).contains(d)).with_context(|| format!("--untagged-days {n}: a number of days (1–3650), or off"))?),
            };
            let r = api.call(Method::PUT, &format!("{}/retention", path_of(&package)?), Some(json!({ "untagged_days": days }))).await?;
            if as_json {
                return print_json(&r);
            }
            match r["untagged_days"].as_i64() {
                Some(d) => println!("untagged versions of {package} go after {d} days"),
                None => println!("every version of {package} is kept"),
            }
        }
        Packages::Login { username, print } => login(api, as_json, &username, print).await?,
    }
    Ok(())
}

/// The rules `login` narrows a roll token to, widest first: a child's rules are within its
/// parent's, so the first the token's own rules cover is the one.
const LOGIN_ACTIONS: &[&[&str]] = &[&["read", "write", "delete"], &["read", "write"], &["read"]];

/// `roll packages login`: the registry's host from `GET /v1/packages`, the token this CLI uses
/// narrowed to packages (a roll token; a roll code token goes as it is), and `docker login` with
/// it on stdin, never on its command line.
async fn login(api: &Api, as_json: bool, username: &str, print: bool) -> anyhow::Result<()> {
    let Some(token) = api.bearer().await? else {
        bail!("no token to log in with: `roll login`, or set ROLL_TOKEN");
    };
    let grant = token.starts_with("rlt_") || token.starts_with("rlo_");
    if !grant && !token.starts_with("rlc_") {
        bail!("the operator's token isn't for registry clients: make a token (roll token create --product packages …) and log in with it");
    }
    let info = api.get("/v1/packages").await?;
    let host = s(&info["host"]);
    let (secret, ends) = if grant { narrowed(api, &token).await? } else { (token, None) };
    if print || as_json {
        let out = json!({ "registry": host, "username": username, "password": secret, "expires_in": ends });
        if as_json {
            return print_json(&out);
        }
        println!("{host}\n{secret}");
        return Ok(());
    }
    let tool = ["docker", "podman"].into_iter().find(|t| crate::mcp_install::on_path(t)).context("neither docker nor podman is on PATH: install one, or `roll packages login --print` for the registry and a password")?;
    use tokio::io::AsyncWriteExt;
    let mut child = tokio::process::Command::new(tool).args(["login", &host, "--username", username, "--password-stdin"]).stdin(std::process::Stdio::piped()).spawn().with_context(|| format!("running {tool}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(secret.as_bytes()).await?;
        stdin.shutdown().await?;
    }
    let status = child.wait().await?;
    if !status.success() {
        bail!("{tool} login {host} failed ({status})");
    }
    if let Some(s) = ends {
        eprintln!("The login is a token for packages only, ending in {} minutes: run roll packages login again then.", (s + 59) / 60);
    }
    Ok(())
}

/// A child of `token` for packages only, at the token endpoint (`roll token narrow`'s exchange):
/// its secret and its seconds.
async fn narrowed(api: &Api, token: &str) -> anyhow::Result<(String, Option<i64>)> {
    let mut last = String::new();
    for actions in LOGIN_ACTIONS {
        let rules = json!([{ "product": "packages", "resources": "*", "actions": actions.iter().map(|a| (a.to_string(), json!("allow"))).collect::<serde_json::Map<_, _>>() }]);
        let form = [
            ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange".to_string()),
            ("subject_token", token.to_string()),
            ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token".to_string()),
            ("rules", rules.to_string()),
            ("name", "roll packages login".to_string()),
        ];
        let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let res = crate::login::form(api.http.post(format!("{}/v1/access/oauth/token", api.base)), &pairs).send().await.with_context(|| crate::unreachable(&api.base))?;
        let status = res.status();
        let out: Value = serde_json::from_str(&res.text().await?).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok((s(&out["access_token"]), out["expires_in"].as_i64()));
        }
        last = out["error_description"].as_str().or(out["error"].as_str()).map_or_else(|| status.to_string(), str::to_string);
        if out["error"] != "invalid_scope" {
            break;
        }
    }
    bail!("narrowing your token to packages: {last}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delete_names_a_package_a_tag_or_a_version() {
        assert!(matches!(target("acme/shop/web"), Target::Package(p) if p == "acme/shop/web"));
        assert!(matches!(target("acme/shop/web:v1.2"), Target::Tag(p, t) if p == "acme/shop/web" && t == "v1.2"));
        assert!(matches!(target("acme/web@sha256:ab"), Target::Version(p, d) if p == "acme/web" && d == "sha256:ab"));
        assert_eq!(path_of("acme/shop/web").unwrap(), "/v1/packages/owners/acme/packages/shop%2Fweb");
        assert!(path_of("web").is_err());
    }
}
