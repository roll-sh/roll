//! What a scoped token may do (docs/permissions.md): rules of products × resources × actions, each
//! action `allow` or `ask`. Pure: no I/O. The evaluator in `roll-access` finds a request's
//! [`Target`] and asks [`Scope::outcome`]; products that need a second check inside one request
//! (a secrets promote reading another environment) ask [`crate::Grant::allows`].

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Every route is exactly one action on one product. Actions don't imply each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// See metadata and data.
    Read,
    /// Create and change.
    Write,
    /// Destroy, or make irreversible.
    Delete,
    /// See a credential or a secret value.
    Reveal,
    /// Change production: land on a default branch, deploy, roll back or promote to production.
    Deploy,
    /// Manage access and settings.
    Admin,
    /// Ask whether some text holds a stored value (a scanner's: a pre-receive hook), never see
    /// one. Not part of `read` or `reveal`.
    Scan,
}

impl Action {
    pub const ALL: [Action; 7] = [Action::Read, Action::Write, Action::Delete, Action::Reveal, Action::Deploy, Action::Admin, Action::Scan];

    pub fn as_str(self) -> &'static str {
        match self {
            Action::Read => "read",
            Action::Write => "write",
            Action::Delete => "delete",
            Action::Reveal => "reveal",
            Action::Deploy => "deploy",
            Action::Admin => "admin",
            Action::Scan => "scan",
        }
    }

    pub fn parse(s: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.as_str() == s)
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a rule says about an action it names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Pause the request until a person approves it.
    Ask,
    Allow,
}

/// What the scope decides for one action on one target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Deny,
    Ask,
    Allow,
}

impl From<Effect> for Outcome {
    fn from(e: Effect) -> Self {
        match e {
            Effect::Ask => Outcome::Ask,
            Effect::Allow => Outcome::Allow,
        }
    }
}

/// The products a rule can name (`"*"` names them all). New products add their name here.
pub const PRODUCTS: &[&str] = &[
    "workspace", "postgres", "redis", "storage", "streams", "nosql", "queues", "tasks", "code", "agents", "secrets", "apps",
    "previews", "search", "packages", "observability", "access", "mcp", "sqlite", "mysql",
];

/// One resource: by its product's own id, or every resource in a workspace project.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Selector {
    Project {
        project: String,
    },
    Id {
        id: String,
        /// Only some named parts of it ([`sub_resources`]: search's indices, `logs-*,a`; secrets'
        /// encryption keys; an upstream MCP server's tools, `search,get_*`), named as
        /// Elasticsearch names indices: each name or pattern a request's `{index}` lists must be
        /// one of these, or start with what's before one's trailing `*`. A request about the
        /// resource as a whole never matches. An upstream's tool may be narrowed once more, to
        /// values of the one argument the operator marked as its resource (`create_issue:acme/site`,
        /// `create_issue:acme/*`): [`VALUE_SEPARATOR`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<String>,
    },
}

/// Exactly `{project}` or `{id, index?}`: a field that isn't one of these (`{project, index}`) is
/// refused, never dropped, since dropping it would widen the rule.
impl<'de> Deserialize<'de> for Selector {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            project: Option<String>,
            id: Option<String>,
            index: Option<String>,
        }
        match Raw::deserialize(d)? {
            Raw { project: Some(project), id: None, index: None } => Ok(Selector::Project { project }),
            Raw { project: None, id: Some(id), index } => Ok(Selector::Id { id, index }),
            _ => Err(serde::de::Error::custom("a resource is {\"project\": …} or {\"id\": …, \"index\"?: …}")),
        }
    }
}

/// What a product's selectors can narrow to by name (`{id, index}`), and the catalogue rows that
/// name it: search's indices (`…/indices/{index}/…`), secrets' encryption keys
/// (`…/transit/{name}/…`, so signing with one key needn't be write on the whole project) and CAs
/// (`ca:<id>`, `…/cas/{id}/sign`: a login kept for certificates signs under its CA and writes
/// nothing), the tools of an upstream MCP server roll fronts (`…/tools/{tool}/call`, so a
/// token can be given some of a server's tools, never all it has or gains), and a workspace
/// project's [`CANVAS`].
pub fn sub_resources(product: &str) -> Option<&'static str> {
    match product {
        "search" => Some("indices"),
        "secrets" => Some("encryption keys and CAs"),
        "mcp" => Some("tools"),
        "workspace" => Some("canvas"),
        _ => None,
    }
}

/// The one named part of a workspace project: where its cards stand (docs/workspace.md, "Moving
/// cards"). `write` on it moves them; adding, taking off and renaming is `write` on the project.
pub const CANVAS: &str = "canvas";

/// A product whose parts are literal names, one to a request (secrets' encryption keys and CAs, an
/// upstream's tools): what one name is, and which names carry a value under it. `None`: its
/// requests name an index expression (search).
#[derive(Clone, Copy)]
struct Literal {
    name: fn(&str) -> bool,
    valued: Valued,
}

/// Which of a product's names carry a value after [`VALUE_SEPARATOR`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Valued {
    /// Every name (an upstream's tools: a call's value of the argument the operator marked as the
    /// tool's resource). A rule's name reaches every value under it.
    EveryName,
    /// Only this one name, as a kind of part of its own (secrets' CAs, `ca:<id>`): what a rule's
    /// plain name or pattern reaches (`*`, `pay*`: encryption keys) never includes one, so a rule
    /// reaches a CA only by naming CAs (`ca:<id>`, `ca:*`).
    Kind(&'static str),
    /// None (a project's canvas).
    Nothing,
}

/// What secrets names a CA in a rule's `index` and a request's: `ca:<id>` (the CA's id, as its
/// routes' `{id}` names it).
pub const SECRETS_CA: &str = "ca";

/// A secrets CA as a part of its project (`{id: "prj_…", index: "ca:<id>"}`): what `…/cas/{id}/sign`
/// names, and what a rule names to sign under that CA alone.
pub fn ca_part(id: &str) -> String {
    format!("{SECRETS_CA}{VALUE_SEPARATOR}{id}")
}

/// Whether a secrets rule's `index` names a CA (an entry `ca:…`).
pub fn names_ca(index: &str) -> bool {
    literal_part("secrets").and_then(|l| l.entries(index)).is_some_and(|e| e.iter().any(|p| p.value.is_some()))
}

fn literal_part(product: &str) -> Option<Literal> {
    match product {
        "secrets" => Some(Literal { name: key_name, valued: Valued::Kind(SECRETS_CA) }),
        "mcp" => Some(Literal { name: tool_name, valued: Valued::EveryName }),
        "workspace" => Some(Literal { name: |n| n == CANVAS, valued: Valued::Nothing }),
        _ => None,
    }
}

/// Between an upstream tool's name and the value of its resource argument, in what a call names
/// (`create_issue:acme/site`) and in a rule (`create_issue:acme/site`, `create_issue:acme/*`). No
/// tool's name holds one ([`tool_name`]), so the first one always ends the name.
pub const VALUE_SEPARATOR: char = ':';

/// A name, and the value under it: what a request names, or one entry of a rule's names (its
/// name may then be a pattern, and so may its value).
struct Part<'a> {
    name: &'a str,
    value: Option<&'a str>,
}

/// A value as a rule's entry holds it: something, with no space around it, and a `*` only at its
/// end (the pattern "starts with"). A `,` never gets here: it ends the entry.
fn rule_value(v: &str) -> bool {
    !v.is_empty() && v.trim() == v && !v.strip_suffix('*').unwrap_or(v).contains('*')
}

/// A value a rule can name exactly as a request sent it: one a rule's entry holds that isn't a
/// pattern there. Any other (it holds a `,`, ends in `*`, starts with a space…) is reached only
/// by a pattern before it, or by a rule for the whole tool.
fn nameable_value(v: &str) -> bool {
    rule_value(v) && !v.ends_with('*') && !v.contains(',') && plain(v)
}

/// Whether a rule's name or pattern reaches exactly `asked`: the same text, or text starting with
/// what's before the pattern's trailing `*`. `asked` is never read as a pattern.
fn reaches(mine: &str, asked: &str) -> bool {
    mine == asked || mine.strip_suffix('*').is_some_and(|prefix| asked.starts_with(prefix))
}

/// Whether a rule's name or pattern covers another rule's: the same, or one starting with what's
/// before the pattern's trailing `*`.
fn within(mine: &str, theirs: &str) -> bool {
    mine == theirs || mine.strip_suffix('*').is_some_and(|prefix| theirs.strip_suffix('*').unwrap_or(theirs).starts_with(prefix))
}

impl Literal {
    /// What a request names: one name, literally (a `*` or `,` in it names none), and for a
    /// product whose names carry values, the one value after the first [`VALUE_SEPARATOR`],
    /// exactly as sent: whatever it holds (a `,`, a `*`, another separator) is part of that one
    /// value, never another name.
    fn asked(self, s: &str) -> Option<Part<'_>> {
        let (name, value) = match (s.split_once(VALUE_SEPARATOR), self.valued) {
            (Some((name, value)), Valued::EveryName) => (name, Some(value)),
            // A kind's part names one of them (`ca:<id>`): an empty one names none.
            (Some((kind, value)), Valued::Kind(k)) if kind == k => return (!value.is_empty()).then_some(Part { name: kind, value: Some(value) }),
            _ => (s, None),
        };
        (self.name)(name).then_some(Part { name, value })
    }

    /// One entry of a rule: `*`, a name, a `prefix*` pattern, or one name with a value or a
    /// `prefix*` pattern of values under it. A value is always under one name, never a pattern's.
    fn entry(self, e: &str) -> Option<Part<'_>> {
        match (e.split_once(VALUE_SEPARATOR), self.valued) {
            (Some((name, value)), Valued::EveryName) => ((self.name)(name) && rule_value(value)).then_some(Part { name, value: Some(value) }),
            (Some((kind, value)), Valued::Kind(k)) if kind == k => rule_value(value).then_some(Part { name: kind, value: Some(value) }),
            _ => (e == "*" || (self.name)(e.strip_suffix('*').unwrap_or(e))).then_some(Part { name: e, value: None }),
        }
    }

    /// Whether a rule's plain name or pattern reaches the values under a name (an upstream's
    /// tool's), rather than none of a kind's ([`Valued::Kind`]).
    fn names_reach_values(self) -> bool {
        self.valued == Valued::EveryName
    }

    /// Literal names in a rule, comma separated. Names are literal: none of an index
    /// expression's meanings (`_all`, `-` exclusions, date math). `None`: an entry isn't one.
    fn entries(self, expr: &str) -> Option<Vec<Part<'_>>> {
        expr.split(',').map(|e| self.entry(e.trim())).collect()
    }

    /// Whether the names `mine` lists reach what a request names. A rule's name reaches every
    /// value under it; a rule's value reaches that value alone, so never a request that has none
    /// (the tool has no resource argument now), unless the product answers value by value
    /// (`any_value`: a listing of what the grant can call at all).
    fn reaches(self, mine: &str, asked: &str, any_value: bool) -> bool {
        let (Some(mine), Some(asked)) = (self.entries(mine), self.asked(asked)) else { return false };
        mine.iter().any(|m| match (m.value, asked.value) {
            (None, None) => reaches(m.name, asked.name),
            (None, Some(_)) => self.names_reach_values() && reaches(m.name, asked.name),
            (Some(mine), Some(asked_value)) => m.name == asked.name && reaches(mine, asked_value),
            (Some(_), None) => any_value && self.names_reach_values() && m.name == asked.name,
        })
    }

    /// Whether the names `mine` lists cover every name or pattern `theirs` lists: a name covers
    /// every value under it, a value only the values it reaches, never the name as a whole.
    fn covers(self, mine: &str, theirs: &str) -> bool {
        let (Some(mine), Some(theirs)) = (self.entries(mine), self.entries(theirs)) else { return false };
        theirs.iter().all(|t| {
            mine.iter().any(|m| match (m.value, t.value) {
                (None, None) => m.name == "*" || within(m.name, t.name),
                (None, Some(_)) => self.names_reach_values() && (m.name == "*" || within(m.name, t.name)),
                (Some(mine), Some(theirs)) => m.name == t.name && within(mine, theirs),
                (Some(_), None) => false,
            })
        })
    }
}

