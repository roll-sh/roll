//! `roll mcp upstream …`: roll's MCP gateway from a terminal (docs/mcp.md, "Gateway"; the routes
//! are `crates/roll-mcp/src/gateway.rs`, and the dashboard's client for the same shapes is
//! `apps/dashboard/src/lib/mcp-gateway-api.ts`).
//!
//! What an upstream says (a tool's name and definition, why it couldn't be read, its authorization
//! server) is text from outside roll. Everything printed here goes through [`seen`] or [`line`],
//! and `--json` through [`json_text`], so none of it reaches the terminal as a control sequence
//! or reorders what a person reads.

use crate::{Api, ApiStatus, s};
use anyhow::{anyhow, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Subcommand)]
pub enum Upstream {
    /// The upstream MCP servers you reach: every one for the operator; for a person, the ones that
    /// take a sign-in (with their own connection to each) and their projects'.
    List {
        /// Only the ones at home in this workspace project (prj_…).
        #[arg(long)]
        project: Option<String>,
    },
    /// Register an upstream MCP server (Streamable HTTP). None of its tools is offered until it's
    /// reviewed (`roll mcp upstream review`).
    Add(Box<Add>),
    /// An upstream read again now: its limits, how its calls went lately, its pinned tools
    /// (offered or held), what it lists that isn't pinned, and each definition as text.
    Show {
        /// Its id (mcpu_…) or name.
        upstream: String,
    },
    /// Pin what an upstream's tools, prompts and resources are now, so agents are offered exactly
    /// those. Shows what would be pinned and asks first; `--yes` doesn't.
    Review {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// Pin exactly these tools (repeat it); any other stops being offered. `NAME=HASH` pins it
        /// only if it still hashes so (a hash `show` printed).
        #[arg(long = "tool", value_name = "NAME[=HASH]")]
        tools: Vec<String>,
        /// Pin these prompts too, the same way; with none named, none is offered.
        #[arg(long = "prompt", value_name = "NAME[=HASH]")]
        prompts: Vec<String>,
        /// Pin these resources and resource templates too, the same way.
        #[arg(long = "resource", value_name = "NAME[=HASH]")]
        resources: Vec<String>,
        /// Pin every tool, prompt and resource it lists now, except a tool whose definition has
        /// findings it wasn't pinned with (`--acknowledge` it, or pin it by name).
        #[arg(long, conflicts_with_all = ["tools", "prompts", "resources"])]
        all: bool,
        /// Pin this tool though its definition has findings (repeat it), once you've read them:
        /// `NAME=DIGEST` only if they're still the ones with that digest (`show` prints it). A
        /// finding of hidden characters can't be acknowledged.
        #[arg(long = "acknowledge", value_name = "NAME[=DIGEST]")]
        acknowledge: Vec<String>,
        #[arg(long)]
        yes: bool,
    },
    /// Curate one pinned tool without unpinning it: list it under another name, describe it in
    /// your own words, hide it, decide its calls as a stricter action than its annotations
    /// gave it, mark one of its arguments as its resource (a token's rule can then name the
    /// values it may be called for), or give it argument constraint sets (a rule `within` one
    /// reaches only calls that meet it). Rules and calls still name the tool as the upstream does.
    Curate(Curate),
    /// How many calls of an upstream's tools roll lets through a minute. Without a flag, the
    /// limits it has.
    Limits(Limits),
    /// The upstream's hook: an https endpoint of yours that roll asks before each call is sent
    /// and again about its answer, which allows, refuses or redacts it (docs/mcp.md, "Hooks").
    /// Setting it prints its signing secret, once. Without a flag, what it is.
    Hook {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// Where roll POSTs each call (https). Setting it again makes a new secret.
        #[arg(long, conflicts_with = "off")]
        url: Option<String>,
        /// Take it off: calls go unhooked from the next one.
        #[arg(long)]
        off: bool,
    },
    /// The kinds of sensitive data roll masks in the upstream's answers before its hook, its
    /// recording or a model reads them (docs/mcp.md, "Sensitive data in the gateway"): `card`,
    /// `iban`, `email`, `ssn`, `national_id`. Every kind is still found, counted and marked
    /// private, masked or not. Without a flag, what it masks.
    Mask {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// The kinds to mask, comma-separated (replacing what it masked).
        #[arg(long, value_delimiter = ',', conflicts_with = "off")]
        kinds: Vec<String>,
        /// Mask nothing.
        #[arg(long)]
        off: bool,
    },
    /// The upstream's recorded calls (docs/mcp.md, "Recording an upstream's calls"): who called
    /// what and how it went, newest first. `--show REC` prints one record with what it sent and
    /// what it answered (reading it takes `reveal`, and is audited). `--on` records its calls from
    /// the next one, `--off` stops (the operator's, or a project admin's signed in).
    Recordings {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// One record (rec_…), with its content.
        #[arg(long, value_name = "REC", conflicts_with_all = ["on", "off", "retention_days"])]
        show: Option<String>,
        /// Record its calls (kept 30 days unless `--retention-days`).
        #[arg(long, conflicts_with = "off")]
        on: bool,
        /// How long records are kept, 1 to 365 days (turns recording on).
        #[arg(long, value_name = "DAYS", conflicts_with = "off")]
        retention_days: Option<u32>,
        /// Record nothing more; what was kept stays until it expires.
        #[arg(long)]
        off: bool,
        /// At most this many records (1 to 200).
        #[arg(long, default_value_t = 50)]
        limit: u32,
    },
    /// Whether people signed in to roll through an enterprise SSO connection get their token at
    /// an `oauth` upstream through it, with no Connect (Enterprise-Managed Authorization; the
    /// operator's). Without a flag, what it is.
    Ema {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// The enterprise SSO connection (sso_…) whose sign-ins it takes. Its own toggle must be on.
        #[arg(long, value_name = "SSO_ID", conflicts_with = "off")]
        ema_connection: Option<String>,
        /// Take none: every token people got through it goes.
        #[arg(long)]
        off: bool,
    },
    /// Remove an upstream, its pinned tools and every person's connection to it. Asks first;
    /// `--yes` doesn't.
    Remove {
        /// Its id (mcpu_…) or name.
        upstream: String,
        #[arg(long)]
        yes: bool,
    },
    /// Who is connected to an upstream that takes a sign-in (the operator's).
    Connections {
        /// Its id (mcpu_…) or name.
        upstream: String,
    },
    /// Drop one person's connection to an upstream (the operator's).
    Drop {
        /// Its id (mcpu_…) or name.
        upstream: String,
        /// The person (usr_…).
        user: String,
    },
    /// Where you sign in to an upstream: in your browser, signed in to roll (a token can't start
    /// it).
    Connect {
        /// Its id (mcpu_…) or name.
        upstream: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Auth {
    /// One credential of the operator's, the same for every caller.
    Shared,
    /// Each signed-in person's own authorization at the upstream.
    Oauth,
}

#[derive(Args)]
pub struct Add {
    /// 1 to 32 lowercase letters, digits and `-`: its tools are listed as `<name>__<tool>`
    /// (with --from: the server's id unless you name it).
    name: Option<String>,
    /// Its MCP endpoint (https; with --from: the server's own unless you give one; none with
    /// --stdio or --service).
    url: Option<String>,
    /// An MCP server deployed as a roll apps service of --project (svc_…), reached privately
    /// through roll apps: it needs no public address. Its credential, if any, as a URL's.
    #[arg(long, value_name = "SVC", requires = "project", conflicts_with_all = ["url", "from", "stdio", "issuer", "client_id", "client_secret_stdin", "scopes", "ema_connection"])]
    service: Option<String>,
    /// With --service: the path its MCP endpoint is on (default: /mcp).
    #[arg(long, value_name = "PATH", requires = "service")]
    path: Option<String>,
    /// Start from a server roll knows (github, linear, sentry, atlassian, notion, stripe,
    /// cloudflare, supabase): its name, URL and `--auth oauth` are filled in, and any flag you
    /// pass wins. It's reviewed like any other.
    #[arg(long, value_name = "ID")]
    from: Option<String>,
    /// Whose credential a call carries (default: shared; with --from, oauth).
    #[arg(long, value_enum)]
    auth: Option<Auth>,
    /// A stdio server roll runs on roll apps, in --project: --image or --package says what runs.
    #[arg(long, requires = "project", conflicts_with_all = ["url", "from", "header", "scheme", "credential_ref", "issuer", "client_id", "client_secret_stdin", "scopes"])]
    stdio: bool,
    /// With --stdio: a container image pinned by digest (name@sha256:…); --arg is its whole command.
    #[arg(long, requires = "stdio", conflicts_with = "package")]
    image: Option<String>,
    /// With --stdio: a package at an exact version, npm:<name>@<version> (npx) or pypi:<name>==<version> (uvx).
    #[arg(long, requires = "stdio")]
    package: Option<String>,
    /// With --stdio: one argument of the server's (repeat it, in order).
    #[arg(long = "arg", value_name = "ARG", requires = "stdio", allow_hyphen_values = true)]
    args: Vec<String>,
    /// With --stdio: the environment variable its credential goes in (--credential-stdin).
    #[arg(long, value_name = "NAME", requires = "stdio")]
    env: Option<String>,
    /// With --stdio: a host it may reach (repeat it; `*.` for subdomains). It reaches nothing else.
    #[arg(long = "host", value_name = "HOST", requires = "stdio")]
    hosts: Vec<String>,
    /// The header the shared credential goes in (default: Authorization).
    #[arg(long)]
    header: Option<String>,
    /// The word before the credential (default for Authorization: Bearer; "" sends it alone).
    #[arg(long)]
    scheme: Option<String>,
    /// Read the shared credential from stdin (never the command line).
    #[arg(long, conflicts_with_all = ["issuer", "client_id", "client_secret_stdin", "scopes", "credential_ref"])]
    credential_stdin: bool,
    /// The shared credential is this roll secret of the upstream's project (`roll://ENV/KEY`),
    /// read at each request as you may read it then (with --project). A reference isn't a
    /// secret, so it may go on the command line.
    #[arg(long, value_name = "roll://…", requires = "project", conflicts_with_all = ["issuer", "client_id", "client_secret_stdin", "scopes"])]
    credential_ref: Option<String>,
    /// An oauth upstream's authorization server, when it isn't the one its metadata names.
    #[arg(long)]
    issuer: Option<String>,
    /// roll's client there, registered by hand (else it registers itself where the server lets it).
    #[arg(long)]
    client_id: Option<String>,
    /// Read that client's secret from stdin (never the command line).
    #[arg(long, requires = "client_id")]
    client_secret_stdin: bool,
    /// The scopes asked for, space separated (default: the ones the upstream names).
    #[arg(long)]
    scopes: Option<String>,
    /// People signed in to roll through this enterprise SSO connection (sso_…) get their token
    /// through it, with no Connect (Enterprise-Managed Authorization; `roll mcp upstream ema`).
    #[arg(long, value_name = "SSO_ID", conflicts_with_all = ["credential_stdin", "credential_ref"])]
    ema_connection: Option<String>,
    /// Register it in this workspace project (prj_…): its members reach it as their roles there
    /// allow, and its admins may register one. Without it, it's the whole deployment's (the
    /// operator's).
    #[arg(long)]
    project: Option<String>,
    // A secret on the command line is in the shell's history and the process list: these two
    // exist only to say where it goes instead, and their values are never read.
    #[arg(long, hide = true)]
    credential: Option<String>,
    #[arg(long, hide = true)]
    client_secret: Option<String>,
}

#[derive(Args)]
pub struct Curate {
    /// Its id (mcpu_…) or name.
    upstream: String,
    /// The tool's own name at the upstream (never an alias).
    tool: String,
    /// List it as `<upstream>__<alias>` instead of under its own name.
    #[arg(long, value_name = "NAME", conflicts_with = "no_alias")]
    alias: Option<String>,
    /// List it under its own name again.
    #[arg(long)]
    no_alias: bool,
    /// Read your description of it from stdin: what a model is told instead of the upstream's.
    #[arg(long, conflicts_with = "no_description")]
    description_stdin: bool,
    /// Use the upstream's own description again.
    #[arg(long)]
    no_description: bool,
    /// Keep it pinned, and neither listed nor callable.
    #[arg(long, conflicts_with = "show")]
    hide: bool,
    /// Offer it again.
    #[arg(long)]
    show: bool,
    /// Decide its calls as a stricter action than its annotations gave it (never a looser one).
    #[arg(long, value_name = "ACTION", value_parser = ["write", "delete"], conflicts_with = "no_action")]
    action: Option<String>,
    /// Decide its calls by its pinned action again.
    #[arg(long)]
    no_action: bool,
    /// The one string argument of it a call is about (`repo`): a rule can then name the values a
    /// token may call it for (`{"id": "mcpu_…", "index": "create_issue:acme/site"}`), and a call
    /// without it is refused. A rule that names only the tool still reaches every value.
    #[arg(long, value_name = "NAME", conflicts_with = "no_resource_arg")]
    resource_arg: Option<String>,
    /// A call is about the tool alone again: rules that name values of it reach nothing.
    #[arg(long)]
    no_resource_arg: bool,
    /// Its argument constraint sets, as JSON, replacing the ones it has:
    /// `{"small": {"amount": {"max": 500}, "currency": {"one_of": ["usd"]}}}` (each argument
    /// `one_of`, `min`, `max`, `glob` or `absent: true`; top-level arguments only). A token's
    /// rule `"within": "small"` then reaches only calls that meet it, and a guardrail
    /// `"outside": "small"` refuses the ones that don't.
    #[arg(long, value_name = "JSON", conflicts_with = "no_constraints")]
    constraints: Option<String>,
    /// Take its constraint sets away: rules within one of them reach nothing.
    #[arg(long)]
    no_constraints: bool,
}

#[derive(Args)]
pub struct Limits {
    /// Its id (mcpu_…) or name.
    upstream: String,
    /// Calls a minute across every caller (0: no such limit).
    #[arg(long, value_name = "N")]
    per_minute: Option<u32>,
    /// Calls a minute for each caller, a token or a person on an upstream that takes a sign-in
    /// (0: no such limit).
    #[arg(long, value_name = "N")]
    per_caller: Option<u32>,
    /// No limits.
    #[arg(long, conflicts_with_all = ["per_minute", "per_caller"])]
    none: bool,
}

/// Whether a reader can't see `c`, or it changes what they see around it: controls (escape
/// sequences start with one), Unicode's format characters (zero-width and bidirectional marks,
/// tags) and line separators, and letters that are drawn as nothing. The dashboard's `UNSEEN`
/// (`lib/sent.ts`), but for line breaks and tabs, which [`line`] adds.
fn unseen(c: char) -> bool {
    matches!(c as u32,
        0x00..=0x08 | 0x0b..=0x1f | 0x7f..=0x9f | 0xad | 0x34f | 0x600..=0x605 | 0x61c | 0x6dd | 0x70f | 0x890..=0x891 | 0x8e2
        | 0x115f..=0x1160 | 0x180e | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0x2800 | 0x3164 | 0xfeff | 0xffa0 | 0xfff9..=0xfffb
        | 0x110bd | 0x110cd | 0x13430..=0x1343f | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a | 0xe0000..=0xe0fff)
}

fn escaped(text: &str, hide: impl Fn(char) -> bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if hide(c) {
            let _ = write!(out, "\\u{{{:x}}}", c as u32);
        } else {
            out.push(c);
        }
    }
    out
}

/// Text from outside roll with nothing unseen in it: each such character as its code point. Its
/// line breaks and tabs stay (a definition is read in lines).
pub fn seen(text: &str) -> String {
    escaped(text, unseen)
}

/// [`seen`] for something printed on one line: its line breaks and tabs are code points too.
pub(crate) fn line(text: &str) -> String {
    escaped(text, |c| unseen(c) || c == '\n' || c == '\t')
}

/// A field of an answer on one line.
fn cell(v: &Value) -> String {
    line(&s(v))
}

/// `v` as JSON a terminal can be shown: what [`unseen`] names is written as JSON's own `\uXXXX`
/// (the same value to whatever parses it). serde_json escapes the controls below a space itself,
/// so the only line breaks left are its own layout.
pub(crate) fn json_text(v: &Value) -> String {
    let text = serde_json::to_string_pretty(v).unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if unseen(c) {
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                let _ = write!(out, "\\u{u:04x}");
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// What of a definition is pinned (and hashed): what a model or a client is shown or acts on.
const PINNED_FIELDS: [(&str, &str); 5] = [("title", "title"), ("description", "description"), ("inputSchema", "input schema"), ("outputSchema", "output schema"), ("annotations", "annotations")];

/// `v` with each object's keys in order: the hash ignores an upstream's own ordering, so what's
/// read does too.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            Value::Object(keys.into_iter().map(|k| (k.clone(), sorted(&o[k]))).collect())
        }
        v => v.clone(),
    }
}

