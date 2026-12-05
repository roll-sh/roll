//! `roll mcp export|plan|apply`: the MCP gateway as a file (docs/mcp.md, "As code"). One JSON (or
//! TOML) file describes upstreams, their pins, curation, argument constraints, hooks,
//! recording and masking. `plan` reads what roll has and prints what `apply` would change; `apply` makes those
//! changes through the gateway's own routes, one by one, and stops at the first refusal.
//!
//! What was decided (docs/mcp.md, "As code"): a pin names the hash a person reviewed, and nothing
//! pins a tool that hashes otherwise now or has findings the file didn't acknowledge; credentials
//! and hook secrets never go in the file or an export (a credential is read from an environment
//! variable or stdin the file names, only when an upstream is registered); nothing is removed
//! unless the file says `removed: true` and `--yes` is given; and every change is a route's, with
//! the caller's own token, so the file can do nothing its author couldn't.

use crate::Api;
use crate::mcp_upstream::{json_text, line};
use anyhow::{Context, anyhow, bail};
use reqwest::Method;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// The file.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gateway {
    #[serde(default)]
    pub upstreams: Vec<UpstreamSpec>,
}

/// One upstream. A section left out (`limits`, `tools`, `prompts`, `resources`, `hook`,
/// `recording`, `mask`, `stdio`, `service`, `credential`) is left as roll has it; one that's there is made so.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamSpec {
    pub name: String,
    /// Its MCP endpoint: needed to register it. roll never answers a URL (a path can hold a key),
    /// so an export has `origin` instead, and either is checked against the origin roll shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// `shared` (the default) or `oauth`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Where a shared credential goes, or the `roll://` reference it is: never its value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<CredentialSpec>,
    /// Where `apply` reads the credential's value when it registers the upstream: `env:NAME` or
    /// `stdin`. Never the value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_from: Option<String>,
    /// An `oauth` upstream's client at its authorization server, registered by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OauthSpec>,
    /// Where that client's secret is read from: `env:NAME` or `stdin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdio: Option<StdioSpec>,
    /// An MCP server deployed as a roll apps service of its project, in place of a `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<ServiceSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<LimitsSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<BTreeMap<String, ToolSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<BTreeMap<String, ItemSpec>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<BTreeMap<String, ItemSpec>>,
    /// `{url}`, or `null` for none.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub hook: Option<Option<HookSpec>>,
    /// `{retention_days}`, or `null` for none.
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub recording: Option<Option<RecordingSpec>>,
    /// The kinds of sensitive data masked in its answers (`card`, `iban`, `email`, `ssn`,
    /// `national_id`); `[]` for none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask: Option<Vec<String>>,
    /// Remove it (with `--yes`): nothing else removes an upstream.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

/// A field that's there, `null` or not: `Some(None)` is `null`, and a field left out stays `None`.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    /// `""` sends the value alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
    /// A roll secret of the upstream's project (`roll://ENV/KEY`): a reference, not a secret.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OauthSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StdioSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// A roll apps service of the upstream's project (`svc_…`) and the path its MCP endpoint is on
/// (`/mcp` when left out).
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitsSpec {
    #[serde(default)]
    pub calls_per_minute: Option<u64>,
    #[serde(default)]
    pub per_caller_per_minute: Option<u64>,
}

/// A pinned tool: the hash a person reviewed, the findings they acknowledged, and its curation
/// (a field left out is none).
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    pub hash: String,
    /// The `findings_digest` read, when its definition has findings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledge: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// `write` or `delete`: stricter than it was pinned with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_arg: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraints: Option<Map<String, Value>>,
}

/// A pinned prompt or resource.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ItemSpec {
    pub hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingSpec {
    #[serde(default = "thirty")]
    pub retention_days: u64,
}

fn thirty() -> u64 {
    30
}

/// Where a value is read from, as the file names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    Env(String),
    Stdin,
}

impl Source {
    fn parse(what: &str, text: &str) -> anyhow::Result<Source> {
        match text.split_once(':') {
            Some(("env", name)) if !name.is_empty() => Ok(Source::Env(name.to_string())),
            _ if text == "stdin" => Ok(Source::Stdin),
            _ => bail!("{what} is \"env:NAME\" or \"stdin\": where the value is read, never the value"),
        }
    }

    fn said(&self) -> String {
        match self {
            Source::Env(n) => format!("${}", line(n)),
            Source::Stdin => "stdin".into(),
        }
    }
}