/// Whether two ids name one resource of `product`. A roll code repo (`owner/name`), an owner of
/// roll code agents and a package go by their name, which is one whatever its case (ASCII), and
/// roll code takes a repo's with `.git` too: a rule and a request that spell one differently are
/// about the same one. Any other product's ids are compared as they are.
fn same_id(product: &str, a: &str, b: &str) -> bool {
    match product {
        "code" => bare_repo(a).eq_ignore_ascii_case(bare_repo(b)),
        "agents" | "packages" => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

/// A repo's name without the `.git` a clone URL ends in (no repo's own name ends so).
pub fn bare_repo(name: &str) -> &str {
    name.trim_end_matches(".git")
}

impl Selector {
    pub fn id(id: impl Into<String>) -> Selector {
        Selector::Id { id: id.into(), index: None }
    }

    fn matches(&self, r: &Resource) -> bool {
        match self {
            Selector::Id { id, index } => {
                [&r.id, &r.also_id].into_iter().flatten().any(|asked| same_id(&r.product, id, asked))
                    && match (index, r.index.as_deref()) {
                        (None, _) => true,
                        (Some(mine), Some(asked)) => match literal_part(&r.product) {
                            // A request names one key or tool, literally: a `*` or `,` in its name names none.
                            Some(literal) => literal.reaches(mine, asked, r.filters_index),
                            None => index_covers(mine, asked),
                        },
                        // A list that answers only what the grant reaches, index by index (it asks
                        // `Grant::allows` with each one's index): a rule limited to some indices
                        // matches it too. No other request that names no index does.
                        (Some(_), None) => r.filters_index,
                    }
            }
            Selector::Project { project } => r.project.as_deref() == Some(project) || r.also_in.contains(project),
        }
    }

    /// Whether everything `other` selects, this selects too (`product`'s: how its parts are named).
    fn covers(&self, other: &Selector, product: &str) -> bool {
        match (self, other) {
            (Selector::Project { project: a }, Selector::Project { project: b }) => a == b,
            // Whoever holds a workspace project holds its canvas.
            (Selector::Project { project: a }, Selector::Id { id: b, index: Some(_) }) => product == "workspace" && a == b,
            (Selector::Id { id: a, index: None }, Selector::Id { id: b, .. }) => same_id(product, a, b),
            (Selector::Id { id: a, index: Some(mine) }, Selector::Id { id: b, index: Some(theirs) }) => {
                same_id(product, a, b)
                    && match literal_part(product) {
                        Some(literal) => literal.covers(mine, theirs),
                        None => index_covers(mine, theirs),
                    }
            }
            _ => false,
        }
    }
}

/// The names and patterns an index expression lists (`logs-*,-logs-old` → `logs-*`): exclusions
/// only narrow what the others reach, so only these need covering. `_all` is `*`.
fn index_names(expr: &str) -> impl Iterator<Item = &str> {
    expr.split(',').map(str::trim).filter(|n| !n.is_empty() && !n.starts_with('-')).map(|n| if n == "_all" { "*" } else { n })
}

/// Whether the indices `mine` lists cover every name or pattern `asked` lists. A pattern covers a
/// name or pattern that starts with what's before its trailing `*`; date math (`<logs-{now/d}>`)
/// and other clusters' indices (`remote:logs`) only by `*`, and never at all, respectively.
fn index_covers(mine: &str, asked: &str) -> bool {
    // A rule never holds an exclusion (`problems`; Elasticsearch's role `names` have none either):
    // one stored before that was refused covers nothing, rather than every index it excluded.
    if excludes(mine) {
        return false;
    }
    let mine: Vec<&str> = index_names(mine).collect();
    let mut asked = index_names(asked).peekable();
    asked.peek().is_some()
        && asked.all(|n| {
            !n.contains(':')
                && mine.iter().any(|m| {
                    *m == "*" || (!n.starts_with('<') && (*m == n || m.strip_suffix('*').is_some_and(|prefix| !prefix.is_empty() && n.starts_with(prefix))))
                })
        })
}

/// Whether an index expression excludes something (`logs-*,-logs-old`).
fn excludes(expr: &str) -> bool {
    expr.split(',').any(|n| n.trim().starts_with('-'))
}

/// An index expression a request used, as a rule can hold it: the names and patterns it lists
/// (`logs-*,-logs-old` is `logs-*`, what a rule needs to cover that request); secrets' keys and
/// an upstream's tools as they are. A tool's value no rule can name exactly ([`nameable_value`])
/// is the tool alone: the narrowest rule that still covers the request, and never the other
/// names a `,` in the value would read as.
pub fn rule_index(product: &str, expr: &str) -> String {
    match literal_part(product) {
        None => index_names(expr).collect::<Vec<_>>().join(","),
        Some(literal) => match literal.asked(expr) {
            // A kind's name alone is another part (`ca`, an encryption key): never widen to it.
            Some(Part { name, value: Some(v) }) if literal.names_reach_values() && (!nameable_value(v) || expr.len() > 200) => name.to_string(),
            _ => expr.to_string(),
        },
    }
}

/// What a call of an upstream's tool names when the tool has a resource argument: the tool, and
/// the argument's value under it, as sent.
pub fn valued_part(name: &str, value: &str) -> String {
    format!("{name}{VALUE_SEPARATOR}{value}")
}

/// One encryption key's name as secrets names them: letters, digits, `-` and `_` (no pattern).
fn key_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// One tool's name as an upstream MCP server lists it: MCP's own characters for one (letters,
/// digits, `_`, `-` and `.`; no pattern). What roll pins is one of these (roll-access's
/// `upstreams::tool_name_ok`, which asks this), so a rule can name every tool there is.
pub fn tool_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Whether an approval's `{index}` can be remembered as a rule as it stands: search's index
/// expression is what the approved request read; a secrets request names one key, and anything
/// else in its place (a `pay*` or `a,b` secrets answers 404 to) would remember as a pattern; a
/// call of an upstream's tool names that one tool, the same way, and with a resource argument
/// that one value, when a rule can name it exactly ([`nameable_value`]).
pub fn rememberable_part(product: &str, index: &str) -> bool {
    match literal_part(product) {
        Some(literal) => index.len() <= 200 && literal.asked(index).is_some_and(|p| p.value.is_none_or(nameable_value)),
        // A search request that excluded indices would remember as a rule reaching them.
        None => !excludes(index),
    }
}

/// `"*"` (every resource, including ones made later) or a list of selectors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resources {
    All,
    Some(Vec<Selector>),
}

impl Serialize for Resources {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Resources::All => s.serialize_str("*"),
            Resources::Some(v) => v.serialize(s),
        }
    }
}

/// By what it is, so a mistake says what's wrong (an untagged enum says only "did not match any
/// variant", for an object in place of the list and for a bad selector inside it alike).
impl<'de> Deserialize<'de> for Resources {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = Resources;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("resources as \"*\" or a list of selectors, like [{\"id\": \"srch_…\"}] or [{\"project\": \"prj_…\"}]")
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<Resources, E> {
                match s {
                    "*" => Ok(Resources::All),
                    s => Err(E::custom(format!("resources must be \"*\" or a list, not {s:?}"))),
                }
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, seq: A) -> Result<Resources, A::Error> {
                Vec::<Selector>::deserialize(serde::de::value::SeqAccessDeserializer::new(seq)).map(Resources::Some)
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    /// A name from [`PRODUCTS`], or `"*"`.
    pub product: String,
    pub resources: Resources,
    /// Only resources whose environment the product knows and is one of these.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environments: Option<Vec<String>>,
    /// Only resources with a path under one of these (`/api` covers `/api/x`, not `/apix`).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "folders")]
    pub paths: Option<Vec<String>>,
    /// Only resources whose environment the product says isn't protected ([`Resource::protected`]),
    /// and never one named [`PRODUCTION`], protected or not: a developer's default (docs/members.md,
    /// "Per-environment narrowing", D3), or a CI token for every environment but the protected ones.
    /// It only narrows.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unprotected: bool,
    /// Secrets only: only these keys of the folders it reaches (`STRIPE_KEY`), never the folder as
    /// a whole. A request about one key matches when it's one of these; one about no key (a list,
    /// a folder's values) only where the product answers key by key ([`Resource::filters_keys`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<Vec<String>>,
    /// Only during this window of the week ([`Hours`]): outside it the rule isn't about anything,
    /// and the grant's other rules decide.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours: Option<Hours>,
    /// At most this many requests a day of each action it names that this rule allows ([`Quota`]):
    /// past it, the rule asks a person instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
    /// MCP only: only calls of an upstream's tool whose arguments meet the operator's constraint
    /// set of this name on that tool (docs/mcp.md, "Argument constraints"; [`Args`]). A call
    /// outside it is decided as if this rule didn't match, and so is anything that isn't a call
    /// (reading or managing the upstream). It only narrows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<String>,
    pub actions: BTreeMap<Action, Effect>,
}

/// What a constraint set is called: what a rule's `within` and a guardrail's `outside` name.
pub fn constraint_set_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// What a request is, as far as an upstream tool's argument constraints go (docs/mcp.md,
/// "Argument constraints"): what a rule's [`Rule::within`] and a guardrail's `outside` read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Args {
    /// Not a call of a tool (reading or managing an upstream, a prompt, anything else): a rule
    /// with `within` reaches nothing here, unless the product answers item by item
    /// ([`Resource::filters_index`]).
    #[default]
    None,
    /// What a grant may call at all (`tools/list`, the upstreams' list): a rule with `within`
    /// reaches the tool, since some arguments may meet its set.
    Any,
    /// One call's arguments, checked against each of its tool's constraint sets.
    Checked(std::sync::Arc<Met>),
}

/// Which of a tool's constraint sets one call's arguments meet: every constraint of the set holds.
/// A set the tool doesn't have is met by nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Met {
    pub held: Vec<String>,
    /// Each set that didn't hold, with the first of its constraints that failed.
    pub unmet: Vec<Unmet>,
}

impl Met {
    pub fn holds(&self, set: &str) -> bool {
        self.held.iter().any(|h| h == set)
    }

    /// Why `set` didn't hold for this call: its first failed constraint, or that the tool has no
    /// such set.
    pub fn why(&self, tool: &str, set: &str) -> Unmet {
        self.unmet.iter().find(|u| u.set == set).cloned().unwrap_or_else(|| Unmet { tool: tool.to_string(), set: set.to_string(), argument: None, constraint: None, failed: "no_such_set".into() })
    }
}

/// A constraint that a call's arguments didn't meet: the tool, the set, the argument and the
/// constraint as the operator wrote it (`{"max": 500}`), and how it failed (`missing`,
/// `wrong_type`, `given` for an argument that must be absent, `outside` for a value that isn't
/// within it, `no_such_set`). Never the value: it's the caller's, and can be anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unmet {
    pub tool: String,
    pub set: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argument: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint: Option<serde_json::Value>,
    pub failed: String,
}