/// A definition as plain text, for a person to read before pinning it: each pinned field, every
/// line under `indent` (so nothing in it reads as a line of roll's own).
fn definition(d: &Value, indent: &str) -> String {
    let mut out = String::new();
    for (key, label) in PINNED_FIELDS {
        let text = match &d[key] {
            Value::Null => continue,
            Value::String(t) => t.clone(),
            v => serde_json::to_string_pretty(&sorted(v)).unwrap_or_default(),
        };
        let _ = writeln!(out, "{indent}{label}:");
        for l in seen(&text).split('\n') {
            let _ = writeln!(out, "{indent}  {l}");
        }
    }
    out
}

/// One tool, prompt or resource in a review: pinned (offered or held) or listed and not pinned.
/// The dashboard's `reviewRows`.
struct Row<'a> {
    /// `tool`, `prompt` or `resource`: what the review's body names it under.
    kind: &'static str,
    name: String,
    /// What a call of it is decided as: a pinned tool's stricter of its annotations' and the
    /// operator's own.
    action: String,
    /// What its annotations said at its review (a pinned tool's).
    pinned_action: Option<String>,
    /// offered; held as changed, gone or unreachable; new; or why it can't be pinned.
    state: String,
    /// The hash pinning it now would send: what it lists now. None: it can't be pinned as it is.
    hash: Option<String>,
    pinned: Option<&'a Value>,
    now: Option<&'a Value>,
    /// How the operator curated it (a pinned tool's): `{alias, description, hidden, action, resource_arg}`.
    curation: Option<&'a Value>,
    /// Its name in an agent's list (a pinned tool's).
    listed_as: Option<String>,
    /// A tool's findings: what roll's scan found in what pinning it now would pin.
    findings: &'a [Value],
    /// Their digest, which an acknowledgement names.
    digest: Option<String>,
}