/// The file, read: JSON, or TOML when its name ends `.toml`. A value written where only where it
/// comes from may go is refused without being repeated.
pub fn read(path: &std::path::Path) -> anyhow::Result<Gateway> {
    let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let raw: Value = if path.extension().is_some_and(|e| e == "toml") {
        let t: toml::Value = toml::from_str(&text).with_context(|| format!("{} isn't TOML", path.display()))?;
        serde_json::to_value(t)?
    } else {
        serde_json::from_str(&text).with_context(|| format!("{} isn't JSON", path.display()))?
    };
    for (i, u) in raw["upstreams"].as_array().into_iter().flatten().enumerate() {
        let inline = u["credential"].is_string() || u["credential"].get("value").is_some() || u.get("client_secret").is_some() || u["oauth"].get("client_secret").is_some();
        if inline {
            bail!("upstream {} of {} holds a secret's value: a credential or a client secret never goes in the file. Name where apply reads it instead (credential_from / client_secret_from: \"env:NAME\" or \"stdin\"); nothing was sent, and treat the value as seen", i + 1, path.display());
        }
    }
    let file: Gateway = serde_json::from_value(raw).with_context(|| format!("{} isn't a gateway file", path.display()))?;
    let mut names = BTreeSet::new();
    let mut stdin = 0;
    for u in &file.upstreams {
        if !names.insert(u.name.as_str()) {
            bail!("{} names upstream {} twice", path.display(), line(&u.name));
        }
        for (what, from) in [("credential_from", &u.credential_from), ("client_secret_from", &u.client_secret_from)] {
            if let Some(f) = from
                && Source::parse(what, f)? == Source::Stdin
            {
                stdin += 1;
            }
        }
        if u.credential_from.is_some() && u.credential.as_ref().is_some_and(|c| c.reference.is_some()) {
            bail!("{}: credential.ref is where the credential is read at each call, so it takes no credential_from", line(&u.name));
        }
        if let Some(s) = &u.stdio
            && s.image.is_some() == s.package.is_some()
        {
            bail!("{}: stdio runs an image (pinned by digest) or a package, one of them", line(&u.name));
        }
        if [u.stdio.is_some(), u.service.is_some(), u.url.is_some()].into_iter().filter(|x| *x).count() > 1 {
            bail!("{}: an upstream is one of url, service or stdio", line(&u.name));
        }
    }
    if stdin > 1 {
        bail!("only one value can come from stdin in one apply");
    }
    Ok(file)
}

/// One change `apply` makes: what it says, and the route.
#[derive(Debug)]
struct Step {
    said: String,
    run: Run,
}

#[derive(Debug)]
enum Run {
    /// Register it: the body, and where its credential and client secret are read from.
    Register { body: Value, credential: Option<Source>, client_secret: Option<Source> },
    Call { method: Method, path: String, body: Option<Value> },
    /// Set its hook: the secret roll answers is printed once.
    Hook { path: String, url: String },
}

/// What `plan` found for one upstream.
#[derive(Debug, Default)]
struct Planned {
    name: String,
    /// Its id, when it's registered.
    id: Option<String>,
    steps: Vec<Step>,
    /// What apply won't do: nothing is applied while there's one.
    refused: Vec<String>,
    /// What's worth knowing and changes nothing: drift it can't fix, what isn't in the file.
    notes: Vec<String>,
    /// It's to be registered first: the rest is planned once it is.
    new: bool,
    removes: bool,
}

fn at(id: &str) -> String {
    format!("/v1/mcp/upstreams/{}", urlencoding::encode(id))
}

/// `scheme://host[:port]` of a URL as roll answers an origin (no default port).
fn origin_of(url: &str) -> Option<String> {
    let u = reqwest::Url::parse(url.trim()).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{}://{host}:{p}", u.scheme()),
        None => format!("{}://{host}", u.scheme()),
    })
}

fn same_origin(a: &str, b: &str) -> bool {
    matches!((origin_of(a), origin_of(b)), (Some(x), Some(y)) if x == y)
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_string)
}

/// The register body for a new upstream, from the file.
fn register(spec: &UpstreamSpec, p: &mut Planned) -> Option<Step> {
    let mut body = json!({ "name": spec.name });
    if let Some(pr) = &spec.project {
        body["project"] = json!(pr);
    }
    if let Some(a) = &spec.auth {
        body["auth"] = json!(a);
    }
    match (&spec.stdio, &spec.service, &spec.url) {
        (Some(s), _, _) => body["stdio"] = serde_json::to_value(s).unwrap_or_default(),
        (None, Some(svc), _) => {
            body["service"] = json!(svc.id);
            if let Some(path) = &svc.path {
                body["path"] = json!(path);
            }
        }
        (None, None, Some(u)) => body["url"] = json!(u),
        (None, None, None) => {
            p.refused.push(format!("{} isn't registered, and the file has no url to register it at (an export has only the origin: roll never answers a URL)", line(&spec.name)));
            return None;
        }
    }
    if let Some(l) = &spec.limits {
        body["limits"] = serde_json::to_value(l).unwrap_or_default();
    }
    if let Some(c) = &spec.credential {
        let mut cred = Map::new();
        if let Some(h) = &c.header {
            cred.insert("header".into(), json!(h));
        }
        if let Some(sc) = &c.scheme {
            cred.insert("scheme".into(), json!(sc));
        }
        if let Some(r) = &c.reference {
            cred.insert("value".into(), json!(r));
        }
        body["credential"] = Value::Object(cred);
    }
    if let Some(o) = &spec.oauth {
        body["oauth"] = serde_json::to_value(o).unwrap_or_default();
    }
    let credential = spec.credential_from.as_deref().map(|f| Source::parse("credential_from", f)).transpose().ok().flatten();
    let client_secret = spec.client_secret_from.as_deref().map(|f| Source::parse("client_secret_from", f)).transpose().ok().flatten();
    if spec.credential.as_ref().is_some_and(|c| c.reference.is_none()) && credential.is_none() && spec.stdio.is_none() {
        p.refused.push(format!("{}: credential says where it goes, and nothing says where apply reads its value (credential_from: \"env:NAME\" or \"stdin\")", line(&spec.name)));
        return None;
    }
    let mut said = format!("register {}", line(&spec.name));
    match (&spec.stdio, &spec.url) {
        (Some(s), _) => said.push_str(&format!(" (stdio: {})", line(s.image.as_deref().or(s.package.as_deref()).unwrap_or_default()))),
        (None, _) if spec.service.is_some() => said.push_str(&format!(" on roll apps service {}", line(spec.service.as_ref().map_or("", |s| s.id.as_str())))),
        (None, Some(u)) => said.push_str(&format!(" at {}", origin_of(u).map_or_else(|| "?".into(), |o| line(&o)))),
        _ => {}
    }
    if let Some(pr) = &spec.project {
        said.push_str(&format!(" in {}", line(pr)));
    }
    if let Some(f) = &credential {
        said.push_str(&format!(", its credential from {}", f.said()));
    }
    Some(Step { said, run: Run::Register { body, credential, client_secret } })
}