impl Unmet {
    /// In words, for a refusal: "create_refund's set small: amount must be at most 500 (it's outside)".
    pub fn words(&self) -> String {
        let what = match (&self.argument, &self.constraint) {
            (Some(a), Some(c)) => format!("{a} must meet {c}"),
            (Some(a), None) => format!("{a} is constrained"),
            _ => "the tool has no such constraint set".to_string(),
        };
        let how = match self.failed.as_str() {
            "missing" => "it wasn't given",
            "wrong_type" => "it isn't of the type the constraint reads",
            "given" => "it was given",
            "outside" => "it doesn't",
            _ => "it can't be met",
        };
        format!("{}'s constraint set {}: {what}, and {how}", self.tool, self.set)
    }
}

/// The most a quota allows a day for one action.
pub const QUOTA_MAX: u32 = 1_000_000;

/// How many requests a day a rule allows of each action, at most (docs/permissions.md, "Quotas"):
/// `{"write": 50}`. Counted by roll-access's gate per grant, rule and UTC day, only for requests
/// the rule itself allowed. Past the count the rule asks for that action instead of allowing it,
/// so a person can let the request go on.
///
/// What's spent is marked for one decision by [`Rule::spend`] (never stored or sent, as a window's
/// `open` isn't): a scope that wasn't marked decides as if nothing were spent.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Quota {
    pub per_day: BTreeMap<Action, u32>,
    #[serde(skip)]
    spent: BTreeSet<Action>,
}

/// The same counts, whatever is spent.
impl PartialEq for Quota {
    fn eq(&self, o: &Quota) -> bool {
        self.per_day == o.per_day
    }
}

impl Eq for Quota {}

impl Quota {
    pub fn new(per_day: impl IntoIterator<Item = (Action, u32)>) -> Quota {
        Quota { per_day: per_day.into_iter().collect(), spent: BTreeSet::new() }
    }
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const DAY: u32 = 24 * 60;
const WEEK: u32 = 7 * DAY;

/// When a rule holds, as GCP IAM conditions use `request.time` (docs/permissions.md, "Time
/// windows"): from `from` until `to` (`HH:MM`, `to` not included) on `days` (every day when left
/// out), in the IANA zone `tz`. A window with `from` after `to` crosses midnight, and belongs to
/// the day it starts: `fri` 22:00–06:00 holds into Saturday morning, not into Friday's.
///
/// Fields stay as written (problems report them, [`Scope::problems`]). A rule's window is decided
/// once per request by [`Scope::at`]; a rule whose window wasn't decided never matches.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hours {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<Vec<String>>,
    pub from: String,
    pub to: String,
    pub tz: String,
    /// Whether it held at the time [`Scope::at`] decided for. Never stored or sent.
    #[serde(skip)]
    open: Option<bool>,
}

/// The same window as written, whenever it was decided for.
impl PartialEq for Hours {
    fn eq(&self, o: &Hours) -> bool {
        (&self.days, &self.from, &self.to, &self.tz) == (&o.days, &o.from, &o.to, &o.tz)
    }
}

impl Eq for Hours {}

fn minute_of_day(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    let ok = |p: &str| p.len() == 2 && p.bytes().all(|b| b.is_ascii_digit());
    let (h, m): (u32, u32) = (ok(h).then(|| h.parse().ok())??, ok(m).then(|| m.parse().ok())??);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

impl Hours {
    pub fn new(days: Option<Vec<String>>, from: &str, to: &str, tz: &str) -> Hours {
        Hours { days, from: from.into(), to: to.into(), tz: tz.into(), open: None }
    }

    /// What's wrong with it, if anything.
    pub fn problem(&self) -> Option<String> {
        let (from, to) = (minute_of_day(&self.from), minute_of_day(&self.to));
        if from.is_none() || to.is_none() {
            Some("hours: from and to are times of day, HH:MM (00:00 to 23:59)".into())
        } else if from == to {
            Some("hours: from and to are the same time (leave hours out for all day)".into())
        } else if self.tz.parse::<chrono_tz::Tz>().is_err() {
            Some(format!("hours: {:?} isn't an IANA time zone (Europe/Berlin, UTC)", self.tz.chars().take(64).collect::<String>()))
        } else if let Some(days) = &self.days
            && (days.is_empty() || days.iter().any(|d| !DAYS.contains(&d.as_str())))
        {
            Some(format!("hours: days are 1 to 7 of {} (leave days out for every day)", DAYS.join(", ")))
        } else {
            None
        }
    }

    /// Whether the window holds at minute `m` of the week (0 is Monday 00:00), in its zone.
    fn holds_at(&self, m: u32) -> bool {
        let (Some(from), Some(to)) = (minute_of_day(&self.from), minute_of_day(&self.to)) else { return false };
        let len = (to + DAY - from) % DAY;
        let starts = |d: u32| (m + WEEK - (d * DAY + from)) % WEEK < len;
        match &self.days {
            None => (0..7).any(starts),
            Some(days) => days.iter().filter_map(|d| DAYS.iter().position(|x| x == d)).any(|d| starts(d as u32)),
        }
    }

    /// Whether it holds at `now` (milliseconds since the epoch). An unknown zone never holds.
    pub fn holds(&self, now: i64) -> bool {
        use chrono::{Datelike, Timelike};
        let (Ok(tz), Some(t)) = (self.tz.parse::<chrono_tz::Tz>(), chrono::DateTime::from_timestamp_millis(now)) else { return false };
        let local = t.with_timezone(&tz);
        self.holds_at(local.weekday().num_days_from_monday() * DAY + local.hour() * 60 + local.minute())
    }

    /// Whether it holds whenever `other` does: in the same zone, every minute of the week `other`
    /// holds, this does.
    fn contains(&self, other: &Hours) -> bool {
        self.tz == other.tz && (0..WEEK).all(|m| !other.holds_at(m) || self.holds_at(m))
    }
}

/// The environment an `unprotected` rule never reaches, whatever the product says of it: production
/// is named, never a default (docs/members.md, D3), also on a project made before it started
/// protected.
pub const PRODUCTION: &str = "production";

/// What rules call every preview's environment, whatever its own name (`pv-12`).
pub const PREVIEW: &str = "preview";

/// Whether an environment entry names previews by their own names (`pv-12`, `pv-*`), which no request
/// is ever about: its environment is [`PREVIEW`].
pub fn names_one_preview(entry: &str) -> bool {
    entry.starts_with("pv-") || entry == "pv*"
}

/// One line of text with no backticks: what a rule names is shown to agents and people as text.
fn plain(s: &str) -> bool {
    !s.chars().any(|c| c.is_control() || c == '`')
}

/// Whether environment entry `pattern` covers `env` (a name, or another entry): the same name, or,
/// for a pattern ending in `*`, any name starting with what's before it (`staging-*` covers
/// `staging-eu`).
pub fn env_covers(pattern: &str, env: &str) -> bool {
    pattern == env || pattern.strip_suffix('*').is_some_and(|prefix| !prefix.is_empty() && env.starts_with(prefix))
}

/// One resource a request is about, as far as the evaluator found it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Resource {
    pub product: String,
    /// The product's own id (`None`: the product as a whole).
    pub id: Option<String>,
    /// Another id a rule may name it by: a bucket of storage's default account, whose rules say
    /// `logs`, is `<that account>/logs` too.
    pub also_id: Option<String>,
    /// A repo's own id, which it keeps when it's renamed. Only roll-access's guardrails read it, and
    /// it's there only while one names a repo: no rule matches it.
    pub own: Option<String>,
    /// The workspace project it's in, at the time of the request.
    pub project: Option<String>,
    /// Other workspace projects it's in too (each user places resources in their own projects).
    /// Build a `Resource` with `..Default::default()` so fields like this one can be added.
    pub also_in: Vec<String>,
    /// The workspace project it's at home in, whose canvas may not show it. Only what forbids reads
    /// it (roll-access's guardrails): it never makes a rule match, so it never allows anything.
    pub home: Home,
    pub environment: Option<String>,
    /// Whether `environment` is protected, as the product says (secrets: a protection policy; apps:
    /// `production`). `None`: not known, and then no `unprotected` rule matches.
    pub protected: Option<bool>,
    pub path: Option<String>,
    /// The indices of it the request names (search's `{index}`: an index expression).
    pub index: Option<String>,
    /// The product answers only what the caller's grant reaches in each environment and path (it
    /// asks [`crate::Grant::allows`] per finding): a rule limited to some environments or paths
    /// matches it too, and the answer leaves out the rest.
    pub filters_itself: bool,
    /// The product answers only the indices the caller's grant reaches (it asks
    /// [`crate::Grant::allows`] with each one's index): a rule limited to some indices matches it
    /// though the request names none. Secrets' encryption key list. With an `index` that names an
    /// upstream's tool and no value: a rule limited to some values of that tool matches it too
    /// (what a grant is listed: a tool it can call for any value at all).
    pub filters_index: bool,
    /// The one secret key the request is about (secrets' `…/secrets/{key}`; not an encryption key,
    /// which is [`Resource::index`]).
    pub key: Option<String>,
    /// The product answers only the keys the caller's grant reaches (it asks [`crate::Grant::allows`]
    /// with each one's key): a rule limited to some keys matches it though the request names none.
    /// Environments and folders still match as they do. A folder's list and values.
    pub filters_keys: bool,
    /// What the request takes in besides what it names. Only what forbids reads it (roll-access's
    /// guardrails): it never makes a rule match, so it never allows anything.
    pub spans: Spans,
    /// A call of an upstream's tool: which of the tool's constraint sets its arguments meet
    /// ([`Rule::within`]).
    pub args: Args,
    /// Something about it couldn't be read: its project, what its environment is, or whether
    /// that's protected (the product's lookup failed; not a resource that isn't there). What's
    /// missing is unknown, never "in no project" or "protected", so nothing is refused for it:
    /// the gate answers 503. A bot's turn's crossing holds on it.
    pub unread: bool,
    /// Which project it's in is what couldn't be read (`unread` too): an entry of a guardrail that
    /// names a project may be about it.
    pub unplaced: bool,
    /// What its path calls it couldn't be looked up (`unplaced` too): `id` may be another name of
    /// something an entry names by its id.
    pub unnamed: bool,
}

/// Where a resource is at home ([`Resource::home`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Home {
    /// Nowhere, or nobody asked: it's read only while a guardrail names a project.
    #[default]
    Unsaid,
    In(String),
    /// It couldn't be read. Nothing but a guardrail that names a project may be about it for that,
    /// so it isn't [`Resource::unread`].
    Unread,
}

/// What a request takes in of a resource without naming it ([`Resource::spans`]): every environment
/// (a project's backup), every folder there or under the one it names (an environment's delete),
/// every key. Each counts only where the request leaves that part out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spans {
    pub environments: bool,
    pub folders: bool,
    pub keys: bool,
}

impl Resource {
    pub fn new(product: &str, id: &str) -> Self {
        Resource { product: product.into(), id: Some(id.into()), ..Default::default() }
    }
}

/// What a request is about.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Target {
    /// One resource.
    One(Resource),
    /// A list of a product's resources: rules that name resources filter it.
    List { product: String },
    /// A new resource, made in a workspace project when one is named. `unprotected`: the product
    /// makes it unprotected (a database's own mark, [`Resource::protected`], starts off; a body
    /// asking for it is a stronger action), so a rule limited to unprotected resources (a
    /// developer's default) may make it, outside [`PRODUCTION`].
    Create { product: String, project: Option<String>, environment: Option<String>, unprotected: bool },
    /// The product as a whole (settings, its usage): only rules for every resource.
    Product { product: String },
}

impl Target {
    pub fn product(&self) -> &str {
        match self {
            Target::One(r) => &r.product,
            Target::List { product } | Target::Create { product, .. } | Target::Product { product } => product,
        }
    }
}