impl Row<'_> {
    /// Whether pinning it now needs its findings acknowledged: a tool that changed or is new and
    /// has findings. One with hidden characters can't be pinned at all ([`Row::refused`]).
    fn needs_acknowledgement(&self) -> bool {
        !self.findings.is_empty() && self.state != "offered"
    }

    fn refused(&self) -> bool {
        self.findings.iter().any(|f| f["kind"] == "hidden_characters")
    }
}

fn rows<'a>(d: &'a Value) -> Vec<Row<'a>> {
    let text = |v: &Value| v.as_str().map(str::to_string);
    let mut out = Vec::new();
    // A prompt or a resource is read, never called: its action is always `read`.
    for (kind, pinned, unpinned) in [("tool", "tools", "unpinned"), ("prompt", "prompts", "unpinned_prompts"), ("resource", "resources", "unpinned_resources")] {
        let action = |t: &Value| if kind == "tool" { cell(&t["action"]) } else { "read".to_string() };
        let findings = |t: &'a Value| t["findings"].as_array().map_or(&[][..], Vec::as_slice);
        out.extend(d[pinned].as_array().into_iter().flatten().map(|t| {
            let held = t["held"].as_str().unwrap_or("unreachable");
            let (state, hash) = match t["state"].as_str() {
                Some("offered") => ("offered".to_string(), text(&t["hash"])),
                _ => (format!("held ({})", line(held)), if held == "changed" { text(&t["now_hash"]) } else { None }),
            };
            Row { kind, name: s(&t["name"]), action: action(t), pinned_action: text(&t["pinned_action"]), state, hash, pinned: Some(&t["pinned"]), now: t.get("now"), curation: t.get("curation"), listed_as: text(&t["listed_as"]), findings: findings(t), digest: text(&t["findings_digest"]) }
        }));
        out.extend(d[unpinned].as_array().into_iter().flatten().map(|t| match (t["reason"].as_str(), text(&t["now_hash"])) {
            (Some("new"), Some(hash)) => Row { kind, name: s(&t["name"]), action: action(t), pinned_action: None, state: "new".into(), hash: Some(hash), pinned: None, now: t.get("now"), curation: None, listed_as: None, findings: findings(t), digest: text(&t["findings_digest"]) },
            _ => Row { kind, name: s(&t["name"]), action: "-".into(), pinned_action: None, state: format!("can't be pinned: {}", cell(&t["reason"])), hash: None, pinned: None, now: None, curation: None, listed_as: None, findings: &[], digest: None },
        }));
    }
    out
}

/// What roll's scan found in a tool's definition, one line each (kind, field, the span as the
/// answer escaped it): nothing for one with none.
fn finding_lines(r: &Row<'_>) -> Vec<String> {
    if r.findings.is_empty() {
        return Vec::new();
    }
    let whether = if r.refused() {
        "hidden characters: it can't be pinned until its vendor fixes the definition".to_string()
    } else if r.needs_acknowledgement() {
        format!("pinned only with --acknowledge {}={}", line(&r.name), r.digest.as_deref().map_or_else(|| "-".to_string(), line))
    } else {
        format!("digest {}", r.digest.as_deref().map_or_else(|| "-".to_string(), line))
    };
    let mut out = vec![format!("    findings ({whether}):")];
    out.extend(r.findings.iter().map(|f| format!("      {}  {}: {}", cell(&f["kind"]), cell(&f["field"]), cell(&f["span"]))));
    out
}

/// How a pinned tool was curated, one line each: nothing for one that wasn't.
fn curation_lines(r: &Row<'_>) -> Vec<String> {
    let Some(c) = r.curation else { return Vec::new() };
    let mut out = Vec::new();
    if c["alias"].is_string() {
        out.push(format!("    listed as: {}", r.listed_as.as_deref().map_or_else(|| cell(&c["alias"]), line)));
    }
    if c["hidden"] == true {
        out.push("    hidden: pinned, and neither listed nor callable".to_string());
    }
    if let Some(yours) = c["action"].as_str() {
        out.push(format!("    action: {}", held_at(yours, &r.action, r.pinned_action.as_deref())));
    }
    if let Some(arg) = c["resource_arg"].as_str() {
        out.push(format!("    resource: {}", about(arg, &r.name)));
    }
    if let Some(sets) = c["constraints"].as_object().filter(|s| !s.is_empty()) {
        out.push(format!("    constraints: {}", constraint_sets(sets)));
    }
    if let Some(d) = c["description"].as_str() {
        out.push("    your description (a model reads it instead of the upstream's):".to_string());
        out.extend(seen(d).split('\n').map(|l| format!("      {l}")));
    }
    out
}

/// The operator's own action for a pinned tool, beside what its annotations said: it decides only
/// while it's the stricter of the two.
fn held_at(yours: &str, decided: &str, pinned: Option<&str>) -> String {
    let pinned = pinned.map_or_else(|| "-".to_string(), line);
    if yours == decided && pinned != decided {
        format!("you hold it at {} (its annotations say {pinned})", line(yours))
    } else {
        format!("you hold it at {}, which changes nothing (its annotations say {pinned})", line(yours))
    }
}

/// A pinned tool's resource argument in words: what a call is about, and how a rule names it.
fn about(arg: &str, tool: &str) -> String {
    format!("a call is about its {} (a rule names values as {}:<value>)", line(arg), line(tool))
}