/// The pins the file wants for one kind, against what roll has pinned and what it lists now.
struct Kind {
    /// `tools`, `prompts` or `resources`.
    field: &'static str,
    unpinned: &'static str,
    /// The file's (`None`: not managed).
    wanted: Option<BTreeMap<String, (String, Option<String>)>>,
}

/// A pinned or listed item's hash now: `Ok(hash)`, or why it has none.
fn hash_now(view: &Value, k: &Kind, name: &str) -> Result<String, String> {
    if view["reachable"] == false {
        return Err(format!("it can't be read now ({})", line(view["error"].as_str().unwrap_or("unreachable"))));
    }
    if let Some(t) = view[k.field].as_array().into_iter().flatten().find(|t| t["name"] == name) {
        return match (t["state"].as_str(), t["held"].as_str()) {
            (Some("offered"), _) => text(&t["hash"]).ok_or_else(|| "no hash".into()),
            (_, Some("changed")) => text(&t["now_hash"]).ok_or_else(|| "no hash".into()),
            (_, Some("gone")) => Err("it no longer lists it".into()),
            _ => Err("it can't be read now".into()),
        };
    }
    match view[k.unpinned].as_array().into_iter().flatten().find(|t| t["name"] == name) {
        Some(t) if t["reason"] == "new" => text(&t["now_hash"]).ok_or_else(|| "no hash".into()),
        Some(t) => Err(format!("it can't be pinned: {}", line(t["reason"].as_str().unwrap_or_default()))),
        None => Err("it doesn't list it".into()),
    }
}

fn singular(field: &str) -> &str {
    field.trim_end_matches('s')
}

/// The review (if one is needed) that pins what the file says, and drift that's worth saying.
fn review(name: &str, id: &str, view: &Value, kinds: &[Kind], p: &mut Planned) {
    let pinned = |k: &Kind| -> BTreeMap<String, Value> { view[k.field].as_array().into_iter().flatten().filter_map(|t| Some((text(&t["name"])?, t.clone()))).collect() };
    let mut body = json!({});
    let mut needed = false;
    let mut changes = Vec::new();
    let mut acknowledge = Map::new();
    for k in kinds {
        let now = pinned(k);
        let Some(wanted) = &k.wanted else {
            // Not in the file: a review keeps what's offered as it is, and can't keep what's held.
            body[k.field] = now.iter().filter(|(_, t)| t["state"] == "offered").map(|(n, t)| (n.clone(), t["hash"].clone())).collect::<Map<_, _>>().into();
            continue;
        };
        for (n, t) in &now {
            let file_hash = wanted.get(n).map(|(h, _)| h.as_str());
            if t["held"] == "changed" && file_hash == t["hash"].as_str() {
                p.refused.push(format!("{}'s {} {} changed at the upstream since it was reviewed (pinned {}, it lists {} now): read it (`roll mcp upstream show {}`), and put the new hash in the file once a person has", line(name), singular(k.field), line(n), line(t["hash"].as_str().unwrap_or_default()), line(t["now_hash"].as_str().unwrap_or_default()), line(name)));
            }
            if t["held"] == "gone" && file_hash.is_some() {
                p.refused.push(format!("{}'s {} {} is pinned and the upstream no longer lists it: take it out of the file", line(name), singular(k.field), line(n)));
            }
            if file_hash.is_none() {
                needed = true;
                changes.push(format!("-{} {}", singular(k.field), line(n)));
            }
        }
        let mut pins = Map::new();
        for (n, (hash, ack)) in wanted {
            pins.insert(n.clone(), json!(hash));
            let had = now.get(n);
            let same_pin = had.is_some_and(|t| t["hash"] == hash.as_str());
            if same_pin && had.is_some_and(|t| t["state"] == "offered" || t["held"] == "unreachable") {
                continue;
            }
            if same_pin && had.is_some_and(|t| t["held"] == "changed" || t["held"] == "gone") {
                continue; // refused above
            }
            needed = true;
            changes.push(format!("+{} {} {}", singular(k.field), line(n), line(hash)));
            match hash_now(view, k, n) {
                Ok(h) if h == *hash => {}
                Ok(h) => p.refused.push(format!("{}'s {} {}: the file pins {}, and it lists {} now. The upstream changed since that hash was reviewed (or the file is wrong): read it (`roll mcp upstream show {}`), and put the hash a person reviewed in the file", line(name), singular(k.field), line(n), line(hash), line(&h), line(name))),
                Err(why) => p.refused.push(format!("{}'s {} {} can't be pinned: {why}", line(name), singular(k.field), line(n))),
            }
            if k.field != "tools" {
                continue;
            }
            // Findings of what pinning it now would pin.
            let row = view["tools"].as_array().into_iter().flatten().chain(view["unpinned"].as_array().into_iter().flatten()).find(|t| t["name"] == n.as_str());
            let findings = row.and_then(|t| t["findings"].as_array()).map_or(&[][..], Vec::as_slice);
            if findings.is_empty() {
                continue;
            }
            if findings.iter().any(|f| f["kind"] == "hidden_characters") {
                p.refused.push(format!("{}'s tool {}: its definition holds characters nobody reviewing it can see, so it's never pinned (its vendor fixes the definition)", line(name), line(n)));
                continue;
            }
            let digest = row.and_then(|t| t["findings_digest"].as_str()).unwrap_or_default();
            match ack {
                Some(a) if a == digest => {
                    acknowledge.insert(n.clone(), json!(a));
                }
                _ => p.refused.push(format!("{}'s tool {} has findings the file doesn't acknowledge: read them (`roll mcp upstream show {}`), then put \"acknowledge\": \"{}\" on it", line(name), line(n), line(name), line(digest))),
            }
        }
        body[k.field] = Value::Object(pins);
        // A tool it lists that the file doesn't name: not pinned (and so not offered).
        for t in view[k.unpinned].as_array().into_iter().flatten().filter(|t| t["reason"] == "new") {
            if let Some(n) = t["name"].as_str().filter(|n| !wanted.contains_key(*n)) {
                p.notes.push(format!("{} lists {} {} (new), which the file doesn't pin", line(name), singular(k.field), line(n)));
            }
        }
    }
    if !needed {
        return;
    }
    // A review replaces every pin, so a kind the file leaves out keeps only what's offered.
    for k in kinds.iter().filter(|k| k.wanted.is_none()) {
        for t in view[k.field].as_array().into_iter().flatten().filter(|t| t["state"] != "offered") {
            p.refused.push(format!("{}'s {} {} is held ({}), and pinning what the file says would drop it: name {}'s {} in the file", line(name), singular(k.field), line(t["name"].as_str().unwrap_or_default()), line(t["held"].as_str().unwrap_or_default()), line(name), k.field));
        }
    }
    if !acknowledge.is_empty() {
        body["acknowledge"] = Value::Object(acknowledge);
    }
    p.steps.push(Step { said: format!("pin {}: {}", line(name), changes.join(", ")), run: Run::Call { method: Method::POST, path: format!("{}/review", at(id)), body: Some(body) } });
}