/// A rule's folders as roll secrets reads them: one trailing `/` past the root is the folder without
/// it (`/api/` is `/api`, as `names::path` takes it). `//` stays as written: [`problems`](Scope::problems)
/// refuses it and [`under`] matches nothing with it.
fn folders<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<String>>, D::Error> {
    let list: Option<Vec<String>> = Option::deserialize(d)?;
    Ok(list.map(|l| l.into_iter().map(|p| if p.len() > 1 && p.ends_with('/') && !p.ends_with("//") { p[..p.len() - 1].to_string() } else { p }).collect()))
}

/// Whether a folder is the root, the whole environment: `/`, or one spelled with more slashes
/// (`//`, which [`under`] reads as `/`). Anything deciding "the whole environment" asks this.
pub fn is_root(path: &str) -> bool {
    path.trim_end_matches('/').is_empty()
}

/// The refusal of a request about a whole secrets folder (a diff, an import, a promote, health)
/// to a grant whose rule would reach it but for its `keys`. `place` is the folder (`production`,
/// `production:/api`); it never names a key.
pub fn keys_only(place: &str, what: &str) -> String {
    format!("this token reaches only some keys of {place}; {what} reads the whole folder, so it needs a rule without keys")
}

/// A rule's folder in its one spelling: `/`, or `/a/b` with no empty, `.` or `..` folder and no
/// trailing `/`, so each folder is named one way and the root is only `/`.
fn canonical_path(p: &str) -> bool {
    p == "/" || p.strip_prefix('/').is_some_and(|rest| rest.split('/').all(|s| !s.is_empty() && s != "." && s != ".."))
}

fn under(path: &str, prefix: &str) -> bool {
    // The root is `/`: a rule stored with `//` before #1186 refused it (remembered past the 8-hour
    // cap on the whole environment) reaches nothing, rather than every folder.
    if prefix != "/" && is_root(prefix) {
        return false;
    }
    let prefix = prefix.trim_end_matches('/');
    prefix.is_empty() || path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

impl Rule {
    fn product_matches(&self, product: &str) -> bool {
        self.product == "*" || self.product == product
    }

    fn environment_matches(&self, env: Option<&str>) -> bool {
        match &self.environments {
            None => true,
            Some(list) => env.is_some_and(|e| list.iter().any(|l| env_covers(l, e))),
        }
    }

    fn path_matches(&self, path: Option<&str>) -> bool {
        match &self.paths {
            None => true,
            Some(list) => path.is_some_and(|p| list.iter().any(|l| under(p, l))),
        }
    }

    /// A rule with keys reaches a request about one of them, or one the product answers key by key.
    fn key_matches(&self, r: &Resource) -> bool {
        match (&self.keys, &r.key) {
            (None, _) => true,
            (Some(list), Some(k)) => list.iter().any(|l| l == k),
            // Not `filters_itself`: those routes answer per environment and folder, not per key.
            (Some(_), None) => r.filters_keys,
        }
    }

    /// A rule `within` a constraint set reaches a call whose arguments meet it, and what a grant
    /// may call at all; nothing else.
    fn args_match(&self, r: &Resource) -> bool {
        match (&self.within, &r.args) {
            (None, _) => true,
            (Some(set), Args::Checked(met)) => met.holds(set),
            (Some(_), Args::Any) => true,
            (Some(_), Args::None) => r.filters_index,
        }
    }

    /// This rule without its `within`: whether it would be about `target` but for the call's
    /// arguments (what `/v1/access/check` and an audit row name when they didn't meet its set).
    pub fn matches_but_for_args(&self, target: &Target) -> bool {
        Rule { within: None, ..self.clone() }.matches(target)
    }

    /// Whether this rule is about `target` at all (whatever its actions). A rule with hours is
    /// only when [`Scope::at`] found its window open.
    pub fn matches(&self, target: &Target) -> bool {
        self.about(target, Spans::default())
    }

    /// [`Rule::matches`] for what forbids (a guardrail): a rule limited to some environments,
    /// folders or keys is about a request that takes them in without naming them too
    /// ([`Resource::spans`]). Never use it to allow anything.
    pub fn meets(&self, target: &Target) -> bool {
        self.about(target, if let Target::One(r) = target { r.spans } else { Spans::default() })
    }

    fn about(&self, target: &Target, spans: Spans) -> bool {
        if !self.product_matches(target.product()) || self.hours.as_ref().is_some_and(|h| h.open != Some(true)) {
            return false;
        }
        match target {
            Target::One(r) => {
                let resource = match &self.resources {
                    Resources::All => true,
                    Resources::Some(sel) => sel.iter().any(|s| s.matches(r)),
                };
                let unprotected = !self.unprotected || (r.protected == Some(false) && r.environment.as_deref() != Some(PRODUCTION));
                let environment = self.environment_matches(r.environment.as_deref()) || (spans.environments && r.environment.is_none());
                let path = self.path_matches(r.path.as_deref()) || (spans.folders && r.path.as_deref().is_none_or(|p| self.paths.iter().flatten().any(|l| under(l, p))));
                resource
                    && (self.key_matches(r) || (spans.keys && r.key.is_none()))
                    && self.args_match(r)
                    && (r.filters_itself || (environment && unprotected && path))
            }
            // A list's items are each checked as one resource, but a rule with keys names no
            // resource of a list (none is a key): it never takes part.
            Target::List { .. } => self.keys.is_none(),
            Target::Create { project, environment, unprotected, .. } => {
                let resource = match &self.resources {
                    Resources::All => true,
                    Resources::Some(sel) => project.as_ref().is_some_and(|p| sel.iter().any(|s| matches!(s, Selector::Project { project } if project == p))),
                };
                let unprotected = !self.unprotected || (*unprotected && environment.as_deref() != Some(PRODUCTION));
                resource && self.environment_matches(environment.as_deref()) && self.paths.is_none() && unprotected && self.keys.is_none() && self.within.is_none()
            }
            Target::Product { .. } => self.resources == Resources::All && self.environments.is_none() && self.paths.is_none() && !self.unprotected && self.keys.is_none() && self.within.is_none(),
        }
    }

    /// Whether everything `other` allows, this rule allows too (and asks no less than it).
    fn covers(&self, other: &Rule) -> bool {
        let product = self.product == "*" || self.product == other.product;
        let resources = match (&self.resources, &other.resources) {
            (Resources::All, _) => true,
            (Resources::Some(_), Resources::All) => false,
            (Resources::Some(mine), Resources::Some(theirs)) => theirs.iter().all(|t| mine.iter().any(|m| m.covers(t, &other.product))),
        };
        let environments = match (&self.environments, &other.environments) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => theirs.iter().all(|t| mine.iter().any(|m| env_covers(m, t))),
        };
        let paths = match (&self.paths, &other.paths) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => theirs.iter().all(|t| mine.iter().any(|m| under(t, m))),
        };
        // `unprotected` narrows: a rule with it covers only rules with it.
        let unprotected = !self.unprotected || other.unprotected;
        let keys = match (&self.keys, &other.keys) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => theirs.iter().all(|t| mine.contains(t)),
        };
        // A window narrows: one covers another it contains, in the same zone.
        let hours = match (&self.hours, &other.hours) {
            (None, _) => true,
            (Some(_), None) => false,
            (Some(mine), Some(theirs)) => mine.contains(theirs),
        };
        // A quota narrows: for each action this rule limits, one the other allows must be limited
        // as much or more (asking is never counted, so an ask needs none).
        let quota = self.quota.as_ref().is_none_or(|mine| {
            mine.per_day.iter().all(|(a, n)| other.actions.get(a) != Some(&Effect::Allow) || other.quota_for(*a).is_some_and(|m| m <= *n))
        });
        let actions = other.actions.iter().all(|(a, e)| self.actions.get(a).is_some_and(|mine| mine >= e));
        // `within` narrows: a rule with it covers only rules within the same set.
        let within = self.within.is_none() || self.within == other.within;
        product && resources && environments && paths && unprotected && keys && hours && quota && within && actions
    }

    /// Its quota for `action` (requests a day), if it has one.
    pub fn quota_for(&self, action: Action) -> Option<u32> {
        self.quota.as_ref().and_then(|q| q.per_day.get(&action).copied())
    }

    /// Its quota for `action` is used up for today: for the decision this scope is part of, it asks
    /// instead of allowing ([`Scope::decide`]). Only the gate marks it, after counting.
    pub fn spend(&mut self, action: Action) {
        if let Some(q) = self.quota.as_mut() {
            q.spent.insert(action);
        }
    }

    /// What it decides for `action` it names: a spent quota's allow asks.
    fn effect(&self, action: Action) -> Option<Effect> {
        let e = *self.actions.get(&action)?;
        Some(if e == Effect::Allow && self.quota.as_ref().is_some_and(|q| q.spent.contains(&action)) { Effect::Ask } else { e })
    }
}

/// A grant's rules. Anything no rule allows is denied.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Scope(pub Vec<Rule>);

impl Scope {
    /// These rules as they decide at `now` (milliseconds since the epoch): each window decided
    /// open or shut, rules in the same places. What every decision about a grant starts from
    /// (`roll_access::store::Grant::effective`); a rule with hours in a scope that didn't come from
    /// here never matches.
    pub fn at(&self, now: i64) -> Scope {
        let mut s = self.clone();
        for h in s.0.iter_mut().filter_map(|r| r.hours.as_mut()) {
            h.open = Some(h.holds(now));
        }
        s
    }

    /// The most permissive outcome among the rules about `target` that name `action`.
    pub fn outcome(&self, target: &Target, action: Action) -> Outcome {
        self.decide(target, action).0
    }

    /// [`Scope::outcome`], and which rule gave it: the first rule (its index here) whose effect is
    /// that outcome. `None` for a denial, which no rule gives.
    pub fn decide(&self, target: &Target, action: Action) -> (Outcome, Option<usize>) {
        let mut out = (Outcome::Deny, None);
        for (i, r) in self.0.iter().enumerate() {
            let Some(e) = r.effect(action) else { continue };
            let o = Outcome::from(e);
            if o > out.0 && r.matches(target) {
                out = (o, Some(i));
                if o == Outcome::Allow {
                    break;
                }
            }
        }
        out
    }

    /// What of resource `r` this scope reaches for `action`, for a route that names none of its
    /// indices and answers only what the grant reaches ([`Resource::filters_index`]): `None` the
    /// whole resource, else the index patterns of the rules that reach it in some indices only
    /// (each rule matching `r` named with that pattern, so its other limits hold). Only allowed
    /// actions count, unless a person approved this very request (`approved`: its outcome was
    /// `ask`, and the gate let it through on the approval): then its `ask` rules reach too, for
    /// it alone (a remembered approval is a temporary `allow` rule already).
    pub fn indices_reaching(&self, r: &Resource, action: Action, approved: bool) -> Option<Vec<String>> {
        let reaches = |o: Outcome| o == Outcome::Allow || (approved && o == Outcome::Ask);
        let whole = Resource { index: None, filters_index: false, ..r.clone() };
        if reaches(self.outcome(&Target::One(whole), action)) {
            return None;
        }
        let mut out = Vec::new();
        for rule in self.0.iter().filter(|rule| rule.actions.get(&action).is_some_and(|e| reaches(Outcome::from(*e)))) {
            let Resources::Some(selectors) = &rule.resources else { continue };
            for s in selectors {
                if let Selector::Id { id, index: Some(ix) } = s
                    && r.id.as_deref() == Some(id.as_str())
                    && rule.matches(&Target::One(Resource { index: Some(ix.clone()), filters_index: false, ..r.clone() }))
                {
                    out.push(ix.clone());
                }
            }
        }
        out.sort();
        out.dedup();
        Some(out)
    }