/// A row as `show` and a review print it: its line, how it was curated, then what was pinned
/// and what it lists now.
fn print_row(r: &Row<'_>, say: &dyn Fn(String)) {
    let kind = if r.kind == "tool" { String::new() } else { format!("{} ", r.kind) };
    say(format!("  {kind}{}  {}  {}  {}", line(&r.name), r.state, r.action, r.hash.as_deref().map_or_else(|| "-".to_string(), line)));
    finding_lines(r).into_iter().for_each(say);
    curation_lines(r).into_iter().for_each(say);
    match (r.pinned, r.now) {
        (Some(was), Some(now)) => {
            say(format!("    pinned:\n{}    now:\n{}", definition(was, "      "), definition(now, "      ")).trim_end().to_string());
        }
        (Some(d), None) | (None, Some(d)) => say(definition(d, "    ").trim_end().to_string()),
        (None, None) => {}
    }
}

/// The kinds an upstream masks, as a list for a line, or `None` when it masks none.
fn mask_text(mask: &Value) -> Option<String> {
    let kinds: Vec<String> = mask.as_array()?.iter().map(cell).collect();
    (!kinds.is_empty()).then(|| kinds.join(", "))
}

/// An upstream's limits in words.
fn limits_text(l: &Value) -> String {
    let said: Vec<String> = [("calls_per_minute", "in all"), ("per_caller_per_minute", "from each caller")].into_iter().filter_map(|(k, whose)| Some(format!("{} calls a minute {whose}", l[k].as_u64()?))).collect();
    if said.is_empty() { "none".to_string() } else { said.join(", ") }
}

/// How an upstream's calls went lately, on the node that answered: counts, how long the answered
/// ones took, and the last failure (its reason may be the upstream's own words).
fn print_stats(st: &Value) {
    let n = |k: &str| st[k].as_u64().unwrap_or(0);
    let took = match (st["p50_ms"].as_u64(), st["p95_ms"].as_u64()) {
        (Some(p50), Some(p95)) => format!("; p50 {p50} ms, p95 {p95} ms"),
        _ => String::new(),
    };
    println!("calls (last {} min, this node): {}, {} tool errors, {} unreachable, {} limited{took}", n("window_minutes"), n("calls"), n("tool_errors"), n("unreachable"), n("limited"));
    if n("hook_denied") + n("hook_failed") + n("hook_redacted") > 0 {
        println!("its hook (since this node started): {} refused, {} failed (so refused), {} redacted", n("hook_denied"), n("hook_failed"), n("hook_redacted"));
    }
    if let (Some(at), Some(e)) = (st["last_error_at"].as_i64(), st["last_error"].as_object()) {
        let why = e.get("upstream_text").or_else(|| e.get("text")).map(cell).unwrap_or_default();
        let whose = if e.get("outside") == Some(&Value::Bool(true)) { ", in its own words" } else { "" };
        println!("last error: {} ({}{whose}): {why}", crate::ago(at / 1000), e.get("kind").map(cell).unwrap_or_default());
    }
}

/// The header of `show`: the upstream as the list has it, and whether it answered.
fn print_upstream(d: &Value) {
    let reviewed = match d["reviewed_at"].as_i64() {
        Some(t) => format!("reviewed {} by {}", crate::ago(t / 1000), cell(&d["reviewed_by"])),
        None => "never reviewed".to_string(),
    };
    println!("{}  {}  {}  {}  {reviewed}", cell(&d["name"]), cell(&d["id"]), cell(&d["origin"]), cell(&d["auth"]));
    if let Some(p) = d["project"].as_str() {
        println!("project: {}", line(p));
    }
    if let Some(c) = d["credential"].as_object() {
        let from = c.get("ref").and_then(Value::as_str).map(|r| format!(", read from {}", line(r))).unwrap_or_default();
        println!("credential: in {}{}{from}", cell(&c["header"]), c["scheme"].as_str().map(|w| format!(" ({})", line(w))).unwrap_or_default());
    }
    if let Some(o) = d["oauth"].as_object() {
        println!("sign-in: at {}, as client {}, scopes {}", cell(&o["issuer"]), cell(&o["client_id"]), cell(&o["scopes"]));
        if let Some(e) = o.get("ema").and_then(Value::as_object) {
            println!("enterprise sign-in: through {} (ID-JAGs for {})", cell(&e["connection"]), cell(&e["issuer"]));
        }
    }
    if d["limits"].is_object() {
        println!("limits: {}", limits_text(&d["limits"]));
    }
    if let Some(h) = d["hook"].as_object() {
        println!("hook: {} (before each call, and on its answer)", cell(&h["origin"]));
    }
    if let Some(r) = d["recording"].as_object() {
        println!("recording: its calls, kept {} days", cell(&r["retention_days"]));
    }
    if let Some(kinds) = mask_text(&d["mask"]) {
        println!("mask: {kinds} in its answers");
    }
    if d["stats"].is_object() {
        print_stats(&d["stats"]);
    }
    if d["reachable"] == false {
        println!("unreachable: {}", cell(&d["error"]));
    }
}

/// Who made a recorded call, on one line.
fn recorded_caller(c: &Value) -> String {
    if c["operator"] == true {
        return "operator".into();
    }
    match (c["person"].as_str(), c["grant"].as_str()) {
        (Some(p), Some(g)) => format!("{} ({})", line(p), line(g)),
        (Some(p), None) => line(p),
        (None, Some(g)) => line(g),
        (None, None) => "-".into(),
    }
}

/// `roll mcp upstream recordings`: turn recording on or off, list the records, or show one.
async fn recordings(api: &Api, json_out: bool, upstream: &str, show: Option<String>, (on, days, off): (bool, Option<u32>, bool), limit: u32) -> anyhow::Result<()> {
    let path = format!("{}/recording", at(upstream));
    if on || off {
        let up = if off {
            api.call(reqwest::Method::DELETE, &path, None).await?;
            find(api, upstream).await?
        } else {
            api.call(reqwest::Method::PUT, &path, Some(json!({ "retention_days": days }))).await?
        };
        if json_out {
            println!("{}", json_text(&json!({ "upstream": up["id"], "name": up["name"], "recording": up["recording"] })));
            return Ok(());
        }
        match up["recording"].as_object() {
            Some(r) => println!("{}: its calls are recorded from the next one, kept {} days", cell(&up["name"]), cell(&r["retention_days"])),
            None => println!("{}: its calls aren't recorded (what was kept stays until it expires)", cell(&up["name"])),
        }
        return Ok(());
    }
    if let Some(rec) = show {
        let r = api.get(&format!("{}/recordings/{}", at(upstream), urlencoding::encode(&rec))).await?;
        if json_out {
            println!("{}", json_text(&r));
            return Ok(());
        }
        println!("{}  {}  {} {}  by {}", cell(&r["id"]), r["at"].as_i64().map_or_else(String::new, |t| crate::ago(t / 1000)), cell(&r["kind"]), cell(&r["name"]), recorded_caller(&r["caller"]));
        println!("{}: {} (HTTP {}) in {} ms; audit row {}", cell(&r["method"]), cell(&r["outcome"]), cell(&r["status"]), cell(&r["duration_ms"]), r["audit"].as_str().map_or_else(|| "none".to_string(), line));
        if r["cut_bytes"].as_i64().unwrap_or(0) > 0 {
            println!("cut: {} bytes past what a record keeps", cell(&r["cut_bytes"]));
        }
        // What the upstream answered is its text, not roll's: printed escaped, as JSON.
        println!("arguments (credentials redacted):\n{}", json_text(&r["content"]["arguments"]));
        println!("answer (the upstream's words, outside roll):\n{}", json_text(&r["content"]["answer"]));
        return Ok(());
    }
    let list = api.get(&format!("{}/recordings?limit={limit}", at(upstream))).await?;
    if json_out {
        println!("{}", json_text(&list));
        return Ok(());
    }
    match list["recording"].as_object() {
        Some(r) => println!("{}: recording, kept {} days", cell(&list["name"]), cell(&r["retention_days"])),
        None => println!("{}: not recording", cell(&list["name"])),
    }
    if list["whose"] == "own" {
        println!("(your own calls only)");
    }
    let records = list["records"].as_array().cloned().unwrap_or_default();
    if records.is_empty() {
        println!("no records");
    }
    for r in &records {
        let cut = if r["cut_bytes"].as_i64().unwrap_or(0) > 0 { "  cut" } else { "" };
        println!("{}  {}  {} {}  {}  {}  {} ms  {}{cut}", cell(&r["id"]), r["at"].as_i64().map_or_else(String::new, |t| crate::ago(t / 1000)), cell(&r["kind"]), cell(&r["name"]), recorded_caller(&r["caller"]), cell(&r["outcome"]), cell(&r["duration_ms"]), cell(&r["bytes"]));
    }
    Ok(())
}