/// A curation's body: the fields that differ, `null` to clear one.
fn curation_diff(now: &Value, want: &[(&str, Value)]) -> Map<String, Value> {
    let mut body = Map::new();
    for (k, v) in want {
        let had = match (*k, &now[*k]) {
            ("hidden", Value::Null) => json!(false),
            ("constraints", Value::Object(o)) if o.is_empty() => Value::Null,
            (_, v) => v.clone(),
        };
        let v = match (*k, v) {
            ("constraints", Value::Object(o)) if o.is_empty() => Value::Null,
            _ => v.clone(),
        };
        if had != v {
            body.insert((*k).to_string(), v);
        }
    }
    body
}

fn tool_curation(t: &ToolSpec) -> Vec<(&'static str, Value)> {
    vec![
        ("alias", json!(t.alias)),
        ("description", json!(t.description)),
        ("hidden", json!(t.hidden)),
        ("action", json!(t.action)),
        ("resource_arg", json!(t.resource_arg)),
        ("constraints", t.constraints.clone().map_or(Value::Null, Value::Object)),
    ]
}

fn item_curation(i: &ItemSpec) -> Vec<(&'static str, Value)> {
    vec![("alias", json!(i.alias)), ("hidden", json!(i.hidden))]
}

fn curations(name: &str, id: &str, view: &Value, spec: &UpstreamSpec, p: &mut Planned) {
    let now = |field: &str, n: &str| view[field].as_array().into_iter().flatten().find(|t| t["name"] == n).map(|t| t["curation"].clone()).unwrap_or_else(|| json!({}));
    let mut each = |field: &str, n: &str, want: Vec<(&'static str, Value)>| {
        let body = curation_diff(&now(field, n), &want);
        if body.is_empty() {
            return;
        }
        let what: Vec<String> = body.iter().map(|(k, v)| if v.is_null() { format!("{k} none") } else { format!("{k} {}", line(&v.to_string())) }).collect();
        let path = format!("{}/{field}/{}/curation", at(id), urlencoding::encode(n));
        p.steps.push(Step { said: format!("curate {}'s {} {}: {}", line(name), singular(field), line(n), what.join(", ")), run: Run::Call { method: Method::PUT, path, body: Some(Value::Object(body)) } });
    };
    for (n, t) in spec.tools.iter().flatten() {
        each("tools", n, tool_curation(t));
    }
    for (field, items) in [("prompts", &spec.prompts), ("resources", &spec.resources)] {
        for (n, i) in items.iter().flatten() {
            each(field, n, item_curation(i));
        }
    }
}