    /// The values of one upstream tool's resource argument this scope reaches for `action`,
    /// allowed or asked (`r.index` names the tool alone): `None` every value (some rule reaches
    /// the tool as a whole), else the values and `prefix*` patterns its rules name under the
    /// tool, each rule's other limits holding. What a grant is told of a tool it's listed.
    pub fn values_reaching(&self, r: &Resource, action: Action) -> Option<Vec<String>> {
        let literal = literal_part(&r.product).filter(|l| l.names_reach_values())?;
        let Some(tool) = r.index.as_deref().and_then(|ix| literal.asked(ix)).filter(|p| p.value.is_none()) else { return Some(Vec::new()) };
        if self.outcome(&Target::One(Resource { filters_index: false, ..r.clone() }), action) != Outcome::Deny {
            return None;
        }
        let any = Target::One(Resource { filters_index: true, ..r.clone() });
        let mut out = Vec::new();
        for rule in self.0.iter().filter(|rule| rule.actions.contains_key(&action) && rule.matches(&any)) {
            let Resources::Some(selectors) = &rule.resources else { continue };
            for s in selectors {
                if let Selector::Id { id, index: Some(ix) } = s
                    && r.id.as_deref() == Some(id.as_str())
                    && let Some(entries) = literal.entries(ix)
                {
                    out.extend(entries.iter().filter(|e| e.name == tool.name).filter_map(|e| e.value).map(str::to_string));
                }
            }
        }
        out.sort();
        out.dedup();
        Some(out)
    }