fn at(upstream: &str) -> String {
    format!("/v1/mcp/upstreams/{}", urlencoding::encode(upstream))
}

/// The upstream `wanted` names (an id or a name), as the list has it: no request to the upstream.
async fn find(api: &Api, wanted: &str) -> anyhow::Result<Value> {
    let list = api.get("/v1/mcp/upstreams").await?;
    list.as_array().into_iter().flatten().find(|u| u["id"] == wanted || u["name"] == wanted).cloned().ok_or_else(|| anyhow!("no upstream {} here (`roll mcp upstream list` shows the ones you reach)", line(wanted)))
}

/// A secret from stdin, never the command line: one line.
fn from_stdin(what: &str) -> anyhow::Result<String> {
    use std::io::{IsTerminal, Read};
    let mut value = String::new();
    if std::io::stdin().is_terminal() {
        // Not echoed: a credential typed here is never on the screen either.
        value = crate::secrets::read_hidden(&format!("{what} (one line; it's read here so it's never in your shell's history): "))?;
    } else {
        std::io::stdin().lock().take(64 << 10).read_to_string(&mut value)?;
    }
    let value = value.trim();
    if value.is_empty() {
        bail!("{what} is empty: pipe it in (`… < file`, or from your password manager's command)");
    }
    Ok(value.to_string())
}

/// A curation's body from its flags: only what was named (a field left out stays as it is).
fn curation(c: &Curate) -> anyhow::Result<Value> {
    use std::io::Read;
    let mut body = serde_json::Map::new();
    if let Some(alias) = &c.alias {
        body.insert("alias".into(), json!(alias));
    } else if c.no_alias {
        body.insert("alias".into(), Value::Null);
    }
    if c.description_stdin {
        let mut text = String::new();
        std::io::stdin().lock().take(64 << 10).read_to_string(&mut text)?;
        if text.trim().is_empty() {
            bail!("the description is empty: pipe it in (`… --description-stdin < description.txt`), or pass --no-description for the upstream's own");
        }
        body.insert("description".into(), json!(text.trim()));
    } else if c.no_description {
        body.insert("description".into(), Value::Null);
    }
    if c.hide || c.show {
        body.insert("hidden".into(), json!(c.hide));
    }
    if let Some(action) = &c.action {
        body.insert("action".into(), json!(action));
    } else if c.no_action {
        body.insert("action".into(), Value::Null);
    }
    if let Some(arg) = &c.resource_arg {
        body.insert("resource_arg".into(), json!(arg));
    } else if c.no_resource_arg {
        body.insert("resource_arg".into(), Value::Null);
    }
    if let Some(text) = &c.constraints {
        let sets: Value = serde_json::from_str(text).map_err(|e| anyhow::anyhow!("--constraints is JSON: {{\"<set>\": {{\"<argument>\": {{\"max\": 500}}}}}} ({e})"))?;
        if !sets.is_object() {
            bail!("--constraints is a JSON object of sets: {{\"<set>\": {{\"<argument>\": {{\"max\": 500}}}}}}");
        }
        body.insert("constraints".into(), sets);
    } else if c.no_constraints {
        body.insert("constraints".into(), json!({}));
    }
    if body.is_empty() {
        bail!("say what to change: --alias NAME or --no-alias, --description-stdin or --no-description, --hide or --show, --action write|delete or --no-action, --resource-arg NAME or --no-resource-arg, --constraints JSON or --no-constraints");
    }
    Ok(Value::Object(body))
}

/// A tool's constraint sets in one line: each set and the arguments it constrains, as the
/// operator wrote them (`small: amount {"max":500}; eu: currency {"one_of":["eur"]}`).
fn constraint_sets(sets: &serde_json::Map<String, Value>) -> String {
    let set = |(name, args): (&String, &Value)| {
        let args: Vec<String> = args.as_object().into_iter().flatten().map(|(a, c)| format!("{} {}", line(a), line(&c.to_string()))).collect();
        format!("{}: {}", line(name), args.join(", "))
    };
    sets.iter().map(set).collect::<Vec<_>>().join("; ")
}

fn new_upstream(a: Add) -> anyhow::Result<Value> {
    if a.credential.is_some() || a.client_secret.is_some() {
        let flag = if a.credential.is_some() { "--credential-stdin" } else { "--client-secret-stdin" };
        bail!("a secret never goes on the command line (it stays in your shell's history and shows in the process list): pass {flag} and pipe it in. Nothing was registered; treat what you typed as seen");
    }
    // A stdio server: what runs, and its credential as the variable it names.
    if a.stdio {
        let Some(name) = a.name else {
            bail!("name the stdio server: roll mcp upstream add <name> --stdio …");
        };
        if a.auth == Some(Auth::Oauth) {
            bail!("a stdio server is one process holding one credential: it's shared, never each person's own sign-in");
        }
        let mut body = json!({ "name": name, "project": a.project });
        let mut stdio = json!({ "args": a.args, "hosts": a.hosts });
        match (a.image, a.package) {
            (Some(i), None) => stdio["image"] = json!(i),
            (None, Some(p)) => stdio["package"] = json!(p),
            _ => bail!("--stdio runs --image (pinned by digest) or --package (npm:<name>@<version>, pypi:<name>==<version>)"),
        }
        if let Some(e) = a.env {
            stdio["env"] = json!(e);
        }
        if a.credential_stdin {
            if stdio.get("env").is_none() {
                bail!("--credential-stdin with --stdio goes in an environment variable: name it with --env");
            }
            body["credential"] = json!({ "value": from_stdin("the server's credential")? });
        }
        body["stdio"] = stdio;
        return Ok(body);
    }
    let known = match (&a.from, &a.service) {
        (_, Some(_)) => None,
        (Some(id), None) => Some(crate::mcp_catalogue::find(id).ok_or_else(|| anyhow!("roll doesn't know a server called {}. --from takes one of:{}", line(id), crate::mcp_catalogue::listing()))?),
        (None, None) => None,
    };
    let mut body = match a.service {
        // A service of its project: its id and path in place of a URL.
        Some(svc) => {
            let Some(name) = a.name else { bail!("name it: roll mcp upstream add <name> --service <svc_…> --project <prj_…>") };
            if a.auth == Some(Auth::Oauth) {
                bail!("an MCP server on roll apps is reached privately with its project's credential: it's shared, never each person's own sign-in");
            }
            let mut body = json!({ "name": name, "service": svc });
            if let Some(p) = a.path {
                body["path"] = json!(p);
            }
            body
        }
        None => {
            let (Some(name), Some(url)) = (a.name.or_else(|| known.map(|k| k.id.to_string())), a.url.or_else(|| known.map(|k| k.url.to_string()))) else {
                bail!("say what to register: <name> <url>, <name> --service <svc_…> --project <prj_…>, or --from <id> for a server roll knows:{}", crate::mcp_catalogue::listing());
            };
            json!({ "name": name, "url": url })
        }
    };
    if let Some(p) = a.project {
        body["project"] = json!(p);
    }
    let auth = a.auth.unwrap_or(if known.is_some() { Auth::Oauth } else { Auth::Shared });
    if let Some(k) = known
        && k.client == crate::mcp_catalogue::Client::Operator
        && auth == Auth::Oauth
        && a.client_id.is_none()
    {
        eprintln!("note: {} doesn't let roll register itself: register an app for roll at {} and pass --client-id and --client-secret-stdin ({})", k.name, k.name, k.docs);
    }
    match auth {
        Auth::Shared => {
            if a.issuer.is_some() || a.client_id.is_some() || a.scopes.is_some() {
                bail!("--issuer, --client-id, --client-secret-stdin and --scopes go with --auth oauth");
            }
            if (a.header.is_some() || a.scheme.is_some()) && !a.credential_stdin && a.credential_ref.is_none() {
                bail!("--header and --scheme go with --credential-stdin or --credential-ref");
            }
            let value = match (a.credential_stdin, a.credential_ref) {
                (true, _) => Some(from_stdin("the upstream's credential")?),
                (false, r) => r,
            };
            if let Some(value) = value {
                let mut credential = json!({ "value": value });
                if let Some(h) = a.header {
                    credential["header"] = json!(h);
                }
                if let Some(w) = a.scheme {
                    credential["scheme"] = json!(w);
                }
                body["credential"] = credential;
            }
        }
        Auth::Oauth => {
            if a.credential_stdin || a.credential_ref.is_some() {
                bail!("an oauth upstream takes each person's own authorization: it has no credential of the operator's");
            }
            body["auth"] = json!("oauth");
            let secret = if a.client_secret_stdin { Some(from_stdin("the client's secret")?) } else { None };
            let filled: serde_json::Map<String, Value> = [("issuer", a.issuer), ("client_id", a.client_id), ("client_secret", secret), ("scopes", a.scopes)].into_iter().filter_map(|(k, v)| Some((k.to_string(), json!(v?)))).collect();
            if !filled.is_empty() {
                body["oauth"] = Value::Object(filled);
            }
        }
    }
    Ok(body)
}