/// What to change on an upstream roll has: `view` is it as `GET /v1/mcp/upstreams/{id}` answers.
fn plan_existing(spec: &UpstreamSpec, view: &Value, p: &mut Planned) {
    let (name, id) = (spec.name.as_str(), view["id"].as_str().unwrap_or_default().to_string());
    p.id = Some(id.clone());
    let origin = view["origin"].as_str().unwrap_or_default();
    // What roll fixes at registration: a different one is a new upstream, never changed in place.
    let fixed = |what: &str, why: &str| format!("{}: its {what} isn't what the file says, and roll {why}: mark it \"removed\": true (and apply --yes), then add it again as a new entry under another name", line(name));
    if let Some(u) = spec.url.as_deref().or(spec.origin.as_deref())
        && spec.stdio.is_none()
        && spec.service.is_none()
        && !same_origin(u, origin)
    {
        p.refused.push(fixed("URL", "changes no upstream's URL in place"));
    }
    if let Some(svc) = &spec.service {
        let now = &view["service"];
        if now["id"].as_str() != Some(svc.id.as_str()) || now["path"].as_str() != Some(svc.path.as_deref().unwrap_or("/mcp")) {
            p.refused.push(fixed("service", "changes no upstream's service in place"));
        }
    }
    if spec.auth.as_deref().unwrap_or("shared") != view["auth"].as_str().unwrap_or("shared") {
        p.refused.push(fixed("auth", "changes no upstream's auth in place"));
    }
    match (spec.project.as_deref(), view["project"].as_str()) {
        (want, Some(now)) if want != Some(now) => p.refused.push(fixed("project", "moves no upstream between projects")),
        // roll answers none while its project is deleted (and restorable).
        (Some(want), None) => p.notes.push(format!("{}: roll answers no project for it, and the file says {} (a deleted project's upstream has none until it's restored)", line(name), line(want))),
        _ => {}
    }
    if let Some(c) = &spec.credential {
        let now = &view["credential"];
        let header = c.header.clone().unwrap_or_else(|| "Authorization".into());
        let differs = now.is_null() || now["header"].as_str() != Some(header.as_str()) || (c.scheme.is_some() && now["scheme"].as_str().unwrap_or_default() != c.scheme.as_deref().unwrap_or_default()) || now["ref"].as_str() != c.reference.as_deref();
        if differs {
            p.refused.push(fixed("credential", "sets a credential only when it registers an upstream"));
        }
    }
    if let Some(l) = &spec.limits {
        let now: LimitsSpec = serde_json::from_value(view["limits"].clone()).unwrap_or_default();
        if *l != now {
            let said = |n: Option<u64>| n.map_or_else(|| "none".into(), |n| n.to_string());
            p.steps.push(Step {
                said: format!("limit {}: {} a minute in all, {} from each caller", line(name), said(l.calls_per_minute), said(l.per_caller_per_minute)),
                run: Run::Call { method: Method::PATCH, path: at(&id), body: Some(json!({ "limits": l })) },
            });
        }
    }
    if let Some(s) = &spec.stdio {
        let now = &view["stdio"];
        if now.is_null() {
            p.refused.push(fixed("stdio", "runs a stdio server only for one registered as one"));
        } else {
            let had = StdioSpec { image: text(&now["image"]), package: text(&now["package"]), args: serde_json::from_value(now["args"].clone()).unwrap_or_default(), env: text(&now["env"]), hosts: serde_json::from_value(now["hosts"].clone()).unwrap_or_default() };
            if had.env != s.env {
                p.refused.push(fixed("stdio.env", "sets the variable its credential goes in when it registers it"));
            } else if had != *s {
                p.steps.push(Step { said: format!("deploy {} again: {}", line(name), line(s.image.as_deref().or(s.package.as_deref()).unwrap_or_default())), run: Run::Call { method: Method::PATCH, path: at(&id), body: Some(json!({ "stdio": s })) } });
            }
        }
    }
    let kinds = [
        Kind { field: "tools", unpinned: "unpinned", wanted: spec.tools.as_ref().map(|t| t.iter().map(|(n, s)| (n.clone(), (s.hash.clone(), s.acknowledge.clone()))).collect()) },
        Kind { field: "prompts", unpinned: "unpinned_prompts", wanted: spec.prompts.as_ref().map(|t| t.iter().map(|(n, s)| (n.clone(), (s.hash.clone(), None))).collect()) },
        Kind { field: "resources", unpinned: "unpinned_resources", wanted: spec.resources.as_ref().map(|t| t.iter().map(|(n, s)| (n.clone(), (s.hash.clone(), None))).collect()) },
    ];
    review(name, &id, view, &kinds, p);
    // Drift in a kind the file leaves out is still worth seeing.
    for k in kinds.iter().filter(|k| k.wanted.is_none()) {
        for t in view[k.field].as_array().into_iter().flatten().filter(|t| t["held"] == "changed") {
            p.notes.push(format!("{}'s {} {} changed at the upstream since it was reviewed, and is held (the file doesn't pin its {})", line(name), singular(k.field), line(t["name"].as_str().unwrap_or_default()), k.field));
        }
    }
    if view["reachable"] == false {
        p.notes.push(format!("{} can't be read now ({}): what it lists wasn't compared", line(name), line(view["error"].as_str().unwrap_or_default())));
    }
    curations(name, &id, view, spec, p);
    match (&spec.hook, view["hook"]["origin"].as_str()) {
        (Some(Some(h)), now) if !now.is_some_and(|o| same_origin(&h.url, o)) => {
            p.steps.push(Step { said: format!("hook {}: every call checked at {} (a new signing secret, printed once)", line(name), origin_of(&h.url).map_or_else(|| line(&h.url), |o| line(&o))), run: Run::Hook { path: format!("{}/hook", at(&id)), url: h.url.clone() } });
        }
        (Some(None), Some(o)) => p.steps.push(Step { said: format!("take {}'s hook at {} off", line(name), line(o)), run: Run::Call { method: Method::DELETE, path: format!("{}/hook", at(&id)), body: None } }),
        _ => {}
    }
    match (&spec.recording, view["recording"]["retention_days"].as_u64()) {
        (Some(Some(r)), now) if now != Some(r.retention_days) => {
            p.steps.push(Step { said: format!("record {}'s calls, kept {} days", line(name), r.retention_days), run: Run::Call { method: Method::PUT, path: format!("{}/recording", at(&id)), body: Some(json!({ "retention_days": r.retention_days })) } });
        }
        (Some(None), Some(_)) => p.steps.push(Step { said: format!("stop recording {}'s calls (what was kept stays until it expires)", line(name)), run: Run::Call { method: Method::DELETE, path: format!("{}/recording", at(&id)), body: None } }),
        _ => {}
    }
    if let Some(mask) = &spec.mask {
        let wanted: BTreeSet<&str> = mask.iter().map(String::as_str).collect();
        let now: BTreeSet<&str> = view["mask"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if wanted != now {
            let said = if wanted.is_empty() { format!("mask nothing in {}'s answers", line(name)) } else { format!("mask {} in {}'s answers", line(&mask.join(", ")), line(name)) };
            p.steps.push(Step { said, run: Run::Call { method: Method::PATCH, path: at(&id), body: Some(json!({ "mask": wanted })) } });
        }
    }
}

/// What roll has: every upstream the caller reaches, by name.
async fn registered(api: &Api) -> anyhow::Result<BTreeMap<String, Value>> {
    let list = api.get("/v1/mcp/upstreams").await?;
    Ok(list.as_array().into_iter().flatten().filter_map(|u| Some((text(&u["name"])?, u.clone()))).collect())
}

async fn plan_one(api: &Api, spec: &UpstreamSpec, found: Option<&Value>) -> anyhow::Result<Planned> {
    let mut p = Planned { name: spec.name.clone(), ..Default::default() };
    match (found, spec.removed) {
        (Some(u), true) => {
            let id = u["id"].as_str().unwrap_or_default().to_string();
            p.removes = true;
            p.steps.push(Step { said: format!("remove {} ({}), its pins and every person's connection to it", line(&spec.name), line(&id)), run: Run::Call { method: Method::DELETE, path: at(&id), body: None } });
            p.id = Some(id);
        }
        (None, true) => {}
        (None, false) => {
            p.new = true;
            if let Some(step) = register(spec, &mut p) {
                p.steps.push(step);
            }
        }
        (Some(u), false) => {
            let view = api.get(&at(u["id"].as_str().unwrap_or_default())).await?;
            plan_existing(spec, &view, &mut p);
        }
    }
    Ok(p)
}

async fn plan_all(api: &Api, file: &Gateway) -> anyhow::Result<(Vec<Planned>, Vec<String>)> {
    let have = registered(api).await?;
    let mut out = Vec::new();
    for spec in &file.upstreams {
        out.push(plan_one(api, spec, have.get(&spec.name)).await?);
    }
    let named: BTreeSet<&str> = file.upstreams.iter().map(|u| u.name.as_str()).collect();
    let others = have.keys().filter(|n| !named.contains(n.as_str())).map(|n| line(n)).collect();
    Ok((out, others))
}

fn print_plan(plans: &[Planned], others: &[String]) {
    let mut any = false;
    for p in plans {
        for s in &p.steps {
            println!("  {}", s.said);
            any = true;
        }
        if p.new && p.refused.is_empty() {
            println!("  (then {}'s pins, curation, hook, recording and mask, as the file says: checked once it's registered)", line(&p.name));
        }
        for n in &p.notes {
            println!("  note: {n}");
        }
        for r in &p.refused {
            println!("  refused: {r}");
        }
    }
    if !others.is_empty() {
        println!("  not in the file, left as they are: {}", others.join(", "));
    }
    if !any && plans.iter().all(|p| p.refused.is_empty()) {
        println!("no changes: roll's gateway is as the file says");
    }
}

fn plan_json(plans: &[Planned], others: &[String]) -> Value {
    let ups: Vec<Value> = plans.iter().map(|p| json!({ "name": p.name, "id": p.id, "new": p.new, "changes": p.steps.iter().map(|s| &s.said).collect::<Vec<_>>(), "refused": p.refused, "notes": p.notes })).collect();
    let changes = plans.iter().map(|p| p.steps.len()).sum::<usize>();
    json!({ "upstreams": ups, "not_in_file": others, "changes": changes, "refused": plans.iter().map(|p| p.refused.len()).sum::<usize>() })
}

/// `roll mcp plan FILE`.
pub async fn plan(api: &Api, json_out: bool, path: &std::path::Path) -> anyhow::Result<()> {
    let file = read(path)?;
    let (plans, others) = plan_all(api, &file).await?;
    if json_out {
        println!("{}", json_text(&plan_json(&plans, &others)));
    } else {
        print_plan(&plans, &others);
    }
    Ok(())
}

/// A value from where the file said: an environment variable, or stdin (one line).
fn value_from(from: &Source, what: &str) -> anyhow::Result<String> {
    let v = match from {
        Source::Env(n) => std::env::var(n).map_err(|_| anyhow!("{what} is read from ${} (the file's), which isn't set: nothing more was applied", line(n)))?,
        Source::Stdin => {
            use std::io::Read;
            let mut v = String::new();
            std::io::stdin().lock().take(64 << 10).read_to_string(&mut v)?;
            v
        }
    };
    let v = v.trim().to_string();
    if v.is_empty() {
        bail!("{what} from {} is empty: nothing more was applied", from.said());
    }
    Ok(v)
}

async fn run(api: &Api, json_out: bool, step: &Step) -> anyhow::Result<Value> {
    match &step.run {
        Run::Register { body, credential, client_secret } => {
            let mut body = body.clone();
            if let Some(f) = credential {
                let v = value_from(f, "the credential")?;
                if !body["credential"].is_object() {
                    body["credential"] = json!({});
                }
                body["credential"]["value"] = json!(v);
            }
            if let Some(f) = client_secret {
                let v = value_from(f, "the client secret")?;
                if !body["oauth"].is_object() {
                    body["oauth"] = json!({});
                }
                body["oauth"]["client_secret"] = json!(v);
            }
            api.post("/v1/mcp/upstreams", body).await
        }
        Run::Call { method, path, body } => api.call(method.clone(), path, body.clone()).await,
        Run::Hook { path, url } => {
            let set = api.call(Method::PUT, path, Some(json!({ "url": url }))).await?;
            // roll's secret, shown this once (as `roll mcp upstream hook` shows it): never in the file.
            let secret = line(set["secret"].as_str().unwrap_or_default());
            if json_out {
                eprintln!("hook signing secret for {} (shown once): {secret}", line(set["name"].as_str().unwrap_or_default()));
            } else {
                println!("    signing secret (shown once; verify each request's webhook-signature with it): {secret}");
            }
            Ok(set)
        }
    }
}

fn made_so_far(n: usize) -> String {
    format!("{n} change{} made before it", if n == 1 { " was" } else { "s were" })
}

/// One step, said as it's made; a refusal stops the apply there.
async fn step(api: &Api, json_out: bool, s: &Step, done: &mut Vec<String>, say: &dyn Fn(String)) -> anyhow::Result<Value> {
    say(format!("  {}", s.said));
    let out = run(api, json_out, s).await.map_err(|e| anyhow!("stopped at \"{}\": {e}. {}", s.said, made_so_far(done.len())))?;
    done.push(s.said.clone());
    Ok(out)
}

/// `roll mcp apply FILE [--yes]`.
pub async fn apply(api: &Api, json_out: bool, path: &std::path::Path, yes: bool) -> anyhow::Result<()> {
    let file = read(path)?;
    let (plans, others) = plan_all(api, &file).await?;
    let say = |l: String| if json_out { eprintln!("{l}") } else { println!("{l}") };
    if plans.iter().any(|p| !p.refused.is_empty()) {
        if json_out {
            println!("{}", json_text(&plan_json(&plans, &others)));
        } else {
            print_plan(&plans, &others);
        }
        bail!("nothing was applied: the plan has refusals (above)");
    }
    if let Some(p) = plans.iter().find(|p| p.removes)
        && !yes
    {
        bail!("the file removes {}, which takes --yes: nothing was applied", line(&p.name));
    }
    let mut done: Vec<String> = Vec::new();
    for (spec, p) in file.upstreams.iter().zip(&plans) {
        let rest;
        let mut steps = p.steps.iter();
        if p.new {
            let Some(reg) = steps.next() else { continue };
            let made = step(api, json_out, reg, &mut done, &say).await?;
            // Registered: the rest of it is planned from what roll has now.
            rest = plan_one(api, spec, Some(&made)).await?;
            if let Some(r) = rest.refused.first() {
                bail!("registered {}, then stopped: {r}. {}", line(&spec.name), made_so_far(done.len()));
            }
            rest.notes.iter().for_each(|n| say(format!("  note: {n}")));
            steps = rest.steps.iter();
        }
        for s in steps {
            step(api, json_out, s, &mut done, &say).await?;
        }
    }
    if json_out {
        println!("{}", json_text(&json!({ "applied": done })));
    } else if done.is_empty() {
        println!("no changes: roll's gateway is as the file says");
    } else {
        println!("applied {} change{}", done.len(), if done.len() == 1 { "" } else { "s" });
    }
    Ok(())
}

/// One upstream as the file has it: what roll answers, with no secret (no credential's value, no
/// URL's path, no hook's path or secret) and no recorded content.
fn exported(view: &Value) -> UpstreamSpec {
    let name = view["name"].as_str().unwrap_or_default().to_string();
    let credential = view["credential"].as_object().map(|c| CredentialSpec { header: c.get("header").and_then(text), scheme: Some(c.get("scheme").and_then(text).unwrap_or_default()), reference: c.get("ref").and_then(text) });
    // Read when it's registered somewhere new; a name, never a value.
    let credential_from = credential.as_ref().filter(|c| c.reference.is_none()).map(|_| format!("env:ROLL_MCP_{}_CREDENTIAL", name.to_ascii_uppercase().replace('-', "_")));
    let stdio = view["stdio"].as_object().map(|s| StdioSpec {
        image: s.get("image").and_then(text),
        package: s.get("package").and_then(text),
        args: s.get("args").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default(),
        env: s.get("env").and_then(text),
        hosts: s.get("hosts").and_then(|a| serde_json::from_value(a.clone()).ok()).unwrap_or_default(),
    });
    let service = view["service"].as_object().and_then(|s| Some(ServiceSpec { id: s.get("id").and_then(text)?, path: s.get("path").and_then(text).filter(|p| p != "/mcp") }));
    let curation = |t: &Value| t["curation"].clone();
    let tools = view["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let c = curation(t);
            // An acknowledgement is of the findings in what was pinned: only an offered pin's are.
            let acknowledge = t["findings_digest"].as_str().filter(|_| t["state"] == "offered" && t["findings"].as_array().is_some_and(|f| !f.is_empty())).map(str::to_string);
            let constraints = c["constraints"].as_object().filter(|o| !o.is_empty()).cloned();
            Some((text(&t["name"])?, ToolSpec { hash: text(&t["hash"])?, acknowledge, alias: text(&c["alias"]), description: text(&c["description"]), hidden: c["hidden"] == true, action: text(&c["action"]), resource_arg: text(&c["resource_arg"]), constraints }))
        })
        .collect();
    let items = |field: &str| view[field].as_array().into_iter().flatten().filter_map(|t| Some((text(&t["name"])?, ItemSpec { hash: text(&t["hash"])?, alias: text(&t["curation"]["alias"]), hidden: t["curation"]["hidden"] == true }))).collect();
    UpstreamSpec {
        name,
        url: None,
        origin: if stdio.is_some() || service.is_some() { None } else { text(&view["origin"]) },
        auth: text(&view["auth"]),
        project: text(&view["project"]),
        credential,
        credential_from,
        oauth: None,
        client_secret_from: None,
        stdio,
        service,
        limits: serde_json::from_value(view["limits"].clone()).ok(),
        tools: Some(tools),
        prompts: Some(items("prompts")),
        resources: Some(items("resources")),
        hook: Some(view["hook"]["origin"].as_str().map(|o| HookSpec { url: o.to_string() })),
        recording: Some(view["recording"]["retention_days"].as_u64().map(|d| RecordingSpec { retention_days: d })),
        mask: Some(view["mask"].as_array().into_iter().flatten().filter_map(text).collect()),
        removed: false,
    }
}