    /// [`Scope::indices_reaching`] for a token held `within` others (its person's session, the
    /// token that asked a bot's turn): the patterns of each that all of them reach, so a narrower
    /// session pattern (`tenant-a-*` within the token's `tenant-*`) is kept, never dropped.
    pub fn indices_reaching_within<'a>(&'a self, within: impl Iterator<Item = &'a Scope>, r: &Resource, action: Action, approved: bool) -> Option<Vec<String>> {
        let all: Vec<&Scope> = std::iter::once(self).chain(within).collect();
        let limits: Vec<Vec<String>> = all.iter().filter_map(|s| s.indices_reaching(r, action, approved)).collect();
        if limits.is_empty() {
            return None;
        }
        let reaches = |s: &Scope, p: &String| {
            let o = s.outcome(&Target::One(Resource { index: Some(p.clone()), filters_index: false, ..r.clone() }), action);
            o == Outcome::Allow || (approved && o == Outcome::Ask)
        };
        let mut out: Vec<String> = limits.into_iter().flatten().filter(|p| all.iter().all(|s| reaches(s, p))).collect();
        out.sort();
        out.dedup();
        Some(out)
    }

    /// Whether any rule names this product with this action (what `tools/list` shows). A rule about
    /// a project's [`CANVAS`] alone doesn't count: no tool moves cards.
    pub fn may(&self, product: &str, action: Action) -> bool {
        let canvas = |r: &Rule| r.product == "workspace" && matches!(&r.resources, Resources::Some(s) if s.iter().all(|s| matches!(s, Selector::Id { index: Some(_), .. })));
        self.0.iter().any(|r| r.product_matches(product) && r.actions.contains_key(&action) && !canvas(r))
    }

    /// Whether this scope allows everything `other` does. Conservative: each of `other`'s rules
    /// must be covered by one rule here.
    pub fn covers(&self, other: &Scope) -> bool {
        other.0.iter().all(|t| self.0.iter().any(|m| m.covers(t)))
    }

    /// A list of problems, empty when the scope is well formed.
    pub fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.0.is_empty() {
            out.push("a token needs at least one rule".to_string());
        }
        if self.0.len() > 64 {
            out.push("at most 64 rules".to_string());
        }
        for (i, r) in self.0.iter().enumerate() {
            let at = format!("rule {}", i + 1);
            if r.product != "*" && !PRODUCTS.contains(&r.product.as_str()) {
                out.push(format!("{at}: unknown product {:?} (one of *, {})", r.product, PRODUCTS.join(", ")));
            }
            if r.actions.is_empty() {
                out.push(format!("{at}: names no actions"));
            }
            match &r.resources {
                Resources::Some(v) if v.is_empty() => out.push(format!("{at}: resources is empty (use \"*\" for all)")),
                Resources::Some(v) if v.len() > 256 => out.push(format!("{at}: at most 256 resources")),
                Resources::Some(v) => {
                    for s in v {
                        let (Selector::Project { project: x } | Selector::Id { id: x, .. }) = s;
                        if x.is_empty() || x.len() > 200 || !plain(x) {
                            out.push(format!("{at}: a resource id must be 1-200 characters, one line without backticks"));
                        }
                        if let Selector::Id { index: Some(ix), .. } = s {
                            if let Some(kind) = sub_resources(&r.product) {
                                let literal = literal_part(&r.product);
                                let ok = match literal {
                                    Some(literal) => literal.entries(ix).is_some(),
                                    None => index_names(ix).next().is_some(),
                                };
                                if !ok || ix.len() > 200 || !plain(ix) {
                                    // A value under a tool is the one more thing an entry may hold.
                                    let valued = match literal.map(|l| l.valued) {
                                        Some(Valued::EveryName) => " (a tool's value as `tool:value` or `tool:prefix*`: no `,`, no space around it, a `*` only at its end)",
                                        Some(Valued::Kind(_)) => " (a CA as `ca:<id>`, or `ca:*` for every CA: no `,`, no space around it, a `*` only at its end)",
                                        Some(Valued::Nothing) | None => "",
                                    };
                                    out.push(format!("{at}: `index` is 1-200 characters naming at least one of its {kind} or a pattern{valued}"));
                                } else if literal.is_none() && excludes(ix) {
                                    out.push(format!("{at}: `index` names {kind} and patterns, never an exclusion (`-logs-old`): name only what it reaches"));
                                }
                            } else {
                                out.push(format!("{at}: only search's indices, secrets' encryption keys and CAs, an MCP upstream's tools and a project's canvas narrow a resource by name"));
                            }
                        }
                    }
                }
                Resources::All => {}
            }
            for (name, list) in [("environments", &r.environments), ("paths", &r.paths)] {
                if let Some(l) = list
                    && (l.is_empty() || l.len() > 32 || l.iter().any(|e| e.is_empty() || e.len() > 200 || !plain(e)))
                {
                    out.push(format!("{at}: {name} must list 1-32 non-empty names"));
                }
            }
            if r.environments.as_ref().is_some_and(|l| l.iter().any(|e| e == "*")) {
                out.push(format!("{at}: \"*\" alone isn't an environment (leave environments out for all of them)"));
            }
            if let Some(paths) = &r.paths
                && paths.iter().any(|p| !canonical_path(p))
            {
                out.push(format!("{at}: paths are / or /folder/…, each folder named once (no empty, . or .. folder: /api or /api/x, not // or /a//b)"));
            }
            if let Some(why) = r.hours.as_ref().and_then(Hours::problem) {
                out.push(format!("{at}: {why}"));
            }
            if let Some(q) = &r.quota {
                if q.per_day.is_empty() {
                    out.push(format!("{at}: quota names no actions (leave quota out for no limit)"));
                }
                for (a, n) in &q.per_day {
                    if r.actions.get(a) != Some(&Effect::Allow) {
                        out.push(format!("{at}: quota: {a} isn't an action this rule allows (only allowed requests are counted)"));
                    } else if !(1..=QUOTA_MAX).contains(n) {
                        out.push(format!("{at}: quota: {a} is 1 to {QUOTA_MAX} requests a day"));
                    }
                }
            }
            if let Some(set) = &r.within {
                if r.product != "mcp" {
                    out.push(format!("{at}: only mcp rules are within a tool's constraint set"));
                } else if !constraint_set_name(set) {
                    out.push(format!("{at}: within names a constraint set: 1-32 of a-z, 0-9, _ and -"));
                }
            }
            if let Some(keys) = &r.keys {
                if r.product != "secrets" {
                    out.push(format!("{at}: only secrets rules name keys"));
                } else if keys.is_empty() || keys.len() > 64 {
                    out.push(format!("{at}: keys must list 1-64 keys (leave keys out for every key in the folders)"));
                } else if let Some(bad) = keys.iter().find(|k| !roll_secrets_ref::is_key(k)) {
                    out.push(format!("{at}: {:?} isn't a key name (a letter or _, then letters, digits and _, up to {} characters)", bad.chars().take(64).collect::<String>(), roll_secrets_ref::KEY_MAX));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(json: serde_json::Value) -> Rule {
        serde_json::from_value(json).unwrap()
    }

    /// A rule with hours matches only inside its window, in its zone: across midnight the window
    /// belongs to the day it starts; a window is narrower than none, and covers only windows it
    /// contains; a malformed one is a problem, never dropped.
    #[test]
    fn a_rule_holds_only_during_its_hours() {
        let deploy = |hours: serde_json::Value| rule(serde_json::json!({ "product": "apps", "resources": "*", "hours": hours, "actions": { "deploy": "allow" } }));
        // 2026-12-07 is a Monday; Berlin is UTC+1 in December.
        let utc = |day: u32, hh: u32, mm: u32| chrono::NaiveDate::from_ymd_opt(2026, 12, day).unwrap().and_hms_opt(hh, mm, 0).unwrap().and_utc().timestamp_millis();
        let at = |r: &Rule, t: i64| Scope(vec![r.clone()]).at(t).outcome(&Target::One(Resource::new("apps", "svc_1")), Action::Deploy) == Outcome::Allow;
        let work = deploy(serde_json::json!({ "days": ["mon", "tue", "wed", "thu", "fri"], "from": "09:00", "to": "18:00", "tz": "Europe/Berlin" }));
        assert!(at(&work, utc(7, 8, 0)) && at(&work, utc(11, 16, 59)), "Monday 09:00 and Friday 17:59 in Berlin");
        assert!(!at(&work, utc(7, 7, 59)) && !at(&work, utc(7, 17, 0)) && !at(&work, utc(12, 10, 0)), "before, at the end, and Saturday");
        assert!(!work.matches(&Target::One(Resource::new("apps", "svc_1"))), "a window nobody decided never matches");
        let night = deploy(serde_json::json!({ "days": ["fri"], "from": "22:00", "to": "06:00", "tz": "UTC" }));
        assert!(at(&night, utc(11, 23, 0)) && at(&night, utc(12, 5, 59)), "Friday night into Saturday");
        assert!(!at(&night, utc(11, 5, 0)) && !at(&night, utc(12, 6, 0)) && !at(&night, utc(12, 23, 0)), "not Friday morning, nor Saturday's night");
        let sunday = deploy(serde_json::json!({ "days": ["sun"], "from": "23:00", "to": "01:00", "tz": "UTC" }));
        assert!(at(&sunday, utc(14, 0, 30)), "Sunday night runs into Monday");
        // Covering: none covers a window, a window none; a window those it contains, in its zone.
        let all = deploy(serde_json::Value::Null);
        let wider = deploy(serde_json::json!({ "from": "08:00", "to": "20:00", "tz": "Europe/Berlin" }));
        assert!(all.covers(&work) && !work.covers(&all) && wider.covers(&work) && !work.covers(&wider) && work.covers(&work));
        assert!(!deploy(serde_json::json!({ "from": "08:00", "to": "20:00", "tz": "UTC" })).covers(&work), "another zone");
        // What's refused: unknown fields at parse, a malformed time, an unknown zone or day.
        assert!(serde_json::from_value::<Rule>(serde_json::json!({ "product": "apps", "resources": "*", "hours": { "from": "09:00", "to": "18:00", "tz": "UTC", "weekdays": ["mon"] }, "actions": { "deploy": "allow" } })).is_err());
        for bad in [
            serde_json::json!({ "from": "9:00", "to": "18:00", "tz": "UTC" }),
            serde_json::json!({ "from": "09:00", "to": "24:00", "tz": "UTC" }),
            serde_json::json!({ "from": "09:00", "to": "09:00", "tz": "UTC" }),
            serde_json::json!({ "from": "09:00", "to": "18:00", "tz": "Mars/Olympus" }),
            serde_json::json!({ "days": ["monday"], "from": "09:00", "to": "18:00", "tz": "UTC" }),
            serde_json::json!({ "days": [], "from": "09:00", "to": "18:00", "tz": "UTC" }),
        ] {
            assert!(!Scope(vec![deploy(bad.clone())]).problems().is_empty(), "{bad}");
        }
        assert!(Scope(vec![work]).problems().is_empty());
    }

    /// A quota narrows: a rule covers one it limits only when that one is limited as much or more
    /// for each action it allows; a spent quota asks instead of allowing (other rules still
    /// decide); a quota on an action the rule doesn't allow, or of 0, is a problem.
    #[test]
    fn a_quota_narrows_and_asks_once_spent() {
        let write = |quota: serde_json::Value| rule(serde_json::json!({ "product": "code", "resources": "*", "quota": quota, "actions": { "read": "allow", "write": "allow" } }));
        let (fifty, ten, none) = (write(serde_json::json!({ "write": 50 })), write(serde_json::json!({ "write": 10 })), write(serde_json::Value::Null));
        assert!(none.covers(&fifty) && fifty.covers(&ten) && fifty.covers(&fifty));
        assert!(!fifty.covers(&none) && !ten.covers(&fifty), "a parent's quota holds its children");
        let reads = rule(serde_json::json!({ "product": "code", "resources": "*", "actions": { "read": "allow", "write": "ask" } }));
        assert!(fifty.covers(&reads), "an action the other only asks for isn't counted");
        let target = Target::One(Resource::new("code", "acme/site"));
        let mut s = Scope(vec![fifty.clone()]);
        s.0[0].spend(Action::Write);
        assert_eq!((s.outcome(&target, Action::Write), s.outcome(&target, Action::Read)), (Outcome::Ask, Outcome::Allow));
        assert_eq!(s.0[0], fifty, "spent isn't part of the rule");
        s.0.push(none.clone());
        assert_eq!(s.decide(&target, Action::Write), (Outcome::Allow, Some(1)), "another rule still allows");
        assert_eq!(serde_json::to_value(&s.0[0]).unwrap()["quota"], serde_json::json!({ "write": 50 }));
        for bad in [serde_json::json!({ "delete": 5 }), serde_json::json!({ "write": 0 }), serde_json::json!({})] {
            assert!(!Scope(vec![write(bad.clone())]).problems().is_empty(), "{bad}");
        }
        assert!(serde_json::from_value::<Rule>(serde_json::json!({ "product": "code", "resources": "*", "quota": { "push": 5 }, "actions": { "write": "allow" } })).is_err());
        assert!(Scope(vec![fifty]).problems().is_empty());
    }

    /// A repo, an owner and a package are one whatever the case they're spelled in, in the rule or
    /// in the request, and a repo with `.git` too; another product's ids are compared as they are.
    #[test]
    fn a_repo_is_one_in_any_spelling() {
        let on = |product: &str, id: &str| rule(serde_json::json!({ "product": product, "resources": [{ "id": id }], "actions": { "write": "allow" } }));
        let asked = |product: &str, id: &str| Target::One(Resource::new(product, id));
        for id in ["acme/site", "ACME/Site", "acme/site.git"] {
            assert!(on("code", "acme/site").matches(&asked("code", id)) && on("*", id).matches(&asked("code", "acme/Site")), "{id}");
            assert!(on("code", "Acme/Site").covers(&on("code", id)), "{id}");
        }
        assert!(!on("code", "acme/site").matches(&asked("code", "acme/site2")));
        assert!(on("agents", "Acme").matches(&asked("agents", "acme")) && on("packages", "Acme/web").matches(&asked("packages", "acme/web")));
        assert!(!on("storage", "default/Logs").matches(&asked("storage", "default/logs")), "a bucket's name has a case");
    }

    /// A rule can name part of a resource: one encryption key of a secrets project, some of its
    /// secret keys, some indices of a search cluster, or a folder; exclusions, `//` and unknown selector
    /// fields are refused, never dropped (that would widen the rule).
    #[test]
    fn a_rule_can_name_part_of_a_resource() {
        {
            // Secrets' encryption keys are literal names: a request names one key, and none of an index
            // expression's meanings (`_all`, lists, exclusions) reach another key.
            let r = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "payments,pay-*" }], "actions": { "write": "allow" } }));
            let at = |key: &str| Target::One(Resource { index: Some(key.into()), ..Resource::new("secrets", "prj_1") });
            for ok in ["payments", "pay-eu", "pay-"] {
                assert!(r.matches(&at(ok)), "{ok}");
            }
            for no in ["pay", "pay-*", "payments,pay-eu", "payments,billing", "_all", "*", "-payments", "billing"] {
                assert!(!r.matches(&at(no)), "{no}");
            }
            let all = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "_all" }], "actions": { "write": "allow" } }));
            assert!(all.matches(&at("_all")) && !all.matches(&at("payments")), "a key named _all is only that key");
            let one = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "pay-eu" }], "actions": { "write": "allow" } }));
            assert!(r.covers(&one) && !one.covers(&r));
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "logs-{now}" }], "actions": { "write": "allow" } }))]).problems().is_empty());
            assert!(super::rememberable_part("secrets", "payments") && !super::rememberable_part("secrets", "pay*") && !super::rememberable_part("secrets", "a,b"));
            // CAs are a kind of their own (`ca:<id>`): no key name or pattern reaches one, and a
            // CA's rule reaches no key, not even one named `ca`.
            let every_key = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "*" }], "actions": { "write": "allow" } }));
            let ca = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "ca:ca_a" }], "actions": { "write": "allow" } }));
            let cas = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "ca:*" }], "actions": { "write": "allow" } }));
            assert!(!every_key.matches(&at("ca:ca_a")) && !r.matches(&at("ca:ca_a")) && !every_key.covers(&ca), "keys never reach a CA");
            assert!(ca.matches(&at("ca:ca_a")) && !ca.matches(&at("ca:ca_b")) && !ca.matches(&at("ca")) && !ca.matches(&at("ca_a")) && !ca.matches(&at("ca:")));
            assert!(cas.matches(&at("ca:ca_b")) && !cas.matches(&at("payments")) && cas.covers(&ca) && !ca.covers(&cas));
            // The key list filters key by key (roll secrets asks each key), and a CA reaches none.
            assert!(!ca.matches(&at("payments")) && !ca.matches(&Target::One(Resource { index: Some("ca".into()), filters_index: true, ..Resource::new("secrets", "prj_1") })), "nor an encryption key, even one named ca");
            assert!(super::names_ca("payments,ca:ca_a") && !super::names_ca("*") && super::rememberable_part("secrets", &super::ca_part("ca_a")));
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "tool:x" }], "actions": { "write": "allow" } }))]).problems().is_empty());
        }
        {
            // An upstream MCP server's tools are literal names too (a call names one): the tool's
            // own name there, never `<upstream>__<tool>`; a rule with none is the whole upstream.
            let r = rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": "search,get_*" }], "actions": { "read": "allow" } }));
            let at = |tool: Option<&str>| Target::One(Resource { index: tool.map(str::to_string), ..Resource::new("mcp", "mcpu_1") });
            for ok in ["search", "get_issue", "get_"] {
                assert!(r.matches(&at(Some(ok))), "{ok}");
            }
            for no in ["get", "create_issue", "search,get_issue", "get_*", "*", "_all", "tracker__search", ""] {
                assert!(!r.matches(&at(Some(no))), "{no}");
            }
            assert!(!r.matches(&at(None)), "the upstream itself");
            assert!(r.matches(&Target::One(Resource { filters_index: true, ..Resource::new("mcp", "mcpu_1") })), "a list that answers tool by tool");
            assert!(!r.matches(&Target::One(Resource { index: Some("search".into()), ..Resource::new("mcp", "mcpu_2") })));
            let whole = rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1" }], "actions": { "read": "allow" } }));
            let one = rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": "get_issue" }], "actions": { "read": "allow" } }));
            let every = rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": "*" }], "actions": { "read": "allow" } }));
            assert!(whole.matches(&at(Some("anything"))) && whole.covers(&r) && r.covers(&one) && !one.covers(&r) && !r.covers(&whole));
            assert!(every.matches(&at(Some("v1.issues-list"))) && !every.matches(&at(None)), "every tool, now and later, still not the upstream's own routes");
            let problems = |index: &str| Scope(vec![rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": index }], "actions": { "read": "allow" } }))]).problems();
            // A tool that isn't pinned (yet) is a name like any other: pins change.
            assert!(problems("search,get_*").is_empty() && problems("not_pinned_yet").is_empty() && problems("v1.issues-list").is_empty());
            assert!(!problems("").is_empty() && !problems("a b").is_empty() && !problems("get_*_issue").is_empty() && !problems("logs-{now}").is_empty());
            assert!(super::rememberable_part("mcp", "search") && !super::rememberable_part("mcp", "get_*") && !super::rememberable_part("mcp", "a,b"));
            assert_eq!(super::sub_resources("mcp"), Some("tools"));
        }
        {
            // A selector's indices cover an index expression name by name and pattern by pattern, as
            // Elasticsearch authorizes one; the cluster as a whole is never theirs.
            let r = rule(serde_json::json!({ "product": "search", "resources": [{ "id": "cl_1", "index": "logs-*,metrics" }], "actions": { "read": "allow" } }));
            let at = |index: Option<&str>| Target::One(Resource { index: index.map(str::to_string), ..Resource::new("search", "cl_1") });
            for ok in ["logs-2025", "logs-2025-*", "logs-*,-logs-old", "metrics", "logs-a,metrics"] {
                assert!(r.matches(&at(Some(ok))), "{ok}");
            }
            for no in ["logs", "l*", "*", "_all", "logs-a,users", "remote:logs-a", "<logs-{now/d}>", "-logs-a", ""] {
                assert!(!r.matches(&at(Some(no))), "{no}");
            }
            assert!(!r.matches(&at(None)), "the cluster itself");
            assert!(!r.matches(&Target::One(Resource { index: Some("logs-a".into()), ..Resource::new("search", "cl_2") })));
            let whole = rule(serde_json::json!({ "product": "search", "resources": [{ "id": "cl_1" }], "actions": { "read": "allow" } }));
            let one = rule(serde_json::json!({ "product": "search", "resources": [{ "id": "cl_1", "index": "logs-a" }], "actions": { "read": "allow" } }));
            assert!(whole.matches(&at(Some("anything"))) && whole.covers(&r) && r.covers(&one) && !one.covers(&r) && !r.covers(&whole));
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "search", "resources": [{ "id": "cl_1", "index": "-x" }], "actions": { "read": "allow" } }))]).problems().is_empty());
            // An exclusion would be dropped, the rule reaching what it excluded: refused, and one
            // stored before covers nothing.
            let excluding = rule(serde_json::json!({ "product": "search", "resources": [{ "id": "cl_1", "index": "logs-*,-logs-secret" }], "actions": { "read": "allow" } }));
            assert!(!Scope(vec![excluding.clone()]).problems().is_empty());
            for no in ["logs-secret", "logs-a", "logs-*"] {
                assert!(!excluding.matches(&at(Some(no))), "{no}");
            }
            assert!(!super::rememberable_part("search", "logs-*,-logs-secret") && super::rememberable_part("search", "logs-*"));
            assert_eq!(super::rule_index("search", "logs-*, -logs-old,metrics"), "logs-*,metrics");
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "redis", "resources": [{ "id": "rdb_1", "index": "x" }], "actions": { "read": "allow" } }))]).problems().is_empty());
            assert!(Scope(vec![rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "payments" }], "actions": { "write": "allow" } }))]).problems().is_empty(), "an encryption key");
            // A field a selector doesn't have is refused, never dropped (that would widen the rule).
            for bad in [serde_json::json!({ "project": "p", "index": "logs-*" }), serde_json::json!({ "id": "a", "extra": 1 }), serde_json::json!({})] {
                assert!(serde_json::from_value::<Selector>(bad.clone()).is_err(), "{bad}");
            }
        }
        {
            // A resource whose product filters per environment and path itself matches rules limited to
            // some environments or paths, never ones about other resources.
            let r = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_a" }], "environments": ["staging"], "paths": ["/api"], "actions": { "read": "allow" } }));
            let at = |id: &str, filters_itself: bool| Target::One(Resource { filters_itself, ..Resource::new("secrets", id) });
            assert!(!r.matches(&at("prj_a", false)) && r.matches(&at("prj_a", true)) && !r.matches(&at("prj_b", true)));
            // A rule limited to one key matches a list that filters by key (it shows that key alone),
            // never another key's request, nor a list that only filters by environment and folder.
            let one_key = rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_a", "index": "payments" }], "actions": { "read": "allow" } }));
            let key = |name: &str| Target::One(Resource { index: Some(name.into()), ..Resource::new("secrets", "prj_a") });
            let by_key = Target::One(Resource { filters_index: true, ..Resource::new("secrets", "prj_a") });
            assert!(one_key.matches(&by_key) && !one_key.matches(&at("prj_a", true)) && !one_key.matches(&at("prj_a", false)) && one_key.matches(&key("payments")) && !one_key.matches(&key("billing")));
            // A folder is spelled one way, and the root only `/`: `//` reads as every folder, so it is
            // the root wherever "the whole environment" is decided, and no rule is made with it.
            assert!(super::is_root("/") && super::is_root("//") && !super::is_root("/api"));
            let paths = |p: &str| Scope(vec![rule(serde_json::json!({ "product": "secrets", "resources": "*", "paths": [p], "actions": { "read": "allow" } }))]).problems();
            for no in ["//", "/a//b", "/./a", "/a/..", "api", "/api//"] {
                assert!(!paths(no).is_empty(), "{no}");
            }
            assert!(paths("/").is_empty() && paths("/api/stripe").is_empty() && paths("/api/").is_empty(), "/api/ is /api");
            // A rule stored with `//` (before it was refused) reaches no folder, not every one.
            let old: Rule = serde_json::from_value(serde_json::json!({ "product": "secrets", "resources": "*", "paths": ["//"], "actions": { "read": "allow" } })).unwrap();
            let folder = |p: &str| Target::One(Resource { path: Some(p.into()), ..Resource::new("secrets", "prj_a") });
            assert!(!old.matches(&folder("/")) && !old.matches(&folder("/api")));
            let api: Rule = serde_json::from_value(serde_json::json!({ "product": "secrets", "resources": "*", "paths": ["/api/"], "actions": { "read": "allow" } })).unwrap();
            assert_eq!(api.paths, Some(vec!["/api".to_string()]));
            assert!(api.matches(&folder("/api/x")) && !api.matches(&folder("/apix")));
        }
        {
            // A secrets rule's keys: exact names only, on secrets only; a request about one key matches
            // when it's listed, one about no key only where the product answers key by key; lists,
            // creates and the product as a whole never; it covers only a subset of its keys. A node that
            // doesn't know `keys` reads such a grant as no rules: denied, never wider.
            let keyed = |keys: serde_json::Value| rule(serde_json::json!({ "product": "secrets", "resources": [{ "project": "prj_a" }], "environments": ["production"], "keys": keys, "actions": { "reveal": "allow" } }));
            let r = keyed(serde_json::json!(["STRIPE_KEY"]));
            assert!(Scope(vec![r.clone()]).problems().is_empty());
            for bad in [serde_json::json!([]), serde_json::json!(["STRIPE_*"]), serde_json::json!(["*"]), serde_json::json!(["9LIVES"]), serde_json::json!(["A,B"])] {
                assert!(!Scope(vec![keyed(bad.clone())]).problems().is_empty(), "{bad}");
            }
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "postgres", "resources": "*", "keys": ["A"], "actions": { "read": "allow" } }))]).problems().is_empty(), "secrets only");
            assert!(!Scope(vec![rule(serde_json::json!({ "product": "*", "resources": "*", "keys": ["A"], "actions": { "read": "allow" } }))]).problems().is_empty(), "not every product's");
            let at = |key: Option<&str>, filters_keys: bool, filters_itself: bool| {
                Target::One(Resource { project: Some("prj_a".into()), environment: Some("production".into()), path: Some("/".into()), key: key.map(Into::into), filters_keys, filters_itself, ..Resource::new("secrets", "prj_a") })
            };
            assert!(r.matches(&at(Some("STRIPE_KEY"), false, false)));
            assert!(!r.matches(&at(Some("STRIPE"), false, false)) && !r.matches(&at(Some("OTHER"), false, false)), "exact names");
            assert!(!r.matches(&at(None, false, false)), "the folder as a whole");
            assert!(r.matches(&at(None, true, false)), "a folder answered key by key");
            assert!(!r.matches(&at(None, false, true)), "a route that filters only by environment and folder");
            assert!(!r.matches(&Target::List { product: "secrets".into() }));
            assert!(!r.matches(&Target::Create { product: "secrets".into(), project: Some("prj_a".into()), environment: Some("production".into()), unprotected: false }));
            assert!(!r.matches(&Target::Product { product: "secrets".into() }));
            // Environments and folders still narrow a keyed rule's key-by-key match.
            let staging = Target::One(Resource { environment: Some("staging".into()), key: Some("STRIPE_KEY".into()), ..Resource::new("secrets", "prj_a") });
            assert!(!r.matches(&staging));
            // Covering: a subset of keys, or no keys (every key); never a keyed rule over a keyless one.
            let two = keyed(serde_json::json!(["STRIPE_KEY", "STRIPE_WEBHOOK"]));
            let keyless = rule(serde_json::json!({ "product": "secrets", "resources": [{ "project": "prj_a" }], "environments": ["production"], "actions": { "reveal": "allow" } }));
            assert!(two.covers(&r) && !r.covers(&two) && keyless.covers(&two) && !two.covers(&keyless));
            // Serialized only when set.
            assert!(serde_json::to_value(&keyless).unwrap().get("keys").is_none());
            assert_eq!(serde_json::to_value(&r).unwrap()["keys"], serde_json::json!(["STRIPE_KEY"]));
            // A node from before `keys` (it refuses fields it doesn't know) reads the grant's rules as
            // none, as roll-access's store does (`unwrap_or_default`): everything denied.
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            #[allow(dead_code)]
            struct Old {
                product: String,
                resources: Resources,
                environments: Option<Vec<String>>,
                actions: BTreeMap<Action, Effect>,
            }
            let stored = serde_json::to_string(&Scope(vec![r.clone()])).unwrap();
            let old: Vec<Old> = serde_json::from_str(&stored).unwrap_or_default();
            assert!(old.is_empty());
        }
    }

    /// A rule narrows an upstream's tool to values of its resource argument (`tool:value`): a
    /// rule naming only the tool reaches every value, one naming a value reaches that value
    /// alone, and a value is matched exactly as it was sent, whatever it holds.
    #[test]
    fn a_rule_names_values_under_an_upstreams_tool() {
        let mcp = |index: &str, effect: &str| rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": index }], "actions": { "write": effect } }));
        let call = |index: &str| Target::One(Resource { index: Some(index.into()), ..Resource::new("mcp", "mcpu_1") });
        let r = mcp("create_issue:acme/site,create_issue:docs/*,close_issue", "allow");
        for ok in ["create_issue:acme/site", "create_issue:docs/", "create_issue:docs/a,b", "create_issue:docs/*", "close_issue:anything", "close_issue:", "close_issue"] {
            assert!(r.matches(&call(ok)), "{ok}");
        }
        // Exactly as sent: no case folding, no trimming, and nothing in a value reads as a
        // second name, a pattern or another tool. A tool with no value now (the operator cleared
        // its argument) isn't the value a rule named.
        for no in ["create_issue:acme/other", "create_issue:acme/site ", "create_issue:Acme/site", "create_issue:acme/site,close_issue", "create_issue:*", "create_issue:", "create_issue", "delete_repo:acme/site", "create_issue:acme/site:x"] {
            assert!(!r.matches(&call(no)), "{no}");
        }
        assert!(!r.matches(&Target::One(Resource::new("mcp", "mcpu_1"))), "the upstream itself");
        // A listing answers value by value: the tool is there for a grant that reaches any value.
        let listed = |tool: &str| Target::One(Resource { index: Some(tool.into()), filters_index: true, ..Resource::new("mcp", "mcpu_1") });
        assert!(r.matches(&listed("create_issue")) && r.matches(&listed("close_issue")) && !r.matches(&listed("delete_repo")));
        // Covering: the tool covers its values, a pattern the values it starts, never the reverse.
        let (tool, one, some) = (mcp("create_issue", "allow"), mcp("create_issue:acme/site", "allow"), mcp("create_issue:acme/*", "allow"));
        assert!(tool.covers(&one) && tool.covers(&some) && some.covers(&one) && mcp("create_*", "allow").covers(&one) && mcp("*", "allow").covers(&some));
        assert!(!one.covers(&tool) && !one.covers(&some) && !some.covers(&tool) && !mcp("close_issue:acme/site", "allow").covers(&one));
        // What a rule can hold: a value under one tool's name, a `*` only at its end.
        let problems = |index: &str| Scope(vec![mcp(index, "allow")]).problems();
        for ok in ["create_issue:acme/site", "create_issue:acme/*", "create_issue:*", "create_issue:https://x.test/a?b=c", "search,create_issue:acme/site"] {
            assert!(problems(ok).is_empty(), "{ok}");
        }
        for no in ["create_issue:", "create_*:acme/site", "*:acme/site", "create_issue: acme/site", "create_issue:a*b", "create_issue:a`b", ":acme/site"] {
            assert!(!problems(no).is_empty(), "{no}");
        }
        assert!(!Scope(vec![rule(serde_json::json!({ "product": "secrets", "resources": [{ "id": "prj_1", "index": "payments:x" }], "actions": { "write": "allow" } }))]).problems().is_empty(), "only an upstream's tools carry values");
        // An approval is remembered, and a refusal proposes a rule, only as what was asked: a
        // value a rule can't name exactly is never remembered, and proposes the tool, never the
        // names a `,` in it would read as.
        assert!(super::rememberable_part("mcp", "create_issue:acme/site") && !super::rememberable_part("mcp", "create_issue:a,delete_repo") && !super::rememberable_part("mcp", "create_issue:a*") && !super::rememberable_part("mcp", "create_issue:"));
        assert_eq!((super::rule_index("mcp", "create_issue:acme/site"), super::rule_index("mcp", "create_issue:a,delete_repo")), ("create_issue:acme/site".to_string(), "create_issue".to_string()));
        // What a grant is told of a tool it's listed: every value, or the ones its rules name.
        let scope = Scope(vec![r.clone(), mcp("create_issue:ask/me", "ask")]);
        let of = |tool: &str| scope.values_reaching(&Resource { index: Some(tool.into()), ..Resource::new("mcp", "mcpu_1") }, Action::Write);
        assert_eq!((of("create_issue"), of("close_issue"), of("delete_repo")), (Some(vec!["acme/site".to_string(), "ask/me".to_string(), "docs/*".to_string()]), None, Some(Vec::new())));
        assert_eq!(scope.outcome(&call("create_issue:ask/me"), Action::Write), Outcome::Ask);
    }

    /// What a grant reaches of a cluster for a route naming none of its indices: the whole of it,
    /// or the patterns of its rules limited to some of its indices (an `ask` and other clusters'
    /// rules leave nothing).
    /// A rule `within` a tool's constraint set reaches a call whose arguments meet it, and what a
    /// grant may call at all; a call outside it (or any request that isn't a call) is decided by
    /// the other rules. It only narrows, and only on `mcp`.
    #[test]
    fn a_rule_within_a_constraint_set_reaches_only_calls_that_meet_it() {
        let scope = Scope(vec![
            rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": "create_refund" }], "within": "small", "actions": { "write": "allow" } })),
            rule(serde_json::json!({ "product": "mcp", "resources": [{ "id": "mcpu_1", "index": "create_refund" }], "actions": { "write": "ask" } })),
        ]);
        let call = |held: &[&str]| {
            let met = Met { held: held.iter().map(|h| h.to_string()).collect(), unmet: Vec::new() };
            Target::One(Resource { index: Some("create_refund".into()), args: Args::Checked(std::sync::Arc::new(met)), ..Resource::new("mcp", "mcpu_1") })
        };
        assert_eq!(scope.decide(&call(&["small"]), Action::Write), (Outcome::Allow, Some(0)));
        assert_eq!(scope.decide(&call(&["cap"]), Action::Write), (Outcome::Ask, Some(1)), "outside it: as if it didn't match");
        assert!(scope.0[0].matches_but_for_args(&call(&[])));
        let listed = Target::One(Resource { index: Some("create_refund".into()), args: Args::Any, ..Resource::new("mcp", "mcpu_1") });
        assert_eq!(Scope(vec![scope.0[0].clone()]).outcome(&listed, Action::Write), Outcome::Allow, "listed: some calls meet it");
        let not_a_call = Target::One(Resource { index: Some("create_refund".into()), ..Resource::new("mcp", "mcpu_1") });
        assert_eq!(Scope(vec![scope.0[0].clone()]).outcome(&not_a_call, Action::Write), Outcome::Deny);
        // It narrows: a rule within a set covers only rules within the same one.
        let plain = Scope(vec![scope.0[1].clone()]);
        let within = |set: &str| Scope(vec![Rule { within: Some(set.into()), ..scope.0[1].clone() }]);
        assert!(plain.covers(&within("small")) && within("small").covers(&within("small")));
        assert!(!within("small").covers(&plain) && !within("small").covers(&within("cap")));
        let off = rule(serde_json::json!({ "product": "postgres", "resources": "*", "within": "small", "actions": { "read": "allow" } }));
        let badly = rule(serde_json::json!({ "product": "mcp", "resources": "*", "within": "Small set", "actions": { "read": "allow" } }));
        assert_eq!((Scope(vec![off]).problems().len(), Scope(vec![badly]).problems().len()), (1, 1));
    }

    #[test]
    fn indices_reaching_a_resource() {
        let scope = |rules: serde_json::Value| -> Scope { serde_json::from_value(rules).unwrap() };
        let r = Resource { filters_index: true, ..Resource::new("search", "srch_1") };
        let limited = scope(serde_json::json!([
            { "product": "search", "resources": [{ "id": "srch_1", "index": "tenant-a-*" }, { "id": "srch_2" }], "actions": { "read": "allow" } },
            { "product": "search", "resources": [{ "id": "srch_1", "index": "logs" }], "actions": { "read": "ask" } }
        ]));
        assert_eq!(limited.indices_reaching(&r, Action::Read, false), Some(vec!["tenant-a-*".to_string()]));
        assert_eq!(limited.indices_reaching(&r, Action::Write, false), Some(Vec::new()));
        // A request a person approved reaches what its `ask` rules name too.
        assert_eq!(limited.indices_reaching(&r, Action::Read, true), Some(vec!["logs".to_string(), "tenant-a-*".to_string()]));
        let whole = scope(serde_json::json!([{ "product": "search", "resources": [{ "id": "srch_1" }], "actions": { "read": "allow" } }]));
        assert_eq!(whole.indices_reaching(&r, Action::Read, false), None);
        // A token held within a session: what both reach, a narrower pattern of either kept.
        let token = scope(serde_json::json!([{ "product": "search", "resources": [{ "id": "srch_1", "index": "tenant-*" }, { "id": "srch_1", "index": "other" }], "actions": { "read": "allow" } }]));
        let session = scope(serde_json::json!([{ "product": "search", "resources": [{ "id": "srch_1", "index": "tenant-a-*" }], "actions": { "read": "allow" } }]));
        assert_eq!(token.indices_reaching_within([&session].into_iter(), &r, Action::Read, false), Some(vec!["tenant-a-*".to_string()]));
        assert_eq!(whole.indices_reaching_within([&token, &session].into_iter(), &r, Action::Read, false), Some(vec!["tenant-a-*".to_string()]), "what every one of them reaches");
        assert_eq!(token.indices_reaching_within([&whole].into_iter(), &r, Action::Read, false), Some(vec!["other".to_string(), "tenant-*".to_string()]));
    }

    /// Resources, environments and paths narrow a rule; the most permissive matching rule wins; a
    /// narrower scope is covered and a wider one isn't; a rule that doesn't parse says why.
    #[test]
    fn rules_narrow_and_cover() {
        {
            let scope = Scope(vec![
                rule(serde_json::json!({ "product": "postgres", "resources": [{ "project": "prj_a" }], "actions": { "read": "allow", "delete": "ask" } })),
                rule(serde_json::json!({ "product": "secrets", "resources": "*", "environments": ["development"], "paths": ["/api"], "actions": { "reveal": "allow" } })),
                rule(serde_json::json!({ "product": "*", "resources": "*", "actions": { "read": "ask" } })),
            ]);
            let in_a = Target::One(Resource { project: Some("prj_a".into()), ..Resource::new("postgres", "db1") });
            let elsewhere = Target::One(Resource::new("postgres", "db2"));
            assert_eq!(scope.outcome(&in_a, Action::Read), Outcome::Allow);
            assert_eq!(scope.outcome(&elsewhere, Action::Read), Outcome::Ask);
            assert_eq!(scope.outcome(&in_a, Action::Delete), Outcome::Ask);
            assert_eq!(scope.outcome(&elsewhere, Action::Delete), Outcome::Deny);
            assert_eq!(scope.outcome(&in_a, Action::Write), Outcome::Deny);
            let secret = |env: Option<&str>, path: &str| {
                Target::One(Resource { environment: env.map(Into::into), path: Some(path.into()), ..Resource::new("secrets", "prj_a") })
            };
            assert_eq!(scope.outcome(&secret(Some("development"), "/api/db"), Action::Reveal), Outcome::Allow);
            assert_eq!(scope.outcome(&secret(Some("development"), "/apix"), Action::Reveal), Outcome::Deny);
            assert_eq!(scope.outcome(&secret(Some("production"), "/api"), Action::Reveal), Outcome::Deny);
            assert_eq!(scope.outcome(&secret(None, "/api"), Action::Reveal), Outcome::Deny);
            // Creating needs the project named; the product as a whole needs "*".
            let create = |p: Option<&str>| Target::Create { product: "postgres".into(), project: p.map(Into::into), environment: None, unprotected: false };
            let one = Scope(vec![rule(serde_json::json!({ "product": "postgres", "resources": [{ "project": "prj_a" }], "actions": { "write": "allow" } }))]);
            assert_eq!(one.outcome(&create(Some("prj_a")), Action::Write), Outcome::Allow);
            assert_eq!(one.outcome(&create(None), Action::Write), Outcome::Deny);
            assert_eq!(one.outcome(&Target::Product { product: "postgres".into() }, Action::Write), Outcome::Deny);
            // Covering: never more than the maker.
            assert!(!scope.covers(&one));
            let wide = Scope(vec![rule(serde_json::json!({ "product": "*", "resources": "*", "actions": { "write": "allow", "read": "allow" } }))]);
            // `unprotected`: only environments the product says aren't protected, never an unknown one.
            let dev = rule(serde_json::json!({ "product": "secrets", "resources": [{ "project": "prj_a" }], "unprotected": true, "actions": { "reveal": "allow" } }));
            let at = |protected: Option<bool>| Target::One(Resource { project: Some("prj_a".into()), environment: Some("x".into()), protected, ..Resource::new("secrets", "prj_a") });
            assert!(dev.matches(&at(Some(false))) && !dev.matches(&at(Some(true))) && !dev.matches(&at(None)));
            // A create the product makes unprotected (a new database) is one such resource; any
            // other create, and one in production, isn't.
            let made = |unprotected: bool, env: Option<&str>| Target::Create { product: "secrets".into(), project: Some("prj_a".into()), environment: env.map(Into::into), unprotected };
            assert!(dev.matches(&made(true, None)) && !dev.matches(&made(false, None)) && !dev.matches(&made(true, Some(PRODUCTION))));
            let everywhere = rule(serde_json::json!({ "product": "secrets", "resources": [{ "project": "prj_a" }], "actions": { "reveal": "allow" } }));
            assert!(everywhere.covers(&dev) && !dev.covers(&everywhere));
            assert!(wide.covers(&one) && !one.covers(&wide));
            let asks = Scope(vec![rule(serde_json::json!({ "product": "postgres", "resources": "*", "actions": { "read": "ask" } }))]);
            assert!(scope.covers(&asks) && !asks.covers(&Scope(vec![rule(serde_json::json!({ "product": "postgres", "resources": "*", "actions": { "read": "allow" } }))])));
            assert!(Scope(vec![]).problems().len() == 1 && serde_json::from_value::<Rule>(serde_json::json!({ "product": "x", "resources": "all", "actions": {} })).is_err());
        }
        {
            let r: Rule = serde_json::from_value(serde_json::json!({ "product": "apps", "resources": "*", "environments": ["preview", "eu-*"], "actions": { "write": "allow" } })).unwrap();
            assert!(r.environment_matches(Some("eu-42")) && r.environment_matches(Some("preview")));
            assert!(!r.environment_matches(Some("production")) && !r.environment_matches(None));
            let narrower: Rule = serde_json::from_value(serde_json::json!({ "product": "apps", "resources": "*", "environments": ["eu-42"], "actions": { "write": "allow" } })).unwrap();
            assert!(r.covers(&narrower) && !narrower.covers(&r));
        }
        {
            // A rule's resources that don't parse say why: what's expected, or what's wrong in a selector.
            let err = |resources: serde_json::Value| serde_json::from_value::<Rule>(serde_json::json!({ "product": "search", "resources": resources, "actions": { "read": "allow" } })).unwrap_err().to_string();
            assert!(err(serde_json::json!({ "id": "srch_1" })).contains("expected resources as \"*\" or a list of selectors, like [{\"id\""), "{}", err(serde_json::json!({ "id": "srch_1" })));
            assert!(err(serde_json::json!("all")).contains("resources must be \"*\" or a list, not \"all\""));
            assert!(err(serde_json::json!([{ "id": "srch_1", "nope": 1 }])).contains("nope"), "{}", err(serde_json::json!([{ "id": "srch_1", "nope": 1 }])));
            assert_eq!(rule(serde_json::json!({ "product": "search", "resources": [{ "id": "srch_1" }], "actions": { "read": "allow" } })).resources, Resources::Some(vec![Selector::Id { id: "srch_1".into(), index: None }]));
            assert_eq!(rule(serde_json::json!({ "product": "search", "resources": "*", "actions": { "read": "allow" } })).resources, Resources::All);
        }
    }
}