/// A person's own connection, as one word (and why it needs them again).
fn connection(u: &Value) -> String {
    match u.get("connection") {
        // The request acts for no person (the operator's token), or the upstream takes no sign-in.
        None => "-".into(),
        Some(Value::Null) => "not connected".into(),
        Some(c) => match (c["state"].as_str(), c["why"].as_str()) {
            (Some("reconnect"), Some(why)) => format!("reconnect ({})", line(why)),
            (state, _) => line(state.unwrap_or("-")),
        },
    }
}

/// Where the dashboard is (`ROLL_WEB_URL`, else the API's own origin).
pub(crate) fn dashboard(api: &Api) -> String {
    let web = std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| api.base.clone());
    format!("{}/dashboard/access", web.trim_end_matches('/'))
}

/// Ask before pinning, unless `--yes`. Without a terminal there's nobody to ask.
fn go_ahead(yes: bool, question: &str) -> anyhow::Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("nothing was pinned: read what's above, then pass --yes to pin it");
    }
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    if !matches!(typed.trim(), "y" | "Y" | "yes") {
        bail!("nothing was pinned");
    }
    Ok(())
}

pub async fn upstream(api: &Api, json_out: bool, cmd: Upstream) -> anyhow::Result<()> {
    match cmd {
        Upstream::List { project } => {
            let path = match &project {
                Some(p) => format!("/v1/mcp/upstreams?project={}", urlencoding::encode(p)),
                None => "/v1/mcp/upstreams".to_string(),
            };
            let list = api.get(&path).await?;
            if json_out {
                println!("{}", json_text(&list));
                return Ok(());
            }
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no upstream MCP servers here (an operator registers one: roll mcp upstream add <name> <url>)");
                return Ok(());
            }
            println!("{:<26} {:<16} {:<36} {:<7} {:<17} {:>5}  {:<14} YOU", "ID", "NAME", "ORIGIN", "AUTH", "PROJECT", "TOOLS", "REVIEWED");
            for u in &list {
                let reviewed = u["reviewed_at"].as_i64().map_or_else(|| "never".to_string(), |t| crate::ago(t / 1000));
                let project = u["project"].as_str().map_or_else(|| "-".to_string(), line);
                println!("{:<26} {:<16} {:<36} {:<7} {project:<17} {:>5}  {reviewed:<14} {}", cell(&u["id"]), cell(&u["name"]), cell(&u["origin"]), cell(&u["auth"]), u["tools"].as_array().map_or(0, Vec::len), connection(u));
            }
        }
        Upstream::Add(a) => {
            let ema = a.ema_connection.clone();
            if ema.is_some() && a.auth != Some(Auth::Oauth) && a.from.is_none() {
                bail!("--ema-connection goes with --auth oauth: an enterprise sign-in gets each person's own token");
            }
            let body = new_upstream(*a)?;
            let mut up = api.post("/v1/mcp/upstreams", body).await?;
            // Turned on once it's registered: it reads the upstream's authorization server.
            if let Some(c) = ema {
                let id = s(&up["id"]);
                up = match api.call(reqwest::Method::PATCH, &at(&id), Some(json!({ "ema": { "connection": c } }))).await {
                    Ok(u) => u,
                    Err(e) => bail!("registered {} ({id}), but its enterprise sign-in wasn't turned on: {e}. Try again with `roll mcp upstream ema {id} --ema-connection …`", cell(&up["name"])),
                };
            }
            if json_out {
                println!("{}", json_text(&up));
                return Ok(());
            }
            let name = cell(&up["name"]);
            println!("registered {name} ({}) at {}", cell(&up["id"]), cell(&up["origin"]));
            if let Some(p) = up["project"].as_str() {
                println!("it's project {}'s: its members reach it as their roles there allow", line(p));
            }
            if let Some(svc) = up["stdio"]["service"].as_str() {
                println!("it runs on roll apps as service {} (mcp-{name}), closed to all but its hosts: its first build is under way, and it sleeps when it isn't called", line(svc));
            }
            if let Some(svc) = up["service"]["id"].as_str() {
                println!("it's reached privately through roll apps, as service {} at {}: only while that service stays in its project", line(svc), cell(&up["service"]["path"]));
            }
            match up["auth"].as_str() {
                Some("oauth") => println!("it takes each person's own sign-in: connect to it yourself ({}), then pin its tools with `roll mcp upstream review {name}` as yourself", dashboard(api)),
                _ => println!("none of its tools is offered yet: read them with `roll mcp upstream show {name}`, then pin them with `roll mcp upstream review {name}`"),
            }
        }
        Upstream::Show { upstream } => {
            let d = api.get(&at(&upstream)).await?;
            if json_out {
                println!("{}", json_text(&d));
                return Ok(());
            }
            print_upstream(&d);
            let all = rows(&d);
            let say = |l: String| println!("{l}");
            for (title, pinned) in [("pinned", true), ("not pinned", false)] {
                let part: Vec<&Row<'_>> = all.iter().filter(|r| r.pinned.is_some() == pinned).collect();
                if !part.is_empty() {
                    println!("\n{title} (name, state, action, hash)");
                    part.into_iter().for_each(|r| print_row(r, &say));
                }
            }
            if all.is_empty() && d["reachable"] != false {
                println!("\nit lists no tools, prompts or resources");
            }
        }
        Upstream::Review { upstream, tools, prompts, resources, all, acknowledge, yes } => {
            if tools.is_empty() && prompts.is_empty() && resources.is_empty() && !all {
                bail!("say what to pin: --tool, --prompt and --resource NAME (repeat them; exactly those are offered after) or --all (everything it lists now). `roll mcp upstream show {}` shows them", line(&upstream));
            }
            let d = api.get(&at(&upstream)).await?;
            let name = cell(&d["name"]);
            if d["reachable"] == false {
                bail!("{name} can't be read now, so there's nothing to review: {}", cell(&d["error"]));
            }
            let listed = rows(&d);
            // Each tool to pin with the hash it was read with: what this command shows, or the one
            // given (what `show` printed earlier).
            // By kind, then name: what the review's body names.
            let mut picked: BTreeMap<(&str, String), String> = BTreeMap::new();
            // Acknowledged findings, by tool: the digest given, or the one read now (printed below).
            let mut acked: BTreeMap<String, String> = BTreeMap::new();
            for a in &acknowledge {
                let (one, given) = a.split_once('=').map_or((a.as_str(), None), |(n, d)| (n, Some(d)));
                let row = listed.iter().find(|r| r.kind == "tool" && r.name == one).ok_or_else(|| anyhow!("{name} lists no tool {} (`roll mcp upstream show {name}`)", line(one)))?;
                if row.refused() {
                    bail!("{}'s definition holds characters nobody reviewing it can see: it can't be pinned, acknowledged or not, until its vendor fixes it", line(one));
                }
                let digest = given.map(str::to_string).or_else(|| row.digest.clone()).ok_or_else(|| anyhow!("{} has no findings to acknowledge", line(one)))?;
                acked.insert(one.to_string(), digest);
            }
            let mut skipped: Vec<&Row<'_>> = Vec::new();
            if all {
                for r in &listed {
                    let Some(hash) = r.hash.clone() else { continue };
                    if r.kind == "tool" && (r.refused() || (r.needs_acknowledgement() && !acked.contains_key(&r.name))) {
                        skipped.push(r);
                        continue;
                    }
                    picked.insert((r.kind, r.name.clone()), hash);
                }
            }
            for (kind, named) in [("tool", &tools), ("prompt", &prompts), ("resource", &resources)] {
                for t in named {
                    let (one, given) = t.split_once('=').map_or((t.as_str(), None), |(n, h)| (n, Some(h)));
                    let row = listed.iter().find(|r| r.kind == kind && r.name == one).ok_or_else(|| anyhow!("{name} lists no {kind} {} (`roll mcp upstream show {name}`)", line(one)))?;
                    let hash = given.map(str::to_string).or_else(|| row.hash.clone()).ok_or_else(|| anyhow!("{} can't be pinned as it is ({})", line(one), row.state))?;
                    picked.insert((kind, one.to_string()), hash);
                }
            }
            if let Some(r) = listed.iter().find(|r| r.kind == "tool" && picked.contains_key(&("tool", r.name.clone())) && r.refused()) {
                bail!("{}'s definition holds characters nobody reviewing it can see, so it can't be pinned until its vendor fixes it (`roll mcp upstream show {name}`)", line(&r.name));
            }
            if let Some(r) = listed.iter().find(|r| r.kind == "tool" && picked.contains_key(&("tool", r.name.clone())) && r.needs_acknowledgement() && !acked.contains_key(&r.name)) {
                bail!("{}'s definition has findings: read them (`roll mcp upstream show {name}`), then pin it with --acknowledge {}", line(&r.name), line(&r.name));
            }
            if let Some(n) = acked.keys().find(|n| !picked.contains_key(&("tool", (*n).clone()))) {
                bail!("--acknowledge {} names a tool this review doesn't pin", line(n));
            }
            let is_picked = |r: &Row<'_>| picked.contains_key(&(r.kind, r.name.clone()));
            // With --json and --yes there's nobody reading: the answer says what was pinned.
            if !(json_out && yes) {
                let say = |l: String| if json_out { eprintln!("{l}") } else { println!("{l}") };
                say(format!("to pin for {name} (name, state, action, hash):"));
                listed.iter().filter(|r| is_picked(r)).for_each(|r| print_row(r, &say));
                let dropped: Vec<String> = listed.iter().filter(|r| r.pinned.is_some() && !is_picked(r)).map(|r| if r.kind == "tool" { line(&r.name) } else { format!("{} {}", r.kind, line(&r.name)) }).collect();
                if !dropped.is_empty() {
                    say(format!("no longer offered: {}", dropped.join(", ")));
                }
                for r in &skipped {
                    let why = if r.refused() { "hidden characters, which can't be acknowledged" } else { "findings: --acknowledge it to pin it" };
                    say(format!("left out ({why}):"));
                    print_row(r, &say);
                }
            }
            let n = picked.len();
            go_ahead(yes, &format!("Pin {} for {name}?", if n == 1 { "this one".to_string() } else { format!("these {n}") }))?;
            let of = |kind: &str| picked.iter().filter(|((k, _), _)| *k == kind).map(|((_, n), h)| (n.clone(), Value::String(h.clone()))).collect::<serde_json::Map<String, Value>>();
            let body = json!({ "tools": of("tool"), "prompts": of("prompt"), "resources": of("resource"), "acknowledge": acked });
            let pinned = match api.refusal(reqwest::Method::POST, &format!("{}/review", at(&upstream)), Some(body)).await? {
                Ok(v) => v,
                Err(ApiStatus { code: Some(code), .. }) if code == "moved" => bail!("{name} changed again since it was read, so nothing was pinned: read it again (`roll mcp upstream show {name}`) and review what it lists now"),
                Err(ApiStatus { code: Some(code), .. }) if code == "unacknowledged" || code == "hidden_characters" => {
                    bail!("{name}'s findings aren't the ones read here any more, so nothing was pinned: read them again (`roll mcp upstream show {name}`)")
                }
                Err(e) => return Err(e.into()),
            };
            if json_out {
                println!("{}", json_text(&pinned));
                return Ok(());
            }
            let mut offered: Vec<String> = pinned["tools"].as_array().into_iter().flatten().map(|t| format!("{} ({})", cell(&t["listed_as"]), cell(&t["action"]))).collect();
            for kind in ["prompts", "resources"] {
                offered.extend(pinned[kind].as_array().into_iter().flatten().map(|t| format!("{} ({})", cell(&t["listed_as"]), kind.trim_end_matches('s'))));
            }
            if offered.is_empty() {
                println!("pinned nothing: {name} offers no tools, prompts or resources");
            } else {
                println!("pinned for {name}: {}", offered.join(", "));
            }
        }
        Upstream::Curate(c) => {
            let body = curation(&c)?;
            let path = format!("{}/tools/{}/curation", at(&c.upstream), urlencoding::encode(&c.tool));
            let done = api.call(reqwest::Method::PUT, &path, Some(body)).await?;
            if json_out {
                println!("{}", json_text(&done));
                return Ok(());
            }
            let now = &done["curation"];
            let mut how = vec![format!("listed as {}", cell(&done["listed_as"]))];
            how.push(if now["description"].is_string() { "with your description".into() } else { "with the upstream's description".to_string() });
            if now["hidden"] == true {
                how.push("hidden (neither listed nor callable)".into());
            }
            if let Some(yours) = now["action"].as_str() {
                how.push(held_at(yours, &cell(&done["action"]), done["pinned_action"].as_str()).replacen("you hold it", "held", 1));
            }
            if let Some(arg) = now["resource_arg"].as_str() {
                how.push(about(arg, &s(&done["name"])));
            }
            if let Some(sets) = now["constraints"].as_object().filter(|s| !s.is_empty()) {
                how.push(format!("constrained ({})", constraint_sets(sets)));
            }
            println!("{}'s {}: {}", line(&c.upstream), cell(&done["name"]), how.join(", "));
        }
        Upstream::Limits(l) => {
            let limit = |n: u32| if n == 0 { Value::Null } else { json!(n) };
            let up = if l.none {
                api.call(reqwest::Method::PATCH, &at(&l.upstream), Some(json!({ "limits": null }))).await?
            } else if l.per_minute.is_some() || l.per_caller.is_some() {
                // Only what was named changes.
                let named: serde_json::Map<String, Value> = [("calls_per_minute", l.per_minute), ("per_caller_per_minute", l.per_caller)].into_iter().filter_map(|(k, n)| Some((k.to_string(), limit(n?)))).collect();
                api.call(reqwest::Method::PATCH, &at(&l.upstream), Some(json!({ "limits": named }))).await?
            } else {
                find(api, &l.upstream).await?
            };
            if json_out {
                println!("{}", json_text(&json!({ "upstream": up["id"], "name": up["name"], "limits": up["limits"] })));
                return Ok(());
            }
            println!("{}: {}", cell(&up["name"]), match limits_text(&up["limits"]).as_str() {
                "none" => "no limits".to_string(),
                said => said.to_string(),
            });
        }
        Upstream::Hook { upstream, url, off } => {
            let id = s(&find(api, &upstream).await?["id"]);
            let path = format!("{}/hook", at(&id));
            let (up, secret) = match (url, off) {
                (Some(url), _) => {
                    let set = api.call(reqwest::Method::PUT, &path, Some(json!({ "url": url }))).await?;
                    let secret = s(&set["secret"]);
                    (json!({ "id": set["upstream"], "name": set["name"], "hook": set["hook"] }), Some(secret))
                }
                (None, true) => {
                    api.call(reqwest::Method::DELETE, &path, None).await?;
                    (find(api, &id).await?, None)
                }
                (None, false) => (find(api, &id).await?, None),
            };
            if json_out {
                let mut v = json!({ "upstream": up["id"], "name": up["name"], "hook": up["hook"] });
                if let Some(secret) = &secret {
                    v["secret"] = json!(secret);
                }
                println!("{}", json_text(&v));
                return Ok(());
            }
            match up["hook"].as_object() {
                Some(h) => println!("{}: every call is checked by the hook at {} first, and its answer after (set {} by {})", cell(&up["name"]), cell(&h["origin"]), h.get("set_at").and_then(Value::as_i64).map_or_else(String::new, |t| crate::ago(t / 1000)), h.get("set_by").map(cell).unwrap_or_default()),
                None => println!("{}: no hook", cell(&up["name"])),
            }
            if let Some(secret) = secret {
                // A secret roll made, shown this once: verify each request's webhook-signature with it.
                println!("signing secret (shown once; requests carry webhook-id, webhook-timestamp and webhook-signature): {}", line(&secret));
            }
        }
        Upstream::Mask { upstream, kinds, off } => {
            let up = match (kinds.is_empty(), off) {
                (false, _) => api.call(reqwest::Method::PATCH, &at(&upstream), Some(json!({ "mask": kinds }))).await?,
                (true, true) => api.call(reqwest::Method::PATCH, &at(&upstream), Some(json!({ "mask": null }))).await?,
                (true, false) => find(api, &upstream).await?,
            };
            if json_out {
                println!("{}", json_text(&json!({ "upstream": up["id"], "name": up["name"], "mask": up["mask"] })));
                return Ok(());
            }
            match mask_text(&up["mask"]) {
                Some(kinds) => println!("{}: masks {kinds} in its answers (every kind is still found and marked private)", cell(&up["name"])),
                None => println!("{}: masks nothing (sensitive data in its answers is found and marked private, and left as it is)", cell(&up["name"])),
            }
        }
        Upstream::Recordings { upstream, show, on, retention_days, off, limit } => recordings(api, json_out, &upstream, show, (on || retention_days.is_some(), retention_days, off), limit).await?,
        Upstream::Ema { upstream, ema_connection, off } => {
            let up = match (ema_connection, off) {
                (Some(c), _) => api.call(reqwest::Method::PATCH, &at(&upstream), Some(json!({ "ema": { "connection": c } }))).await?,
                (None, true) => api.call(reqwest::Method::PATCH, &at(&upstream), Some(json!({ "ema": null }))).await?,
                (None, false) => find(api, &upstream).await?,
            };
            let ema = &up["oauth"]["ema"];
            if json_out {
                println!("{}", json_text(&json!({ "upstream": up["id"], "name": up["name"], "ema": ema })));
                return Ok(());
            }
            match ema.as_object() {
                Some(e) => println!("{}: people signed in through {} get their token with no Connect (ID-JAGs for {})", cell(&up["name"]), cell(&e["connection"]), cell(&e["issuer"])),
                None => println!("{}: no enterprise sign-in; people connect themselves", cell(&up["name"])),
            }
        }
        Upstream::Remove { upstream, yes } => {
            let up = find(api, &upstream).await?;
            let (id, name) = (s(&up["id"]), cell(&up["name"]));
            crate::apps::confirm(yes, &name, &format!("the upstream {name}, its pinned tools and every person's connection to it"))?;
            api.call(reqwest::Method::DELETE, &at(&id), None).await?;
            if json_out { println!("{}", json_text(&json!({ "removed": id }))) } else { println!("removed {name}") }
        }
        Upstream::Connections { upstream } => {
            let list = api.get(&format!("{}/connections", at(&upstream))).await?;
            if json_out {
                println!("{}", json_text(&list));
                return Ok(());
            }
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("nobody is connected");
                return Ok(());
            }
            println!("{:<24} {:<20} {:<12} {:<14} ISSUER", "USER", "HANDLE", "STATE", "CONNECTED");
            for c in &list {
                let connected = c["connected_at"].as_i64().map_or_else(|| "-".to_string(), |t| crate::ago(t / 1000));
                println!("{:<24} {:<20} {:<12} {connected:<14} {}", cell(&c["user"]), cell(&c["handle"]), cell(&c["state"]), cell(&c["issuer"]));
            }
        }
        Upstream::Drop { upstream, user } => {
            api.call(reqwest::Method::DELETE, &format!("{}/connections/{}", at(&upstream), urlencoding::encode(&user)), None).await?;
            if json_out { println!("{}", json_text(&json!({ "dropped": user, "upstream": upstream }))) } else { println!("dropped {}'s connection to {}", line(&user), line(&upstream)) }
        }
        Upstream::Connect { upstream } => {
            let up = find(api, &upstream).await?;
            let name = cell(&up["name"]);
            if up["auth"] != "oauth" {
                bail!("{name} runs on one credential of the operator's: nobody signs in to it");
            }
            let page = dashboard(api);
            if json_out {
                println!("{}", json_text(&json!({ "upstream": up["id"], "name": up["name"], "connect_at": page, "connection": up.get("connection") })));
                return Ok(());
            }
            let state = up.get("connection").and_then(|c| c["state"].as_str());
            match state {
                Some("connected") => println!("you're connected to {name}. To connect again or disconnect, open \"MCP servers\" at\n\n  {page}"),
                _ => {
                    let again = if state == Some("reconnect") { format!(" ({name} needs you again: {})", connection(&up)) } else { String::new() };
                    println!("Signing in to {name} happens in your browser, in your roll session: a token can't start it{again}. Open\n\n  {page}\n\nand choose Connect beside {name} under \"MCP servers\".");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A definition never drives the terminal: an escape sequence, a carriage return, a bidi
    /// override and hidden tag characters are all written as code points, in text and in JSON.
    #[test]
    fn text_from_outside_is_written_out() {
        let d = json!({ "name": "t", "description": "safe\u{1b}[2J\rline two\n\u{202e}reversed\u{e0041}", "inputSchema": { "b": 1, "a": "x\u{9b}31m" } });
        let text = definition(&d, "  ");
        assert_eq!(text, "  description:\n    safe\\u{1b}[2J\\u{d}line two\n    \\u{202e}reversed\\u{e0041}\n  input schema:\n    {\n      \"a\": \"x\\u{9b}31m\",\n      \"b\": 1\n    }\n");
        assert_eq!(line("a\nb\tc\u{61c}\u{2800}\u{ffa0}"), "a\\u{a}b\\u{9}c\\u{61c}\\u{2800}\\u{ffa0}");
        let json = json_text(&d);
        assert!(json.chars().all(|c| c == '\n' || !unseen(c)), "{json:?}");
        assert_eq!(serde_json::from_str::<Value>(&json).unwrap(), d);
    }

    /// A review's rows carry the hash pinning each now would send, as the dashboard's do.
    #[test]
    fn rows_carry_the_hash_to_pin() {
        let d = json!({
            "tools": [
                { "name": "a", "action": "read", "hash": "h1", "state": "offered", "pinned": {} },
                { "name": "b", "action": "write", "hash": "h2", "state": "held", "held": "changed", "pinned": {}, "now": {}, "now_hash": "h3" },
                { "name": "c", "action": "write", "hash": "h4", "state": "held", "held": "gone", "pinned": {} },
            ],
            "unpinned": [{ "name": "d", "reason": "new", "now": {}, "now_hash": "h5", "action": "delete" }, { "name": "e\u{1b}", "reason": "its name" }],
        });
        let got: Vec<(String, String, Option<String>)> = rows(&d).into_iter().map(|r| (r.name, r.state, r.hash)).collect();
        let want = [("a", "offered", Some("h1")), ("b", "held (changed)", Some("h3")), ("c", "held (gone)", None), ("d", "new", Some("h5")), ("e\u{1b}", "can't be pinned: its name", None)];
        assert_eq!(got, want.map(|(n, st, h)| (n.to_string(), st.to_string(), h.map(str::to_string))));
    }
}