/// `roll mcp export [--upstream ID]…`: the file, on stdout.
pub async fn export(api: &Api, upstreams: &[String]) -> anyhow::Result<()> {
    let have = registered(api).await?;
    let mut file = Gateway::default();
    for u in have.values() {
        if !upstreams.is_empty() && !upstreams.iter().any(|w| u["id"] == w.as_str() || u["name"] == w.as_str()) {
            continue;
        }
        let view = api.get(&at(u["id"].as_str().unwrap_or_default())).await?;
        file.upstreams.push(exported(&view));
    }
    if let Some(w) = upstreams.iter().find(|w| !have.values().any(|u| u["id"] == w.as_str() || u["name"] == w.as_str())) {
        bail!("no upstream {} here (`roll mcp upstream list` shows the ones you reach)", line(w));
    }
    println!("{}", json_text(&serde_json::to_value(&file)?));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> anyhow::Result<Gateway> {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("gateway.json");
        std::fs::write(&p, text).unwrap();
        read(&p)
    }

    /// A value is never taken from the file, and the refusal doesn't repeat it.
    #[test]
    fn a_secret_in_the_file_is_refused() {
        for body in [r#"{"upstreams": [{"name": "a", "credential": {"value": "sk-live-123"}}]}"#, r#"{"upstreams": [{"name": "a", "credential": "sk-live-123"}]}"#, r#"{"upstreams": [{"name": "a", "oauth": {"client_secret": "sk-live-123"}}]}"#] {
            let e = file(body).unwrap_err().to_string();
            assert!(e.contains("never goes in the file") && !e.contains("sk-live-123"), "{e}");
        }
        assert!(file(r#"{"upstreams": [{"name": "a", "credential_from": "sk-live-123"}]}"#).unwrap_err().to_string().contains("env:NAME"));
        let ok = file(r#"{"upstreams": [{"name": "a", "url": "https://x/mcp", "credential": {"header": "X-Key"}, "credential_from": "env:A_KEY", "hook": null}]}"#).unwrap();
        assert!(matches!(ok.upstreams[0].hook, Some(None)) && ok.upstreams[0].recording.is_none());
    }

    #[test]
    fn origins_compare_as_roll_answers_them() {
        assert!(same_origin("https://Mcp.Example.com:443/v1/mcp?key=1", "https://mcp.example.com"));
        assert!(!same_origin("https://mcp.example.com:8443/", "https://mcp.example.com"));
    }

    /// Unchanged constraints and a cleared field both read as no change; a new alias is one.
    #[test]
    fn a_curation_sends_only_what_differs() {
        let now = json!({ "alias": null, "description": null, "hidden": false, "action": null, "resource_arg": null, "constraints": { "small": { "amount": { "max": 500 } } } });
        let t = ToolSpec { hash: "h".into(), constraints: Some(json!({ "small": { "amount": { "max": 500 } } }).as_object().unwrap().clone()), ..Default::default() };
        assert!(curation_diff(&now, &tool_curation(&t)).is_empty());
        let t = ToolSpec { alias: Some("find".into()), ..t };
        assert_eq!(Value::Object(curation_diff(&now, &tool_curation(&t))), json!({ "alias": "find" }));
        let t = ToolSpec { constraints: None, ..t };
        assert_eq!(Value::Object(curation_diff(&now, &tool_curation(&t))), json!({ "alias": "find", "constraints": null }));
    }
}
