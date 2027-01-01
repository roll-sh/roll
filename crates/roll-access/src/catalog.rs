//! Every control-plane route as one action on one product (docs/permissions.md, "Actions"), and
//! how to find the resource it's about. The gate matches a request's route pattern and method
//! here; a route with no row is the operator's alone (403 for every grant).
//!
//! A row names an exact route pattern, or a prefix ending in `/` that covers every pattern under
//! it (the longest prefix wins; an exact row beats any prefix). `crates/rolld/tests/auth.rs`
//! checks that every route rolld serves is classified or listed in [`OPERATOR_ONLY`].

use roll_auth::person_only;
use roll_auth::scope::Action;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeSet;

/// How the action is decided.
#[derive(Clone, Copy, Debug)]
pub enum Act {
    Is(Action),
    /// GET and HEAD read, DELETE deletes, the rest write.
    ByMethod,
    /// `deploy` when the path parameter is `production`, else `write`.
    ProductionIf(&'static str),
    /// Decided from the JSON body.
    Body(fn(&Value) -> Action),
    /// Decided from the raw body (NDJSON: search's bulk).
    Raw(fn(&[u8]) -> Action),
    /// A git push: from the ref updates at the start of its body (the evaluator reads them):
    /// `deploy` onto the default branch, `delete` for a ref deleted, else `write`.
    GitPush,
    /// The action pinned for the tool this path parameter names, on the upstream the row's target
    /// names (the MCP gateway, docs/mcp.md "Gateway"): `read`, `write` or `delete`, from the tool's
    /// annotations as the operator last reviewed them, or the stricter one the operator holds it
    /// at (`upstreams::Pinned::action`; the evaluator reads it). A tool that isn't pinned has no
    /// action, and the call is refused. The body is read too: a tool the operator gave a resource
    /// argument is called for that argument's value (`upstreams::Pinned::resource_value`), which
    /// goes under the tool in the resource's `index` (`create_issue:acme/site`).
    Pinned(&'static str),
}

/// What the request is about.
#[derive(Clone, Copy, Debug)]
pub enum Tgt {
    /// One resource, named by these path parameters joined with `/` (`owner`, `repo`), of `kind`
    /// (a [`crate::Resolver`] may map it to the resource rules name, e.g. a branch to its project).
    Param(&'static [&'static str], &'static str),
    /// A list of the product's resources: items are filtered by `id_field` (in `items`, or the
    /// answer itself when it's an array) for rules that name resources. An `id_field` starting
    /// with `/` is a JSON pointer into each item ([`list_item_id`]).
    List { items: Option<&'static str>, id_field: &'static str, kind: Option<&'static str> },
    /// A new resource. With a project-scoped rule the project comes from the path parameter
    /// `project`, or the `X-Roll-Project` header; the new resource (`id_field` of the answer)
    /// is then put in it, when `place` names its workspace kind.
    Create { project: Option<&'static str>, place: Option<&'static str>, id_field: &'static str },
    /// The product as a whole.
    Product,
    /// Any live grant (its own info, the MCP endpoint whose tools each make their own requests).
    AnyGrant,
}

/// Where the resource's environment comes from, besides its product's resolver.
#[derive(Clone, Copy, Debug)]
pub enum EnvFrom {
    None,
    Param(&'static str),
    Fixed(&'static str),
    /// A string field of the JSON body ([`body_field`]: `from.environment`), for a route whose path
    /// names no environment (secrets' shares' `from`). Without it the request is about every
    /// environment, as [`EnvFrom::None`]'s are.
    Body(&'static str),
}

/// A list item's id field ([`Tgt::List`]): a field of the item, or a JSON pointer into it.
pub fn list_item_id<'a>(item: &'a Value, id_field: &str) -> Option<&'a Value> {
    if id_field.starts_with('/') { item.pointer(id_field) } else { item.get(id_field) }
}

/// A field of a JSON body: dots name a field of an object in it (`from.path`).
pub fn body_field<'a>(body: &'a Value, field: &str) -> Option<&'a Value> {
    field.split('.').try_fold(body, |v, name| v.get(name))
}

/// What a request is besides, when its body raised its action ([`Row::raises`]).
#[derive(Clone, Copy, Debug)]
pub enum Raises {
    From(Action),
    /// As the body says; none when it does nothing else.
    By(fn(&[u8]) -> Option<Action>),
    /// The same of a JSON body.
    ByJson(fn(&Value) -> Option<Action>),
}

#[derive(Clone, Copy, Debug)]
pub struct Row {
    /// `GET`, `POST`, … or `*` for any.
    pub method: &'static str,
    pub route: &'static str,
    pub product: &'static str,
    pub act: Act,
    pub target: Tgt,
    pub env: EnvFrom,
    /// The query parameter carrying a path inside the resource (secrets' folders): `/` without it.
    pub path_query: Option<&'static str>,
    /// Fields of the answer that are credentials: replaced unless the grant may `reveal`.
    pub reveals: &'static [&'static str],
    /// Fields of the request's JSON body (not its answer: that's [`Row::reveals`]) that can hold a
    /// value (apps' saved `query`): the access audit keeps only their length (`[redacted, N
    /// bytes]`), and so does every place an approval leaves roll (a chat card); the approval
    /// itself keeps them whole for the person deciding in the dashboard, and its request hash
    /// binds the exact text ([`crate::redact`]).
    pub redacts_body: &'static [&'static str],
    /// Where the request names another environment of the same resource whose values it copies
    /// (apps' `variables_from`, secrets' promote `?from=`): it also needs `reveal` there.
    pub copies_from: Option<CopyFrom>,
    /// The path parameter naming indices of the resource (search's `{index}`): rules can grant
    /// some indices of it (`{"id": "cl_1", "index": "logs-*"}`). An upstream MCP server's `{tool}`
    /// too: some of its tools (`{"id": "mcpu_1", "index": "search,get_*"}`).
    pub index: Option<&'static str>,
    /// What goes before [`Row::index`]'s value to make the index's name (search's judgment
    /// lists: `{name}` is index `roll-judgments-<name>`). Without a [`Row::index`] it's the whole
    /// name: a route about one part that's always called the same ([`Row::part`]).
    pub index_prefix: &'static str,
    /// The product answers only what the caller's grant reaches per environment and path (secrets'
    /// health and leak scan): rules limited to some environments or paths match it too.
    pub filters_itself: bool,
    /// The product answers only the indices the grant reaches (`roll_auth::scope::Resource::filters_index`).
    /// On a list (the MCP gateway's upstreams): an item a rule reaches in some indices only stays
    /// in the answer, and the product leaves out of it what the grant doesn't reach there.
    pub filters_index: bool,
    /// A request under `…/environments/{env}/secrets/{key}` is about that one secret key
    /// ([`secret_key_in`] reads it from the request's path, never from a parameter's name): rules
    /// limited to some keys (`keys: ["STRIPE_KEY"]`) reach it when it's one of theirs.
    pub secret_key: bool,
    /// The product answers, or writes, only the keys the grant reaches, asking `Grant::allows` with
    /// each one's key (`roll_auth::scope::Resource::filters_keys`): a folder's list and values.
    pub filters_keys: bool,
    /// Other resources whose credentials the request hands to this one (apps' links put a
    /// database's address and password in a service's variables): it also needs `reveal` on each.
    pub lends: Option<Lend>,
    /// A request header that makes it `admin` when it's `1` (apps' `X-Roll-Override`: going past
    /// a deploy freeze the team set is a person's call, never a deploy token's).
    pub admin_if: Option<&'static str>,
    /// A stronger action the product may use within this route when the grant allows it (Postgres
    /// SQL as the database's superuser only for a grant that may `admin` the endpoint): the gate
    /// asks it quietly, never refusing for it, and says yes with `roll_auth::Capable`.
    pub capable: &'static [Action],
    /// A create whose project its JSON body names (this top-level field), beside or instead of
    /// `X-Roll-Project`: the gate decides it by that project, and refuses a body and a header
    /// that name two (previews' `project`).
    pub project_in_body: Option<&'static str>,
    /// A secrets folder its JSON body names (this field, [`body_field`]; absent is `/`), as
    /// [`path_query`](Row::path_query) is one its query names: the folder the product reads. On a
    /// row whose environment is the body's ([`EnvFrom::Body`]), only beside that environment.
    pub path_body: Option<&'static str>,
    /// Its body is a JSON array (secrets' imports), not the object every other row decided from its
    /// body reads by field name.
    pub array_body: bool,
    /// More actions its body needs beside the row's (a `.env` import that replaces: delete, and the
    /// write it also does).
    pub needs_too: Option<fn(&Value) -> Vec<Action>>,
    /// Decided by a person's standing rules only (docs/members-v1-1.md, D16): a time-boxed
    /// elevation does the work, and never decides for others (a review, an accept, a fork's run).
    pub standing: bool,
    /// A person's own call (a second pair of eyes): only their signed-in session decides it, never a
    /// token of any kind (their own, `roll login`'s, an agent's or a workload's), as roll-access's
    /// approvals are. The operator's token isn't decided here, and keeps what it does.
    pub session_only: Option<SessionOnly>,
    /// A JSON body field whose presence makes it `admin` (apps' `freeze`: setting or lifting a
    /// freeze is the same call as going past one).
    pub admin_if_field: Option<&'static [&'static str]>,
    /// The action it also is when its body makes it `admin` ([`Act::Body`]) or `delete`: a landing
    /// past the rules is a landing still, a bulk with one deleting line writes the others. What a
    /// header or a field raised is told without it ([`Row::raised`]).
    pub raises: Option<Raises>,
    /// Another product's resource the route also writes, as the caller, beside its own (apps'
    /// deploys move a service's variables into its roll secrets folder). That product decides the
    /// write itself with the caller's grant where it happens, never the gate: `/check` and the
    /// what-if name it (`also`, [`crate::decide::Also`]) and decide nothing by it.
    pub writes_too: Option<WritesToo>,
    /// A list read that never holds or asks (the MCP registry, which clients poll): where the
    /// grant's rules would ask about it, it answers only the items they allow outright, and
    /// anything else that would ask (an agent's policy, a quota, unusual use) refuses or lets it
    /// through instead. Clients don't make a person approve a poll.
    pub never_asks: bool,
    /// How the same request only reads (Postgres SQL's `"read_only": true`), when its body decides
    /// between reading and writing: a grant that may read there but not what was asked is told to
    /// send that, never offered the write (docs/permissions.md, "Postgres SQL").
    pub reads_with: Option<ReadsWith>,
    /// A person's own act in the product (roll code's comments, reactions, stars, follows and
    /// release watches: `roll_auth::person_only`), which the product refuses to a grant with no
    /// person behind it (a token the operator made) whatever it allows. The gate refuses that grant
    /// first, with the product's own 403 (`not_a_person` and this text), so roll's policy never asks
    /// a person to approve a call that can't run.
    pub refuses_without_person: Option<&'static str>,
    /// What the call does, when the flow guard holds it once an agent's token read outside text,
    /// whatever the policy's `flow_guard_acts` (docs/mcp.md, "Flow guard"): it changes what an
    /// agent is told on every later turn (a bot's instructions), so words an agent just read can't
    /// become its standing orders. roll code's own MCP server holds the same routes
    /// (`code_control::mcp_flow::HELD`; rolld's tests keep them equal).
    pub flow_holds: Option<&'static str>,
    /// What its JSON body makes public, when it does (a roll code repo or bot made without
    /// `visibility: private`, or changed to `public`: `roll_auth::mcp::makes_public`): the flow
    /// guard counts the request as a write to something public (docs/mcp.md, "Flow guard").
    /// Only `visibility` is read, never the body's text.
    pub publishes: Option<(&'static str, Makes)>,
    /// A storage bucket's change whose body may set its bucket policy (`policy`): the flow guard
    /// asks storage (rolld's `bucket-policy` check) whether that policy would let anyone outside
    /// the bucket's own account read it, and counts the request as sending data out when it would
    /// (another account on the same roll is another tenant). A policy allowing anyone is
    /// [`Row::publishes`]' already, from the body alone. Fails closed.
    pub bucket_policy: bool,
    /// Where its request's text lands when that can be somewhere anyone reads whatever the body's
    /// `visibility` (a bot session on a public repo's issue, a public bot's profile, a status page,
    /// people outside roll): the flow guard counts the request as sending data out when the place
    /// is public (docs/mcp.md, "Flow guard"). roll code's own MCP server finds the same places
    /// (`code_control::mcp_flow`), and roll-mcp marks a tool on an [`Lands::Out`] row open-world.
    pub lands: Option<Lands>,
    /// roll apps' deploy of a service to one of its environments: one that carries nothing the
    /// agent wrote, to an environment that isn't protected and follows its repo's default branch,
    /// isn't data going out when everything private the agent read came from that service
    /// (docs/mcp.md, "Flow guard", "A service's own deploy"; [`crate::flow::OWN_DEPLOY_FIELDS`]).
    pub own_deploy: bool,
    /// The body field naming a URL the caller chose that the route fetches (a plan's or an
    /// import's public Git repository): what's in it reaches whoever serves it, so the flow guard
    /// counts the request as data going out whatever its action (`evaluate::egress`).
    pub fetches: Option<&'static str>,
    /// A create whose product makes the resource unprotected (a Redis database: its own
    /// `protected` mark starts off, and a body asking for it is `admin`): a rule limited to
    /// unprotected resources (a developer's default, docs/members.md) may make it
    /// (`Target::Create`'s `unprotected`).
    pub makes_unprotected: bool,
    /// How it takes something out of a project, or changes the name an entry knows it by: held when
    /// a guardrail names it there (docs/permissions.md, "Guardrails"; `crate::takes_out`).
    pub takes_out: Option<TakesOut>,
}

/// A route that moves something out of a project ([`Row::takes_out`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TakesOut {
    /// A canvas's `…/resources/{kind}/{ref}`: put on it (off another), or taken off it.
    Card,
    /// `…/homes/{kind}/{ref}`: at home in another project.
    Home,
    /// The project itself, with everything in it.
    Project,
    /// A service to the project the body names, or an offered one (`{tid}`) accepted.
    Service,
    /// A repo to another owner (`owner`) or another name (`name`).
    Repo,
    /// An org's `name`, which its repos carry.
    OrgName,
}

/// Where a request's text lands ([`Row::lands`]). Only targets and visibility are read, never the
/// body's text.
#[derive(Clone, Copy, Debug)]
pub enum Lands {
    /// A bot session on the change or issue the body's `subject` (`{kind, id}`) names: public when
    /// its repo is (resolvers `change`/`work`, then `public-repo`).
    Subject,
    /// The bot session the path's `{id}` names: public when its subject's repo is (resolver
    /// `bot-session`, then `public-repo`).
    Session,
    /// The bot the path's `{owner}/{handle}` names, when the body sets what anyone reads of it
    /// (`roll_auth::mcp::PUBLIC_BOT_FIELDS`): public when the bot is (resolver `public-bot`).
    BotProfile,
    /// The storage bucket the path's `{name}` names, when anyone outside its own storage account
    /// may read it now (resolver `public-bucket`: its `public` flag, a policy or ACL that names
    /// anyone or another account; one roll can't check counts).
    Bucket,
    /// The change of the preview the path's `{id}` names (a comment or a work item on it): public
    /// when its repo is (resolvers `preview-repo`, then `public-repo`).
    Preview,
    /// Always somewhere anyone reads, or people outside roll: in words.
    Out(&'static str),
    /// Outside roll when the body says so (where it sends, never its text): in words.
    OutWhen(&'static str, Makes),
    /// Outside roll when the body says so, as [`Lands::OutWhen`]; otherwise a write to the bucket
    /// the path's `{name}` names, as [`Lands::Bucket`] (a presigned GET is anyone's who holds the
    /// link; a presigned PUT writes to the bucket).
    BucketOr(&'static str, Makes),
    /// Out of roll when the body says so: where, in words (an automation with a step that sends
    /// data out of roll, `roll_auth::mcp::automation_sends_out`). Only the body's targets and kinds
    /// are read, never its text.
    OutIf(fn(&Value) -> Option<String>),
}

/// Whether a request's JSON body makes something public ([`Row::publishes`]).
pub type Makes = fn(&Value) -> bool;

/// The read form of a request whose body decides its action ([`Row::reads_with`]).
#[derive(Clone, Copy, Debug)]
pub struct ReadsWith {
    /// The body field that makes it a read, set to `true`.
    pub field: &'static str,
    /// How a person and an agent send it, for the refusal.
    pub how: &'static str,
}

/// What a route writes as the caller in another product ([`Row::writes_too`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritesToo {
    /// roll apps' env store (docs/apps/README.md, "roll secrets as the env store"): `write` on the
    /// route's service's own roll secrets folder (`/services/<id>`) in the route's environment, on
    /// the service's project. Refused there, the variables stay roll apps' own and the route goes on.
    ServiceFolder,
}

/// A row only a person's session decides ([`Row::session_only`]).
#[derive(Clone, Copy, Debug)]
pub struct SessionOnly {
    /// What the call is, for the refusal: "{what} needs your signed-in session".
    pub what: &'static str,
    /// Where the person does it in the dashboard (`{param}`s from the route's), answered as `url` so
    /// a tool or an agent can hand it to them.
    pub page: &'static str,
}

impl SessionOnly {
    /// The dashboard page, its `{param}`s filled from the request's path parameters.
    pub fn url(&self, web: &str, params: &[(String, String)]) -> String {
        let mut page = self.page.to_string();
        for (k, v) in params {
            let v: String = v.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).collect();
            page = page.replace(&format!("{{{k}}}"), &v);
        }
        format!("{web}{page}")
    }
}

/// Where a request names other resources it hands to this one ([`Row::lends`]).
#[derive(Clone, Copy, Debug)]
pub enum Lend {
    /// Two path parameters, the kind and the ref, of a link: `reveal` on it.
    Path(&'static str, &'static str),
    /// What the JSON body names, each with the action it needs there.
    Each(fn(&Value) -> Vec<Lent>),
    /// As [`Lend::Each`], of the row's own product: a topic a message is published to. It's asked
    /// about beside the product as a whole, so a guardrail on that topic holds there too.
    Own(fn(&Value) -> Vec<Lent>),
    /// As [`Lend::Own`], named by the path and [`roll_auth::tasks::QUEUE_HEADER`] instead of the
    /// body, which can be anything ([`Row::read_headers`]).
    OwnPath(fn(&[(String, String)]) -> Vec<Lent>),
}

/// Another resource a request hands to this one, as an apps link kind names it, and the action
/// that needs there.
#[derive(Clone, Debug, PartialEq)]
pub struct Lent {
    pub kind: String,
    pub r#ref: String,
    pub action: Action,
    /// Kind `secret` only: the folder (environment, path) of a roll secret the route writes as the
    /// caller, whose `ref` is its workspace project ("" for the one the route's own resource is on,
    /// as the route picks it). `None` on a `secret`: a folder roll secrets can't name, refused.
    pub folder: Option<(String, String)>,
    /// Kind `secret` only: the one key it lends, when the body names it (an approval card says it).
    pub key: Option<String>,
}

/// Apps' `links: [{kind, ref}]`: each linked resource's credentials go to the service (reveal).
/// An entry that isn't `{kind, ref}` names a kind roll doesn't know, so it's refused.
fn apps_links(b: &Value) -> Vec<Lent> {
    items(b, &LINKS).take(PAST_NAMED).map(|l| Lent { kind: l["kind"].as_str().unwrap_or("").into(), r#ref: l["ref"].as_str().unwrap_or("").into(), action: Action::Reveal, folder: None, key: None }).collect()
}

/// The queues, topics, schedules and functions roll tasks keeps, by the name a request gives one.
fn tasks_named(kind: &str, name: Option<&str>) -> Option<Lent> {
    name.map(|n| Lent { kind: kind.into(), r#ref: n.into(), action: Action::Write, folder: None, key: None })
}

/// The topic and the queue one message is published to. Names are taken as they're sent, as roll
/// tasks looks them up: `Orders` is another topic than `orders`.
fn tasks_message(m: &Value) -> Vec<Lent> {
    let text = |k: &str| m.get(k).and_then(Value::as_str);
    tasks_named("tasks-topic", text("topic")).into_iter().chain(tasks_named("tasks-queue", text("queue"))).collect()
}

/// Every topic and queue of a batch, each once: one it may not publish to refuses all of it. A
/// batch over the limit is refused by roll tasks, whatever it names.
fn tasks_batch(b: &Value) -> Vec<Lent> {
    let messages = b.as_array().filter(|l| l.len() <= roll_auth::tasks::MAX_BATCH).map(Vec::as_slice).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    messages.iter().flat_map(tasks_message).filter(|l| seen.insert((l.kind.clone(), l.r#ref.clone()))).collect()
}

/// What a schedule publishes to on every fire, the function it starts, and its own id when the
/// request picks one.
fn tasks_schedule(b: &Value) -> Vec<Lent> {
    let text = |k: &str| b.get(k).and_then(Value::as_str);
    let mut out = tasks_message(inside(b, &SCHEDULED));
    out.extend(tasks_named("tasks-function", text("function")));
    out.extend(tasks_named("tasks-schedule", text("id")));
    out
}

/// The topic a raw publish's path names (none for an address) and the queue its header does.
fn tasks_destination(params: &[(String, String)]) -> Vec<Lent> {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let topic = get("destination").and_then(roll_auth::tasks::topic_in_path);
    tasks_named("tasks-topic", topic).into_iter().chain(tasks_named("tasks-queue", get(roll_auth::tasks::QUEUE_HEADER))).collect()
}

/// A roll secret a search route writes once as the caller, named by the body's
/// `secret: {environment, key, path?, project?}` (a rotated admin password is stored there). Its
/// environment and path as roll secrets takes them (`names::slug`, `names::path`): anything else,
/// a pattern like `prod*` included, names no folder and is refused, since an approval of it would
/// be remembered as a wildcard. Not for a secret a product keeps following (an inference
/// endpoint's key, a `roll://` reference): that's re-checked as its maker at every use, so only a
/// reveal allowed outright stands.
fn search_secret_write(b: &Value) -> Vec<Lent> {
    let s = inside(b, &STORED_IN);
    let Some(env) = s["environment"].as_str() else { return Vec::new() };
    let path = secret_path(s["path"].as_str().unwrap_or(""));
    let folder = path.filter(|_| roll_secrets_ref::is_slug(env)).map(|p| (env.to_string(), p));
    // Named on the approval card: only a key as roll secrets names one.
    let key = s["key"].as_str().filter(|k| roll_secrets_ref::is_key(k)).map(str::to_string);
    vec![Lent { kind: "secret".into(), r#ref: s["project"].as_str().unwrap_or("").into(), action: Action::Write, folder, key }]
}

/// The one secret key a request's path is about (`/v1/secrets/projects/{project}/environments/{env}/secrets/{key}…`),
/// as roll secrets names keys: what an approval of it remembers (`keys: [key]`), never the folder.
pub fn secret_key_in(path: &str) -> Option<String> {
    let segs: Vec<&str> = path.split('?').next().unwrap_or(path).trim_start_matches('/').split('/').collect();
    match segs.as_slice() {
        ["v1", "secrets", "projects", _, "environments", _, "secrets", key, ..] => Some(decode(key)).filter(|k| roll_secrets_ref::is_key(k)),
        _ => None,
    }
}

/// A folder as roll secrets' `names::path` normalizes it, or `None` where it refuses it (one
/// function for both: [`roll_secrets_ref::folder`]).
pub(crate) fn secret_path(p: &str) -> Option<String> {
    roll_secrets_ref::folder(p)
}

/// A worker's `run.scale.stream`, `run.scale.vhost` or `run.scale.redis`: apps reads that stream
/// group's lag, that vhost's queue's depth, or a queue's length in that Redis, for it (read on the
/// stream, queue or Redis).
fn apps_scale(b: &Value) -> Vec<Lent> {
    let lent = |kind: &str, field: &str| inside(b, &SCALE)[field].as_str().map(|s| Lent { kind: kind.into(), r#ref: s.into(), action: Action::Read, folder: None, key: None });
    lent("stream", "stream").into_iter().chain(lent("queue", "vhost")).chain(lent("redis", "redis")).collect()
}

/// A web service's `run.push`: apps reads each stream for it as a consumer group (read on it), and
/// appends a record its app keeps refusing to a dead-letter topic there (write, for a rule with
/// one).
fn apps_push(b: &Value) -> Vec<Lent> {
    items(b, &PUSH)
        .filter_map(|r| {
            let s = r.get("stream").and_then(Value::as_str)?;
            let action = if r.get("dead_letter").is_some_and(|d| !d.is_null()) { Action::Write } else { Action::Read };
            Some(Lent { kind: "stream".into(), r#ref: s.into(), action, folder: None, key: None })
        })
        .take(PAST_NAMED)
        .collect()
}

/// A drain into a roll storage bucket (`bucket`): apps mints a key that writes there for it.
fn apps_drain_bucket(b: &Value) -> Vec<Lent> {
    b.get("bucket").and_then(Value::as_str).map(|r| Lent { kind: "bucket".into(), r#ref: r.into(), action: Action::Write, folder: None, key: None }).into_iter().collect()
}

/// A domain's DNS token (`cloudflare_token`, or `digitalocean_token` when `provider` says so), a
/// `roll://` reference apps reads once as the caller to write the records (roll secrets'
/// `use_once`, nothing kept; each provider's under its own use id, `apps.dns` and
/// `apps.dnsdigitalocean`, so a sensitive key opted in for one host is never sent to the other):
/// reveal on its folder, so an `ask` there is an approval naming it.
/// Its project is the one the reference names, else the service's. Anything else lends nothing:
/// apps refuses it before reading anything (400, "a reference, never the token"), and the keyless
/// providers (`route53`, `clouddns`) read no secret at all.
fn apps_dns_token(b: &Value) -> Vec<Lent> {
    // The field apps reads for the provider named (none named: Cloudflare), never another's.
    let field = match b.get("provider") {
        None | Some(Value::Null) => "cloudflare_token",
        Some(p) => match p.as_str() {
            Some("cloudflare") => "cloudflare_token",
            Some("digitalocean") => "digitalocean_token",
            _ => return Vec::new(),
        },
    };
    let Some(Ok(Some(r))) = b.get(field).and_then(Value::as_str).map(roll_secrets_ref::Reference::parse) else { return Vec::new() };
    vec![Lent { kind: "secret".into(), r#ref: r.project.unwrap_or_default(), action: Action::Reveal, folder: Some((r.env, r.path)), key: Some(r.key) }]
}

/// The roll code repos the body names, which apps reads for the caller (`repo` for a plan or an
/// import, `source.repo` for a service built from one, `build.submodule_repos` its private
/// submodules come from): read on each, so a token can't learn a repo's stack, head or roll.toml,
/// or build and run its code, without being allowed to read it.
fn apps_repo(b: &Value) -> Vec<Lent> {
    let source = inside(b, &SOURCE);
    let from_source = source["repo"].as_str().filter(|_| source["kind"] == "repo");
    let subs = inside(b, &BUILD).get("submodule_repos").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).take(PAST_NAMED);
    b.get("repo").and_then(Value::as_str).or(from_source).into_iter().chain(subs).map(|r| Lent { kind: "repo".into(), r#ref: r.into(), action: Action::Read, folder: None, key: None }).collect()
}

/// A new service: its links, its scaling and pushed streams and the repo it's built from.
fn apps_create_lends(b: &Value) -> Vec<Lent> {
    let mut out = apps_links(b);
    out.extend(apps_scale(b));
    out.extend(apps_push(b));
    out.extend(apps_repo(b));
    out
}

/// A service's settings: its scaling and pushed streams and, when its source changes, the repo.
fn apps_patch_lends(b: &Value) -> Vec<Lent> {
    let mut out = apps_scale(b);
    out.extend(apps_push(b));
    out.extend(apps_repo(b));
    out
}

/// A search cluster made as a branch of `parent` (a body field, unlike `…/{id}/branches`): it
/// copies the parent's indices, so it needs what branching there does, `write` on the parent.
fn search_parent(b: &Value) -> Vec<Lent> {
    b.get("parent").and_then(Value::as_str).map(|p| Lent { kind: "search".into(), r#ref: p.into(), action: Action::Write, folder: None, key: None }).into_iter().collect()
}

/// A search API key's action, by what the key may do: `reveal` for a `read` key; `write` for an
/// `append` one, which adds documents; `delete` for a `data` key, whose role manages indices and lifecycle policies (it deletes indices, runs
/// delete-by-query, sets ILM); `admin` for an `admin` one, the default, or anything else (it fails
/// closed). Each answers the key, so search asks `reveal` too (the row's `capable`).
fn search_key_action(b: &Value) -> Action {
    match b.get("access").and_then(Value::as_str) {
        Some("read") => Action::Reveal,
        // An `otel` key adds documents to OpenTelemetry's data streams and reads nothing.
        Some("append" | "otel") => Action::Write,
        Some("data") => Action::Delete,
        _ => Action::Admin,
    }
}

/// A search cluster linked as another's remote (`cluster`): roll issues a cross-cluster API key
/// of it, so the link needs `admin` on it too, as making its keys does.
fn search_remote(b: &Value) -> Vec<Lent> {
    b.get("cluster").and_then(Value::as_str).map(|p| Lent { kind: "search".into(), r#ref: p.into(), action: Action::Admin, folder: None, key: None }).into_iter().collect()
}

/// The roll Postgres project a search connector reads (`project`): `reveal` on it, since roll makes
/// a role there that reads every table for the cluster. A body without one lends nothing, and
/// search refuses it before anything is made.
fn search_postgres_link(b: &Value) -> Vec<Lent> {
    b.get("project").and_then(Value::as_str).map(|p| Lent { kind: "postgres".into(), r#ref: p.into(), action: Action::Reveal, folder: None, key: None }).into_iter().collect()
}

/// What an apps link's kind is, as a rule names it: its product and the resource kind its ids are.
pub fn link_target(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "postgres" => ("postgres", "postgres-project"),
        "redis" => ("redis", "database"),
        "bucket" => ("storage", "bucket"),
        "stream" => ("streams", "stream"),
        "queue" => ("queues", "vhost"),
        "nosql" => ("nosql", "nosql-database"),
        "sqlite" => ("sqlite", "sqlite-database"),
        "mysql" => ("mysql", "mysql-database"),
        "search" => ("search", "cluster"),
        // A tasks tenant: an API key of the link's own and its signing keys.
        "tasks" => ("tasks", "tasks"),
        // Another service's URLs: no credential, but held to the same `reveal` as the rest.
        "service" => ("apps", "service"),
        // Not a link: a repo apps reads (`apps_repo`).
        "repo" => ("code", "repo"),
        // Nor these: what a publish or a schedule names (`tasks_message`).
        "tasks-queue" => ("tasks", "tasks-queue"),
        "tasks-topic" => ("tasks", "tasks-topic"),
        "tasks-schedule" => ("tasks", "tasks-schedule"),
        "tasks-function" => ("tasks", "tasks-function"),
        _ => return None,
    })
}

/// The route that reads a lent resource of a product people aren't members of (`kind` as
/// [`link_target`] names it): what `Access::acting_may` asks for a person about it, as their own
/// request there would be decided. `None`: a kind with no such route here, or a `ref` that isn't
/// one plain name of it (`owner/name` for a repo), so it can't stand for another path.
pub fn lent_read_route(kind: &str, r#ref: &str) -> Option<String> {
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && s != "." && s != "..";
    match kind {
        "repo" => {
            let (owner, name) = r#ref.split_once('/')?;
            (plain(owner) && plain(name)).then(|| format!("/v1/code/repos/{owner}/{name}"))
        }
        _ => None,
    }
}

/// Where a copying request names the environment it copies from.
#[derive(Clone, Copy, Debug)]
pub enum CopyFrom {
    /// A top-level string field of the JSON body.
    Body(&'static str),
    /// A query parameter.
    Query(&'static str),
    /// Each `(environment, path)` the JSON body lists (`None`: the request's own path).
    Each(fn(&Value) -> Sources),
}

/// Environments (and paths inside them, `None`: the request's own) a request copies from.
pub type Sources = Vec<(String, Option<String>)>;

/// A field of a body whose own fields the gate reads, on the routes that do. It's read through
/// [`inside`] or [`items`] alone, and [`Row::check_body`] holds its shape there, so one of another
/// shape is refused and never read as left out.
pub(crate) struct Inside {
    at: &'static [&'static str],
    list: bool,
    routes: &'static [&'static str],
}

const fn object_at(at: &'static [&'static str], routes: &'static [&'static str]) -> Inside {
    Inside { at, list: false, routes }
}

/// A list of objects.
const fn objects_at(at: &'static [&'static str], routes: &'static [&'static str]) -> Inside {
    Inside { at, list: true, routes }
}

const APPS_NEW: &[&str] = &["/v1/apps/services", "/v1/apps/projects/{project}/services"];
const APPS_RUN: &[&str] = &["/v1/apps/services", "/v1/apps/projects/{project}/services", "/v1/apps/services/{id}"];
const APPS_REPO: &[&str] = &["/v1/apps/services", "/v1/apps/projects/{project}/services", "/v1/apps/services/{id}", "/v1/apps/plan", "/v1/apps/import"];
const BUCKET: &[&str] = &["/v1/storage/buckets/{name}"];

static SOURCE: Inside = object_at(&["source"], APPS_REPO);
static BUILD: Inside = object_at(&["build"], APPS_REPO);
static RUN: Inside = object_at(&["run"], APPS_RUN);
static SCALE: Inside = object_at(&["run", "scale"], APPS_RUN);
static PUSH: Inside = objects_at(&["run", "push"], APPS_RUN);
static LINKS: Inside = objects_at(&["links"], APPS_NEW);
static WEBSITE: Inside = object_at(&["website"], BUCKET);
static ACCESS_BLOCK: Inside = object_at(&["public_access_block"], BUCKET);
static NOTIFICATIONS: Inside = objects_at(&["notifications", "configurations"], BUCKET);
static REPLICATION: Inside = objects_at(&["replication", "rules"], BUCKET);
static STREAM_SETTINGS: Inside = object_at(&["settings"], &["/v1/streams/{s}"]);
static TOPIC_CONFIGS: Inside = object_at(&["configs"], &["/v1/streams/{s}/topics/{t}"]);
/// What a schedule publishes on every fire.
static SCHEDULED: Inside = object_at(&["publish"], &["/v1/tasks/schedules", "/v1/tasks/schedules/{id}"]);
static MASKING: Inside = object_at(&["masking"], &["/v1/previews/projects/{project}/settings"]);
static STORED_IN: Inside = object_at(&["secret"], &["/v1/search/clusters/{id}/password"]);
/// Read by [`EnvFrom::Body`] and [`Row::path_body`], as `from.environment` and `from.path`.
static SHARED_FROM: Inside = object_at(&["from"], &["/v1/secrets/projects/{project}/shares"]);
static NEW_REPO: Inside = object_at(&["repo"], &["/v1/code/agents/{owner}/machines/{machine}/projects"]);
pub(crate) static SUBJECT: Inside = object_at(&["subject"], &["/v1/code/agents/{owner}/bots/{handle}/sessions"]);
/// Several statements of one query, as a transaction.
static STATEMENTS: Inside = objects_at(&["statements"], &["/v1/sqlite/databases/{id}/query", "/v1/mysql/databases/{id}/query"]);
/// A pinned tool's ([`Act::Pinned`]).
static ARGUMENTS: Inside = object_at(&["arguments"], &["/v1/mcp/upstreams/{id}/tools/{tool}/call"]);

/// Each of them: what [`Row::check_body`] holds (a test counts them).
static INSIDE: [&Inside; 20] = [
    &SOURCE,
    &BUILD,
    &RUN,
    &SCALE,
    &PUSH,
    &LINKS,
    &WEBSITE,
    &ACCESS_BLOCK,
    &NOTIFICATIONS,
    &REPLICATION,
    &STREAM_SETTINGS,
    &TOPIC_CONFIGS,
    &SCHEDULED,
    &MASKING,
    &STORED_IN,
    &SHARED_FROM,
    &NEW_REPO,
    &SUBJECT,
    &STATEMENTS,
    &ARGUMENTS,
];

/// What a body has at `field`, null when it's left out.
pub(crate) fn inside<'a>(b: &'a Value, field: &Inside) -> &'a Value {
    field.at.iter().fold(b, |v, name| &v[*name])
}

/// The objects a body lists at `field`.
fn items<'a>(b: &'a Value, field: &Inside) -> impl Iterator<Item = &'a Value> {
    inside(b, field).as_array().into_iter().flatten()
}

impl Inside {
    /// Whether what a body has there, and on the way there, is what's read (or null, or left out).
    fn fits(&self, b: &Value) -> bool {
        let mut v = b;
        for name in self.at {
            if !v.is_object() {
                return v.is_null();
            }
            v = &v[*name];
        }
        v.is_null() || if self.list { objects(v) } else { v.is_object() }
    }
}

/// Whether `list` holds objects only.
fn objects(list: &Value) -> bool {
    list.as_array().is_some_and(|l| l.iter().all(Value::is_object))
}

/// A word a product reads into an enum, in both forms its parser takes.
fn word(v: &Value) -> Option<&str> {
    v.as_str().or_else(|| v.as_object().filter(|o| o.len() == 1)?.iter().find(|(_, v)| v.is_null()).map(|(k, _)| k.as_str()))
}

/// So many links, repos to build with or folders to import from a request names at most: more than any product takes at once
/// (roll secrets 20 imports, roll apps 32 submodules).
pub(crate) const MAX_NAMED: usize = 100;
/// What is read of a longer list: enough to see that it's too long ([`Row::check_body`] refuses it). It counts what names something:
/// a list is never cut before that, or what comes after it would be let through unseen.
const PAST_NAMED: usize = MAX_NAMED + 1;

impl Row {
    /// Whether the gate reads the request's body before it decides: for what the row is about and
    /// does ([`Row::needs_body`]), or for what it needs beside that ([`Row::needs_too`]).
    pub fn reads_body(&self) -> bool {
        self.needs_body() || self.needs_too.is_some()
    }

    pub fn needs_body(&self) -> bool {
        matches!(self.takes_out, Some(TakesOut::Service | TakesOut::Repo | TakesOut::OrgName)) || self.publishes.is_some() || self.fetches.is_some() || matches!(self.lands, Some(Lands::Subject | Lands::BotProfile | Lands::OutIf(_) | Lands::OutWhen(..) | Lands::BucketOr(..))) || self.admin_if_field.is_some() || self.project_in_body.is_some() || self.path_body.is_some() || matches!(self.env, EnvFrom::Body(_)) || matches!(self.act, Act::Body(_) | Act::Raw(_) | Act::Pinned(_)) || matches!(self.copies_from, Some(CopyFrom::Body(_) | CopyFrom::Each(_))) || matches!(self.lends, Some(Lend::Each(_) | Lend::Own(_)))
    }

    /// Whether the path alone says what it's about: no part of that is in the body.
    pub(crate) fn path_decides(&self) -> bool {
        matches!(self.target, Tgt::Param(..)) && !matches!(self.env, EnvFrom::Body(_)) && self.path_body.is_none() && self.project_in_body.is_none() && !matches!(self.act, Act::Pinned(_) | Act::GitPush)
    }

    /// Whether what it names beside its target is its own product's ([`Lend::Own`]), so nothing of
    /// another's decides it.
    pub fn names_own(&self) -> bool {
        matches!(self.lends, Some(Lend::Own(_) | Lend::OwnPath(_)))
    }

    /// Whether one request names many of its own product's (a batch): its audit row names them
    /// together ([`crate::audit::names`]), never one row each.
    pub fn names_many(&self) -> bool {
        self.array_body && self.names_own()
    }

    /// `params` with what a header names, for a row that decides by it ([`Lend::OwnPath`]).
    pub fn read_headers(&self, headers: &axum::http::HeaderMap, params: &mut Vec<(String, String)>) {
        if let (Some(Lend::OwnPath(_)), Some(queue)) = (self.lends, roll_auth::tasks::queue_in_headers(headers)) {
            params.push((roll_auth::tasks::QUEUE_HEADER.into(), queue.into()));
        }
    }

    /// Whether a JSON body has the shape this row decides from: an object (an array of them where
    /// the row says so), and an [`Inside`] of this route's as it's read; and names no more than [`MAX_NAMED`] others.
    pub fn check_body(&self, body: Option<&Value>) -> Result<(), String> {
        let Some(b) = body.filter(|_| self.reads_json()) else { return Ok(()) };
        if self.array_body && b.is_array() {
            if !objects(b) {
                return Err("the body is a JSON array of objects".into());
            }
        } else if !b.is_object() {
            return Err(if self.array_body { "the body is a JSON array of objects" } else { "the body is a JSON object" }.into());
        }
        match INSIDE.iter().find(|f| f.routes.contains(&self.route) && !f.fits(b)) {
            Some(f) => Err(format!("{} is {}", f.at.join("."), if f.list { "a list of objects" } else { "an object" })),
            None if self.names(b) > MAX_NAMED => Err(format!("the body names more than {MAX_NAMED} other resources")),
            None => Ok(()),
        }
    }

    /// How many resources beside its own a body names, each of which is looked up. (Not its own product's: roll tasks' batch has a
    /// limit of its own.)
    fn names(&self, b: &Value) -> usize {
        let lent = match self.lends {
            Some(Lend::Each(f)) => f(b).len(),
            _ => 0,
        };
        lent + match self.copies_from {
            Some(CopyFrom::Each(f)) => f(b).len(),
            _ => 0,
        }
    }

    /// Whether its body is JSON to the gate, not commands or a push it reads as bytes.
    pub(crate) fn reads_json(&self) -> bool {
        !matches!(self.act, Act::Raw(_) | Act::GitPush)
    }

    /// The environment its JSON body names ([`EnvFrom::Body`]), as the product reads it: a string.
    pub fn env_in_body(&self, body: Option<&Value>) -> Option<String> {
        let EnvFrom::Body(field) = self.env else { return None };
        body.and_then(|b| body_field(b, field)).and_then(Value::as_str).map(str::to_string)
    }

    pub fn action(&self, method: &str, params: &[(String, String)], body: Option<&Value>) -> Action {
        match self.act {
            Act::Is(a) => a,
            Act::ByMethod => match method {
                "GET" | "HEAD" | "OPTIONS" => Action::Read,
                "DELETE" => Action::Delete,
                _ => Action::Write,
            },
            Act::ProductionIf(p) => {
                if params.iter().any(|(k, v)| k == p && v == "production") { Action::Deploy } else { Action::Write }
            }
            Act::Body(f) => f(body.unwrap_or(&Value::Null)),
            // Without the bytes (a dry run), the strongest it can be; the evaluator reads them.
            Act::Raw(_) => Action::Delete,
            // The strongest it can be; the evaluator reads its commands (`git_push`).
            Act::GitPush => Action::Deploy,
            // The strongest a pinned tool can be; the evaluator reads the pin.
            Act::Pinned(_) => Action::Delete,
        }
    }
}

const fn row(method: &'static str, route: &'static str, product: &'static str, act: Act, target: Tgt) -> Row {
    Row { method, route, product, act, target, env: EnvFrom::None, path_query: None, reveals: &[], redacts_body: &[], copies_from: None, index: None, index_prefix: "", lends: None, filters_itself: false, filters_index: false, secret_key: false, filters_keys: false, admin_if: None, admin_if_field: None, raises: None, capable: &[], project_in_body: None, path_body: None, array_body: false, needs_too: None, standing: false, session_only: None, writes_too: None, never_asks: false, reads_with: None, refuses_without_person: None, publishes: None, bucket_policy: false, flow_holds: None, lands: None, own_deploy: false, fetches: None, makes_unprotected: false, takes_out: None }
}

const R: Act = Act::Is(Action::Read);
const W: Act = Act::Is(Action::Write);
const D: Act = Act::Is(Action::Delete);
const REVEAL: Act = Act::Is(Action::Reveal);
const DEPLOY: Act = Act::Is(Action::Deploy);
const ADMIN: Act = Act::Is(Action::Admin);
const SCAN: Act = Act::Is(Action::Scan);
const M: Act = Act::ByMethod;

const fn one(params: &'static [&'static str], kind: &'static str) -> Tgt {
    Tgt::Param(params, kind)
}
const fn list(id_field: &'static str) -> Tgt {
    Tgt::List { items: None, id_field, kind: None }
}
/// A list whose items are resources of `kind` (tasks' queues, topics, …).
/// The MCP registry's lists: `servers`, each entry's upstream id under roll's key in its `_meta`
/// (a JSON pointer: the key holds a `/`).
const REGISTRY: Tgt = Tgt::List { items: Some("servers"), id_field: "/_meta/sh.roll~1upstream/id", kind: Some(crate::upstreams::KIND) };
const fn list_of(kind: &'static str, id_field: &'static str) -> Tgt {
    Tgt::List { items: None, id_field, kind: Some(kind) }
}
const fn create(place: &'static str, id_field: &'static str) -> Tgt {
    Tgt::Create { project: None, place: Some(place), id_field }
}

impl Row {
    const fn env(mut self, e: EnvFrom) -> Row {
        self.env = e;
        self
    }
    const fn reveals(mut self, f: &'static [&'static str]) -> Row {
        self.reveals = f;
        self
    }
    const fn takes_out(mut self, way: TakesOut) -> Row {
        self.takes_out = Some(way);
        self
    }
    const fn redacts_body(mut self, f: &'static [&'static str]) -> Row {
        self.redacts_body = f;
        self
    }
    const fn path_query(mut self, q: &'static str) -> Row {
        self.path_query = Some(q);
        self
    }
    const fn array_body(mut self) -> Row {
        self.array_body = true;
        self
    }
    const fn needs_too(mut self, f: fn(&Value) -> Vec<Action>) -> Row {
        self.needs_too = Some(f);
        self
    }
    const fn path_body(mut self, field: &'static str) -> Row {
        self.path_body = Some(field);
        self
    }
    const fn project_in_body(mut self, field: &'static str) -> Row {
        self.project_in_body = Some(field);
        self
    }
    const fn capable(mut self, a: &'static [Action]) -> Row {
        self.capable = a;
        self
    }
    const fn admin_if(mut self, header: &'static str) -> Row {
        self.admin_if = Some(header);
        self
    }
    const fn admin_if_field(mut self, fields: &'static [&'static str]) -> Row {
        self.admin_if_field = Some(fields);
        self
    }

    /// See [`Row::raises`].
    const fn raises(mut self, from: Action) -> Row {
        self.raises = Some(Raises::From(from));
        self
    }

    /// See [`Row::raises`]: the body says.
    const fn also_by(mut self, f: fn(&[u8]) -> Option<Action>) -> Row {
        self.raises = Some(Raises::By(f));
        self
    }

    /// The same of a row that JSON decides: the body as the gate decoded it.
    const fn also_if(mut self, f: fn(&Value) -> Option<Action>) -> Row {
        self.raises = Some(Raises::ByJson(f));
        self
    }

    /// The action with the request's headers: `admin` when [`Row::admin_if`]'s is `1`.
    pub fn action_with(&self, method: &str, params: &[(String, String)], body: Option<&Value>, headers: &axum::http::HeaderMap) -> Action {
        let action = match (self.admin_if, self.admin_if_field) {
            (Some(h), _) if headers.get(h).is_some_and(|v| v == "1") => Action::Admin,
            (_, Some(fs)) if fs.iter().any(|f| body.and_then(|b| b.get(f)).is_some()) => Action::Admin,
            _ => self.action(method, params, body),
        };
        debug_assert!(crate::never_match::can_be(self.product, action), "a {} of {} (never_match::DEPLOYS)", action, self.product);
        action
    }
    /// What the request does besides, when a header, a field or its body raised it to `admin` or
    /// `delete`: a deploy past a freeze is a deploy still, so it needs both, and what the policy
    /// says about deploys (its approval rules, its guardrails) holds it. Only what changes
    /// something: a `reveal` raised to admin says with [`Row::capable`] whether it shows the value.
    /// `raw`: the body as it came, when it was read; one that wasn't does all it could.
    pub fn raised(&self, method: &str, params: &[(String, String)], body: Option<&Value>, raw: Option<&[u8]>, headers: &axum::http::HeaderMap) -> Option<Action> {
        let action = match (self.act, raw) {
            (Act::Raw(f), Some(b)) => f(b),
            _ => self.action_with(method, params, body, headers),
        };
        let own = match (action, self.raises) {
            (Action::Admin | Action::Delete, Some(Raises::By(f))) => raw.map_or(Some(Action::Write), f)?,
            (Action::Admin | Action::Delete, Some(Raises::ByJson(f))) => body.map_or(Some(Action::Write), f)?,
            (Action::Admin, Some(Raises::From(a))) => a,
            (Action::Admin, None) => self.action(method, params, body),
            _ => return None,
        };
        (own != action && matches!(own, Action::Write | Action::Delete | Action::Deploy)).then_some(own)
    }

    /// Whether its answer is a credential whatever else the request is ([`Row::capable`]): a new
    /// password, a key. A console request's and the CDN Worker's settings' are only sometimes, which
    /// their products tell.
    pub fn answers_credential(&self) -> bool {
        self.capable.contains(&Action::Reveal) && !matches!(self.route, "/v1/search/clusters/{id}/request" | "/v1/storage/cdn/worker")
    }
    /// A route that keeps only what the caller's `Grant` allows in each answer (secrets' health
    /// and leaks): a rule limited to some environments or folders matches it too.
    const fn filters_itself(mut self) -> Row {
        self.filters_itself = true;
        self
    }
    /// A list that keeps only the indices the caller's `Grant` reaches (secrets' encryption keys):
    /// a rule limited to some indices matches it too.
    const fn filters_index(mut self) -> Row {
        self.filters_index = true;
        self
    }

    const fn never_asks(mut self) -> Row {
        self.never_asks = true;
        self
    }
    /// See [`Row::refuses_without_person`].
    const fn refuses_without_person(mut self, why: &'static str) -> Row {
        self.refuses_without_person = Some(why);
        self
    }
    /// See [`Row::reads_with`].
    const fn reads_with(mut self, field: &'static str, how: &'static str) -> Row {
        self.reads_with = Some(ReadsWith { field, how });
        self
    }
    /// See [`Row::secret_key`].
    const fn secret_key(mut self) -> Row {
        self.secret_key = true;
        self
    }
    /// See [`Row::filters_keys`].
    const fn filters_keys(mut self) -> Row {
        self.filters_keys = true;
        self
    }
    const fn writes_too(mut self, w: WritesToo) -> Row {
        self.writes_too = Some(w);
        self
    }
    const fn lends(mut self, l: Lend) -> Row {
        self.lends = Some(l);
        self
    }
    const fn index(mut self, param: &'static str) -> Row {
        self.index = Some(param);
        self
    }
    /// [`Row::index`] for a route whose parameter names the index under a prefix.
    const fn index_named(mut self, param: &'static str, prefix: &'static str) -> Row {
        self.index = Some(param);
        self.index_prefix = prefix;
        self
    }
    /// See [`Row::index_prefix`].
    const fn part(mut self, name: &'static str) -> Row {
        self.index_prefix = name;
        self
    }
    const fn copies_from(mut self, from: CopyFrom) -> Row {
        self.copies_from = Some(from);
        self
    }
    const fn standing(mut self) -> Row {
        self.standing = true;
        self
    }
    /// See [`Row::makes_unprotected`].
    const fn makes_unprotected(mut self) -> Row {
        self.makes_unprotected = true;
        self
    }
    /// See [`Row::publishes`].
    const fn publishes(mut self, what: &'static str, f: Makes) -> Row {
        self.publishes = Some((what, f));
        self
    }
    /// See [`Row::bucket_policy`].
    const fn bucket_policy(mut self) -> Row {
        self.bucket_policy = true;
        self
    }
    const fn session_only(mut self, what: &'static str, page: &'static str) -> Row {
        self.session_only = Some(SessionOnly { what, page });
        self
    }
    /// See [`Row::fetches`].
    const fn fetches(mut self, field: &'static str) -> Row {
        self.fetches = Some(field);
        self
    }
    const fn flow_holds(mut self, what: &'static str) -> Row {
        self.flow_holds = Some(what);
        self
    }
    /// See [`Row::lands`].
    const fn lands(mut self, l: Lands) -> Row {
        self.lands = Some(l);
        self
    }
    /// See [`Row::own_deploy`].
    const fn own_deploy(mut self) -> Row {
        self.own_deploy = true;
        self
    }
}

/// The workspace kind of a product's resources (docs/workspace.md), for project selectors.
pub fn workspace_kind(product: &str) -> Option<&'static str> {
    Some(match product {
        "postgres" => "postgres",
        "redis" => "redis",
        "streams" => "stream",
        "storage" => "bucket",
        "nosql" => "nosql",
        "code" => "repo",
        "queues" => "queue",
        "tasks" => "tasks",
        "search" => "search",
        "apps" => "service",
        "mcp" => "mcp_upstream",
        "sqlite" => "sqlite",
        "mysql" => "mysql",
        _ => return None,
    })
}

/// The row that makes one of `product`'s resources in a project, for the products a canvas has.
pub(crate) fn creates(product: &str) -> Option<&'static Row> {
    ROWS.iter().find(|r| r.product == product && r.method == "POST" && matches!(r.target, Tgt::Create { .. }))
}

/// roll's MCP tools a bot's turn calls before its turn is lowered (docs/code/bots.md, "Its own
/// sandbox"): what makes, changes, sizes, starts, stops and removes a turn's databases, whose
/// answers are only roll's own words (ids, states, numbers, times, connection URLs roll made, and
/// names: one the turn chose, or a Redis name, an identifier of letters, digits, `-` and `_`).
/// Never one whose answer holds text anyone else wrote (a description, a commit message, an
/// issue's text, a log, a query's rows, a file, an upstream's answer); roll-mcp's tests check each
/// against its answer's fields (`src/rolls-own.json`). Every other tool, and every route a token
/// calls itself, waits for the lowering. Called through roll's MCP server only (its `McpCall`, which
/// no client can send).
pub const TURN_TOOLS: &[&str] = &[
    "postgres_create_project",
    "postgres_delete_branch",
    "postgres_delete_endpoint",
    "postgres_delete_project",
    "postgres_get_endpoint",
    "postgres_start_endpoint",
    "postgres_suspend_endpoint",
    "postgres_update_endpoint",
    "redis_create_branch",
    "redis_create_database",
    "redis_create_replica",
    "redis_delete_database",
    "redis_delete_replica",
    "redis_get_database",
    "redis_list_databases",
    "redis_list_replicas",
    "redis_update_database",
];

/// roll's MCP tools a bot's turn calls before its turn is lowered whose answers hold others' words
/// in some fields (a commit's message, what a build or the app printed, a repo or Git URL someone
/// chose): each answer is cut to the fields listed here, by path (`a.b` a field of an object,
/// `a[].b` of each item of a list), and roll's MCP server says the rest is held ([`DETAILS_HELD`]).
/// What's kept is only roll's own words: ids, states, numbers, times, addresses roll made, and
/// names (a service's or an environment's: identifiers). Asking for the rest (the call's `details`)
/// lowers the turn first, as every other tool does. Only while the turn would wait
/// (`turns::GrantEvents::waits`); roll-mcp's tests check every field of each answer, from its
/// product's contract, is kept or named withheld (`src/rolls-own.json`).
pub const TURN_CUT: &[(&str, &[&str])] = &[
    ("apps_create_service", SERVICE_KEPT),
    ("apps_get_service", SERVICE_KEPT),
    ("apps_deploy", DEPLOY_KEPT),
    ("apps_get_deploy", DEPLOY_KEPT),
    ("apps_wait_deploy", DEPLOY_KEPT),
];

/// What a cut answer says instead of what it held back ([`TURN_CUT`]).
pub const DETAILS_HELD: &str = "details held until this turn asks before commands; ask for them to see them";

/// A service's fields a turn sees before it's lowered (docs/apps/http-api.md `Service`).
const SERVICE_KEPT: &[&str] = &[
    "id",
    "project",
    "name",
    "template",
    "created_at",
    "links[].kind",
    "links[].ref",
    "environments[].name",
    "environments[].state",
    "environments[].url",
    "environments[].active.id",
    "environments[].active.revision",
    "environments[].active.created_at",
    "environments[].latest.id",
    "environments[].latest.status",
    "environments[].attention",
    "environments[].needs_deploy",
    "environments[].ephemeral",
    "environments[].region",
    "http_status",
];

/// A deployment's fields a turn sees before it's lowered (docs/apps/http-api.md `Deployment`).
const DEPLOY_KEPT: &[&str] = &[
    "id",
    "service",
    "environment",
    "status",
    "trigger",
    "url",
    "revision",
    "rollback_of",
    "created_at",
    "started_at",
    "finished_at",
    "ready_ms",
    "pinned_at",
    "pruned_at",
    "image_bytes",
    "steps[].step",
    "steps[].at",
    "http_status",
];

/// The fields of `tool`'s answer kept for a turn that would wait ([`TURN_CUT`]).
pub fn turn_cut(tool: &str) -> Option<&'static [&'static str]> {
    TURN_CUT.iter().find(|(t, _)| *t == tool).map(|(_, k)| *k)
}

/// Whether a bot's turn's grant calls `tool` before its turn is lowered: [`TURN_TOOLS`], or
/// [`TURN_CUT`] (its answer cut).
pub fn turn_may_call(tool: &str) -> bool {
    TURN_TOOLS.contains(&tool) || turn_cut(tool).is_some()
}

/// Routes only the operator may call, on purpose (no grant ever, whatever its rules): they hand
/// out power the evaluator can't narrow.
pub const OPERATOR_ONLY: &[(&str, &str)] = &[
    ("/v1/billing/accounts", "every billing account, and the plans, prices and quotas behind them, are the operator's"),
    ("/v1/billing/accounts/{account}", "setting an account's plan, price, included usage, quotas or big VMs is the operator's (enterprise and custom plans)"),
    ("/v1/billing/accounts/{account}/statements/{period}", "any account's statement is the operator's; an org's own is under /v1/orgs/{org}/billing"),
    ("/v1/code/mcp", "roll code's own MCP server calls roll code's routes without the gate: grants use /v1/mcp"),
    ("/v1/access/approvals/{id}/approve", "a grant never approves a request"),
    ("/v1/access/approvals/{id}/deny", "a grant never decides a request"),
    ("/v1/access/elevations/{id}/confirm", "a person confirms an elevation their token asked for in their own session, never with a token"),
    ("/v1/access/approvals/{id}/factor", "a grant never approves a request: a person proves a fresh second factor"),
    ("/v1/access/oauth/authorize", "the consent screen is the operator's"),
    ("/v1/access/oauth/devices/{code}", "only a person signs a device in, as on the consent screen"),
    ("/v1/access/notify", "where approvals go is the operator's choice"),
    ("/v1/access/policy", "the rules for every token are the operator's"),
    ("/v1/access/enterprise", "which identity providers roll trusts is the operator's"),
    ("/v1/access/enterprise/idps", "which identity providers roll trusts is the operator's"),
    ("/v1/access/tokens/revoke", "an incident's cut-off of many tokens at once is the operator's"),
    ("/v1/access/people/{user}/revoke", "cutting a person off (every token, connection and session of theirs) is the operator's or an admin's, never a token's"),
    ("/v1/access/enterprise/apps", "which apps an identity provider may sign people in to is the operator's"),
    ("/v1/access/enterprise/apps/{id}", "which apps an identity provider may sign people in to is the operator's"),
    ("/v1/access/enterprise/apps/{id}/rotate", "an enterprise app's credential is the operator's"),
    ("/v1/access/clients", "a token makes no machine clients: the operator, or a person signed in, makes their own"),
    ("/v1/access/clients/{id}", "a token revokes no machine clients: the operator, or a person signed in, revokes their own"),
    ("/v1/access/clients/{id}/rotate", "a token rotates no machine client's credential: the operator, or a person signed in, rotates their own"),
    ("/v1/access/audit/sinks", "where the audit log is sent is the operator's choice"),
    ("/v1/mcp/upstreams/{id}/connect", "a token never signs a person in to an upstream MCP server: a person does, signed in to roll"),
    ("/v1/code/github/callback", "a person's GitHub authorization ends in the browser that started it (its cookie and the state), never with a token"),
    ("/v1/mcp/upstreams/{id}/connect/callback", "a sign-in to an upstream MCP server ends in the browser session that started it, never with a token"),
    ("/v1/mcp/upstreams/{id}/connection", "a token never ends a person's connection to an upstream MCP server: the person does, signed in, or the operator drops it"),
    ("/v1/mcp/me/connections", "a person's own connections are theirs, in their session: a token never signs them in to a service, nor reads which they connected"),
    ("/v1/access/audit/sinks/{id}", "where the audit log is sent is the operator's choice"),
    ("/v1/access/audit/sinks/{id}/retry", "where the audit log is sent is the operator's choice"),
    ("/v1/access/audit/sinks/{id}/skip", "what the audit log's receivers never get is the operator's choice"),
    ("/v1/secrets/issuer/rotate", "roll's OIDC issuer key signs for every project: rotating it is the operator's"),
    ("/v1/secrets/audit/key/rotate", "the audit log's digest key signs every project's digests: rotating or pulling it is the operator's"),
    ("/v1/secrets/regions/{region}/retire", "writing off a read region's unmerged audit rows as a gap, so a key rotation can finish, is the operator's"),
    ("/v1/secrets/policy", "roll secrets' guardrails are floors for every project: reading and setting them is the operator's (or an admin account's)"),
    ("/v1/secrets/policy/report", "every project's distance from roll secrets' guardrails, and every grant past them: the operator's (or an admin account's)"),
    ("/v1/previews/mail/me", "a person's own previews mail settings are their session's (rolld's gate sees it), never a token's"),
    ("/v1/previews/{id}/visit", "a browser session in a team-access preview is a signed-in person's (rolld's gate sees their session), never a token's"),
    ("/v1/code/sandboxes/visit", "a browser session in a sandbox's preview is a signed-in person's (rolld's gate sees their session), never a token's"),
    ("/v1/apps/services/{id}/environments/{env}/visit", "a browser session in a sign-in-gated environment is a signed-in person's (rolld's gate sees their session), never a token's"),
    ("/v1/search/held-names/{name}", "letting a deleted cluster's name go hands whoever takes it what's still sent there: the operator's"),
    ("/v1/previews/health", "the whole deployment's reseal under its deployment key (counts and a key's id, no value): whether the previous key can go is the operator's question"),
    ("/v1/apps/health", "the whole deployment's reseal under its deployment key (counts and a key's id, no value): whether the previous key can go is the operator's question"),
    ("/v1/apps/services/{id}/environments/{env}/views/{name}", "a view runs a preview's code on copies of its data, shut in: roll previews' plumbing for its flows runs (in process, as the operator), never a token's, and of people only an admin's (who acts as the operator)"),
    ("/v1/apps/services/{id}/github", "roll's GitHub App installations span tenants: connecting a service to one (its tokens fetch any repository the installation sees) is the operator's, as connecting a repo is roll code's admin token's"),
];

/// What a person's session does for itself, past the member rules (docs/members.md): making a
/// project or an org (docs/orgs.md), which they then own (a project in an org: the workspace asks
/// their org role). Tokens are decided by its row as ever.
pub const PERSON_OWN: &[(&str, &str)] = &[("POST", "/v1/workspace/projects"), ("POST", "/v1/orgs")];

/// Creates on a member product that are a person's own when they name no project
/// (`X-Roll-Project`): a person's search cluster is theirs, held to their caps by the product, as
/// before members. Named in a project, the person's role there decides, by the row.
pub const PERSON_OWN_UNPLACED: &[(&str, &str)] = &[("POST", "/v1/search/clusters")];

pub fn rows() -> &'static [Row] {
    ROWS
}

/// A row and the path parameters it found (when it matched the real path, not the route).
pub struct Found {
    pub row: &'static Row,
    /// Set when the row was matched against the request's path (under a catch-all route); else
    /// the router's own parameters apply.
    pub params: Option<Vec<(String, String)>>,
}

fn method_rank(r: &Row, method: &str) -> Option<u8> {
    if r.method == method || (method == "HEAD" && r.method == "GET") {
        Some(2)
    } else if r.method == "*" {
        Some(1)
    } else {
        None
    }
}

/// The row for a request. An exact route first (a row naming the method beats `*`), else the
/// longest prefix. A route that is a catch-all (`/v1/tasks/{*rest}`, storage's nest) is the
/// product's own router in disguise: its rows are matched against the request's path.
/// The catalogue by shape, built once: every request looks its route up here.
struct Index {
    exact: std::collections::HashMap<String, Vec<&'static Row>>,
    prefixes: Vec<(String, &'static Row)>,
    operator_only: std::collections::HashSet<String>,
}

static INDEX: std::sync::LazyLock<Index> = std::sync::LazyLock::new(|| {
    let mut exact: std::collections::HashMap<String, Vec<&'static Row>> = std::collections::HashMap::new();
    let mut prefixes = Vec::new();
    for r in ROWS {
        if r.route.ends_with('/') {
            prefixes.push((shape(r.route), r));
        } else {
            exact.entry(shape(r.route)).or_default().push(r);
        }
    }
    Index { exact, prefixes, operator_only: OPERATOR_ONLY.iter().map(|(r, _)| shape(r)).collect() }
});

pub fn find(method: &str, route: &str, path: &str) -> Option<Found> {
    // Patterns are compared by shape: a product naming a parameter `{key}` where its row says
    // `{name}` still matches its row (a rename must never change an action).
    let shape = shape(route);
    if INDEX.operator_only.contains(&shape) {
        return None;
    }
    let exact = INDEX.exact.get(&shape).into_iter().flatten().filter_map(|r| method_rank(r, method).map(|m| (m, *r))).max_by_key(|(m, _)| *m);
    if let Some((_, row)) = exact {
        return Some(Found { row, params: None });
    }
    let prefix = INDEX
        .prefixes
        .iter()
        .filter(|(s, _)| shape.starts_with(s.as_str()))
        .filter_map(|(_, r)| method_rank(r, method).map(|m| ((r.route.len(), m), *r)))
        .max_by_key(|(k, _)| *k);
    if let Some((_, row)) = prefix {
        return Some(Found { row, params: None });
    }
    // A nested service (storage) has no matched route at all: its path decides.
    let nested = route == "unmatched" && NESTS.iter().any(|n| path == *n || path.starts_with(&format!("{n}/")));
    let forwarded = FORWARDS.iter().any(|(r, _, _)| *r == route);
    if !route.contains("{*") && !is_nest(route) && !nested && !forwarded {
        return None;
    }
    by_path(method, path)
}

/// Makes a project the home of a resource.
pub const HOME_ROUTE: &str = "/v1/workspace/projects/{id}/homes/{kind}/{ref}";

/// A workspace membership change (`PUT`/`DELETE …/projects/{id}/resources/{kind}/{ref}`): the
/// product and id of the resource being moved, which the evaluator also checks.
pub fn placement(row: &Row, params: &[(String, String)]) -> Option<(&'static str, String)> {
    if !matches!(row.route, "/v1/workspace/projects/{id}/resources/{kind}/{ref}" | HOME_ROUTE) {
        return None;
    }
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let product = match get("kind")?.as_str() {
        "postgres" => "postgres",
        "redis" => "redis",
        "stream" => "streams",
        "bucket" => "storage",
        "nosql" => "nosql",
        "repo" => "code",
        "queue" => "queues",
        "tasks" => "tasks",
        "search" => "search",
        "service" => "apps",
        "mcp_upstream" => "mcp",
        "sqlite" => "sqlite",
        "mysql" => "mysql",
        // Its card is only a way to it: whoever opens it is asked by roll code.
        "ci" => "workspace",
        // An unknown kind: the workspace refuses it anyway; check it as the workspace's own.
        _ => "workspace",
    };
    Some((product, get("ref")?))
}

/// Signed hops a node forwards to a product's owner or leader after its own gate (storage's
/// metadata owner, the tasks cell's leader), and the header with the client's original path and
/// query. The route only takes signed requests (`roll_cluster::require_signed`, after the gate);
/// the gate here decides the original request again, on this node.
/// Signed hops to an owner or leader: `(route, the header carrying the client's path, the product
/// whose route it carries)`. A hop is decided by the route it carries, and only its own product's.
pub const FORWARDS: &[(&str, &str, &str)] = &[("/internal/storage/control", "x-roll-storage-uri", "storage"), ("/internal/tasks", "x-roll-tasks-uri", "tasks")];

/// A route pattern with its parameters' names dropped (`/a/{id}/{*rest}` → `/a/{}/{*}`).
pub fn shape(route: &str) -> String {
    route
        .split('/')
        .map(|seg| match seg.strip_prefix('{') {
            Some(rest) if rest.starts_with('*') => "{*}",
            Some(_) => "{}",
            None => seg,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Products mounted with `nest_service`: axum gives their requests no matched route.
pub const NESTS: &[&str] = &["/v1/storage"];

/// The row for a request by its path alone (what a catch-all hides, or a tool's route).
pub fn by_path(method: &str, path: &str) -> Option<Found> {
    let path = path.split('?').next().unwrap_or(path);
    if OPERATOR_ONLY.iter().any(|(r, _)| score(r, path).is_some()) {
        return None;
    }
    // Every row is tried (a request under a catch-all, each tool's route), so rows are scored
    // without allocating; only the one that wins has its parameters read.
    let exact = ROWS
        .iter()
        .filter(|r| !r.route.ends_with('/'))
        .filter_map(|r| {
            let rank = method_rank(r, method)?;
            Some(((score(r.route, path)?, rank), r))
        })
        .max_by_key(|(k, _)| *k);
    if let Some((_, row)) = exact {
        return Some(Found { row, params: match_pattern(row.route, path).map(|(_, p)| p) });
    }
    ROWS.iter()
        .filter(|r| r.route.ends_with('/'))
        .filter_map(|r| {
            let rank = method_rank(r, method)?;
            prefix_fits(r.route, path).then_some(((r.route.len(), rank), r))
        })
        .max_by_key(|(k, _)| *k)
        .map(|(_, row)| Found { row, params: prefix_params(method, path).or_else(|| match_prefix(row.route, path)) })
}

/// What the path of a request that a prefix row decides names, all of it: the environment may come after the prefix
/// (`…/projects/{project}/` for `…/projects/{project}/environments/{env}/folders`). The gate has it from the route that matched.
/// By the path alone it's read from the routes themselves, each of which is listed (rolld's auth test sees to that).
fn prefix_params(method: &str, path: &str) -> Option<Vec<(String, String)>> {
    static ROUTES: std::sync::LazyLock<Vec<(&'static str, &'static str)>> = std::sync::LazyLock::new(|| prefix_reviewed_routes().collect());
    let of = |m: &str| m == method || m == "*" || (method == "HEAD" && m == "GET");
    let (_, route) = ROUTES.iter().filter(|(m, _)| of(m)).filter_map(|(_, r)| Some((score(r, path)?, *r))).max_by_key(|(n, _)| *n)?;
    match_pattern(route, path).map(|(_, params)| params)
}

/// How a route pattern is classified for grants, whatever the method: its product, `by path` (a
/// catch-all whose real routes have rows), `operator only` (on purpose), or `None`: no row, so no
/// grant can call it. rolld logs it for every route at startup; `rolld/tests/auth.rs` reads it.
pub fn classified(route: &str) -> Option<&'static str> {
    let shape = shape(route);
    if INDEX.operator_only.contains(&shape) {
        return Some("operator only");
    }
    if let Some(r) = own_rows(&shape).next() {
        return Some(r.product);
    }
    if let Some((_, r)) = INDEX.prefixes.iter().filter(|(s, _)| shape.starts_with(s.as_str())).max_by_key(|(_, r)| r.route.len()) {
        return Some(r.product);
    }
    if FORWARDS.iter().any(|(r, _, _)| *r == route) {
        return Some("by path");
    }
    if route.contains("{*") || is_nest(route) {
        let base = route.split("{*").next().unwrap_or(route);
        if ROWS.iter().any(|r| r.route.starts_with(base) && r.route != base) {
            return Some("by path");
        }
    }
    None
}

/// Whether `method route` is decided by a prefix row: no row of the route's own names that method
/// (a route with its own `GET` row can still have a `PUT` a prefix decides), and a prefix row
/// covers it.
pub fn method_by_prefix(method: &str, route: &str) -> bool {
    let shape = shape(route);
    let own = own_rows(&shape).any(|r| r.method == "*" || r.method == method);
    !own && !INDEX.operator_only.contains(&shape) && INDEX.prefixes.iter().any(|(s, _)| shape.starts_with(s.as_str()))
}

/// The rows whose own route has this shape, in the catalogue's order: an exact route's, or a
/// prefix row's when the route is that prefix itself (`/v1/storage/`).
fn own_rows(shape: &str) -> impl Iterator<Item = &'static Row> {
    let exact = INDEX.exact.get(shape).into_iter().flatten().copied();
    exact.chain(INDEX.prefixes.iter().filter(move |(s, _)| s == shape).map(|(_, r)| *r))
}

/// Whether `method route`, decided by a prefix row, was looked at (`prefix-reviewed.txt`, one
/// `METHOD route` a line).
pub fn prefix_reviewed(method: &str, route: &str) -> bool {
    include_str!("prefix-reviewed.txt").lines().map(str::trim).any(|l| l.split_once(' ').is_some_and(|(m, r)| m == method && r == route))
}

/// Every route a prefix row decides that was looked at, as `(method, route)`.
pub fn prefix_reviewed_routes() -> impl Iterator<Item = (&'static str, &'static str)> {
    include_str!("prefix-reviewed.txt").lines().map(str::trim).filter(|l| !l.starts_with('#')).filter_map(|l| l.split_once(' '))
}

/// A route listed for a nest (`/v1/storage`, `/v1/storage/`): its rows are matched by path.
fn is_nest(route: &str) -> bool {
    NESTS.iter().any(|n| route == *n || route.starts_with(&format!("{n}/")))
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

/// `pattern` against a path: the parameters and how many static segments matched.
fn match_pattern(pattern: &str, path: &str) -> Option<(usize, Vec<(String, String)>)> {
    let pat: Vec<&str> = pattern.trim_start_matches('/').split('/').collect();
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let mut params = Vec::new();
    let mut statics = 0;
    for (i, p) in pat.iter().enumerate() {
        if let Some(name) = p.strip_prefix("{*").and_then(|p| p.strip_suffix('}')) {
            if i >= segs.len() {
                return None;
            }
            params.push((name.to_string(), decode(&segs[i..].join("/"))));
            return Some((statics, params));
        }
        let s = segs.get(i)?;
        match p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            Some(name) if !s.is_empty() => params.push((name.to_string(), decode(s))),
            Some(_) => return None,
            None if p == s => statics += 1,
            None => return None,
        }
    }
    (pat.len() == segs.len()).then_some((statics, params))
}

/// Whether `pattern` matches `path`, and how many of its segments are static: [`match_pattern`]'s
/// score, allocating nothing.
fn score(pattern: &str, path: &str) -> Option<usize> {
    score_segments(pattern.trim_start_matches('/').split('/'), path.trim_start_matches('/').split('/'))
}

fn score_segments<'p, 's>(mut pat: impl Iterator<Item = &'p str>, mut segs: impl Iterator<Item = &'s str>) -> Option<usize> {
    let mut statics = 0;
    loop {
        match (pat.next(), segs.next()) {
            (None, None) => return Some(statics),
            (Some(p), s) if p.strip_prefix("{*").is_some_and(|rest| rest.ends_with('}')) => return s.map(|_| statics),
            (Some(p), Some(s)) => match p.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
                Some(_) if !s.is_empty() => {}
                Some(_) => return None,
                None if p == s => statics += 1,
                None => return None,
            },
            _ => return None,
        }
    }
}

/// [`match_prefix`] without its parameters.
fn prefix_fits(prefix: &str, path: &str) -> bool {
    let base = prefix.trim_end_matches('/').trim_start_matches('/');
    let n = base.split('/').count();
    let segs = path.trim_start_matches('/').split('/');
    segs.clone().count() > n && score_segments(base.split('/'), segs.take(n)).is_some()
}

/// A prefix row (`/a/{x}/`) against a path with something after it.
fn match_prefix(prefix: &str, path: &str) -> Option<Vec<(String, String)>> {
    let base = prefix.trim_end_matches('/');
    let n = base.trim_start_matches('/').split('/').count();
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    if segs.len() <= n {
        return None;
    }
    let head = format!("/{}", segs[..n].join("/"));
    match_pattern(base, &head).map(|(_, p)| p)
}

/// A row as the catalogue route (and the dashboard) shows it.
#[derive(Serialize)]
pub struct RowView {
    pub method: &'static str,
    pub route: &'static str,
    pub product: &'static str,
    pub action: String,
    pub target: &'static str,
}

pub fn view(r: &Row) -> RowView {
    let action = match r.act {
        Act::Is(a) => a.as_str().to_string(),
        Act::ByMethod => "by method".into(),
        Act::ProductionIf(p) => format!("deploy when {{{p}}} is production, else write{}", r.admin_if.map(|h| format!("; admin too with {h}: 1")).unwrap_or_default()),
        Act::Body(_) | Act::Raw(_) => "from the body".into(),
        Act::GitPush => "deploy onto the default branch, delete for a deleted ref, else write".into(),
        Act::Pinned(p) => format!("read, write or delete, as {{{p}}} was reviewed (its pinned annotations)"),
    };
    let target = match r.target {
        Tgt::Param(..) => "one",
        Tgt::List { .. } => "list",
        Tgt::Create { .. } => "create",
        Tgt::Product => "product",
        Tgt::AnyGrant => "any grant",
    };
    RowView { method: r.method, route: r.route, product: r.product, action, target }
}

// ── body-decided actions ──

/// Whose comments and strings a statement has.
#[derive(Clone, Copy, PartialEq)]
enum Lang {
    /// Postgres': tagged dollar quotes, `E'…'`, nested block comments.
    Sql { backslashes: bool },
    /// Cassandra's: `$$…$$`, and `//` is a comment too.
    Cql,
}

/// A statement without its comments, as its database reads it, so nothing that only looks like a
/// comment hides what runs after it. What's inside a dollar quote is a function's own text, so its
/// comments go too. `None` when dollar quotes are nested deeper than anyone writes them: what runs
/// then can't be told.
fn uncommented(text: &str, lang: Lang) -> Option<String> {
    without_comments(text, lang, 0)
}

/// Dollar quotes inside each other, at most (a function that runs text that makes a function is 3).
const DOLLAR_DEPTH: usize = 8;

fn without_comments(text: &str, lang: Lang, depth: usize) -> Option<String> {
    if depth > DOLLAR_DEPTH {
        return None;
    }
    let (b, sql) = (text.as_bytes(), lang != Lang::Cql);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || (sql && c == b'$') || c >= 0x80;
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    // The last word was `E`, right before this byte: a quote here has backslash escapes. So has the
    // next piece of such a string, with only spaces and comments between them (`continued`).
    let (mut escaped, mut continued) = (false, false);
    while i < b.len() {
        let rest = &b[i..];
        let after_e = std::mem::take(&mut escaped);
        let line = rest.starts_with(b"--") || (!sql && rest.starts_with(b"//"));
        let len = if line {
            rest.iter().position(|c| matches!(c, b'\n' | b'\r')).unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            let (mut open, mut n) = (1, 2);
            while open > 0 && n < rest.len() {
                match &rest[n..] {
                    [b'*', b'/', ..] => (open, n) = (open - 1, n + 2),
                    [b'/', b'*', ..] if sql => (open, n) = (open + 1, n + 2),
                    _ => n += 1,
                }
            }
            n
        } else if let Some(tag) = dollar_tag(rest, sql) {
            let body = &rest[tag..];
            continued = false;
            let len = body.windows(tag).position(|w| w == &rest[..tag]).unwrap_or(body.len());
            out.push(b' ');
            out.extend_from_slice(without_comments(&String::from_utf8_lossy(&body[..len]), lang, depth + 1)?.as_bytes());
            (tag + len + tag).min(rest.len())
        } else {
            let len = match rest[0] {
                q @ (b'\'' | b'"') => {
                    continued = q == b'\'' && (after_e || continued);
                    let escapes = continued || (q == b'\'' && lang == Lang::Sql { backslashes: true });
                    let mut n = 1;
                    while n < rest.len() && rest[n] != q {
                        n += if escapes && rest[n] == b'\\' { 2 } else { 1 };
                    }
                    (n + 1).min(rest.len())
                }
                c if word(c) && !c.is_ascii_digit() && c != b'$' => {
                    let n = rest.iter().position(|c| !word(*c)).unwrap_or(rest.len());
                    (escaped, continued) = (sql && rest[..n].eq_ignore_ascii_case(b"e"), false);
                    n
                }
                c => {
                    continued &= c.is_ascii_whitespace() || c == 0x0b;
                    1
                }
            };
            out.extend_from_slice(&rest[..len]);
            i += len;
            continue;
        };
        out.push(b' ');
        i += len;
    }
    Some(String::from_utf8_lossy(&out).into_owned())
}

/// The length of the dollar quote `b` starts with (`$$`, and in SQL `$tag$`).
fn dollar_tag(b: &[u8], tags: bool) -> Option<usize> {
    let name = b.strip_prefix(b"$")?;
    let n = name.iter().position(|c| *c == b'$')?;
    let named = |t: &[u8]| tags && !t[0].is_ascii_digit() && t.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c >= 0x80);
    (n == 0 || named(&name[..n])).then_some(n + 2)
}

/// [`grants_access`] of Postgres SQL. Whether a plain string has backslash escapes is the
/// database's own setting (`standard_conforming_strings`), which the gate doesn't know: both ways.
fn sql_grants_access(sql: &str) -> bool {
    [false, true].into_iter().any(|backslashes| uncommented(sql, Lang::Sql { backslashes }).is_none_or(|t| grants_access(&t)))
}

/// Statements that make or change database credentials and privileges: `admin`, whatever else
/// the body does (a login made in SQL would outlive the token and skip `reveal`). `text` is
/// without its comments, which its language reads.
fn grants_access(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    let words: Vec<&str> = t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect();
    words.windows(2).any(|w| matches!(w[0], "create" | "alter" | "drop") && matches!(w[1], "role" | "user"))
        || words.iter().any(|w| matches!(*w, "grant" | "revoke" | "superuser"))
}

/// Postgres SQL: `read_only: true` reads (Postgres enforces it: the SQL runs as a role that can
/// only read); anything else writes, and SQL that touches roles or privileges is `admin`.
fn sql_action(b: &Value) -> Action {
    let sql = b.get("sql").and_then(Value::as_str).unwrap_or("");
    if b.get("read_only").and_then(Value::as_bool) == Some(true) {
        Action::Read
    } else if sql_grants_access(sql) {
        Action::Admin
    } else {
        Action::Write
    }
}

/// What a query's body asks of roll sqlite or roll mysql: `read_only: true` reads (the database
/// itself refuses to write), a statement with a word in `deletes` deletes, the rest writes. The
/// words are looked for in the whole text, strings and comments too: a statement can't do it
/// without the word, and one that only mentions it needs a little more than it should.
fn statements_action(b: &Value, deletes: &[&str]) -> Action {
    if b.get("read_only") == Some(&Value::Bool(true)) {
        return Action::Read;
    }
    let says = |sql: &str| sql.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| deletes.iter().any(|d| w.eq_ignore_ascii_case(d)));
    if statements_in(b).any(says) { Action::Delete } else { Action::Write }
}

/// The SQL of a query's one statement, or of each of several.
fn statements_in(b: &Value) -> impl Iterator<Item = &str> {
    b.get("sql").into_iter().chain(items(b, &STATEMENTS).filter_map(|s| s.get("sql"))).filter_map(Value::as_str)
}

fn sqlite_action(b: &Value) -> Action {
    statements_action(b, &["drop"])
}

/// MySQL's also delete by `TRUNCATE`, and by text a statement puts together (`PREPARE … FROM @x`)
/// or a stored program holds, and in a comment it runs (`/*!50000DROP …*/`).
fn mysql_action(b: &Value) -> Action {
    match statements_action(b, &["drop", "truncate", "prepare", "execute", "call"]) {
        Action::Write if hides_mysql(b) => Action::Delete,
        a => a,
    }
}

/// Whether a statement has a comment MySQL runs (`/*!`): its version number can touch the word
/// after it.
fn hides_mysql(b: &Value) -> bool {
    statements_in(b).any(|s| s.contains("/*!"))
}

/// SQL that deletes may write as well ([`Row::raises`]): the word that says so can be in one of several
/// statements, or only in a value (`INSERT INTO t VALUES ('drop')`).
fn sql_writes_too(_: &Value) -> Option<Action> {
    Some(Action::Write)
}

/// A token or user with full access writes, and may drop: making one needs `write` beside the
/// `reveal` of the credential.
fn full_access_writes(b: &Value) -> Vec<Action> {
    if b.get("access").and_then(Value::as_str) == Some("read_only") { Vec::new() } else { vec![Action::Write] }
}

/// A NoSQL database's settings: `admin` when they loosen what keeps its data safe, a masking
/// policy (applied at read time for every role: dropping it shows a reader the raw values) or a
/// read-only flag turned off; the rest (name, idle timeout, durability, history, expiry) `write`.
fn nosql_patch_action(b: &Value) -> Action {
    if b.get("masking").is_some() || b.get("read_only") == Some(&Value::Bool(false)) {
        Action::Admin
    } else {
        Action::Write
    }
}

/// A Redis database made protected (`"protected": true`) is `admin`: a developer's default reaches
/// only unprotected ones (docs/members.md), so they never make one they then can't change. The
/// rest is `write`.
fn made_protected_action(b: &Value) -> Action {
    if b.get("protected") == Some(&Value::Bool(true)) { Action::Admin } else { Action::Write }
}

/// Redis: commands that only read are `read`, flushes `delete`, the rest `write`.
fn redis_action(b: &Value) -> Action {
    // `{"command": ["SET", "k", "v"]}` (the route's shape), or one string.
    let cmd = match b.get("command") {
        Some(Value::Array(a)) => a.first().and_then(Value::as_str).unwrap_or(""),
        Some(Value::String(s)) => s.as_str(),
        _ => "",
    };
    let first = cmd.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    match first.as_str() {
        // A script can run anything, flushes included: the strongest a command can be.
        "FLUSHDB" | "FLUSHALL" | "SWAPDB" | "EVAL" | "EVALSHA" | "EVAL_RO" | "EVALSHA_RO" | "FCALL" | "FCALL_RO" | "FUNCTION" | "SCRIPT" => Action::Delete,
        // The server's, not the data's: Redis's own @dangerous category. MONITOR and SYNC stream
        // everyone's commands and data, CLIENT sees and ends other connections, SLOWLOG shows other
        // commands' arguments.
        "ACL" | "CONFIG" | "AUTH" | "HELLO" | "MIGRATE" | "MODULE" | "DEBUG" | "SHUTDOWN" | "REPLICAOF" | "SLAVEOF" | "MONITOR" | "SYNC" | "PSYNC" | "REPLCONF"
        | "CLIENT" | "SLOWLOG" | "LATENCY" | "CLUSTER" | "FAILOVER" | "ROLE" | "BGSAVE" | "SAVE" | "BGREWRITEAOF" | "LASTSAVE" | "RESTORE" | "RESTORE-ASKING"
        | "PFDEBUG" | "PFSELFTEST" => Action::Admin,
        "GET" | "MGET" | "STRLEN" | "GETRANGE" | "EXISTS" | "TYPE" | "TTL" | "PTTL" | "EXPIRETIME" | "KEYS" | "SCAN" | "DBSIZE" | "HGET" | "HMGET" | "HGETALL"
        | "HKEYS" | "HVALS" | "HLEN" | "HEXISTS" | "HSCAN" | "HSTRLEN" | "LRANGE" | "LLEN" | "LINDEX" | "LPOS" | "SMEMBERS" | "SISMEMBER" | "SMISMEMBER"
        | "SCARD" | "SSCAN" | "SRANDMEMBER" | "SINTER" | "SUNION" | "SDIFF" | "ZRANGE" | "ZRANGEBYSCORE" | "ZREVRANGE" | "ZREVRANGEBYSCORE" | "ZSCORE"
        | "ZMSCORE" | "ZCARD" | "ZCOUNT" | "ZRANK" | "ZREVRANK" | "ZSCAN" | "XRANGE" | "XREVRANGE" | "XLEN" | "XINFO" | "PING" | "ECHO" | "INFO" | "MEMORY"
        | "OBJECT" | "RANDOMKEY" | "BITCOUNT" | "GETBIT" | "BITPOS" | "PFCOUNT" | "GEOPOS" | "GEODIST" | "GEOSEARCH" | "TIME" => {
            Action::Read
        }
        _ => Action::Write,
    }
}

/// What a Redis command does besides its action ([`Row::raises`]): a script can write as well as
/// flush, a restore writes a key, and a migration takes its keys out of this database.
fn redis_also(body: &Value) -> Option<Action> {
    let cmd = body["command"].as_array().map_or(&body["command"], |a| a.first().unwrap_or(&Value::Null)).as_str()?;
    match cmd.split_whitespace().next()?.to_ascii_uppercase().as_str() {
        "EVAL" | "EVALSHA" | "FCALL" | "RESTORE" | "RESTORE-ASKING" => Some(Action::Write),
        "MIGRATE" => Some(Action::Delete),
        _ => None,
    }
}

/// CQL: `SELECT` (and `DESCRIBE`, `USE`) read, `DROP` and `TRUNCATE` delete, the rest write. A
/// body with several statements is the strongest of them.
fn cql_action(b: &Value) -> Action {
    let raw = cql_text(b);
    let Some(text) = uncommented(raw, Lang::Cql) else { return Action::Admin };
    if cql_grants_access(&text) || reads_roles(&text, b.get("keyspace").and_then(Value::as_str)) {
        return Action::Admin;
    }
    cql_statements(&text).into_iter().max().unwrap_or(Action::Write)
}

fn cql_text(b: &Value) -> &str {
    b.get("query").or_else(|| b.get("cql")).or_else(|| b.get("statement")).and_then(Value::as_str).unwrap_or("")
}

/// Each statement's own action, of CQL without its comments.
fn cql_statements(text: &str) -> Vec<Action> {
    text.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match cql_word(s).0.as_str() {
            "SELECT" | "DESCRIBE" | "DESC" | "USE" => Action::Read,
            "LIST" => Action::Admin,
            "DROP" | "TRUNCATE" => Action::Delete,
            _ => Action::Write,
        })
        .collect()
}

/// A statement's first word, and what's after it. A quoted name may follow it with no space between.
fn cql_word(s: &str) -> (String, &str) {
    let s = s.trim_start();
    let (word, rest) = s.split_at(s.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(s.len()));
    (word.to_ascii_uppercase(), rest)
}

/// [`grants_access`] of CQL without its comments: an identity (a client certificate's name) signs in
/// as the role it's added to.
fn cql_grants_access(text: &str) -> bool {
    let identity = |s: &str| {
        let (first, rest) = cql_word(s);
        matches!(first.as_str(), "ADD" | "DROP") && cql_word(rest).0 == "IDENTITY"
    };
    grants_access(text) || text.split(';').any(identity)
}

/// `write` when one of its statements writes, a grant among them ([`Row::raises`]).
fn cql_also(body: &Value) -> Option<Action> {
    let text = uncommented(cql_text(body), Lang::Cql)?;
    (cql_statements(&text).contains(&Action::Write) || cql_grants_access(&text)).then_some(Action::Write)
}

/// CQL (without its comments) that names a database's roles tables, or describes them.
fn reads_roles(text: &str, keyspace: Option<&str>) -> bool {
    let t = text.to_ascii_lowercase();
    let words: Vec<&str> = t.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').map(|w| w.trim_end_matches('_')).filter(|w| !w.is_empty()).collect();
    let table = |w: &str| matches!(w, "roles" | "role_members" | "role_permissions" | "role_attributes" | "service_levels_v2");
    let system = keyspace.is_some_and(|k| k.eq_ignore_ascii_case("system"));
    keyspace.is_some_and(|k| k.eq_ignore_ascii_case("system_auth"))
        || words.contains(&"system_auth")
        || words.windows(2).any(|w| w[0] == "system" && table(w[1]))
        || system && words.iter().any(|w| table(w))
        || words.first().is_some_and(|w| matches!(*w, "describe" | "desc")) && words.contains(&"schema") && words.iter().any(|w| matches!(*w, "internals" | "passwords"))
}

/// A change that also deletes is a change still ([`Row::raises`]).
fn changes(_: &[u8]) -> Option<Action> {
    Some(Action::Write)
}

/// An Elasticsearch bulk (NDJSON): `delete` when an action line deletes or an update runs a script
/// (`ctx.op = 'delete'` deletes), or when a line isn't JSON (it fails closed); else `write`.
fn bulk_action(b: &[u8]) -> Action {
    for line in b.split(|c| *c == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)) {
        if !line.trim_ascii_start().starts_with(b"{") || any_key(line, |k, top| top == Some(0) && matches!(k, "delete" | "script")) {
            return Action::Delete;
        }
    }
    Action::Write
}

/// `write` when a line does anything but delete a document, or can't be read ([`Row::raises`]).
fn bulk_also(b: &[u8]) -> Option<Action> {
    let only_deletes = b.split(|c| *c == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace)).all(|line| {
        let deletes = std::cell::Cell::new(false);
        let other = any_key(line, |k, top| {
            deletes.set(deletes.get() || top == Some(0) && k == "delete");
            top == Some(0) && k != "delete"
        });
        line.trim_ascii_start().starts_with(b"{") && deletes.get() && !other
    });
    (!only_deletes).then_some(Action::Write)
}

/// Updating an index's documents by query: `delete` when the body has a `script` (one can set
/// `ctx.op = 'delete'`, as a bulk update's script can) or isn't JSON (it fails closed); else
/// `write`. Every key is read as it's parsed, duplicates included.
fn update_by_query_action(b: &[u8]) -> Action {
    if b.iter().all(u8::is_ascii_whitespace) {
        return Action::Write;
    }
    if any_key(b, |k, top| top.is_some() && k.split('.').next() == Some("script")) { Action::Delete } else { Action::Write }
}

/// Writing an index's settings: `delete` when the body names a lifecycle (ILM's
/// `index.lifecycle.*`, OpenSearch ISM's `…index_state_management…`), whose policy can delete the
/// index, which `write` can't; or when it isn't JSON (it fails closed); else `write`. Every key is
/// read, duplicates included, in every form a settings body takes (`{"index": {"lifecycle": …}}`,
/// `"index.lifecycle.name"`, under `settings`).
fn index_settings_action(b: &[u8]) -> Action {
    let lifecycle = |k: &str, _| {
        let k = k.to_ascii_lowercase();
        k.contains("lifecycle") || k.contains("index_state_management")
    };
    if any_key(b, lifecycle) { Action::Delete } else { Action::Write }
}

/// Whether `is` holds of a key of the JSON document `b`, or `b` isn't JSON. Each key is looked at as it's parsed: a duplicate as
/// often as it appears (a `Value` would keep only the last). `is` is told where it is ([`Keys::top`]).
fn any_key(b: &[u8], is: impl Fn(&str, Option<usize>) -> bool) -> bool {
    let (mut de, mut found) = (serde_json::Deserializer::from_slice(b), false);
    let read = serde::de::DeserializeSeed::deserialize(Keys { top: Some(0), is: &is, found: &mut found }, &mut de).and_then(|()| de.end());
    read.is_err() || found
}

/// See [`any_key`].
struct Keys<'a, F> {
    /// While the objects around it have no name that isn't empty: how many they are.
    top: Option<usize>,
    is: &'a F,
    found: &'a mut bool,
}

impl<'de, F: Fn(&str, Option<usize>) -> bool> serde::de::DeserializeSeed<'de> for Keys<'_, F> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de, F: Fn(&str, Option<usize>) -> bool> serde::de::Visitor<'de> for Keys<'_, F> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("JSON")
    }
    fn visit_map<M: serde::de::MapAccess<'de>>(self, mut m: M) -> Result<(), M::Error> {
        while let Some(k) = m.next_key::<String>()? {
            *self.found |= (self.is)(&k, self.top);
            m.next_value_seed(Keys { top: self.top.filter(|_| k.is_empty()).map(|n| n + 1), is: self.is, found: &mut *self.found })?;
        }
        Ok(())
    }
    fn visit_seq<S: serde::de::SeqAccess<'de>>(self, mut s: S) -> Result<(), S::Error> {
        while s.next_element_seed(Keys { top: self.top, is: self.is, found: &mut *self.found })?.is_some() {}
        Ok(())
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }
    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }
    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }
    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

/// Secrets' imports (`[{project?, environment, path}]`): importing another project's folder is
/// admin on the importing folder (that project's admin exports it too); in-project ones are write,
/// plus reveal on each source ([`secrets_import_sources`]).
fn secrets_imports_action(b: &Value) -> Action {
    let list = b.as_array().map(Vec::as_slice).unwrap_or_default();
    if list.iter().any(|i| i.get("project").is_some_and(|p| !p.is_null())) { Action::Admin } else { Action::Write }
}

/// The in-project folders an imports body reads from: every reader of the importing folder will
/// read them.
fn secrets_import_sources(b: &Value) -> Sources {
    let list = b.as_array().map(Vec::as_slice).unwrap_or_default();
    list.iter()
        .filter(|i| i.get("project").is_none_or(Value::is_null))
        .filter_map(|i| Some((i.get("environment")?.as_str()?.to_string(), i.get("path").and_then(Value::as_str).map(str::to_string))))
        .take(PAST_NAMED)
        .collect()
}

/// A .env import: `delete` when it replaces the folder (keys the file lacks go), else `write`.
fn secrets_import_action(b: &Value) -> Action {
    if b["replace"] == true { Action::Delete } else { Action::Write }
}

/// A replacing import writes the file's keys too.
/// Rotating a link redeploys the environment it names, or every one that uses the link
/// (production among them) when it names none: `deploy` too unless it names one other than
/// production, as a deploy there is.
/// A call whose answer is a credential shown once (a token, an install code, a signing secret)
/// needs `reveal` before it runs: asked, it waits for a person before anything is made; refused,
/// nothing is. Redacting it afterwards would leave a live credential nobody can use.
fn mints_credential(_: &Value) -> Vec<Action> {
    vec![Action::Reveal]
}

/// Storage credentials' action, by what they may do (`permission`: an access key's level, or what a
/// role's session is narrowed to): `reveal` for ones that only read, `admin` for any other, a
/// session at its role's own level too.
fn storage_key_action(b: &Value) -> Action {
    if b["permission"] == "read" { Action::Reveal } else { Action::Admin }
}

/// What they need beside it ([`Row::needs_too`]): `reveal`, since the answer is the one time
/// they're shown, and all that ones that write do themselves.
fn storage_key_also(b: &Value) -> Vec<Action> {
    if b["permission"] == "read" { Vec::new() } else { vec![Action::Write, Action::Delete, Action::Reveal] }
}

/// What the storage credential in a request's answer opens, for the guardrails ([`crate::opens`]).
pub(crate) struct Opens {
    /// The buckets it's limited to. `None`: every one there is, and those made later.
    pub buckets: Option<BTreeSet<String>>,
    /// Whether it opens every account's, whichever the request names.
    pub all_accounts: bool,
    /// What whoever holds it may do there.
    pub may: &'static [Action],
    /// What one that opens every bucket is told, and the way on.
    pub every: &'static str,
    /// The answer's fields that hold it, when the answer is worth having without them: they're left
    /// out where the request would be refused otherwise.
    pub leaves_out: &'static [&'static str],
}

/// How many buckets a credential names one by one: past that it counts as one for all of them.
const OPENS_MAX: usize = 1000;

/// What the storage credential `row` hands out opens. One it can't read the buckets of opens all:
/// none named, a list storage refuses, a session as wide as its role (storage alone knows its).
pub(crate) fn opens(row: &Row, body: &Value) -> Option<Opens> {
    const READS: &[Action] = &[Action::Read, Action::Reveal];
    const ALL: &[Action] = &[Action::Read, Action::Write, Action::Delete, Action::Reveal, Action::Admin];
    let every = match (row.method, row.route) {
        ("POST", "/v1/storage/keys") => "a key that names no buckets opens every one, those made later too: name the ones it's for (`roll storage keys create --bucket <name>`, or `\"buckets\"` in the body)",
        ("POST", "/v1/storage/roles/{name}/sessions") => "a session that names no buckets opens what its role does, and that may be every one: name the ones it's for (`roll storage sessions create --bucket <name>`, or `\"buckets\"` in the body), for a role that wasn't made through IAM",
        // The settings are still there without the key. A rotation isn't: nobody would see the new one.
        (_, "/v1/storage/api" | "/v1/storage/api/auth" | "/v1/storage/api/keys/rotate") => {
            let leaves_out: &[&str] = if row.method == "POST" { &[] } else { &["service_key"] };
            let every = "the developer API's service key opens every bucket of the account, those made later too: make an access key for the ones you need (`roll storage keys create --bucket <name>`)";
            return Some(Opens { buckets: None, all_accounts: false, may: ALL, every, leaves_out });
        }
        ("GET", "/v1/storage/cdn/worker") => {
            let every = "the CDN Worker's key signs links to files in every bucket, those made later too (a Worker that runs keeps the one it has)";
            return Some(Opens { buckets: None, all_accounts: true, may: ALL, every, leaves_out: CDN_WORKER_SECRETS });
        }
        _ => return None,
    };
    let names = |l: &Vec<Value>| l.iter().map(|b| b.as_str().map(str::to_string)).collect::<Option<BTreeSet<String>>>();
    let buckets = body["buckets"].as_array().filter(|l| (1..=OPENS_MAX).contains(&l.len())).and_then(names);
    let may = if storage_key_action(body) == Action::Reveal { READS } else { ALL };
    Some(Opens { buckets, all_accounts: false, may, every, leaves_out: &[] })
}

/// Whether what `row` needs is held by the guardrails before it runs: not the `reveal` of an answer
/// they only take the credential out of ([`Opens::leaves_out`]).
pub(crate) fn held_before(row: &Row, need: Action) -> bool {
    need != Action::Reveal || opens(row, &Value::Null).is_none_or(|o| o.leaves_out.is_empty())
}

/// A credential a call hands out that needs more than `reveal`, for its refusal ([`credential`]).
pub(crate) struct Credential {
    /// What the call does.
    pub what: &'static str,
    /// The same for one that only reads, and how it's asked for: the way on with a narrower grant.
    pub reads: Option<(&'static str, &'static str)>,
}

/// The storage credential `row` hands out.
pub(crate) fn credential(row: &Row) -> Option<Credential> {
    Some(match (row.method, row.route) {
        ("POST", "/v1/storage/keys") => Credential {
            what: "making an access key that can change files",
            reads: Some(("a key that only reads", "`roll storage keys create --permission read`, or `\"permission\": \"read\"` in the body")),
        },
        ("POST", "/v1/storage/roles/{name}/sessions") => Credential {
            what: "a session that isn't limited to reading",
            reads: Some(("a session that only reads", "`roll storage sessions create --permission read`, or `\"permission\": \"read\"` in the body, for a role that wasn't made through IAM")),
        },
        ("GET", "/v1/storage/api") => Credential { what: "seeing the developer API's keys, which can do everything in the account,", reads: None },
        _ => return None,
    })
}

fn apps_rotate_also(b: &Value) -> Vec<Action> {
    match b.get("environment").and_then(Value::as_str) {
        Some(e) if e != "production" => Vec::new(),
        _ => vec![Action::Deploy],
    }
}

/// A saved query's new text: `admin` too, what making its links takes (review 28, finding 3).
fn apps_query_text_also(b: &Value) -> Vec<Action> {
    if b.get("query").is_some() { vec![Action::Admin] } else { Vec::new() }
}

fn secrets_import_also(b: &Value) -> Vec<Action> {
    if b["replace"] == true { vec![Action::Write] } else { Vec::new() }
}

/// A service's Git login: `deploy` when it names a project secret (`secret`): the service's
/// fetches then send that production secret to its source's host, which only someone who may
/// change what production runs gets to decide; `write` for a password the caller gives itself.
fn apps_git_login_action(b: &Value) -> Action {
    if b.get("secret").is_some() { Action::Deploy } else { Action::Write }
}

/// A new apps notification: a webhook (the default) answers its signing secret once, so `reveal`;
/// a Slack, Discord or email one (the project's owner) answers none, so `write`.
fn apps_notification_action(b: &Value) -> Action {
    if mails_the_project(b) {
        return Action::Admin;
    }
    match b["kind"].as_str() {
        // Nothing comes back from these (an on-call key was the caller's to begin with).
        // (`chat` is refused here: its own route makes one.)
        Some("slack" | "discord" | "teams" | "googlechat" | "email" | "pagerduty" | "opsgenie" | "chat") => Action::Write,
        _ => Action::Reveal,
    }
}

/// An apps notification's edit: `reveal` (it can send a webhook more), `admin` when it mails the
/// project's admins or members.
fn apps_notification_edit_action(b: &Value) -> Action {
    if mails_the_project(b) { Action::Admin } else { Action::Reveal }
}

/// A project's public status page ([`Row::lands`]).
const STATUS_PAGE: &str = "a project's public status page";
/// A notification's target: who it sends to, or whom it mails, is outside the caller's grant
/// ([`Row::lands`]); changing what it sends, or to whom, sends every later event there.
const NOTIFIED: &str = "a notification's recipients outside roll";

/// A storage bucket's notifications or replication ([`Row::lands`]).
const BUCKET_SENDS: &str = "a bucket's notification or replication targets outside roll";

/// A presigned link that reads an object ([`Row::lands`]).
const PRESIGNED_GET: &str = "a presigned link anyone holding it can open";

/// A presign for anything but a PUT ([`Row::lands`]): a GET, which is the default (`method` is
/// read, case aside; one the product refuses counts too).
fn presigns_a_read(b: &Value) -> bool {
    !b["method"].as_str().is_some_and(|m| m.eq_ignore_ascii_case("PUT"))
}

/// A link to read a file hands out what's in it: `read`, beside the `reveal` every link takes
/// ([`Row::needs_too`]).
fn link_also(_: &Value) -> Vec<Action> {
    vec![Action::Read]
}

/// A presigned link does what its method does, for whoever holds it: a GET (the default) reads the
/// file ([`link_also`]), anything else takes `write` ([`Row::needs_too`]).
fn presign_also(b: &Value) -> Vec<Action> {
    let reads = b.is_object()
        && match b.get("method") {
            None | Some(Value::Null) => true,
            Some(m) => m.as_str().is_some_and(|m| m.eq_ignore_ascii_case("GET")),
        };
    if reads { link_also(b) } else { vec![Action::Write] }
}

/// A bucket rule preset (`s3_server::app::preset_policy`) that lets people outside the grant read
/// its objects: `public-read` (anyone), `authenticated-read` (anyone signed in to the app, which
/// anyone may be) ([`Row::publishes`]). Only `preset` is read.
fn preset_lets_others_read(b: &Value) -> bool {
    matches!(b["preset"].as_str(), Some("public-read" | "authenticated-read"))
}

/// A new bucket anyone may read ([`Row::publishes`]).
fn bucket_made_public(b: &Value) -> bool {
    b["public"] == true
}

/// A bucket changed so that anyone may read it ([`Row::publishes`]): `public: true`, a website, a
/// policy that allows anyone (`*`), or its own public access block loosened or removed. Only
/// these fields are read, never an object's text. A policy naming another storage account is
/// storage's to judge ([`Row::bucket_policy`]): only it knows the bucket's own account.
fn bucket_set_public(b: &Value) -> bool {
    let anyone = |p: &Value| match p {
        Value::String(s) => s == "*",
        Value::Array(a) => a.iter().any(|p| p == "*"),
        Value::Object(o) => o.values().any(|p| p == "*" || p.as_array().is_some_and(|a| a.iter().any(|p| p == "*"))),
        _ => false,
    };
    // A policy is an object or its JSON text; one that doesn't parse is the product's to refuse.
    let policy = match &b["policy"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        p => p.clone(),
    };
    let statements = match &policy["Statement"] {
        Value::Array(a) => a.clone(),
        s @ Value::Object(_) => vec![s.clone()],
        _ => Vec::new(),
    };
    let allows_anyone = statements.iter().any(|s| s["Effect"] == "Allow" && anyone(&s["Principal"]));
    let removed = b.get("public_access_block").is_some_and(Value::is_null);
    let loosened = removed || inside(b, &ACCESS_BLOCK).as_object().is_some_and(|o| o.values().any(|v| v == false));
    b["public"] == true || inside(b, &WEBSITE).is_object() || allows_anyone || loosened
}

/// A project's preview settings that send data out of roll ([`Row::publishes`]): `access:
/// "public"` (every preview's pages are anyone's), or a masking rule set to `keep` (a column of a
/// branch handed out unmasked: since #3067 what looks like people's data is masked by default, and
/// `keep` is the only way to unmask it). Only `access` and the masking rules are read, case aside;
/// a body that sets neither, or lowers them, isn't held.
fn previews_settings_send_out(b: &Value) -> bool {
    let public = word(&b["access"]).is_some_and(|a| a.trim().eq_ignore_ascii_case("public"));
    let keeps = inside(b, &MASKING).as_object().is_some_and(|m| m.values().filter_map(Value::as_object).flat_map(|rules| rules.values()).any(|r| r.as_str().is_some_and(|r| r.trim().eq_ignore_ascii_case("keep"))));
    public || keeps
}

/// A bucket change that sends its events or copies of its objects on ([`Row::lands`]): event
/// notifications other than to roll's own queues and streams, or replication rules (a roll
/// bucket a rule names may be public, and a target outside roll is people outside it).
fn bucket_sends_out(b: &Value) -> bool {
    let roll_own = |t: &Value| t["destination"].as_str().is_some_and(|d| d.starts_with("arn:roll:queues:") || d.starts_with("arn:roll:streams:"));
    items(b, &NOTIFICATIONS).any(|t| !roll_own(t)) || items(b, &REPLICATION).next().is_some()
}

/// An environment's own HTML on the open web ([`Row::lands`]).
const PUBLIC_HTML: &str = "an environment's public pages (its snippets, error or maintenance pages)";

/// An environment change that puts its own text on every visitor's page ([`Row::lands`]):
/// `snippets`, `pages` or `maintenance` set to something with text (cleared, `true` or `false`
/// puts nothing of the request's there). Only whether they hold anything is read, never the text.
fn sets_public_html(b: &Value) -> bool {
    let holds = |v: &Value| match v {
        Value::Null | Value::Bool(_) => false,
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => o.values().any(|v| !v.is_null()),
        _ => true,
    };
    ["snippets", "pages", "maintenance"].iter().any(|f| holds(&b[*f]))
}

/// An email notification to the project's admins or members (`to`): it mails people, as a chat
/// install posts as them, so it's an admin's call.
fn mails_the_project(b: &Value) -> bool {
    matches!(b["to"].as_str(), Some("admins" | "members"))
}

/// A new apps service: `deploy` unless its source is an upload (which deploys only with `roll up`).
fn apps_create_action(b: &Value) -> Action {
    if inside(b, &SOURCE)["kind"] == "upload" { Action::Write } else { Action::Deploy }
}

/// A service's run settings that change only how much of it runs and how it's watched: its size,
/// scale, health checks, timers, alerts, rollout and restarts. Every other run key decides what
/// production runs, when, or who reaches it (start, pre-deploy, schedule, schedules and their
/// timezone and retries, kind, port, volume, public, tcp, a worker's `health_command`, which runs
/// in its instances, and `rollback_on_crash`, which has roll
/// put an older deployment live by itself), and so does any key apps adds later until it's listed
/// here: a new setting is never a quiet way into production.
const APPS_WRITE_RUN: [&str; 27] = [
    "min_instances",
    "max_instances",
    "concurrency",
    "queue_s",
    "latency_target_ms",
    "cpu",
    "memory_mb",
    "health_path",
    "health_timeout_s",
    "health_every_s",
    "health_failures",
    "suspend_after_s",
    "sleep_after_s",
    "alerts",
    "slo",
    "metrics",
    "schedule_scale",
    "log_metrics",
    "rollout",
    "scale",
    "drain_s",
    "cpu_target",
    "memory_target",
    "restart",
    "restart_tries",
    "affinity",
    "timeout_s",
];

/// A service's settings: `deploy` when they change what runs or who reaches it (`source`, `build`,
/// any run key not in [`APPS_WRITE_RUN`]); `write` for the rest of `run`.
fn apps_patch_action(b: &Value) -> Action {
    let runs = b.get("source").is_some() || b.get("build").is_some() || inside(b, &RUN).as_object().is_some_and(|r| r.keys().any(|k| !APPS_WRITE_RUN.contains(&k.as_str())));
    if runs { Action::Deploy } else { Action::Write }
}

/// A new roll code repo: `admin` when it connects a GitHub repository (any installation's
/// repositories could be imported that way: listing installations is admin too), else `write`.
/// A repo or a bot made public: one made that doesn't say otherwise ([`Row::publishes`]).
fn creates_public(b: &Value) -> bool {
    roll_auth::mcp::makes_public(b, true)
}

/// A repo or a bot changed to public ([`Row::publishes`]).
fn sets_public(b: &Value) -> bool {
    roll_auth::mcp::makes_public(b, false)
}

/// A machine's new project's repo (`repo: {name, visibility?}`), made public ([`Row::publishes`]).
fn project_repo_public(b: &Value) -> bool {
    roll_auth::mcp::makes_public(inside(b, &NEW_REPO), true)
}

fn code_repo_action(b: &Value) -> Action {
    if b.get("source").is_some_and(Value::is_object) { Action::Admin } else { Action::Write }
}

/// Landing: `deploy`, and `admin` with `bypass: true` (it lands over the repo's required reviews,
/// the merge queue and a secret-leak blocker; roll code allows that to its admin only).
fn code_land_action(b: &Value) -> Action {
    if b.get("bypass") == Some(&Value::Bool(true)) { Action::Admin } else { Action::Deploy }
}

/// A note for a bot's memory (docs/code/bots.md §7.8): `write` for one repo's, `admin` for an
/// owner-wide one (`repo` null or missing), which every turn of the bot in every repo loads.
fn bot_memory_action(b: &Value) -> Action {
    if b.get("repo").is_none_or(Value::is_null) { Action::Admin } else { Action::Write }
}

/// A stream's settings: `delete` when they change its retention (a shorter one drops records at
/// once), else `write`.
fn stream_settings_action(b: &Value) -> Action {
    if inside(b, &STREAM_SETTINGS).get("retention_ms").is_some() { Action::Delete } else { Action::Write }
}

/// A topic's change: `delete` when its configs change what's kept (`retention.*`,
/// `cleanup.policy`, `delete.retention.ms`: records go at once), else `write` (partitions only grow).
fn topic_change_action(b: &Value) -> Action {
    let drops = inside(b, &TOPIC_CONFIGS).as_object().is_some_and(|c| c.keys().any(|k| k.starts_with("retention.") || k == "cleanup.policy" || k == "delete.retention.ms"));
    if drops { Action::Delete } else { Action::Write }
}

// Credentials in answers, per product: replaced unless the grant may reveal.
const PG_SECRETS: &[&str] = &["connection_uri", "app_connection_uri", "password"];
const REDIS_SECRETS: &[&str] = &["redis_url", "rest_token", "password"];
const NOSQL_SECRETS: &[&str] = &["password", "http_token", "secret_access_key"];
/// A new token, whole: `auth.token` of a database just made.
const SQLITE_SECRETS: &[&str] = &["token"];
const MYSQL_SECRETS: &[&str] = &["password", "url"];
const STREAM_SECRETS: &[&str] = &["connect", "secret", "password"];
/// Tasks: the headers a message, schedule or run forwards to its destination
/// (`Roll-Forward-Authorization: Bearer …`, or `headers` in the body), stored as given.
const TASKS_SECRETS: &[&str] = &["headers"];
const STORAGE_SECRETS: &[&str] = &["webhook_secret", "secret_access_key", "session_token", "anon_key", "service_key"];
/// What the CDN's Worker signs with (`GET /v1/storage/cdn/worker?secrets=true`).
const CDN_WORKER_SECRETS: &[&str] = &["ROLL_CDN_PRESIGN_SECRET", "ROLL_CDN_JWT_SECRET"];
const QUEUE_SECRETS: &[&str] = &["password", "urls", "password_hash"];
const SEARCH_SECRETS: &[&str] = &["password"];
/// A preview's answer: its link and each service's and earlier push's carry the link's access
/// token, and so does where Open lands (the link at the page the change is about).
const PREVIEW: &[&str] = &["share_url", "open_url"];

const PG: &[&str] = &["id"];
/// A judgment list's index is `roll-judgments-<name>` (search-control's `judgments::index_name`).
const JUDGMENTS: &str = "roll-judgments-";
const REPO: &[&str] = &["owner", "repo"];
/// A roll packages package: its owner and its (decoded) name.
const PACKAGE: &[&str] = &["owner", "name"];

static ROWS: &[Row] = &[
    // ── access (this crate) ──
    row("GET", "/v1/access", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/catalog", "access", R, Tgt::AnyGrant),
    row("POST", "/v1/access/check", "access", R, Tgt::AnyGrant),
    // The policy what-if: it replays every grant's recent requests, so it's admin (it changes nothing).
    row("POST", "/v1/access/simulate", "access", ADMIN, Tgt::Product),
    row("GET", "/v1/access/tokens", "access", R, Tgt::Product),
    row("POST", "/v1/access/tokens", "access", ADMIN, Tgt::Product),
    row("GET", "/v1/access/tokens/{id}", "access", R, Tgt::Product),
    row("PATCH", "/v1/access/tokens/{id}", "access", ADMIN, Tgt::Product),
    row("DELETE", "/v1/access/tokens/{id}", "access", ADMIN, Tgt::Product),
    row("POST", "/v1/access/tokens/{id}/rotate", "access", ADMIN, Tgt::Product),
    // Sponsors, suspending and access reviews (docs/permissions.md): each route checks who it is
    // too (an admin, or the person who owns or sponsors the token).
    row("POST", "/v1/access/tokens/{id}/suspend", "access", ADMIN, Tgt::Product),
    row("POST", "/v1/access/tokens/{id}/resume", "access", ADMIN, Tgt::Product),
    row("PUT", "/v1/access/tokens/{id}/sponsor", "access", ADMIN, Tgt::Product),
    row("POST", "/v1/access/tokens/{id}/confirm", "access", ADMIN, Tgt::Product),
    // Deciding a person's pending token is an admin's (the handler refuses any token).
    row("POST", "/v1/access/tokens/{id}/approve", "access", ADMIN, Tgt::Product),
    row("POST", "/v1/access/tokens/{id}/deny", "access", ADMIN, Tgt::Product),
    row("GET", "/v1/access/tokens/{id}/tighten", "access", R, Tgt::Product),
    row("GET", "/v1/access/tokens/{id}/networks", "access", R, Tgt::Product),
    // What an agent with the token is offered over MCP (roll-mcp reads the token as the caller first).
    row("GET", "/v1/access/tokens/{id}/tools", "access", R, Tgt::Product),
    // How many tools each product has and their context cost: counts only, for the connect panel.
    row("GET", "/v1/mcp/toolsets", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/checkup", "access", R, Tgt::Product),
    // Who can do X on a resource: it names every principal that can, so it's admin, as secrets'
    // own reach is (a person who isn't an admin sees only their own lines; docs/permissions.md).
    row("GET", "/v1/access/reach", "access", ADMIN, Tgt::Product),
    row("POST", "/v1/access/tokens/{id}/tighten", "access", ADMIN, Tgt::Product),
    row("DELETE", "/v1/access/tokens/{id}/temporary/{approval}", "access", ADMIN, Tgt::Product),
    // A token asks for more for itself (a person decides): any grant may ask, as it may ask whoami.
    row("POST", "/v1/access/requests", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/approvals", "access", R, Tgt::Product),
    // A connection's own approvals' decisions (the handler answers no one else's).
    row("GET", "/v1/access/approvals/decided", "access", R, Tgt::AnyGrant),
    // A grant waits on its own approvals (the handler checks it's its own, or access read).
    row("GET", "/v1/access/approvals/{id}", "access", R, Tgt::AnyGrant),
    // A person's elevations (docs/members-v1-1.md): a token of theirs lists, reads and ends them
    // (ending only narrows); the handler keeps it to its person's own.
    row("GET", "/v1/access/elevations", "access", R, Tgt::AnyGrant),
    // A person's token asks for its person (`TOKENS_ASK_FOR_ELEVATION`, named on the ask); the
    // elevation never reaches that token (D19).
    row("POST", "/v1/access/elevations", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/elevations/{id}", "access", R, Tgt::AnyGrant),
    row("DELETE", "/v1/access/elevations/{id}", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/audit", "access", R, Tgt::Product),
    // The audit chain's head, digest keys and digests: hashes and public keys, never a row.
    row("GET", "/v1/access/audit/digests", "access", R, Tgt::Product),
    row("GET", "/v1/access/activity", "access", R, Tgt::Product),
    row("GET", "/v1/access/alerts", "access", R, Tgt::Product),
    // Any connection may tell the operator what was hard (it changes nothing; capped an hour).
    row("POST", "/v1/access/feedback", "access", R, Tgt::AnyGrant),
    row("GET", "/v1/access/oauth/clients", "access", R, Tgt::Product),
    row("GET", "/v1/access/oauth/clients/{id}", "access", R, Tgt::Product),
    row("GET", "/v1/access/oauth/step-ups/{id}", "access", R, Tgt::Product),
    // The MCP server: every tool call is its own request through the gate.
    row("*", "/v1/mcp", "access", R, Tgt::AnyGrant),
    // The MCP gateway (docs/mcp.md, "Gateway"): upstream MCP servers roll fronts. Registering,
    // removing and reviewing one decides what every agent is offered: admin. A call is the action
    // its tool was pinned with, on that tool (`{tool}` is the resource's `index`): a rule can name
    // some of an upstream's tools (`{"id": "mcpu_1", "index": "search,get_*"}`), and one that
    // names none is the whole upstream. A tool with a resource argument is called for one value
    // of it, under the tool (`"index": "create_issue:acme/site"`); a rule that names only the tool
    // reaches every value. The list keeps an upstream such a rule reaches, and the
    // gateway answers only the tools the grant reaches in it; reading one (its pinned definitions,
    // for whoever reviews it) stays the whole upstream's.
    // An upstream homed in a workspace project is in it (docs/mcp.md, "In a project"): its items
    // are resolved as upstreams, so a member's role there reaches them. A registration naming
    // `project` in its body is decided by that project (`admin` there), and one naming none by a
    // rule on every upstream, as before; the route homes and places it itself.
    row("GET", "/v1/mcp/upstreams", "mcp", R, list_of(crate::upstreams::KIND, "id")).filters_index(),
    row("POST", "/v1/mcp/upstreams", "mcp", ADMIN, Tgt::Create { project: None, place: None, id_field: "id" }).project_in_body("project"),
    // The web services an upstream may be registered on in a project: decided as registering one
    // there is (a create in the project), never a read of apps' own list.
    row("GET", "/v1/mcp/projects/{project}/services", "mcp", ADMIN, Tgt::Create { project: Some("project"), place: None, id_field: "id" }),
    row("GET", "/v1/mcp/upstreams/{id}", "mcp", R, one(&["id"], crate::upstreams::KIND)),
    // Its limits (how many calls a minute roll lets through to it): the operator's, like a review.
    row("PATCH", "/v1/mcp/upstreams/{id}", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("DELETE", "/v1/mcp/upstreams/{id}", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("POST", "/v1/mcp/upstreams/{id}/review", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    // Its hook (docs/mcp.md, "Hooks"): managing it, as a review is. The route takes it only from
    // the operator or a person in their own session (never a token: a token choosing where every
    // call is sent would be a way out), so the secret its PUT answers once reaches no token.
    row("PUT", "/v1/mcp/upstreams/{id}/hook", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("DELETE", "/v1/mcp/upstreams/{id}/hook", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    // Its calls recorded (docs/mcp.md, "Recording an upstream's calls"): turning it on or off is
    // managing it, and like a hook the route takes it only from the operator or a person in their
    // own session. A list is what was called, by whom and how it went (`read`; a caller who
    // neither manages it nor may reveal on it lists only their own calls); a record's content is
    // whatever the upstream answered anyone, so reading it is `reveal`.
    row("PUT", "/v1/mcp/upstreams/{id}/recording", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("DELETE", "/v1/mcp/upstreams/{id}/recording", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("GET", "/v1/mcp/upstreams/{id}/recordings", "mcp", R, one(&["id"], crate::upstreams::KIND)),
    row("GET", "/v1/mcp/upstreams/{id}/recordings/{rec}", "mcp", REVEAL, one(&["id"], crate::upstreams::KIND)),
    // Who is connected to an upstream that takes people's own sign-in, and dropping one of them:
    // other people's names, so the operator's (never a token of theirs: no row answers one).
    row("GET", "/v1/mcp/upstreams/{id}/connections", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("DELETE", "/v1/mcp/upstreams/{id}/connections/{user}", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    // The agent's `arguments` are its own words, whatever it read: on the approval for the person
    // deciding, only their keys and lengths in a card that leaves roll (`redacts_body`).
    row("POST", "/v1/mcp/upstreams/{id}/tools/{tool}/call", "mcp", Act::Pinned("tool"), one(&["id"], crate::upstreams::KIND)).index("tool").redacts_body(&["arguments"]),
    // Curating a pinned tool (its listed name, its description, hidden, a stricter action) is a
    // review decision: `admin` on the whole upstream, never a rule for one tool of it.
    row("PUT", "/v1/mcp/upstreams/{id}/tools/{tool}/curation", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    // A pinned prompt or resource (or resource template) is read: `read` on the upstream, its own
    // name the resource's `index` as a tool's is, so a rule that names some tools names these the
    // same way (`{"id": "mcpu_1", "index": "triage,docs"}`). A completion of a prompt's argument
    // is a read of that prompt. Curating one is a review decision, as a tool's is.
    row("POST", "/v1/mcp/upstreams/{id}/prompts/{prompt}/get", "mcp", R, one(&["id"], crate::upstreams::KIND)).index("prompt"),
    row("POST", "/v1/mcp/upstreams/{id}/prompts/{prompt}/complete", "mcp", R, one(&["id"], crate::upstreams::KIND)).index("prompt"),
    row("POST", "/v1/mcp/upstreams/{id}/resources/{resource}/read", "mcp", R, one(&["id"], crate::upstreams::KIND)).index("resource"),
    row("PUT", "/v1/mcp/upstreams/{id}/prompts/{prompt}/curation", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    row("PUT", "/v1/mcp/upstreams/{id}/resources/{resource}/curation", "mcp", ADMIN, one(&["id"], crate::upstreams::KIND)),
    // The upstreams as a private MCP Registry (docs/mcp.md, "Private registry"): a read of the
    // upstreams' list, each entry kept by its upstream's id (`_meta`), and the gateway answers
    // only the upstreams with tools, prompts or resources the caller is allowed outright. One entry
    // by its name is the same list's: the gateway's 404 for one it doesn't reach. Clients poll it,
    // so it never asks: a rule that asks leaves its entries out.
    row("GET", "/v1/mcp/registry/{api}/servers", "mcp", R, REGISTRY).filters_index().never_asks(),
    row("GET", "/v1/mcp/registry/{api}/servers/{name}/versions", "mcp", R, REGISTRY).filters_index().never_asks(),
    row("GET", "/v1/mcp/registry/{api}/servers/{name}/versions/{version}", "mcp", R, REGISTRY).filters_index().never_asks(),
    // rolld's own.
    row("GET", "/v1/info", "access", R, Tgt::AnyGrant),
    // ── workspace projects ──
    row("GET", "/v1/workspace/projects", "workspace", R, list("id")),
    row("POST", "/v1/workspace/projects", "workspace", W, Tgt::Product),
    row("GET", "/v1/workspace/projects/{id}", "workspace", R, one(&["id"], "project")),
    row("PATCH", "/v1/workspace/projects/{id}", "workspace", W, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}", "workspace", D, one(&["id"], "project")).takes_out(TakesOut::Project),
    row("PUT", "/v1/workspace/projects/{id}/resources/{kind}/{ref}", "workspace", W, one(&["id"], "project")).takes_out(TakesOut::Card),
    row("DELETE", "/v1/workspace/projects/{id}/resources/{kind}/{ref}", "workspace", W, one(&["id"], "project")).takes_out(TakesOut::Card),
    // One thing shared with another project: its own project's admins decide; the workspace asks
    // what the other project takes.
    row("PUT", "/v1/workspace/projects/{id}/resources/{kind}/{ref}/shares/{with}", "workspace", ADMIN, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}/resources/{kind}/{ref}/shares/{with}", "workspace", ADMIN, one(&["id"], "project")),
    // Only where cards already here stand: a developer's too, by their rule for this one part.
    row("PATCH", "/v1/workspace/projects/{id}/canvas", "workspace", W, one(&["id"], "project")).part(roll_auth::scope::CANVAS),
    // What the caller may do on each card, for a page to know which buttons to show
    // ([`crate::can`]).
    row("GET", "/v1/workspace/projects/{id}/can", "workspace", R, one(&["id"], "project")),
    // Members (docs/members.md): seeing who's in a project is a read; managing them is the
    // project's admin (and a role is given only when the caller's rules cover it). Leaving is any
    // member's own. A home changes which project stands for a resource: admin on the project, and
    // admin outright on the resource ([`placement`]).
    row("GET", "/v1/workspace/projects/{id}/members", "workspace", R, one(&["id"], "project")),
    row("GET", "/v1/workspace/projects/{id}/elevation-policy", "workspace", R, one(&["id"], "project")),
    row("PUT", "/v1/workspace/projects/{id}/elevation-policy", "workspace", ADMIN, one(&["id"], "project")).standing(),
    // The project's events feed (member, group role and invite changes), for whoever sees its
    // members; an invite's address only for its admins. roll MCP's `workspace.event`.
    row("GET", "/v1/workspace/projects/{id}/events", "workspace", R, one(&["id"], "project")),
    // The live feed across every project the caller sees (docs/workspace.md, "The live feed"):
    // the workspace asks of every event whether the caller reaches its project and the grant reads
    // it (`Actor::allowed`), so it's any grant's; roll MCP's `workspace.change`.
    row("GET", "/v1/workspace/feed", "workspace", R, Tgt::AnyGrant),
    row("PATCH", "/v1/workspace/projects/{id}/members/{user}", "workspace", ADMIN, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}/members/{user}", "workspace", ADMIN, one(&["id"], "project")),
    // Leaving is the person's own, whatever their role, and only in their signed-in session: a
    // token narrowed to reading (CI's, a read-only MCP connection) never takes them out.
    row("DELETE", "/v1/workspace/projects/{id}/members/me", "workspace", R, one(&["id"], "project")).session_only("leaving a project", "/dashboard/projects/{id}/members"),
    row("GET", "/v1/workspace/projects/{id}/invites", "workspace", ADMIN, one(&["id"], "project")),
    row("POST", "/v1/workspace/projects/{id}/invites", "workspace", ADMIN, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}/invites/{invite}", "workspace", ADMIN, one(&["id"], "project")),
    // What stands in the way of deleting it: the workspace answers only who may delete the project.
    row("GET", "/v1/workspace/projects/{id}/homes", "workspace", R, one(&["id"], "project")),
    row("PUT", "/v1/workspace/projects/{id}/homes/{kind}/{ref}", "workspace", ADMIN, one(&["id"], "project")).takes_out(TakesOut::Home),
    // Groups' roles (docs/members-v1-1.md): seeing which groups hold a role is a read; giving or
    // taking one away is the project's admin (covered by the caller's own rules, and only by one
    // who is in the group, D11). The groups themselves (`/v1/workspace/groups…`) are the
    // operator's: no row.
    row("GET", "/v1/workspace/projects/{id}/groups", "workspace", R, one(&["id"], "project")),
    row("PUT", "/v1/workspace/projects/{id}/groups/{group}", "workspace", ADMIN, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}/groups/{group}", "workspace", ADMIN, one(&["id"], "project")),
    // Sharing a project with an org (docs/orgs.md, "Sharing a project"): a group's role, for the
    // org's people; the workspace also asks that the caller is in the org.
    row("PUT", "/v1/workspace/projects/{id}/orgs/{org}", "workspace", ADMIN, one(&["id"], "project")),
    row("DELETE", "/v1/workspace/projects/{id}/orgs/{org}", "workspace", ADMIN, one(&["id"], "project")),
    // The built-in roles and their rules: any grant.
    row("GET", "/v1/workspace/roles", "workspace", R, Tgt::AnyGrant),
    // Moving a project into an org (docs/orgs.md, "Transfer"): admin on the project; the workspace
    // also asks admin on the org of the caller's own rules.
    row("POST", "/v1/workspace/projects/{id}/transfer", "workspace", ADMIN, one(&["id"], "project")),
    // ── orgs (docs/orgs.md) ── An org is in itself, as a project is (kind `org`: its id, name or
    // an old name), and a member's role is rules on it: a member reads, an admin manages its
    // members and settings, an owner deletes it. Making one is a person's own (`PERSON_OWN`);
    // answering an invite is a person's session's (`/v1/org-invites`, no row).
    row("GET", "/v1/orgs", "workspace", R, list("id")),
    row("POST", "/v1/orgs", "workspace", W, Tgt::Product),
    row("GET", "/v1/orgs/{org}", "workspace", R, one(&["org"], "org")),
    row("PATCH", "/v1/orgs/{org}", "workspace", ADMIN, one(&["org"], "org")).takes_out(TakesOut::OrgName),
    row("DELETE", "/v1/orgs/{org}", "workspace", D, one(&["org"], "org")),
    row("GET", "/v1/orgs/{org}/members", "workspace", R, one(&["org"], "org")),
    // A member's own, whatever their role (a member only reads the org): showing the membership on
    // their public profile, and leaving. Only in their signed-in session: a token narrowed to
    // reading never publishes their membership or takes them out (docs/orgs.md).
    row("PATCH", "/v1/orgs/{org}/members/me", "workspace", R, one(&["org"], "org")).session_only("showing an org on your profile", "/{org}?tab=people"),
    row("DELETE", "/v1/orgs/{org}/members/me", "workspace", R, one(&["org"], "org")).session_only("leaving an org", "/{org}?tab=people"),
    row("PATCH", "/v1/orgs/{org}/members/{user}", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/members/{user}", "workspace", ADMIN, one(&["org"], "org")),
    row("GET", "/v1/orgs/{org}/invites", "workspace", ADMIN, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/invites", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/invites/{invite}", "workspace", ADMIN, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/invites/{invite}/resend", "workspace", ADMIN, one(&["org"], "org")),
    // SCIM groups linked to the org (docs/orgs.md, "Groups from an identity provider"): managing
    // members, so `admin`, as invites; the workspace also asks that the caller's rules cover an
    // owner's to link or unlink one (only owners do), and that a person is in the group they link.
    row("GET", "/v1/orgs/{org}/groups", "workspace", ADMIN, one(&["org"], "org")),
    row("PUT", "/v1/orgs/{org}/groups/{group}", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/groups/{group}", "workspace", ADMIN, one(&["org"], "org")),
    // A project shared with the org goes out of it: who manages its people decides what reaches them.
    row("DELETE", "/v1/orgs/{org}/shared/{project}", "workspace", ADMIN, one(&["org"], "org")),
    // Affiliated orgs (docs/orgs.md, "Affiliated organisations"): a member reads which; linking,
    // changing and ending are the org's `admin` here, and the workspace asks an owner's rules, on
    // the other org too wherever it does something at once rather than asking its owners.
    row("GET", "/v1/orgs/{org}/affiliated", "workspace", R, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/affiliated", "workspace", ADMIN, one(&["org"], "org")),
    row("PUT", "/v1/orgs/{org}/affiliated/{other}", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/affiliated/{other}", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/affiliated/asks/{ask}", "workspace", ADMIN, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/affiliated/asks/{ask}/accept", "workspace", ADMIN, one(&["org"], "org")),
    // An org's billing (docs/billing.md): its members read where it stands this month and
    // what it used a day (totals alone); its owners and admins read statements (every resource's line) and set the spend cap. Checkout and the
    // portal answer a Stripe link that manages the org's payment: a person's signed-in session's,
    // never a token's.
    row("GET", "/v1/orgs/{org}/billing", "workspace", R, one(&["org"], "org")),
    row("GET", "/v1/orgs/{org}/billing/days", "workspace", R, one(&["org"], "org")),
    row("GET", "/v1/orgs/{org}/billing/statements/{period}", "workspace", ADMIN, one(&["org"], "org")),
    row("PUT", "/v1/orgs/{org}/billing/cap", "workspace", ADMIN, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/billing/checkout", "workspace", ADMIN, one(&["org"], "org")).session_only("choosing an org's plan", "/dashboard/orgs/{org}/billing"),
    row("POST", "/v1/orgs/{org}/billing/portal", "workspace", ADMIN, one(&["org"], "org")).session_only("opening an org's billing portal", "/dashboard/orgs/{org}/billing"),
    // An org's notifications (docs/notifications.md): its members read where they go, what's wrong
    // and what was sent, and turn their own email off, as the person they're signed in as; its
    // owners and admins change where they go.
    row("GET", "/v1/orgs/{org}/notifications", "workspace", R, one(&["org"], "org")),
    row("PUT", "/v1/orgs/{org}/notifications/email", "workspace", R, one(&["org"], "org")).session_only("turning your own notification email on or off", "/dashboard/orgs/{org}/notifications"),
    row("POST", "/v1/orgs/{org}/notifications/places", "workspace", ADMIN, one(&["org"], "org")),
    row("PATCH", "/v1/orgs/{org}/notifications/places/{place}", "workspace", ADMIN, one(&["org"], "org")),
    row("DELETE", "/v1/orgs/{org}/notifications/places/{place}", "workspace", ADMIN, one(&["org"], "org")),
    row("POST", "/v1/orgs/{org}/notifications/places/{place}/test", "workspace", ADMIN, one(&["org"], "org")),
    row("GET", "/v1/orgs/{org}/notifications/places/{place}/deliveries", "workspace", R, one(&["org"], "org")),
    // ── Postgres ──
    row("GET", "/v1/health", "postgres", R, Tgt::AnyGrant),
    row("GET", "/v1/projects", "postgres", R, list("id")).reveals(PG_SECRETS),
    row("POST", "/v1/projects", "postgres", W, create("postgres", "id")).reveals(PG_SECRETS),
    // What a project would cost, before it's made: prices only, nothing made or read.
    row("POST", "/v1/projects/quote", "postgres", R, Tgt::AnyGrant),
    row("GET", "/v1/projects/{id}", "postgres", R, one(PG, "postgres-project")).reveals(PG_SECRETS),
    row("PATCH", "/v1/projects/{id}", "postgres", W, one(PG, "postgres-project")).reveals(PG_SECRETS),
    row("DELETE", "/v1/projects/{id}", "postgres", D, one(PG, "postgres-project")),
    row("POST", "/v1/projects/{id}/branches", "postgres", W, one(PG, "postgres-project")).reveals(PG_SECRETS),
    row("DELETE", "/v1/projects/{id}/branches/{branch}", "postgres", D, one(PG, "postgres-project")),
    // A branch's own app role (feature/roll-previews): its answer has the role's password.
    // Answers the branch's own role's connection string (reveal). Rotating its password (`rotate`)
    // changes it under the apps and environments that hold it: admin, and the answer is the new
    // password, so roll Postgres refuses a grant that can't reveal it too (`capable`).
    row("POST", "/v1/projects/{id}/branches/{branch}/app-role", "postgres", REVEAL, one(PG, "postgres-project")).admin_if_field(&["rotate"]).capable(&[Action::Reveal]),
    row("GET", "/v1/projects/{id}/branches/{branch}/history", "postgres", R, one(PG, "postgres-project")),
    // Rewinds the branch in place (the old state is kept as a branch, but clients see it gone).
    row("POST", "/v1/projects/{id}/branches/{branch}/restore", "postgres", D, one(PG, "postgres-project")),
    // Re-branches from the parent in place (roll previews): the branch's own writes are gone.
    row("POST", "/v1/projects/{id}/branches/{branch}/reset", "postgres", D, one(PG, "postgres-project")),
    row("POST", "/v1/projects/{id}/branches/{branch}/backup", "postgres", W, one(PG, "postgres-project")),
    row("POST", "/v1/projects/{id}/branches/{branch}/evict", "postgres", W, one(PG, "postgres-project")),
    row("POST", "/v1/projects/{id}/branches/{branch}/replicas", "postgres", W, one(PG, "postgres-project")).reveals(PG_SECRETS),
    // Decoy roles (roll secrets' Postgres decoys): the proxy refuses their logins; no password.
    row("POST", "/v1/projects/{id}/decoy-roles", "postgres", W, one(PG, "postgres-project")),
    row("DELETE", "/v1/projects/{id}/decoy-roles/{role}", "postgres", W, one(PG, "postgres-project")),
    row("GET", "/v1/projects/{id}/usage", "postgres", R, one(PG, "postgres-project")),
    row("GET", "/v1/endpoints/{id}", "postgres", R, one(PG, "endpoint")).reveals(PG_SECRETS),
    row("PATCH", "/v1/endpoints/{id}", "postgres", W, one(PG, "endpoint")),
    row("DELETE", "/v1/endpoints/{id}", "postgres", D, one(PG, "endpoint")),
    row("POST", "/v1/endpoints/{id}/start", "postgres", W, one(PG, "endpoint")),
    row("POST", "/v1/endpoints/{id}/suspend", "postgres", W, one(PG, "endpoint")),
    // SQL that isn't read-only runs as a role that owns the database's objects but is never the
    // superuser (pg-control's `SqlAs::Writer`), unless the grant may `admin` the endpoint; it
    // drops objects only if the grant may `delete` there.
    // SQL text can carry a value (`INSERT … 'sk_live_…'`): whole on an approval for the person
    // deciding, its length only in audit rows and cards that leave roll (`redacts_body`).
    row("POST", "/v1/endpoints/{id}/query", "postgres", Act::Body(sql_action), one(PG, "endpoint"))
        .redacts_body(&["sql"])
        .capable(&[Action::Admin, Action::Delete])
        .reads_with("read_only", "`roll db sql --read-only`, the postgres_query tool, or `\"read_only\": true` in the body")
        .raises(Action::Write),
    // Tables, columns, indexes and links, never a row; a compute that sleeps isn't woken for it
    // with `wake=false`. One table's defaults, enum words, comments and definitions
    // (`definitions=true`) can hold a value: roll Postgres leaves them out for a caller who may
    // not reveal (`capable`).
    row("GET", "/v1/endpoints/{id}/schema", "postgres", R, one(PG, "endpoint")),
    row("GET", "/v1/endpoints/{id}/schema/{table}", "postgres", R, one(PG, "endpoint")).capable(&[Action::Reveal]),
    // Makes one of roll's short list of extensions that need a superuser (pg_stat_statements), as
    // roll's own SQL: a schema change, never the superuser in the caller's hands.
    row("POST", "/v1/endpoints/{id}/extensions", "postgres", W, one(PG, "endpoint")),
    // What the dashboard's Advice is judged from: tables', indexes' and counters' names, sizes and
    // counts, never a value. As the schema and the two below, `wake=false` answers for a compute
    // that sleeps from what roll kept.
    row("GET", "/v1/endpoints/{id}/advice", "postgres", R, one(PG, "endpoint")),
    // The slowest statements the database's own roles ran, with their text, read as roll's own
    // SQL (read-only SQL's role can't see others' text in pg_stat_statements).
    row("GET", "/v1/endpoints/{id}/slow-queries", "postgres", R, one(PG, "endpoint")),
    // Every session's state, waits and blockers and the health checks, read as roll's own SQL;
    // statements' text only for the database's own roles, never one that holds a password.
    row("GET", "/v1/endpoints/{id}/activity", "postgres", R, one(PG, "endpoint")),
    // ── Redis ──
    row("GET", "/v1/redis", "redis", R, Tgt::AnyGrant),
    row("GET", "/v1/redis/databases", "redis", R, list("id")).reveals(REDIS_SECRETS),
    // A database starts unprotected, so a developer in the project makes one (docs/members.md);
    // asking for it protected, or changing the mark, is a project admin's.
    row("POST", "/v1/redis/databases", "redis", Act::Body(made_protected_action), create("redis", "id")).raises(Action::Write).reveals(REDIS_SECRETS).makes_unprotected(),
    row("GET", "/v1/redis/databases/{id}", "redis", R, one(PG, "database")).reveals(REDIS_SECRETS),
    row("PATCH", "/v1/redis/databases/{id}", "redis", W, one(PG, "database")).reveals(REDIS_SECRETS).admin_if_field(&["protected"]),
    row("DELETE", "/v1/redis/databases/{id}", "redis", D, one(PG, "database")),
    row("POST", "/v1/redis/databases/{id}/branches", "redis", W, one(PG, "database")).reveals(REDIS_SECRETS),
    row("POST", "/v1/redis/databases/{id}/restore", "redis", D, one(PG, "database")),
    // A new password cuts every client using the old one (roll apps' links to it): admin, as
    // Postgres' app-role rotate and search's admin password are; it's in the answer, so the product
    // refuses a grant that can't reveal it too (`capable`).
    row("POST", "/v1/redis/databases/{id}/password", "redis", ADMIN, one(PG, "database")).capable(&[Action::Reveal]),
    row("GET", "/v1/redis/databases/{id}/replicas", "redis", R, one(PG, "database")).reveals(REDIS_SECRETS),
    row("POST", "/v1/redis/databases/{id}/replicas", "redis", W, one(PG, "database")).reveals(REDIS_SECRETS),
    row("GET", "/v1/redis/databases/{id}/usage", "redis", R, one(PG, "database")),
    row("POST", "/v1/redis/databases/{id}/unload", "redis", W, one(PG, "database")),
    // A command can carry a value (`["SET", "session:1", "<value>"]`, `AUTH`, `CONFIG SET
    // requirepass`): whole on an approval, its length elsewhere, as SQL's.
    row("POST", "/v1/redis/databases/{id}/command", "redis", Act::Body(redis_action), one(PG, "database")).also_if(redis_also).redacts_body(&["command"]),
    row("DELETE", "/v1/redis/replicas/{id}", "redis", D, one(PG, "replica")),
    row("POST", "/v1/redis/replicas/{id}/unload", "redis", W, one(PG, "replica")),
    // ── streams ──
    row("GET", "/v1/kafka", "streams", R, Tgt::AnyGrant),
    row("GET", "/v1/streams", "streams", R, list("id")),
    row("POST", "/v1/streams", "streams", W, create("stream", "id")).reveals(STREAM_SECRETS),
    row("GET", "/v1/streams/{s}", "streams", R, one(&["s"], "stream")),
    row("PATCH", "/v1/streams/{s}", "streams", Act::Body(stream_settings_action), one(&["s"], "stream")).also_by(changes),
    row("DELETE", "/v1/streams/{s}", "streams", D, one(&["s"], "stream")),
    // A copy-on-write branch of the stream (roll previews): its answer has the branch's own key.
    row("POST", "/v1/streams/{s}/branches", "streams", W, one(&["s"], "stream")).reveals(STREAM_SECRETS),
    row("GET", "/v1/streams/{s}/keys", "streams", R, one(&["s"], "stream")),
    row("POST", "/v1/streams/{s}/keys", "streams", REVEAL, one(&["s"], "stream")),
    row("DELETE", "/v1/streams/{s}/keys/{username}", "streams", ADMIN, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics", "streams", R, one(&["s"], "stream")),
    row("POST", "/v1/streams/{s}/topics", "streams", W, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics/{t}", "streams", R, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics/{t}/offsets", "streams", R, one(&["s"], "stream")),
    row("PATCH", "/v1/streams/{s}/topics/{t}", "streams", Act::Body(topic_change_action), one(&["s"], "stream")).also_by(changes),
    row("DELETE", "/v1/streams/{s}/topics/{t}", "streams", D, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/groups", "streams", R, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/groups/{g}", "streams", R, one(&["s"], "stream")),
    row("DELETE", "/v1/streams/{s}/groups/{g}", "streams", D, one(&["s"], "stream")),
    row("POST", "/v1/streams/{s}/groups/{g}/reset", "streams", D, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/usage", "streams", R, one(&["s"], "stream")),
    row("POST", "/v1/streams/{s}/topics/{t}/records", "streams", W, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics/{t}/records", "streams", R, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics/{t}/partitions/{p}/records", "streams", R, one(&["s"], "stream")),
    row("GET", "/v1/streams/{s}/topics/{t}/tail", "streams", R, one(&["s"], "stream")),
    row("POST", "/v1/streams/{s}/groups/{g}/commit", "streams", W, one(&["s"], "stream")),
    row("DELETE", "/v1/streams/{s}/groups/{g}/consumers/{c}", "streams", W, one(&["s"], "stream")),
    // ── tasks (rolld's catch-all: classified by the real path) ──
    row("GET", "/v1/tasks/health", "tasks", R, Tgt::AnyGrant),
    // Publishing is the server's as a whole (a message can go to any address), and asks about the
    // topic and the queue it names too.
    row("POST", "/v1/tasks/publish", "tasks", W, Tgt::Product).lends(Lend::Own(tasks_message)),
    row("POST", "/v1/tasks/publish/{*destination}", "tasks", W, Tgt::Product).lends(Lend::OwnPath(tasks_destination)),
    row("POST", "/v1/tasks/batch", "tasks", W, Tgt::Product).array_body().lends(Lend::Own(tasks_batch)),
    row("GET", "/v1/tasks/messages", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("POST", "/v1/tasks/messages/cancel", "tasks", D, Tgt::Product),
    row("GET", "/v1/tasks/messages/{id}", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("DELETE", "/v1/tasks/messages/{id}", "tasks", D, Tgt::Product),
    row("POST", "/v1/tasks/messages/{id}/retry", "tasks", W, Tgt::Product),
    row("GET", "/v1/tasks/dlq", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("POST", "/v1/tasks/dlq/retry", "tasks", W, Tgt::Product),
    row("DELETE", "/v1/tasks/dlq/{id}", "tasks", D, Tgt::Product),
    row("GET", "/v1/tasks/queues", "tasks", R, list_of("tasks-queue", "name")),
    row("GET", "/v1/tasks/queues/{name}", "tasks", R, one(&["name"], "tasks-queue")),
    row("PUT", "/v1/tasks/queues/{name}", "tasks", W, one(&["name"], "tasks-queue")),
    row("DELETE", "/v1/tasks/queues/{name}", "tasks", D, one(&["name"], "tasks-queue")),
    row("POST", "/v1/tasks/queues/{name}/", "tasks", W, one(&["name"], "tasks-queue")),
    row("GET", "/v1/tasks/topics", "tasks", R, list_of("tasks-topic", "name")),
    row("GET", "/v1/tasks/topics/{name}", "tasks", R, one(&["name"], "tasks-topic")),
    row("PUT", "/v1/tasks/topics/{name}", "tasks", W, one(&["name"], "tasks-topic")),
    row("DELETE", "/v1/tasks/topics/{name}", "tasks", D, one(&["name"], "tasks-topic")),
    row("POST", "/v1/tasks/topics/{name}/endpoints", "tasks", W, one(&["name"], "tasks-topic")),
    row("DELETE", "/v1/tasks/topics/{name}/endpoints", "tasks", W, one(&["name"], "tasks-topic")),
    row("GET", "/v1/tasks/schedules", "tasks", R, list_of("tasks-schedule", "id")).reveals(TASKS_SECRETS),
    row("POST", "/v1/tasks/schedules", "tasks", W, Tgt::Product).lends(Lend::Own(tasks_schedule)),
    row("GET", "/v1/tasks/schedules/{id}", "tasks", R, one(&["id"], "tasks-schedule")).reveals(TASKS_SECRETS),
    row("PATCH", "/v1/tasks/schedules/{id}", "tasks", W, one(&["id"], "tasks-schedule")).lends(Lend::Own(tasks_schedule)),
    row("DELETE", "/v1/tasks/schedules/{id}", "tasks", D, one(&["id"], "tasks-schedule")),
    row("POST", "/v1/tasks/schedules/{id}/", "tasks", W, one(&["id"], "tasks-schedule")),
    row("GET", "/v1/tasks/events", "tasks", R, Tgt::Product),
    row("POST", "/v1/tasks/events", "tasks", W, Tgt::Product),
    row("GET", "/v1/tasks/events/{id}", "tasks", R, Tgt::Product),
    row("POST", "/v1/tasks/e/{*name}", "tasks", W, Tgt::Product),
    row("GET", "/v1/tasks/apps", "tasks", R, Tgt::Product),
    row("POST", "/v1/tasks/apps", "tasks", W, Tgt::Product).capable(&[Action::Read]),
    row("DELETE", "/v1/tasks/apps/{id}", "tasks", D, Tgt::Product),
    row("GET", "/v1/tasks/functions", "tasks", R, list_of("tasks-function", "id")),
    row("GET", "/v1/tasks/functions/{id}", "tasks", R, one(&["id"], "tasks-function")),
    row("POST", "/v1/tasks/functions/{id}/", "tasks", W, one(&["id"], "tasks-function")),
    row("POST", "/v1/tasks/functions/{id}/cancel", "tasks", D, one(&["id"], "tasks-function")),
    row("GET", "/v1/tasks/runs", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("GET", "/v1/tasks/runs/{id}", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("GET", "/v1/tasks/runs/{id}/wait", "tasks", R, Tgt::Product).reveals(TASKS_SECRETS),
    row("POST", "/v1/tasks/runs/{id}/cancel", "tasks", D, Tgt::Product),
    row("POST", "/v1/tasks/runs/{id}/rerun", "tasks", W, Tgt::Product),
    row("POST", "/v1/tasks/runs/{id}/retry", "tasks", W, Tgt::Product),
    row("GET", "/v1/tasks/keys", "tasks", REVEAL, Tgt::Product),
    // New signing keys for every receiver: admin, with reveal for the answer (`capable`; roll
    // tasks checks it on the node the request came in on, where the gate's mark is).
    row("POST", "/v1/tasks/keys/rotate", "tasks", ADMIN, Tgt::Product).capable(&[Action::Reveal]),
    row("GET", "/v1/tasks/api-keys", "tasks", R, Tgt::Product),
    row("POST", "/v1/tasks/api-keys", "tasks", REVEAL, Tgt::Product),
    row("DELETE", "/v1/tasks/api-keys/{id}", "tasks", ADMIN, Tgt::Product),
    row("GET", "/v1/tasks/usage", "tasks", R, Tgt::Product),
    row("GET", "/v1/tasks/stats", "tasks", R, Tgt::Product),
    // ── queues ──
    row("GET", "/v1/queues/health", "queues", R, Tgt::AnyGrant),
    row("GET", "/v1/queues/overview", "queues", R, Tgt::Product),
    row("GET", "/v1/queues/rates", "queues", R, Tgt::Product),
    row("GET", "/v1/queues/usage", "queues", R, Tgt::Product),
    row("GET", "/v1/queues/vhosts", "queues", R, list_of("vhost", "name")),
    row("POST", "/v1/queues/vhosts", "queues", W, create("queue", "name")).reveals(QUEUE_SECRETS),
    row("DELETE", "/v1/queues/vhosts/{vhost}", "queues", D, one(&["vhost"], "vhost")),
    // A password for the vhost's own user, or for `user`: the answer is a credential (reveal). A
    // named user, or a new password for one that exists, re-passwords it and widens it to the whole
    // vhost (roll secrets' queue links' users too), as `PUT /v1/queues/users/{name}` does: admin.
    // Only roll queues knows whether the vhost's own user exists yet, so it asks both (`capable`).
    row("POST", "/v1/queues/vhosts/{vhost}/credentials", "queues", REVEAL, one(&["vhost"], "vhost")).admin_if_field(&["user"]).capable(&[Action::Admin, Action::Reveal]),
    row("POST", "/v1/queues/vhosts/{vhost}/suspend", "queues", W, one(&["vhost"], "vhost")),
    row("POST", "/v1/queues/vhosts/{vhost}/wake", "queues", W, one(&["vhost"], "vhost")),
    row("*", "/v1/queues/vhosts/{vhost}/", "queues", M, one(&["vhost"], "vhost")),
    row("POST", "/v1/queues/vhosts/{vhost}/queues/{queue}/purge", "queues", D, one(&["vhost"], "vhost")),
    row("GET", "/v1/queues/connections", "queues", R, Tgt::Product),
    row("DELETE", "/v1/queues/connections/{id}", "queues", ADMIN, Tgt::Product),
    row("GET", "/v1/queues/channels", "queues", R, Tgt::Product),
    row("GET", "/v1/queues/policies", "queues", R, Tgt::Product),
    row("PUT", "/v1/queues/policies/{vhost}/{name}", "queues", ADMIN, one(&["vhost"], "vhost")),
    row("DELETE", "/v1/queues/policies/{vhost}/{name}", "queues", ADMIN, one(&["vhost"], "vhost")),
    row("GET", "/v1/queues/users", "queues", R, Tgt::Product),
    row("PUT", "/v1/queues/users/{name}", "queues", ADMIN, Tgt::Product),
    row("DELETE", "/v1/queues/users/{name}", "queues", ADMIN, Tgt::Product),
    row("PUT", "/v1/queues/permissions/{vhost}/{user}", "queues", ADMIN, one(&["vhost"], "vhost")),
    row("DELETE", "/v1/queues/permissions/{vhost}/{user}", "queues", ADMIN, one(&["vhost"], "vhost")),
    row("GET", "/v1/queues/definitions", "queues", REVEAL, Tgt::Product),
    row("POST", "/v1/queues/definitions", "queues", ADMIN, Tgt::Product),
    row("*", "/v1/queues/migrate", "queues", ADMIN, Tgt::Product),
    // ── storage (rolld's catch-all: classified by the real path) ──
    row("GET", "/v1/storage", "storage", R, Tgt::Product),
    row("GET", "/v1/storage/usage", "storage", R, Tgt::Product),
    row("*", "/v1/storage/accounts", "storage", ADMIN, Tgt::Product).reveals(STORAGE_SECRETS),
    row("GET", "/v1/storage/accounts", "storage", R, Tgt::Product),
    row("*", "/v1/storage/accounts/{id}", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/accounts/{id}", "storage", R, Tgt::Product),
    row("GET", "/v1/storage/buckets", "storage", R, list("name")).reveals(STORAGE_SECRETS),
    // A public bucket is anyone's to read (over S3, or its website): making one, or writing to one
    // that is, counts as sending data out to the flow guard (docs/mcp.md, "Flow guard"), and so do
    // notifications and replication that send its objects' news or copies on.
    row("POST", "/v1/storage/buckets", "storage", W, create("bucket", "name")).reveals(STORAGE_SECRETS).publishes("bucket", bucket_made_public),
    row("GET", "/v1/storage/buckets/{name}", "storage", R, one(&["name"], "bucket")).reveals(STORAGE_SECRETS),
    row("PATCH", "/v1/storage/buckets/{name}", "storage", ADMIN, one(&["name"], "bucket")).reveals(STORAGE_SECRETS).publishes("bucket", bucket_set_public).bucket_policy().lands(Lands::OutWhen(BUCKET_SENDS, bucket_sends_out)),
    row("DELETE", "/v1/storage/buckets/{name}", "storage", D, one(&["name"], "bucket")),
    row("POST", "/v1/storage/buckets/{name}/branches", "storage", W, one(&["name"], "bucket")).reveals(STORAGE_SECRETS).lands(Lands::Bucket),
    row("GET", "/v1/storage/buckets/{name}/", "storage", R, one(&["name"], "bucket")),
    row("DELETE", "/v1/storage/buckets/{name}/object", "storage", D, one(&["name"], "bucket")),
    row("POST", "/v1/storage/buckets/{name}/delete", "storage", D, one(&["name"], "bucket")),
    row("PUT", "/v1/storage/buckets/{name}/upload", "storage", W, one(&["name"], "bucket")).lands(Lands::Bucket),
    // A presigned GET lets whoever holds the link read the object, outside roll; a presigned PUT
    // is a write to the bucket (public or not, as an upload's). An object's URL is always a GET
    // (presigned on a private bucket), so it's held the same way, whenever a tool calls it.
    row("POST", "/v1/storage/buckets/{name}/presign", "storage", REVEAL, one(&["name"], "bucket")).lands(Lands::BucketOr(PRESIGNED_GET, presigns_a_read)).needs_too(presign_also),
    row("POST", "/v1/storage/buckets/{name}/url", "storage", REVEAL, one(&["name"], "bucket")).lands(Lands::Out(PRESIGNED_GET)).needs_too(link_also),
    row("POST", "/v1/storage/buckets/{name}/trash/restore", "storage", W, one(&["name"], "bucket")).lands(Lands::Bucket),
    // A preset that lets others read (anyone, or any of the app's signed-in users) makes the
    // bucket public to the flow guard.
    row("POST", "/v1/storage/buckets/{name}/rules", "storage", ADMIN, one(&["name"], "bucket")).publishes("bucket", preset_lets_others_read),
    row("GET", "/v1/storage/keys", "storage", R, Tgt::Product),
    row("POST", "/v1/storage/keys", "storage", Act::Body(storage_key_action), Tgt::Product).needs_too(storage_key_also),
    row("DELETE", "/v1/storage/keys/{id}", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/roles", "storage", R, Tgt::Product),
    row("*", "/v1/storage/roles", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/roles/{name}", "storage", R, Tgt::Product),
    row("*", "/v1/storage/roles/{name}", "storage", ADMIN, Tgt::Product),
    row("POST", "/v1/storage/roles/{name}/revoke", "storage", ADMIN, Tgt::Product),
    row("POST", "/v1/storage/roles/{name}/sessions", "storage", Act::Body(storage_key_action), Tgt::Product).needs_too(storage_key_also),
    row("POST", "/v1/storage/session-keys/rotate", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/replication-targets", "storage", R, Tgt::Product),
    row("*", "/v1/storage/replication-targets", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/replication-targets/{name}", "storage", R, Tgt::Product),
    row("*", "/v1/storage/replication-targets/{name}", "storage", ADMIN, Tgt::Product),
    row("GET", "/v1/storage/sends", "storage", R, Tgt::Product),
    row("GET", "/v1/storage/cdn", "storage", R, Tgt::Product),
    row("PATCH", "/v1/storage/cdn", "storage", ADMIN, Tgt::Product),
    // Its keys are in the answer only with `?secrets=true`, which storage refuses a grant that may
    // not reveal (`capable`).
    row("GET", "/v1/storage/cdn/worker", "storage", ADMIN, Tgt::Product).capable(&[Action::Reveal]).reveals(CDN_WORKER_SECRETS),
    row("POST", "/v1/storage/iam", "storage", Act::Body(crate::iam_actions::action), Tgt::Product).needs_too(crate::iam_actions::also),
    // Its service key does everything in the account, past every bucket's rules: admin, with reveal
    // for the answer.
    row("GET", "/v1/storage/api", "storage", ADMIN, Tgt::Product).needs_too(mints_credential).capable(&[Action::Reveal]),
    // New keys stop the old ones at once, under every app holding them: admin, with reveal for the
    // answer (`capable`), as a new Redis password.
    row("POST", "/v1/storage/api/keys/rotate", "storage", ADMIN, Tgt::Product).capable(&[Action::Reveal]),
    // Its answer is `GET /v1/storage/api`'s, keys and all.
    row("PUT", "/v1/storage/api/auth", "storage", ADMIN, Tgt::Product).reveals(STORAGE_SECRETS),
    // ── roll sqlite ── (docs/sqlite/http-api.md, "Who may do what")
    row("GET", "/v1/sqlite", "sqlite", R, Tgt::AnyGrant),
    row("GET", "/v1/sqlite/databases", "sqlite", R, list("id")),
    row("POST", "/v1/sqlite/databases", "sqlite", Act::Body(made_protected_action), create("sqlite", "id")).raises(Action::Write).reveals(SQLITE_SECRETS).makes_unprotected(),
    row("GET", "/v1/sqlite/databases/{id}", "sqlite", R, one(PG, "sqlite-database")),
    row("PATCH", "/v1/sqlite/databases/{id}", "sqlite", W, one(PG, "sqlite-database")).admin_if_field(&["protected"]),
    row("DELETE", "/v1/sqlite/databases/{id}", "sqlite", D, one(PG, "sqlite-database")),
    row("POST", "/v1/sqlite/databases/{id}/undelete", "sqlite", W, one(PG, "sqlite-database")),
    // Nobody can bring it back then.
    row("DELETE", "/v1/sqlite/databases/{id}/trash", "sqlite", ADMIN, one(PG, "sqlite-database")),
    row("GET", "/v1/sqlite/databases/{id}/branches", "sqlite", R, one(PG, "sqlite-database")),
    row("POST", "/v1/sqlite/databases/{id}/branches", "sqlite", W, one(PG, "sqlite-database")).reveals(SQLITE_SECRETS),
    row("POST", "/v1/sqlite/databases/{id}/restore", "sqlite", D, one(PG, "sqlite-database")),
    row("GET", "/v1/sqlite/databases/{id}/tokens", "sqlite", R, one(PG, "sqlite-database")),
    row("POST", "/v1/sqlite/databases/{id}/tokens", "sqlite", REVEAL, one(PG, "sqlite-database")).needs_too(full_access_writes),
    // It cuts a client off, as a new Redis password does.
    row("DELETE", "/v1/sqlite/databases/{id}/tokens/{token}", "sqlite", ADMIN, one(PG, "sqlite-database")),
    row("GET", "/v1/sqlite/databases/{id}/usage", "sqlite", R, one(PG, "sqlite-database")),
    row("POST", "/v1/sqlite/databases/{id}/query", "sqlite", Act::Body(sqlite_action), one(PG, "sqlite-database"))
        .redacts_body(&["sql", "params", "statements"])
        .reads_with("read_only", "`roll sqlite query --read-only`, the sqlite_query tool, or `\"read_only\": true` in the body")
        .also_if(sql_writes_too),
    row("GET", "/v1/sqlite/databases/{id}/schema", "sqlite", R, one(PG, "sqlite-database")),
    row("GET", "/v1/sqlite/databases/{id}/dump", "sqlite", R, one(PG, "sqlite-database")),
    // SQL text can drop tables: sqlite asks for `delete` beside it (a file only goes into an empty database).
    row("POST", "/v1/sqlite/databases/{id}/import", "sqlite", W, one(PG, "sqlite-database")).capable(&[Action::Delete]),
    // ── roll mysql ── (docs/mysql/http-api.md, "Who may do what")
    row("GET", "/v1/mysql", "mysql", R, Tgt::AnyGrant),
    row("GET", "/v1/mysql/databases", "mysql", R, list("id")),
    row("POST", "/v1/mysql/databases", "mysql", Act::Body(made_protected_action), create("mysql", "id")).raises(Action::Write).reveals(MYSQL_SECRETS).makes_unprotected(),
    row("GET", "/v1/mysql/databases/{id}", "mysql", R, one(PG, "mysql-database")),
    row("PATCH", "/v1/mysql/databases/{id}", "mysql", W, one(PG, "mysql-database")).admin_if_field(&["protected"]),
    row("DELETE", "/v1/mysql/databases/{id}", "mysql", D, one(PG, "mysql-database")),
    row("POST", "/v1/mysql/databases/{id}/undelete", "mysql", W, one(PG, "mysql-database")),
    row("DELETE", "/v1/mysql/databases/{id}/trash", "mysql", ADMIN, one(PG, "mysql-database")),
    row("GET", "/v1/mysql/databases/{id}/branches", "mysql", R, one(PG, "mysql-database")),
    row("POST", "/v1/mysql/databases/{id}/branches", "mysql", W, one(PG, "mysql-database")).reveals(MYSQL_SECRETS),
    row("POST", "/v1/mysql/databases/{id}/restore", "mysql", D, one(PG, "mysql-database")),
    row("GET", "/v1/mysql/databases/{id}/users", "mysql", R, one(PG, "mysql-database")),
    row("POST", "/v1/mysql/databases/{id}/users", "mysql", REVEAL, one(PG, "mysql-database")).needs_too(full_access_writes),
    // A new password cuts every client using the old one, and is in the answer: as Redis'.
    row("POST", "/v1/mysql/databases/{id}/users/{user}/password", "mysql", ADMIN, one(PG, "mysql-database")).capable(&[Action::Reveal]),
    row("DELETE", "/v1/mysql/databases/{id}/users/{user}", "mysql", ADMIN, one(PG, "mysql-database")),
    row("GET", "/v1/mysql/databases/{id}/usage", "mysql", R, one(PG, "mysql-database")),
    row("POST", "/v1/mysql/databases/{id}/query", "mysql", Act::Body(mysql_action), one(PG, "mysql-database"))
        .redacts_body(&["sql", "params", "statements"])
        .capable(&[Action::Admin])
        .reads_with("read_only", "`roll mysql query --read-only`, the mysql_query tool, or `\"read_only\": true` in the body")
        .also_if(sql_writes_too),
    row("GET", "/v1/mysql/databases/{id}/schema", "mysql", R, one(PG, "mysql-database")),
    // ── NoSQL ──
    row("GET", "/v1/nosql", "nosql", R, Tgt::AnyGrant),
    row("GET", "/v1/nosql/databases", "nosql", R, list("id")).reveals(NOSQL_SECRETS),
    row("POST", "/v1/nosql/databases", "nosql", W, create("nosql", "id")).reveals(NOSQL_SECRETS),
    row("GET", "/v1/nosql/databases/{id}", "nosql", R, one(PG, "nosql-database")).reveals(NOSQL_SECRETS),
    row("PATCH", "/v1/nosql/databases/{id}", "nosql", Act::Body(nosql_patch_action), one(PG, "nosql-database")).raises(Action::Write).reveals(NOSQL_SECRETS),
    row("DELETE", "/v1/nosql/databases/{id}", "nosql", D, one(PG, "nosql-database")),
    row("POST", "/v1/nosql/databases/{id}/branches", "nosql", W, one(PG, "nosql-database")).reveals(NOSQL_SECRETS),
    row("POST", "/v1/nosql/databases/{id}/reset", "nosql", D, one(PG, "nosql-database")).reveals(NOSQL_SECRETS),
    row("POST", "/v1/nosql/databases/{id}/restore", "nosql", D, one(PG, "nosql-database")),
    row("GET", "/v1/nosql/databases/{id}/diff", "nosql", R, one(PG, "nosql-database")),
    row("GET", "/v1/nosql/databases/{id}/imports", "nosql", R, one(PG, "nosql-database")),
    row("POST", "/v1/nosql/databases/{id}/imports", "nosql", D, one(PG, "nosql-database")),
    // A new superuser password: admin, with reveal for the answer (`capable`), as redis's.
    row("POST", "/v1/nosql/databases/{id}/password", "nosql", ADMIN, one(PG, "nosql-database")).capable(&[Action::Reveal]),
    // CQL text can carry a value too: kept whole only for the approver, as SQL's is.
    row("POST", "/v1/nosql/databases/{id}/cql", "nosql", Act::Body(cql_action), one(PG, "nosql-database")).also_if(cql_also).redacts_body(&["query"]),
    row("GET", "/v1/nosql/databases/{id}/schema", "nosql", R, one(PG, "nosql-database")),
    row("GET", "/v1/nosql/databases/{id}/usage", "nosql", R, one(PG, "nosql-database")),
    row("GET", "/v1/nosql/databases/{id}/alternator", "nosql", REVEAL, one(PG, "nosql-database")),
    row("GET", "/v1/nosql/databases/{id}/activity", "nosql", R, one(PG, "nosql-database")),
    row("POST", "/v1/nosql/databases/{id}/flush", "nosql", W, one(PG, "nosql-database")),
    row("POST", "/v1/nosql/databases/{id}/compact", "nosql", W, one(PG, "nosql-database")),
    row("POST", "/v1/nosql/databases/{id}/unload", "nosql", W, one(PG, "nosql-database")),
    // ── search (feature/roll-search) ──
    row("GET", "/v1/search", "search", R, Tgt::AnyGrant),
    row("GET", "/v1/search/clusters", "search", R, list("id")).reveals(SEARCH_SECRETS),
    // Usage summed over the clusters the caller reaches (the route narrows the list as roll-access
    // decides; the gate filters `clusters` too).
    row("GET", "/v1/search/usage", "search", R, Tgt::List { items: Some("clusters"), id_field: "cluster_id", kind: None }),
    row("POST", "/v1/search/clusters", "search", W, create("search", "id")).reveals(SEARCH_SECRETS).lends(Lend::Each(search_parent)),
    row("GET", "/v1/search/clusters/{id}", "search", R, one(PG, "cluster")).reveals(SEARCH_SECRETS),
    row("PATCH", "/v1/search/clusters/{id}", "search", ADMIN, one(PG, "cluster")).reveals(SEARCH_SECRETS),
    row("DELETE", "/v1/search/clusters/{id}", "search", D, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/branches", "search", W, one(PG, "cluster")).reveals(SEARCH_SECRETS),
    // A new admin password: managing the cluster (every client using the old one stops), and the
    // new one is in the answer, so search refuses it to a grant that can't reveal too (`capable`).
    row("POST", "/v1/search/clusters/{id}/password", "search", ADMIN, one(PG, "cluster")).capable(&[Action::Reveal]).lends(Lend::Each(search_secret_write)),
    // A deleted cluster back (its id still resolves while it is kept): a write, like a create.
    row("POST", "/v1/search/clusters/{id}/restore", "search", W, one(PG, "cluster")),
    // A cluster's indices back in place, to a moment inside its history (`at`, keeping an undo
    // copy) or to a copy of it (`from`: previews' restore points, an undo copy): it discards what
    // was written since, so a delete, as every reset is; the copy named in the body is one the
    // caller may write, and whose IP allowlist admits it (search checks both).
    row("POST", "/v1/search/clusters/{id}/reset", "search", D, one(PG, "cluster")),
    // Any request as the cluster's owner. One that answers or sets a credential (decided by
    // search on the API the cluster routes it to) needs reveal too: the gate says whether the
    // grant has it (`capable`), without reading the body.
    row("POST", "/v1/search/clusters/{id}/request", "search", ADMIN, one(PG, "cluster")).capable(&[Action::Reveal]),
    // An API key: its secret is in the answer, so search refuses it to a grant that can't reveal
    // too (`capable`). The action is what the key may do (`search_key_action`): `admin` access
    // (the default) is everything the cluster's own user may do, as the console is; a `data` key
    // deletes indices and sets lifecycle policies (`delete`); an `append` key adds documents
    // (`write`); a `read` key is reveal.
    row("POST", "/v1/search/clusters/{id}/keys", "search", Act::Body(search_key_action), one(PG, "cluster")).capable(&[Action::Reveal]),
    row("DELETE", "/v1/search/clusters/{id}/keys/{key}", "search", ADMIN, one(PG, "cluster")),
    // Keys a web page ships (read-only, rate limited): the new key's secret is in the answer;
    // the list has none.
    row("GET", "/v1/search/clusters/{id}/browser-keys", "search", R, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/browser-keys", "search", REVEAL, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/browser-keys/{key}", "search", ADMIN, one(PG, "cluster")),
    // A browser key's usage: counts and reasons, top users and origins (never a body or address).
    row("GET", "/v1/search/clusters/{id}/browser-keys/{key}/usage", "search", R, one(PG, "cluster")),
    // A derivable browser key's new signing secret: a credential, in the answer.
    // A new signing secret: keys derived under the old one stop working at once. Admin, with reveal
    // for the answer (`capable`).
    row("POST", "/v1/search/clusters/{id}/browser-keys/{key}/rotate", "search", ADMIN, one(PG, "cluster")).capable(&[Action::Reveal]),
    // A branch's own browser keys after its parent's (roll previews): it revokes the ones it made
    // before (admin, as a revoke is), and the keys and secrets are in the answer (search asks
    // reveal too, the row's `capable`).
    row("POST", "/v1/search/clusters/{id}/browser-keys/from-parent", "search", ADMIN, one(PG, "cluster")).capable(&[Action::Reveal]),
    // Revokes the copies that stand for no parent key any longer: admin, as a revoke is.
    row("POST", "/v1/search/clusters/{id}/browser-keys/from-parent/prune", "search", ADMIN, one(PG, "cluster")),
    // A snapshot repository, the only way its credentials can be roll secrets references: it
    // changes the cluster as the console does; roll secrets checks `reveal` on each reference
    // itself (search_control::secret_refs).
    row("PUT", "/v1/search/clusters/{id}/repositories/{name}", "search", ADMIN, one(PG, "cluster")),
    // A migration's listing reads another Elasticsearch or OpenSearch through roll with
    // credentials the caller gives (never kept) and changes nothing on roll: a write. The
    // migration itself adds to the cluster's reindex whitelist (an admin's setting), creates
    // indices with the remote's settings and aliases and starts reindex tasks as the cluster's
    // own user (what the console does, an admin's): admin.
    row("POST", "/v1/search/clusters/{id}/migrate/inspect", "search", W, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/migrate", "search", ADMIN, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/remotes", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/remotes/{alias}", "search", ADMIN, one(PG, "cluster")).lends(Lend::Each(search_remote)),
    row("DELETE", "/v1/search/clusters/{id}/remotes/{alias}", "search", ADMIN, one(PG, "cluster")),
    // Health alerts (search-control's `alerts`): a rule makes roll send what it observes of the
    // cluster to a URL or a channel (write); their secrets are never answered.
    row("GET", "/v1/search/clusters/{id}/alerts", "search", R, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/alerts", "search", W, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/alerts/{rule}", "search", R, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/alerts/{rule}", "search", D, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/alerts/{rule}/test", "search", W, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/alerts/{rule}/deliveries", "search", R, one(PG, "cluster")),
    // The cluster's push export over OTLP (search-control's `exports`): it sends the cluster's
    // metrics, slow log (queries' and documents' sources) and audit log to a URL the caller
    // chooses, with a collector's key in its headers (sealed, never answered), so setting it is
    // admin, as an outside integration's setup is; stopping it too (it silences the audit
    // log's copy). Reading it (state, never the headers' values or the URL's query) is a read; a
    // test send to where it already points, a write, as a health alert's is.
    // A roll stream's topic into the cluster: `read` on the stream is asked by search itself
    // (`Grant::allows`, and roll-access for the maker on every read).
    row("POST", "/v1/search/clusters/{id}/connectors/roll-stream", "search", W, one(PG, "cluster")),
    // A roll Postgres table or query into the cluster: roll makes a reader role of the connector's
    // own on the database, whose password only a sync ever holds, so linking lends the database
    // (`reveal` on it, as linking it to a roll apps service does); search asks the maker's reveal
    // again on every sync. Listing, reading, pausing and deleting the links are the cluster's.
    row("POST", "/v1/search/clusters/{id}/connectors/roll-postgres", "search", W, one(PG, "cluster")).lends(Lend::Each(search_postgres_link)),
    row("GET", "/v1/search/clusters/{id}/connectors/roll-postgres", "search", R, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/connectors/roll-postgres/{connector}", "search", R, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/connectors/roll-postgres/{connector}", "search", D, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/pause", "search", W, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/connectors/roll-postgres/{connector}/resume", "search", W, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/export", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/export", "search", ADMIN, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/export", "search", ADMIN, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/export/test", "search", W, one(PG, "cluster")),
    // Past a batch the collector keeps refusing: what the export never sends is the admin's call,
    // as an audit sink's skip is the operator's.
    row("POST", "/v1/search/clusters/{id}/export/streams/{stream}/skip", "search", ADMIN, one(PG, "cluster")),
    // Inference endpoints keyed by a project's secret: making one changes the cluster as the
    // console does; roll secrets checks `reveal` on the secret itself, as the caller.
    row("GET", "/v1/search/clusters/{id}/inference/secrets", "search", R, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/inference/secrets", "search", ADMIN, one(PG, "cluster")),
    // Request metrics and the slow logs (queries' and documents' sources, cut): reads of the
    // cluster's data.
    row("GET", "/v1/search/clusters/{id}/metrics", "search", R, one(PG, "cluster")),
    // The same numbers as a Prometheus scrape target (OpenMetrics text): a read, so a scraper's
    // token needs only `read` on the one cluster.
    row("GET", "/v1/search/clusters/{id}/metrics/prometheus", "search", R, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/slowlog", "search", R, one(PG, "cluster")),
    // The security audit log: a read, not a reveal (entries never hold a credential).
    row("GET", "/v1/search/clusters/{id}/audit", "search", R, one(PG, "cluster")),
    // Search analytics: the indices' query text, aggregated; a read of the cluster's data.
    row("GET", "/v1/search/clusters/{id}/analytics", "search", R, one(PG, "cluster")),
    // Discover's saved searches (views of the cluster, kept in roll's catalogue): reading them is
    // a read of the cluster, keeping, renaming or removing one a write (no data goes with it).
    row("GET", "/v1/search/clusters/{id}/saved-searches", "search", R, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/saved-searches", "search", W, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/saved-searches/{search}", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/saved-searches/{search}", "search", W, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/saved-searches/{search}", "search", W, one(PG, "cluster")),
    // A chat profile's answer (docs/search/rag.md): a read of what the profile retrieves, run as
    // the cluster's owner, answered by the owner's model under the profile's daily token cap.
    // The profile names its index or search application, so it stays the cluster's.
    row("POST", "/v1/search/clusters/{id}/chat/{profile}", "search", R, one(PG, "cluster")),
    row("*", "/v1/search/clusters/{id}/", "search", M, one(PG, "cluster")),
    // An index's routes are about those indices (`{index}`: a name, or on reads an expression),
    // so a rule can grant some of a cluster's indices. The console (`request`) and the index list
    // stay the cluster's: they reach every index.
    row("*", "/v1/search/clusters/{id}/indices/{index}", "search", M, one(PG, "cluster")).index("index"),
    row("*", "/v1/search/clusters/{id}/indices/{index}/", "search", M, one(PG, "cluster")).index("index"),
    row("POST", "/v1/search/clusters/{id}/indices/{index}/search", "search", R, one(PG, "cluster")).index("index"),
    // A preset makes the index and a search application over it alone, named after it
    // (`<index>-search`, refused when the name is taken): a write of the index.
    row("POST", "/v1/search/clusters/{id}/indices/{index}/preset", "search", W, one(PG, "cluster")).index("index"),
    // ES|QL, read-only: a query names its own indices, so the engine checks each it reads against
    // the indices the grant reaches (`IndexScope` on the cluster's route, the path's on an index's).
    row("POST", "/v1/search/clusters/{id}/esql", "search", R, one(PG, "cluster")).filters_index(),
    row("POST", "/v1/search/clusters/{id}/indices/{index}/esql", "search", R, one(PG, "cluster")).index("index"),
    // Analyzing text with an index's analyzers reads the index.
    row("POST", "/v1/search/clusters/{id}/indices/{index}/analyze", "search", R, one(PG, "cluster")).index("index"),
    // Scoring search configurations against judgments runs searches of the index, nothing else.
    row("POST", "/v1/search/clusters/{id}/indices/{index}/evaluate", "search", R, one(PG, "cluster")).index("index"),
    row("POST", "/v1/search/clusters/{id}/indices/{index}/delete_by_query", "search", D, one(PG, "cluster")).index("index"),
    // Each document indexed again (embedding a field added since): write; a script can delete
    // (`ctx.op = 'delete'`), so with one it's delete, as a bulk's script is.
    row("POST", "/v1/search/clusters/{id}/indices/{index}/update_by_query", "search", Act::Raw(update_by_query_action), one(PG, "cluster")).also_by(changes).index("index"),
    // A task's status and result (an update by query's): a read of the cluster.
    row("GET", "/v1/search/clusters/{id}/tasks/{task}", "search", R, one(PG, "cluster")),
    // A bulk can delete as well as index: its action lines decide.
    row("POST", "/v1/search/clusters/{id}/indices/{index}/bulk", "search", Act::Raw(bulk_action), one(PG, "cluster")).also_by(bulk_also).index("index"),
    // Query suggestions built from the index's search analytics: reading them (aggregated query
    // text, like the analytics) and rebuilding its suggestions index now (a write of the cluster).
    row("GET", "/v1/search/clusters/{id}/indices/{index}/suggestions", "search", R, one(PG, "cluster")).index("index"),
    row("POST", "/v1/search/clusters/{id}/indices/{index}/suggestions/rebuild", "search", W, one(PG, "cluster")).index("index"),
    // Relevance tuning: an index's settings (the engine refuses private, internal and managed
    // ones to every caller) change how it searches, as a mapping does, so they're write, except a
    // lifecycle policy, which can delete the index (`index_settings_action`); `_explain` reads one
    // document's score.
    row("PUT", "/v1/search/clusters/{id}/indices/{index}/settings", "search", Act::Raw(index_settings_action), one(PG, "cluster")).also_by(changes).index("index"),
    row("POST", "/v1/search/clusters/{id}/indices/{index}/explain/{doc}", "search", R, one(PG, "cluster")).index("index"),
    // Synonyms sets and query rulesets are the cluster's (any index's analyzer or query may name
    // one): reading them is read; putting or deleting a set, a rule or a ruleset changes search
    // behaviour, never a credential, so it's write; testing a ruleset reads it.
    row("GET", "/v1/search/clusters/{id}/synonyms", "search", R, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/synonyms/{set}", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/synonyms/{set}", "search", W, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/synonyms/{set}", "search", W, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/synonyms/{set}/{rule}", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/synonyms/{set}/{rule}", "search", W, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/synonyms/{set}/{rule}", "search", W, one(PG, "cluster")),
    // Judgment lists are indices of the cluster (`roll-judgments-<name>`): a list's routes are
    // about its index, so a rule can grant some of a cluster's lists (`"index":
    // "roll-judgments-shop-*"`); the list of lists answers those the grant reaches.
    row("GET", "/v1/search/clusters/{id}/judgments", "search", R, one(PG, "cluster")).filters_index(),
    row("GET", "/v1/search/clusters/{id}/judgments/{name}", "search", R, one(PG, "cluster")).index_named("name", JUDGMENTS),
    row("PUT", "/v1/search/clusters/{id}/judgments/{name}", "search", W, one(PG, "cluster")).index_named("name", JUDGMENTS),
    row("DELETE", "/v1/search/clusters/{id}/judgments/{name}", "search", D, one(PG, "cluster")).index_named("name", JUDGMENTS),
    // Writes the list; reading the body's `index`'s click analytics needs read there too, which
    // the product asks (`roll_auth::OtherIndex`).
    row("POST", "/v1/search/clusters/{id}/judgments/{name}/_from_clicks", "search", W, one(PG, "cluster")).index_named("name", JUDGMENTS),
    row("GET", "/v1/search/clusters/{id}/query_rules", "search", R, one(PG, "cluster")),
    row("GET", "/v1/search/clusters/{id}/query_rules/{ruleset}", "search", R, one(PG, "cluster")),
    row("PUT", "/v1/search/clusters/{id}/query_rules/{ruleset}", "search", W, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/query_rules/{ruleset}", "search", W, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/query_rules/{ruleset}/test", "search", R, one(PG, "cluster")),
    // The web crawler's verified domains and origins are each cluster's own (the token is its
    // owner's, shared by their clusters, but a verification and its limits aren't), so a grant
    // on one cluster reaches that cluster's alone. Starting, checking or dropping one changes the
    // limits its crawls get: write. The token it answers is meant to be published (DNS or the
    // origin), not a credential.
    row("GET", "/v1/search/clusters/{id}/site-verifications", "search", R, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/site-verifications", "search", W, one(PG, "cluster")),
    row("DELETE", "/v1/search/clusters/{id}/site-verifications/{site}", "search", W, one(PG, "cluster")),
    row("POST", "/v1/search/clusters/{id}/site-verifications/{site}/check", "search", W, one(PG, "cluster")),
    // `crawl-test` stores nothing, but it makes roll send requests to a site: write.
    row("POST", "/v1/search/clusters/{id}/crawl-test", "search", W, one(PG, "cluster")),
    // ── secrets (feature/roll-secrets, docs/secrets.md) ──
    // The caller and its grant's project (`roll run`), and health: any grant.
    row("GET", "/v1/secrets/whoami", "secrets", R, Tgt::AnyGrant),
    row("GET", "/v1/secrets/health", "secrets", R, Tgt::AnyGrant),
    // Search across projects: secrets keeps each project's results only where the token may read
    // (`Grant::allows`, one check per project inside the request).
    row("GET", "/v1/secrets/search", "secrets", R, Tgt::AnyGrant),
    row("GET", "/v1/secrets/findings", "secrets", R, Tgt::AnyGrant),
    // What stops when a resource moves: secrets answers only an admin of the project it's at home
    // in, and names only the keys the grant may read.
    row("GET", "/v1/secrets/moves/{kind}/{ref}", "secrets", R, Tgt::AnyGrant),
    // Deleted projects in their recovery window: secrets keeps those the caller may recover (an
    // admin of their secrets, asked of the grant per project, or the person whose project it was).
    row("GET", "/v1/secrets/deleted", "secrets", R, Tgt::AnyGrant),
    // Recovering one is its secrets admin's, as deleting it was.
    row("POST", "/v1/secrets/projects/{project}/recover", "secrets", ADMIN, one(&["project"], "project")),
    // A deleted environment's recovery is its admin's (docs/secrets.md, "When a secret, an
    // environment or the project goes").
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/recover", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("GET", "/v1/secrets/projects/{project}/", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("GET", "/v1/secrets/projects/{project}", "secrets", R, one(&["project"], "project")),
    // How long a project keeps old values (history_days): purging is the project admin's. Its
    // break-glass list (who may push past the leak hook) decides for others: roll secrets asks a
    // standing admin's session for it, by the body (D16).
    row("PATCH", "/v1/secrets/projects/{project}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("PUT", "/v1/secrets/projects/{project}/", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("DELETE", "/v1/secrets/projects/{project}/", "secrets", D, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // A rename (`slug`) changes what rules naming the old or new slug reach: roll secrets asks a
    // standing admin's session for it, by the body (D16); a name, expiry or max age is any admin's.
    row("PATCH", "/v1/secrets/projects/{project}/environments/{env}", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/secrets/projects/{project}/environments/order", "secrets", ADMIN, one(&["project"], "project")),
    // A decoy key (docs/secrets.md, "Decoys"): an admin's, and it answers the key, never its value.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/decoys", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing(),
    // Imports: write, reveal on each in-project source, admin for another project's folder.
    row("PUT", "/v1/secrets/projects/{project}/environments/{env}/imports", "secrets", Act::Body(secrets_imports_action), one(&["project"], "project")).raises(Action::Write)
        .array_body()
        .env(EnvFrom::Param("env"))
        .path_query("path")
        .copies_from(CopyFrom::Each(secrets_import_sources)),
    // Promote copies the selected keys' values from `?from=` into `{env}`: reveal there too.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/promote", "secrets", W, one(&["project"], "project"))
        .env(EnvFrom::Param("env"))
        .path_query("path")
        .copies_from(CopyFrom::Query("from")),
    // Findings across every environment (expired, missing, exposed, weak, …), names only: read on
    // the project. Secrets keeps only what the caller may read (weak ones: may reveal).
    // `filters_itself`: secrets asks the caller's `Grant` for each finding, so a token limited to
    // some environments or folders gets theirs and nothing else.
    row("GET", "/v1/secrets/projects/{project}/health", "secrets", R, one(&["project"], "project")).filters_itself(),
    // A finding isn't to fix, with a reason, and taking that back: write where the finding is (the
    // project's admin for one with no environment), which secrets checks against the body's
    // environment and folder (`filters_itself`).
    row("POST", "/v1/secrets/projects/{project}/health/dismiss", "secrets", W, one(&["project"], "project")).filters_itself(),
    row("POST", "/v1/secrets/projects/{project}/health/reopen", "secrets", W, one(&["project"], "project")).filters_itself(),
    row("POST", "/v1/secrets/projects/{project}/adopt", "secrets", ADMIN, one(&["project"], "project")),
    // Which candidates are this project's stored values (`roll secrets scan`): read on the
    // project. Secrets keeps only matches in folders the caller may reveal, so it's no oracle.
    row("POST", "/v1/secrets/projects/{project}/leaks", "secrets", R, one(&["project"], "project")).filters_itself(),
    // A scanner's check (a pre-receive hook): which whole candidates are values, never a value
    // and never which one it would have been. Its own action, `scan`, so a scanner's token needs
    // no `read` or `reveal`; secrets keeps only matches where the caller may scan.
    row("POST", "/v1/secrets/projects/{project}/scan", "secrets", SCAN, one(&["project"], "project")).filters_itself(),
    // Validity checks (docs/secrets.md, "Is it live?"): asking a credential's provider whether a
    // credential found in code works is a write (it calls out and is audited, rate-limited per
    // project); a kept answer by fingerprint (never the value) is a read.
    row("POST", "/v1/secrets/projects/{project}/validity", "secrets", W, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/unstored/{fingerprint}", "secrets", R, one(&["project"], "project")),
    // Rotators: URLs roll calls to issue and revoke values that live outside roll. Listing shows
    // names and hosts; adding one answers its signing secret once; both changes are admin.
    row("GET", "/v1/secrets/projects/{project}/rotations", "secrets", R, one(&["project"], "project")),
    // A customer-managed key wrapping the project's data key: seeing, setting and removing it are
    // the project admin's (it decides whether roll can read the project at all).
    row("*", "/v1/secrets/projects/{project}/kms", "secrets", ADMIN, one(&["project"], "project")),
    // Rotating the project's data key (a new one seals; the sweeper re-encrypts and destroys the
    // older one): the project admin's, as the wrapping is.
    row("POST", "/v1/secrets/projects/{project}/kms/rotate-data-key", "secrets", ADMIN, one(&["project"], "project")),
    // AWS roles a project registers for dynamic credentials: listing is a read; adding one (roll
    // assumes it to check) and deleting one are admin.
    row("GET", "/v1/secrets/projects/{project}/aws-roles", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/aws-roles", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/aws-roles/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/aws-roles/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/aws-users", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/aws-users", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/aws-users/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/aws-users/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/rotators", "secrets", R, one(&["project"], "project")),
    // A signing secret signs calls that mint vendor keys: shown only to who may also reveal.
    row("POST", "/v1/secrets/projects/{project}/rotators", "secrets", ADMIN, one(&["project"], "project")).reveals(&["secret"]),
    row("DELETE", "/v1/secrets/projects/{project}/rotators/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/rotators/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/rotators/{id}/rotate-secret", "secrets", ADMIN, one(&["project"], "project")).reveals(&["secret"]),
    // SaaS rotators: vendor credentials roll issues and revokes keys with. Listing shows vendors
    // and targets; the credential is never answered, so adding one reveals nothing.
    row("GET", "/v1/secrets/projects/{project}/saas", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/saas", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/saas/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/saas/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/public-certs", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/public-certs", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/public-certs/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/public-certs/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/public-certs/{id}/renew", "secrets", W, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/public-certs/{id}/revoke", "secrets", ADMIN, one(&["project"], "project")),
    // Lists only the keys the caller's grant reaches (`Grants::reaches_key`, each key's name as
    // its index), so a rule limited to some keys sees those.
    row("GET", "/v1/secrets/projects/{project}/transit", "secrets", R, one(&["project"], "project")).filters_index(),
    row("POST", "/v1/secrets/projects/{project}/transit", "secrets", ADMIN, one(&["project"], "project")),
    // Each key's routes name it (`.index("name")`): a rule can grant one key
    // (`{"id": "prj_x", "index": "payments"}`); the list and making a key stay the project's.
    row("PATCH", "/v1/secrets/projects/{project}/transit/{name}", "secrets", ADMIN, one(&["project"], "project")).index("name"),
    row("DELETE", "/v1/secrets/projects/{project}/transit/{name}", "secrets", ADMIN, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/rotate", "secrets", ADMIN, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/encrypt", "secrets", W, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/rewrap", "secrets", W, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/decrypt", "secrets", REVEAL, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/datakey", "secrets", REVEAL, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/sign", "secrets", W, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/verify", "secrets", R, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/hmac", "secrets", W, one(&["project"], "project")).index("name"),
    row("POST", "/v1/secrets/projects/{project}/transit/{name}/hmac/verify", "secrets", W, one(&["project"], "project")).index("name"),
    row("GET", "/v1/secrets/projects/{project}/transit/{name}/public", "secrets", R, one(&["project"], "project")).index("name"),
    row("GET", "/v1/secrets/projects/{project}/cas", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas", "secrets", ADMIN, one(&["project"], "project")),
    // `write` on the project, or on the environment the body names when the CA lists it (as
    // linking it there); roll secrets checks that the CA lists it.
    // `write` on the CA (`{id: project, index: "ca:<id>"}`, `roll_auth::scope::ca_part`): a rule
    // naming the CA signs under it and reaches nothing else; roll secrets asks again with the CA's
    // environments (`need_to_sign`).
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/sign", "secrets", W, one(&["project"], "project")).env(EnvFrom::Body("environment")).index_named("id", "ca:"),
    row("PUT", "/v1/secrets/projects/{project}/cas/{id}/chain", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/renew", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/cas/{id}/certificates", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/revoke", "secrets", W, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/cas/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // ACME on a CA: its directory, pre-authorization and External Account Bindings. A binding's
    // HMAC key is answered once, to who may also reveal; making, revoking and pre-authorizing are
    // the project admin's (an account acts with its binding's names).
    row("GET", "/v1/secrets/projects/{project}/cas/{id}/acme", "secrets", R, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/cas/{id}/acme", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/eab", "secrets", ADMIN, one(&["project"], "project")).reveals(&["hmac_key"]),
    row("DELETE", "/v1/secrets/projects/{project}/cas/{id}/acme/eab/{eab}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/cas/{id}/acme/devices", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/devices", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/acme/devices/remove", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/cas/{id}/est", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/est/bindings", "secrets", ADMIN, one(&["project"], "project")).reveals(&["password"]),
    row("DELETE", "/v1/secrets/projects/{project}/cas/{id}/est/bindings/{binding}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/cas/{id}/est/bindings/{binding}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cas/{id}/est/proxies", "secrets", ADMIN, one(&["project"], "project")).reveals(&["secret"]),
    row("DELETE", "/v1/secrets/projects/{project}/cas/{id}/est/proxies/{proxy}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/ssh-cas", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/ssh-cas", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/ssh-cas/{id}/sign-host", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/ssh-cas/{id}/sign-user", "secrets", REVEAL, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/ssh-cas/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/cloud-accounts", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/cloud-accounts", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/cloud-accounts/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/github-apps", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/github-apps", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/github-apps/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/github-apps/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/outside-databases", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/outside-databases", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/outside-databases/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // LDAP and Active Directory: listing never shows the bind password; registering takes one.
    row("GET", "/v1/secrets/projects/{project}/directories", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/directories", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/directories/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/directories/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // Snowflake accounts: listing never shows the admin's private key; registering takes one.
    row("GET", "/v1/secrets/projects/{project}/snowflake-accounts", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/snowflake-accounts", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/snowflake-accounts/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/snowflake-accounts/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // MongoDB Atlas projects: listing shows the service account's client id, never its secret;
    // registering takes one.
    row("GET", "/v1/secrets/projects/{project}/atlas-projects", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/atlas-projects", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/atlas-projects/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/atlas-projects/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // Gateways into private networks (docs/secrets.md, "Gateways"): records are the project's;
    // a gateway's own link is write on the gateway by its id, which only its token's rule names
    // (a project-wide rule doesn't reach it).
    row("GET", "/v1/secrets/projects/{project}/gateways", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/gateways", "secrets", ADMIN, one(&["project"], "project")).reveals(&["token"]),
    row("DELETE", "/v1/secrets/projects/{project}/gateways/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/gateways/{id}/connect", "secrets", W, one(&["id"], "gateway")),
    row("PATCH", "/v1/secrets/projects/{project}/outside-databases/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/outside-databases/{id}/rotate-admin", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/kubernetes", "secrets", R, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/kubernetes", "secrets", ADMIN, one(&["project"], "project")),
    row("PATCH", "/v1/secrets/projects/{project}/kubernetes/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/kubernetes/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // A backup seals every environment's values to a key the caller chooses; a restore loads a
    // whole project; a verify compares an opened backup with every value. All admin; a backup and a
    // verify need reveal over the whole project too, which secrets asks (and `sealed` is a credential).
    row("POST", "/v1/secrets/projects/{project}/backup", "secrets", ADMIN, one(&["project"], "project")).reveals(&["sealed"]),
    row("POST", "/v1/secrets/projects/{project}/backup/verify", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/backup/latest", "secrets", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/secrets/projects/{project}/backup/schedule", "secrets", ADMIN, one(&["project"], "project")),
    row("PUT", "/v1/secrets/projects/{project}/backup/schedule", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/backup/schedule", "secrets", ADMIN, one(&["project"], "project")),
    // An archive that sets protection, folder policies or break-glass decides for others: roll
    // secrets asks a standing admin's session for it, by the body (D16), as setting each does.
    row("POST", "/v1/secrets/projects/{project}/restore", "secrets", ADMIN, one(&["project"], "project")),
    // Who must approve a change, and whether one is needed (protection, its approvals and
    // approvers, a folder's policy): deciding for others, so a person's standing rules alone (D16:
    // an elevated admin could drop the approvals, write, and put them back) and their own signed-in
    // session, never a token (theirs, `roll login`'s, an agent's). Applying or rolling back
    // without approval (`bypass`) is decided in roll secrets, by its body.
    row("PUT", "/v1/secrets/projects/{project}/environments/{env}/policy", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("changing who must approve an environment's changes", "/dashboard/projects/{project}/secrets?env={env}"),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("changing a folder's approvals", "/dashboard/projects/{project}/secrets?env={env}"),
    row("DELETE", "/v1/secrets/projects/{project}/environments/{env}/folder-policies", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("removing a folder's approvals", "/dashboard/projects/{project}/secrets?env={env}"),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/review", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("reviewing a change request", "/dashboard/projects/{project}/secrets?env={env}&tab=requests"),
    // Approved reveals (docs/secrets.md, "Approved reveals"): asking and reading are read (roll
    // secrets asks reveal of whoever asks: an approval never widens what they may reveal); deciding
    // is another person's call for them, as a review is: their standing admin role and their own
    // signed-in session, never a token or an agent.
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")),
    // What reads an environment as people, with the lasting approval each was made under: its
    // standing admins' review, who decide its reveal requests (names and hosts, never a value;
    // roll secrets decides that), and what reads as anyone else who reads it ("mine"), to renew.
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/lasting-access", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/lasting-access/{registration}/{id}/renew", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/approve", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("approving a reveal request", "/dashboard/projects/{project}/secrets?env={env}&tab=requests"),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/deny", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("denying a reveal request", "/dashboard/projects/{project}/secrets?env={env}&tab=requests"),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/reveal-requests/{id}/withdraw", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).standing().session_only("withdrawing a reveal request's approval", "/dashboard/projects/{project}/secrets?env={env}&tab=requests"),
    // Values and a folder's list answer only the keys the grant reaches (a rule limited to some
    // keys reads those alone).
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/values", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").filters_keys(),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").filters_keys(),
    // A batch writes only keys the grant reaches: roll secrets refuses one naming others.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/changes", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").filters_keys(),
    // A watcher's read of what changed since the values it holds: values, so reveal. It and the
    // folder's digest (what a watch polls) are worked out over the keys the grant reaches.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/values/delta", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").filters_keys(),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/digest", "secrets", R, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").filters_keys(),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/value", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // A TOTP key's current code is a credential: reveal, never the prefix's read.
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // Checking a code reveals nothing (`{valid}`), but it's a guessing oracle over a million codes:
    // write, as an HMAC verify is, so only who could set the seed may ask. Not reveal: a service
    // that checks codes never needs to read one.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/totp/verify", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/versions/{v}/value", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // What hands out more than the request itself: syncs (they push values
    // elsewhere), audit sinks and required keys are admin; a share link of a value reveals it.
    row("*", "/v1/secrets/projects/{project}/syncs", "secrets", ADMIN, one(&["project"], "project")).reveals(&["signing_secret"]),
    row("GET", "/v1/secrets/projects/{project}/syncs", "secrets", R, one(&["project"], "project")),
    row("*", "/v1/secrets/projects/{project}/syncs/", "secrets", ADMIN, one(&["project"], "project")),
    // Editing a sync chooses where its values go, as making one does.
    row("PUT", "/v1/secrets/projects/{project}/syncs/{id}", "secrets", ADMIN, one(&["project"], "project")),
    // The events feed (docs/secrets.md, "Events"): names, kinds and counts, never a value. Secrets
    // asks the caller's `Grant` for each event's environment (and for `environment=`'s), so a token
    // limited to some environments reads only theirs.
    row("GET", "/v1/secrets/projects/{project}/events", "secrets", R, one(&["project"], "project")).filters_itself(),
    // A person's own notifications of those events (docs/secrets.md, "Being told"): whoever may read
    // the project may be told of what they read; secrets asks their rights again for every event
    // it sends, and lists or deletes only their own (all of the project's for its admins).
    row("*", "/v1/secrets/projects/{project}/notifications", "secrets", R, one(&["project"], "project")),
    row("*", "/v1/secrets/projects/{project}/notifications/", "secrets", R, one(&["project"], "project")),
    // Checking the audit log's chain answers where it breaks, never what a row says.
    row("GET", "/v1/secrets/projects/{project}/audit/verify", "secrets", R, one(&["project"], "project")),
    row("*", "/v1/secrets/projects/{project}/audit/sinks", "secrets", ADMIN, one(&["project"], "project")).reveals(&["secret"]),
    row("*", "/v1/secrets/projects/{project}/audit/sinks/", "secrets", ADMIN, one(&["project"], "project")),
    // Pausing a sink or sending it a test event: where the audit log goes is the project admin's.
    row("PATCH", "/v1/secrets/projects/{project}/audit/sinks/{id}", "secrets", ADMIN, one(&["project"], "project")),
    row("POST", "/v1/secrets/projects/{project}/audit/sinks/{id}/test", "secrets", ADMIN, one(&["project"], "project")),
    row("PUT", "/v1/secrets/projects/{project}/required", "secrets", ADMIN, one(&["project"], "project")),
    // Identities mint tokens, as `tokens` does: seeing or changing them is the project admin's.
    row("*", "/v1/secrets/projects/{project}/identities", "secrets", ADMIN, one(&["project"], "project")),
    row("*", "/v1/secrets/projects/{project}/identities/", "secrets", ADMIN, one(&["project"], "project")),
    // Pinning an issuer's keys decides which tokens log in as the identity: the identity's admin.
    row("PUT", "/v1/secrets/projects/{project}/identities/{id}/jwks", "secrets", ADMIN, one(&["project"], "project")),
    // A machine identity's bootstrap token: the identity's admin, and the answer is a credential.
    row("POST", "/v1/secrets/projects/{project}/identities/{id}/bootstrap", "secrets", ADMIN, one(&["project"], "project")).reveals(&["secret"]),
    // Renewing a lease extends a credential whoever could read it holds. Its environment is the
    // lease's, which only roll secrets knows: decided about the project, and asked again there.
    row("POST", "/v1/secrets/projects/{project}/leases/{id}/renew", "secrets", REVEAL, one(&["project"], "project")),
    // Ending a credential only takes access away: whoever could reveal it may.
    row("DELETE", "/v1/secrets/projects/{project}/leases/{id}", "secrets", REVEAL, one(&["project"], "project")),
    // Exporting an environment's folder shares it with another project.
    // Sharing a folder with another project decides who reads it: roll secrets asks a standing
    // admin for any new share, and their own signed-in session for a protected folder or one under
    // a folder policy (D16). Not `.standing().session_only()` here: the row can't tell a protected
    // folder from any other, and unsharing stays any admin's (a token ends a share in an incident).
    row("PUT", "/v1/secrets/projects/{project}/environments/{env}/exports", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")),
    // Who and what can read a folder: the project's credentials, as the tokens list (a project admin's).
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/reach", "secrets", ADMIN, one(&["project"], "project")),
    // An incident's cut-off revokes the project's credentials that reach a folder, and its freeze
    // locks readers out until an admin lifts it: both the project admin's, as reach is. Lifting it
    // is an incident's decision, so a person's standing rules alone (D16): an elevated admin, who
    // may be whom the incident is about, never lets every reader back in. Cutting off only takes
    // access away, so an elevation may.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/reach/cut-off", "secrets", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/environments/{env}/reach/cut-off", "secrets", ADMIN, one(&["project"], "project")).standing(),
    // A share of a stored key (`from`) is a reveal there; one of a value from elsewhere, of the project.
    row("POST", "/v1/secrets/projects/{project}/shares", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Body("from.environment")).path_body("from.path"),
    // A secret request asks someone outside roll for a folder's values: its answer is written as
    // the asker, so asking is a write there; the list shows names only; cancelling is the asker's
    // (or the folder admin's: the product checks).
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/value-requests", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path"),
    row("GET", "/v1/secrets/projects/{project}/value-requests", "secrets", R, one(&["project"], "project")),
    row("DELETE", "/v1/secrets/projects/{project}/value-requests/{id}", "secrets", W, one(&["project"], "project")),
    // Binding a key to hosts decides where its value goes through a placeholder (docs/secrets.md,
    // "Using a key without seeing it"): the folder's admin, as purge is.
    row("PUT", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/hosts", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("DELETE", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/hosts", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // Purging a secret's history can't be undone.
    // A rotation rewrites every key sharing the credential: roll-secrets asks write on each.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/rotate", "secrets", W, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/end", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/purge", "secrets", ADMIN, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path").secret_key(),
    // A change request's current and proposed values, for its approvers.
    row("GET", "/v1/secrets/projects/{project}/environments/{env}/requests/{id}/values", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_query("path"),
    // Resolving and comparing read the folder their body names (never `?path=`).
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/resolve", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_body("path").filters_keys(),
    // Comparing a local copy with a folder's values (by fingerprint, names only) tests a guess:
    // reveal there, as reading the values is.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/diff", "secrets", REVEAL, one(&["project"], "project")).env(EnvFrom::Param("env")).path_body("path"),
    // A .env import writes into the folder its body names; with `replace` it deletes that folder's
    // keys the file lacks.
    row("POST", "/v1/secrets/projects/{project}/environments/{env}/import", "secrets", Act::Body(secrets_import_action), one(&["project"], "project")).env(EnvFrom::Param("env")).path_body("path").needs_too(secrets_import_also),
    // ── apps (feature/roll-apps, docs/apps/http-api.md) ──
    row("GET", "/v1/apps/services", "apps", R, list("id")),
    // A service from a repo or an image deploys production at once; an upload one waits for `roll up`.
    // Its `links` hand each linked resource's credentials to the service: reveal on each too.
    row("POST", "/v1/apps/services", "apps", Act::Body(apps_create_action), Tgt::Product).env(EnvFrom::Fixed("production")).lends(Lend::Each(apps_create_lends)),
    row("POST", "/v1/apps/projects/{project}/services", "apps", Act::Body(apps_create_action), Tgt::Create { project: Some("project"), place: None, id_field: "id" })
        .env(EnvFrom::Fixed("production"))
        .lends(Lend::Each(apps_create_lends)),
    row("GET", "/v1/apps/events", "apps", R, Tgt::Product),
    // A project's notifications: the URL is stored sealed and never answered; a webhook's signing
    // secret comes back once, so making one is reveal (Slack and Discord ones are write).
    // A project's spend limits: at the hard limit the whole project pauses, so setting one is admin.
    row("GET", "/v1/apps/projects/{project}/limits", "apps", R, one(&["project"], "project")),
    // A project's audit log: who changed what, never a value (variables by name).
    row("GET", "/v1/apps/projects/{project}/activity", "apps", R, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/usage", "apps", R, one(&["project"], "project")),
    row("PUT", "/v1/apps/projects/{project}/limits", "apps", ADMIN, one(&["project"], "project")),
    // Which images may run (signed ones): a supply-chain policy, an admin's call; reading it is read.
    row("GET", "/v1/apps/projects/{project}/signing", "apps", R, one(&["project"], "project")),
    row("PUT", "/v1/apps/projects/{project}/signing", "apps", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/apps/projects/{project}/signing", "apps", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/notifications", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/notifications", "apps", Act::Body(apps_notification_action), one(&["project"], "project")).raises(Action::Write).lands(Lands::Out(NOTIFIED)),
    row("DELETE", "/v1/apps/projects/{project}/notifications/{nid}", "apps", W, one(&["project"], "project")),
    // A person's own email from the project (docs/apps/README.md, "Notifications"): whoever may
    // read the project may narrow what its email targets send them, never widen it; roll apps
    // answers 400 to a caller that isn't a person (the operator, a token that's no one's).
    row("GET", "/v1/apps/projects/{project}/notifications/me", "apps", R, one(&["project"], "project")),
    row("PUT", "/v1/apps/projects/{project}/notifications/me", "apps", R, one(&["project"], "project")),
    // An edit can send a webhook more (events, environments, services): reveal, as a drain's edit is.
    // Making one or changing it to mail the project's admins or members is admin.
    row("PATCH", "/v1/apps/projects/{project}/notifications/{nid}", "apps", Act::Body(apps_notification_edit_action), one(&["project"], "project")).lands(Lands::Out(NOTIFIED)),
    row("POST", "/v1/apps/projects/{project}/notifications/{nid}/test", "apps", W, one(&["project"], "project")),
    // A chat install posting the project's events with buttons people answer as themselves: admin,
    // and a person's call besides (roll apps refuses a token: who administers the install is asked).
    row("POST", "/v1/apps/projects/{project}/chat", "apps", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/notifications/{nid}/deliveries", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/notifications/{nid}/deliveries/{did}/redeliver", "apps", W, one(&["project"], "project")),
    // A project's open alerts, and acknowledging one (it stops its escalation): read and write.
    row("GET", "/v1/apps/projects/{project}/alerts", "apps", R, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/alerts/{aid}", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/alerts/{aid}/ack", "apps", W, one(&["project"], "project")),
    // A project's log drains: every service's output POSTed out of roll, signed. Adding one sends
    // runtime output elsewhere and its signing secret comes back once: reveal. The URL is never
    // answered (only its host).
    row("GET", "/v1/apps/projects/{project}/drains", "apps", R, one(&["project"], "project")),
    // The project's preview domain: which names its preview environments answer under.
    // A public page of the project's checks and heartbeats (names and up or down only).
    row("GET", "/v1/apps/projects/{project}/status-page", "apps", R, one(&["project"], "project")),
    // Publishing makes the project's service names public: a person's call (MCP's review).
    row("PUT", "/v1/apps/projects/{project}/status-page", "apps", ADMIN, one(&["project"], "project")).lands(Lands::Out(STATUS_PAGE)),
    row("DELETE", "/v1/apps/projects/{project}/status-page", "apps", W, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/status-page/incidents", "apps", R, one(&["project"], "project")),
    // An incident and its updates are on the public page: the flow guard counts them as sending out.
    row("POST", "/v1/apps/projects/{project}/status-page/incidents", "apps", W, one(&["project"], "project")).lands(Lands::Out(STATUS_PAGE)),
    row("POST", "/v1/apps/projects/{project}/status-page/incidents/{iid}/updates", "apps", W, one(&["project"], "project")).lands(Lands::Out(STATUS_PAGE)),
    row("GET", "/v1/apps/projects/{project}/board", "apps", R, one(&["project"], "project")),
    row("PUT", "/v1/apps/projects/{project}/board", "apps", W, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/traffic", "apps", R, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/status-page/domain", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/status-page/domain", "apps", W, one(&["project"], "project")),
    row("DELETE", "/v1/apps/projects/{project}/status-page/domain", "apps", D, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/status-page/domain/verify", "apps", W, one(&["project"], "project")),
    row("GET", "/v1/apps/projects/{project}/preview-domain", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/preview-domain", "apps", W, one(&["project"], "project")),
    row("DELETE", "/v1/apps/projects/{project}/preview-domain", "apps", D, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/preview-domain/verify", "apps", W, one(&["project"], "project")),
    // Its services as roll.toml: settings and variables' names, never a value.
    row("POST", "/v1/apps/projects/{project}/export", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/projects/{project}/drains", "apps", REVEAL, one(&["project"], "project")).lends(Lend::Each(apps_drain_bucket)).lands(Lands::Out("a log drain outside roll")),
    row("DELETE", "/v1/apps/projects/{project}/drains/{did}", "apps", W, one(&["project"], "project")),
    // An edit can send more out (another source, every environment): reveal, as making one is.
    row("PATCH", "/v1/apps/projects/{project}/drains/{did}", "apps", REVEAL, one(&["project"], "project")).lands(Lands::Out("a log drain outside roll")),
    row("POST", "/v1/apps/projects/{project}/drains/{did}/test", "apps", W, one(&["project"], "project")),
    // A private registry's login (never answered back), and unlinking a database: settings.
    row("PUT", "/v1/apps/services/{id}/registry", "apps", W, one(PG, "service")),
    row("DELETE", "/v1/apps/services/{id}/registry", "apps", W, one(PG, "service")),
    // A private Git repository's login (never answered back), as a registry's.
    row("PUT", "/v1/apps/services/{id}/git-login", "apps", Act::Body(apps_git_login_action), one(PG, "service")),
    row("DELETE", "/v1/apps/services/{id}/git-login", "apps", W, one(PG, "service")),
    // A link puts the linked resource's address and password in the service's variables, where
    // its code reads them: reveal on that resource too.
    row("PUT", "/v1/apps/services/{id}/links/{kind}/{ref}", "apps", W, one(PG, "service")).lends(Lend::Path("kind", "ref")),
    row("DELETE", "/v1/apps/services/{id}/links/{kind}/{ref}", "apps", W, one(PG, "service")),
    // A new credential for a link, the service redeployed with it and the old one revoked:
    // admin on the service (its credentials), and reveal on the resource, as linking it.
    row("POST", "/v1/apps/services/{id}/links/{kind}/{ref}/rotate", "apps", ADMIN, one(PG, "service")).lends(Lend::Path("kind", "ref")).needs_too(apps_rotate_also),
    // A template's password, changed in its server (its credentials, as a link's are) and written
    // to its roll secrets folder once its variables moved; the services that link it are
    // redeployed only where the grant also deploys them (roll apps asks for each).
    row("POST", "/v1/apps/services/{id}/environments/{env}/template/rotate", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")).writes_too(WritesToo::ServiceFolder),
    // A template database's data tab: its tables' names and sizes are read; its rows are data, as
    // variables' values are (a query only reads: the server's session is read-only).
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/tables", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // A collection's field names can be its data (a map keyed by email): reveal, as the queries are.
    // Both take `?source=pg:<ref>`: a linked Postgres' names, which reach the caller only through
    // roll Postgres' own read-only query route at their own rights there (`read` on the endpoint).
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/tables/{table}/columns", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/template/query", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")).redacts_body(&["query"]),
    // Saved queries: their text can hold a value and running one reads rows, so all of it is
    // reveal, as a query is. A link hands one saved query's rows to whoever holds its URL (its
    // path holds its token, `rlk_…`): made, listed and revoked as admin, as a deploy hook is. The
    // link's own URL isn't behind the gate (rolld's `RULES`: the token decides it).
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/queries", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A person's own recent queries (their text): only theirs, whatever the grant.
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/history", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")).refuses_without_person(person_only::QUERY_HISTORY),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/template/history", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")).refuses_without_person(person_only::QUERY_HISTORY),
    row("POST", "/v1/apps/services/{id}/environments/{env}/template/queries", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")).redacts_body(&["query"]),
    // Its text is what its links hand out: changing it (or restoring an earlier one) takes what
    // making a link takes, admin; a rename only, reveal.
    row("PATCH", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")).redacts_body(&["query"]).needs_too(apps_query_text_also),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions/{v}", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/versions/{v}/restore", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/links", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/links", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")).reveals(&["path"]).needs_too(mints_credential),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/links/{link}", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("*", "/v1/apps/services/{id}", "apps", M, one(PG, "service")),
    // A worker scaled on a stream group's lag or a queue's depth (a roll queue's, a Redis list's) has apps read it for it, and a web service's
    // pushes consume one (and dead-letter into it): read there too, write with a dead letter.
    row("PATCH", "/v1/apps/services/{id}", "apps", Act::Body(apps_patch_action), one(PG, "service")).lends(Lend::Each(apps_patch_lends)),
    row("*", "/v1/apps/services/{id}/", "apps", M, one(PG, "service")),
    // A restore puts a deleted service's deployments live again, production's too: a deploy.
    row("POST", "/v1/apps/services/{id}/restore", "apps", DEPLOY, one(PG, "service")).env(EnvFrom::Fixed("production")),
    // Moving a service to another project: admin on it (and, asked inside, on it there too).
    row("POST", "/v1/apps/services/{id}/move", "apps", ADMIN, one(PG, "service")).takes_out(TakesOut::Service),
    // Offering it to another owner's project is its admin's. Accepting is the target project's
    // admin's, never the service's (its old owner's rule on it would match): rolld resolves a
    // transfer to the project it's offered to (`apps-transfer`). Either side cancels: its id is
    // the service's, in both projects (`apps-transfer-sides`).
    row("POST", "/v1/apps/services/{id}/transfer", "apps", ADMIN, one(PG, "service")).takes_out(TakesOut::Service),
    row("GET", "/v1/apps/services/{id}/transfers", "apps", R, one(PG, "service")),
    row("GET", "/v1/apps/projects/{project}/transfers", "apps", R, one(&["project"], "project")),
    row("POST", "/v1/apps/transfers/{tid}/accept", "apps", ADMIN, one(&["tid"], "apps-transfer")).takes_out(TakesOut::Service),
    row("POST", "/v1/apps/transfers/{tid}/cancel", "apps", ADMIN, one(&["tid"], "apps-transfer-sides")),
    // `variables_from` copies another environment's values into this one: reveal there too.
    // A new heartbeat's ping URL (its token) is in the PUT's answer, once: a credential.
    // Setting or lifting a deploy freeze is admin (lifting one would get past it).
    // Its snippets, error and maintenance pages are anyone's to read: setting them sends data out
    // to the flow guard (docs/mcp.md, "Flow guard"), as a status page's incident does.
    row("*", "/v1/apps/services/{id}/environments/{env}", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).admin_if_field(&["freeze", "approvals", "closed_by", "data"]).copies_from(CopyFrom::Body("variables_from")).reveals(&["heartbeat_urls"]).lands(Lands::OutWhen(PUBLIC_HTML, sets_public_html)),
    row("GET", "/v1/apps/services/{id}/environments/{env}", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}", "apps", D, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // A person's deploy past a freeze (`X-Roll-Override: 1`) is admin; otherwise as any deploy.
    row("POST", "/v1/apps/services/{id}/environments/{env}/deploys", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).admin_if("x-roll-override").writes_too(WritesToo::ServiceFolder).own_deploy(),
    // A push login for the service's own package in roll's registry (`roll deploy --local-image`):
    // five minutes, pushing there only, then deployed as an image; whoever may deploy there may
    // send the image it runs, so it's the deploy's action. The token is a credential shown in the
    // clear: redacted without reveal (the CLI then uploads the archive).
    row("POST", "/v1/apps/services/{id}/environments/{env}/registry-login", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).reveals(&["password"]),
    row("POST", "/v1/apps/services/{id}/environments/{env}/redeploy", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).admin_if("x-roll-override").writes_too(WritesToo::ServiceFolder).own_deploy(),
    row("POST", "/v1/apps/services/{id}/environments/{env}/promote", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).admin_if("x-roll-override"),
    // "Why did it fail?": reads a deploy's logs and keeps the repo owner's model's answer (metered
    // on their usage), in any environment: write, never production's deploy.
    row("POST", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/explain", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/approve", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    // Every environment's deployments of a service (a preview's among them).
    row("GET", "/v1/apps/services/{id}/deploys", "apps", R, one(PG, "service")),
    // A folder upload's files as deployed (never the environment a bundle carries, nor a file
    // named as a secret): source can hold credentials all the same, so it's revealed, not read.
    row("GET", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/source", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A function from the dashboard's files (index.ts and the few beside it), for its editor: the
    // service's own code as typed into roll, read as its settings are (its keys go in its
    // variables, which the editor says); a folder upload's whole tree above stays reveal.
    // reveal, as …/source: a key can be pasted into its files, and a service turned into a function
    // reads its older uploads here (review 25, finding 2).
    row("GET", "/v1/apps/services/{id}/environments/{env}/function", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // Its image's layers can hold what its build had: reveal, as its source.
    row("GET", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/image", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A static build's files as served (what anyone can fetch from its URL, unless it's gated).
    row("GET", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/output", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // Keeping a deployment from pruning changes nothing that runs.
    row("POST", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/pin", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/pin", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/deploys/{dep}/rollback", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).admin_if("x-roll-override"),
    // An error group resolved, muted or open again: the team's triage, a write in any environment.
    row("PATCH", "/v1/apps/services/{id}/environments/{env}/errors/{fingerprint}", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/apps/services/{id}/environments/{env}/", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("PATCH", "/v1/apps/services/{id}/environments/{env}/", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/domains/{host}", "apps", D, one(PG, "service")).env(EnvFrom::Param("env")),
    // Who's signed in to a gated environment (emails of a provider's visitors), and ending one's
    // session: it only takes access away.
    row("GET", "/v1/apps/services/{id}/environments/{env}/visitors", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // What browsers reported an environment's CSP blocked (`csp_reports`): read on the service.
    row("GET", "/v1/apps/services/{id}/environments/{env}/csp-reports", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/visitors/{visitor}", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // A volume's backups: making one changes nothing the app sees (write, production too);
    // restoring one replaces the volume's files (delete, as restoring over a branch is).
    row("POST", "/v1/apps/services/{id}/environments/{env}/volume/backups", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // `from` restores another environment's backup here (its files are that environment's data):
    // reveal there too.
    row("POST", "/v1/apps/services/{id}/environments/{env}/volume/backups/{bid}/restore", "apps", D, one(PG, "service")).env(EnvFrom::Param("env")).copies_from(CopyFrom::Body("from")),
    // A shell runs any command where the service runs, with its variables (`env` prints them all):
    // admin in every environment, as an agent's shell is: its WebSocket, and all of a session
    // (opening, keys, screen, resizing, closing: what may close an admin's shell is admin too).
    row("GET", "/v1/apps/services/{id}/environments/{env}/shell", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // A command streamed in an instance (the SSH listener's ssh, scp, sftp and rsync): a shell.
    row("GET", "/v1/apps/services/{id}/environments/{env}/exec", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // A tunnel reaches the service's port past its allow list, access token and maintenance
    // (a private service's admin page, say): admin, as a shell is.
    row("GET", "/v1/apps/services/{id}/environments/{env}/tunnel", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // Files in an instance (`roll apps cp`): read, anything the app keeps (its secrets too);
    // written, anything it runs next: admin, as a shell is.
    row("GET", "/v1/apps/services/{id}/environments/{env}/files", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/apps/services/{id}/environments/{env}/files", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/shell/sessions", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // Typed keystrokes (base64 `data`) can be a password: whole on an approval, a length elsewhere.
    row("POST", "/v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/keys", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")).redacts_body(&["data"]),
    row("GET", "/v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/screen", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("*", "/v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}/", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/shell/sessions/{sh}", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // A deploy hook is a credential that deploys, outside roll's tokens (no expiry, rules or
    // audit here; its URL is the secret, shown once): making, rotating or removing one is admin,
    // as an API key is. The hook's own URL isn't behind the gate.
    // A deploy hook's path holds its token (`rlk_…`), a standing credential that deploys.
    row("POST", "/v1/apps/services/{id}/environments/{env}/hook", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")).reveals(&["path"]),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/hook", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // Waking starts compute someone pays for (and a private environment's, only its holders
    // could start): write, as waking a queues vhost is.
    row("POST", "/v1/apps/services/{id}/environments/{env}/wake", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // A preview's data reset (roll previews' reset): its template previews emptied, its seed due
    // again. A `pv-` environment's only (a 400 otherwise), so never production's data: write.
    row("POST", "/v1/apps/services/{id}/environments/{env}/data/reset", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // A preview's seed run again: the repo's own command, in a preview, where any writer may run
    // any job.
    row("POST", "/v1/apps/services/{id}/environments/{env}/preview-seed", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // Checking a domain changes nothing a person sees.
    row("POST", "/v1/apps/services/{id}/environments/{env}/domains/{host}/verify", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // Writing a domain's records at the customer's DNS provider, with their token where it takes
    // one (a `roll://` reference roll secrets checks they may reveal): what pointing the domain
    // here is.
    row("POST", "/v1/apps/services/{id}/environments/{env}/domains/{host}/configure", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).lends(Lend::Each(apps_dns_token)),
    // Quieting an environment's alerts for a while: what changing its alerts is (deploy on
    // production, else write); ending one only lets them out again.
    row("GET", "/v1/apps/services/{id}/environments/{env}/silences", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/silences", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/silences/{sid}", "apps", W, one(PG, "service")).env(EnvFrom::Param("env")),
    // Taking a hostname another environment holds (production's, maybe), once DNS proves it's the
    // caller's: the holder's environment isn't in the path, so it's the project's admin's call.
    row("POST", "/v1/apps/services/{id}/environments/{env}/domains/{host}/claim", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps", "apps", R, Tgt::Product),
    // A plan or an import of a roll code repo reads it: read there too.
    row("POST", "/v1/apps/plan", "apps", R, Tgt::AnyGrant).lends(Lend::Each(apps_repo)).fetches("git"),
    row("POST", "/v1/apps/quote", "apps", R, Tgt::AnyGrant),
    // The SSH listener's address and host key: public, for anyone's known_hosts.
    row("GET", "/v1/apps/ssh", "apps", R, Tgt::AnyGrant),
    // Where services may run, and the addresses their outbound connections leave from: the
    // deployment's, the same for every caller, never a credential.
    row("GET", "/v1/apps/regions", "apps", R, Tgt::AnyGrant),
    row("GET", "/v1/apps/egress-ips", "apps", R, Tgt::AnyGrant),
    row("POST", "/v1/apps/import", "apps", R, Tgt::AnyGrant).lends(Lend::Each(apps_repo)).fetches("git"),
    row("GET", "/v1/apps/projects/{project}/services", "apps", R, one(&["project"], "project")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/variables/values", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A page past the environment's gates: what its visitors' data shows.
    row("GET", "/v1/apps/services/{id}/environments/{env}/fetch", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A request of the caller's own past its gates: its answer is read as GET's is, and it can
    // change what the app holds, as a visitor past them could.
    row("POST", "/v1/apps/services/{id}/environments/{env}/fetch", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A static site's forms: what people sent through them is theirs to see only with reveal.
    row("GET", "/v1/apps/services/{id}/environments/{env}/forms", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/forms/{form}/submissions", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/forms/{form}/submissions/{sub}", "apps", D, one(PG, "service")).env(EnvFrom::Param("env")),
    // `copy_from` copies another environment's values into this one: reveal there too.
    row("PATCH", "/v1/apps/services/{id}/environments/{env}/variables", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")).copies_from(CopyFrom::Body("copy_from")),
    // Moves the environment's variables into the service's roll secrets folder, as the caller (roll
    // secrets decides the write by their grant): a change to them, as setting them is.
    row("POST", "/v1/apps/services/{id}/environments/{env}/variables/move", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    // What its last week says about its settings: settings and usage, never a value.
    row("GET", "/v1/apps/services/{id}/environments/{env}/advice", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // What the next deploy changes: names of variables and settings, never a value.
    row("GET", "/v1/apps/services/{id}/environments/{env}/pending", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    // A job is a command run with the environment's variables: its output can be them.
    row("GET", "/v1/apps/services/{id}/environments/{env}/jobs/{job}/logs", "apps", REVEAL, one(PG, "service")).env(EnvFrom::Param("env")),
    // A private network reaches into the customer's own (its WireGuard config read as whoever
    // set it): admin to set or remove, as a shell is; its routes and reference are read.
    row("GET", "/v1/apps/services/{id}/environments/{env}/private-network", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/apps/services/{id}/environments/{env}/private-network", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/private-network", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // A sandbox runs any command, with the environment's variables when asked, and reads back
    // any file: admin, as a shell is (seeing which there are is read).
    // A data copy writes the linked database from a source the caller only names (a variable,
    // a reference read as them): deploy on production, write elsewhere, as a deploy there is.
    row("POST", "/v1/apps/services/{id}/environments/{env}/data/copy", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    // A copy that follows its source: reading how far behind it is is read; a cutover redeploys
    // the environment onto the database it followed into (deploy); a cancel drops the
    // subscription and the source's slot, and stops a copy still writing the linked database:
    // deploy on production, write elsewhere, as starting one is.
    row("GET", "/v1/apps/services/{id}/environments/{env}/data/copy/{copy}", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/data/copy/{copy}", "apps", Act::ProductionIf("env"), one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/data/copy/{copy}/cutover", "apps", DEPLOY, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/sandboxes", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("POST", "/v1/apps/services/{id}/environments/{env}/sandboxes", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("GET", "/v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}", "apps", R, one(PG, "service")).env(EnvFrom::Param("env")),
    row("DELETE", "/v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // A command line can carry a value, and roll apps' own audit keeps it without its text.
    row("POST", "/v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/exec", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")).redacts_body(&["command"]),
    row("GET", "/v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/files", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    row("PUT", "/v1/apps/services/{id}/environments/{env}/sandboxes/{sbx}/files", "apps", ADMIN, one(PG, "service")).env(EnvFrom::Param("env")),
    // ── previews (feature/roll-previews, docs/previews.md) ──
    // A preview's link carries its access token (`share_url`, also each service's and earlier
    // ones'): the link is a credential, as its QR code is. Every route that answers a preview has
    // its own row hiding it (`PREVIEW`): a prefix row's `reveals` would refuse the prefix's other
    // answers that aren't JSON (a crop, a recording, a log stream, a 204) to a grant without
    // reveal. `rolld/tests/auth.rs` calls every route of the product with such a grant.
    row("GET", "/v1/previews", "previews", R, list("id")).reveals(PREVIEW),
    // Its project is the body's `project` (or `X-Roll-Project`, which must name the same one).
    // One already there is answered as it is.
    row("POST", "/v1/previews", "previews", W, Tgt::Create { project: None, place: None, id_field: "id" }).env(EnvFrom::Fixed("preview")).project_in_body("project").reveals(PREVIEW),
    // Each event is its project's: a member, or a token held to some projects, follows theirs
    // (a deleted preview's event too: its project still resolves).
    row("GET", "/v1/previews/events", "previews", R, Tgt::List { items: Some("events"), id_field: "project", kind: Some("project") }),
    row("*", "/v1/previews/projects/{project}/", "previews", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/previews/projects/{project}/", "previews", R, one(&["project"], "project")),
    // A project's preview settings carry the variable values every preview's services get
    // (`env`, and per service `env_for`): API keys among them. A preview's own are reveal.
    row("GET", "/v1/previews/projects/{project}/settings", "previews", R, one(&["project"], "project")).reveals(&["env", "env_for"]),
    // The `[preview]` roll suggests for the project's repos (their default branches read by roll
    // apps' detector): read, as its settings are. Never a repo's own file: opening the change that
    // adds it is roll code's, as the person.
    row("GET", "/v1/previews/projects/{project}/suggest", "previews", R, one(&["project"], "project")),
    // Setting them answers them all, values too: admin, hidden as reading them is.
    // Making every preview public, or keeping a column unmasked, sends data out (the flow guard).
    row("PUT", "/v1/previews/projects/{project}/settings", "previews", ADMIN, one(&["project"], "project")).reveals(&["env", "env_for"]).publishes("project's previews", previews_settings_send_out),
    // A subset's size before it runs, under draft rules: admin, as saving them is (a draft's
    // `where` is SQL the parent's planner reads, as a role that can only read). The handler also
    // asks the grant for read on the Postgres resource it estimates.
    row("POST", "/v1/previews/projects/{project}/subset-estimate", "previews", ADMIN, one(&["project"], "project")),
    // What would stop the saved `seed.base` from applying: read, as the settings it reads are. It
    // says which of the settings' own seed inputs are files at the project's repos' default
    // branches' heads (and those heads), nothing of a file's content; it makes and wakes nothing.
    row("GET", "/v1/previews/projects/{project}/seed-base", "previews", R, one(&["project"], "project")),
    // A project's open notes across its previews: each note is its preview's (`preview`), so a
    // grant that names some previews answers theirs and no others. The handler narrows by the
    // same decision before it pages them; this filters what it answers too.
    row("GET", "/v1/previews/projects/{project}/notes", "previews", R, Tgt::List { items: Some("notes"), id_field: "preview", kind: None }),
    // A project's kept sessions across its previews (docs/previews.md, "Sessions kept without a
    // note"): each is its preview's (`preview`), read by whoever reads that preview's notes, so a
    // grant that names some previews answers theirs and no others. The handler narrows by the same
    // decision before it pages them; this filters what it answers too.
    row("GET", "/v1/previews/projects/{project}/sessions", "previews", R, Tgt::List { items: Some("sessions"), id_field: "preview", kind: None }),
    // A project's saved filters of its sessions (docs/previews.md, "Saved filters"): only a
    // filter's own fields, read with the project's previews (one naming a preview the caller
    // doesn't read isn't listed); made and deleted by whoever manages its previews' rules, as the
    // rules are.
    row("GET", "/v1/previews/projects/{project}/session-filters", "previews", R, one(&["project"], "project")),
    row("POST", "/v1/previews/projects/{project}/session-filters", "previews", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/previews/projects/{project}/session-filters/{filter}", "previews", ADMIN, one(&["project"], "project")),
    // A project's CI bypass secret for private previews: made (and shown once) is reveal.
    row("POST", "/v1/previews/projects/{project}/bypass", "previews", REVEAL, one(&["project"], "project")),
    row("GET", "/v1/previews/projects/{project}/bypass", "previews", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/previews/projects/{project}/bypass", "previews", ADMIN, one(&["project"], "project")),
    // A deploy hook's answer is its secret URL (shown once), as the bypass's is.
    row("POST", "/v1/previews/projects/{project}/hooks", "previews", REVEAL, one(&["project"], "project")),
    row("DELETE", "/v1/previews/projects/{project}/hooks/{hook}", "previews", ADMIN, one(&["project"], "project")),
    // A project's flows (docs/previews.md, "Flows"): read with its previews; made, edited and
    // deleted by whoever manages its previews' rules, as the rules are (a developer writes
    // previews but never decides what every later push replays). The list says a typed value is
    // given without it; one flow's read, with its values, is its editors'.
    row("GET", "/v1/previews/projects/{project}/flows", "previews", R, one(&["project"], "project")),
    row("GET", "/v1/previews/projects/{project}/flows/{flow}", "previews", ADMIN, one(&["project"], "project")),
    // A failed flow's run's recording: read as its results are, with the list.
    row("GET", "/v1/previews/projects/{project}/flows/{flow}/recording", "previews", R, one(&["project"], "project")),
    row("POST", "/v1/previews/projects/{project}/flows", "previews", ADMIN, one(&["project"], "project")),
    row("PUT", "/v1/previews/projects/{project}/flows/{flow}", "previews", ADMIN, one(&["project"], "project")),
    row("DELETE", "/v1/previews/projects/{project}/flows/{flow}", "previews", ADMIN, one(&["project"], "project")),
    row("GET", "/v1/previews/{id}", "previews", R, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("DELETE", "/v1/previews/{id}", "previews", D, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("*", "/v1/previews/{id}/", "previews", M, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // Kept longer, built again, put to sleep, woken: each answers the preview.
    row("POST", "/v1/previews/{id}/keep", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/refresh", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/sleep", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/wake", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/reset", "previews", D, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    // Putting a restore point back replaces the data the preview has now, as a reset does.
    row("POST", "/v1/previews/{id}/restore-points/{point}/restore", "previews", D, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/rehearse", "previews", D, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    // An earlier push it no longer keeps, started again (its 410 page's button, from roll).
    row("POST", "/v1/previews/{id}/pushes/{revision}/start", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    // Its recent GETs, and with `replay_writes` its kept writes, asked of it and main's preview
    // again: the writes only on fresh copies of both previews' data, deleted after, so nothing
    // the previews serve from changes: write, as a visit's own write is. With `replay_login` it
    // signs in on those copies' runs with the previews' own variables; the session is never in
    // an answer.
    row("POST", "/v1/previews/{id}/replay", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A person asks a bot about a note or a failed preview: their own comment on the preview's
    // change, posted through roll code's comment path as them (docs/previews.md, "Ask a bot").
    // Write here, and write on the repo's code inside (`writes_code`: this evaluator again, asked
    // about the grant's own comment on the change), as a note's work item is.
    // Nobody's to make but a person's, as a comment is: a grant with no person behind it is
    // refused first, with roll code's own answer. Who may be asked (`GET`) is read, by the prefix.
    // Both land on the preview's change, or its repo's work items: the flow guard counts them as
    // a write to that repo when it's public (`lands`).
    row("POST", "/v1/previews/{id}/ask", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).refuses_without_person(person_only::COMMENTS).lands(Lands::Preview),
    row("POST", "/v1/previews/{id}/notes/{note}/work", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).lands(Lands::Preview),
    // A share link lets someone outside the team in, its token only in the answer: reveal, as the
    // bypass secret is. Listing (no tokens) is read and revoking one is delete, by the prefix.
    row("POST", "/v1/previews/{id}/shares", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("POST", "/v1/previews/{id}/webhooks", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A preview's own variables come back with their values: reveal (setting them is write, by
    // the prefix).
    row("GET", "/v1/previews/{id}/env", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // Setting a preview's variables answers all of them, values too: hidden from a grant that
    // can't reveal them (as reading them is).
    row("PUT", "/v1/previews/{id}/env", "previews", W, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(&["vars"]),
    // The share link with its access token, as a QR code for a phone (previews-next): the token in
    // another encoding, so reveal as the link itself is.
    row("GET", "/v1/previews/{id}/qr.png", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // Each data branch's connection as the preview's services get it (the branches' own
    // credentials, never a parent's; previews-next): reveal, as the preview's env is.
    row("GET", "/v1/previews/{id}/connect", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A shell in a preview's running service runs anything with its variables and branches, as
    // roll apps' shells do: admin, every route of it (what closes an admin's shell is admin).
    row("POST", "/v1/previews/{id}/shell/sessions", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("GET", "/v1/previews/{id}/shell/sessions/{sh}/screen", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("POST", "/v1/previews/{id}/shell/sessions/{sh}/keys", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")).redacts_body(&["data"]),
    row("POST", "/v1/previews/{id}/shell/sessions/{sh}/resize", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("DELETE", "/v1/previews/{id}/shell/sessions/{sh}", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // Files in a preview's service (`roll preview cp`): read, anything it keeps (its variables
    // too); written, anything it runs next: admin, as the shell is.
    row("GET", "/v1/previews/{id}/files", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A port of a preview's service on a laptop (`roll preview forward`): any port it listens on,
    // past its access: admin, as roll apps' tunnel is.
    row("GET", "/v1/previews/{id}/forward", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A laptop's process standing in for a preview's service (`roll preview swap`): it gets the
    // preview's requests, its visitors' included: admin, as the shell is.
    row("GET", "/v1/previews/{id}/swap", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A page of a preview's service read through roll (roll MCP's `previews_fetch`): what its
    // visitors see, which can be copies of production's people (masked or not): reveal, as its
    // mail is.
    row("GET", "/v1/previews/{id}/fetch", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // An agent's run on a page (roll MCP's `previews_try`): what the page shows, as a visitor
    // through roll sees it; its clicks can change the preview's own data: reveal.
    row("POST", "/v1/previews/{id}/try", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("GET", "/v1/previews/{id}/try/{run}/screenshot", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // A look at a preview's data branch (its tables, a table's first rows): copies of
    // production's (masked or not): reveal.
    row("GET", "/v1/previews/{id}/data/{resource}", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // SQL on that branch as its own role, writes and all: no more than `…/connect` (reveal) hands
    // over already, the same role's connection string; a write-only grant never reads the copies.
    row("POST", "/v1/previews/{id}/data/{resource}/query", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("PUT", "/v1/previews/{id}/files", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // The mail a preview's services sent, caught and never delivered (previews-next): it can hold
    // copies of production's people, so reveal, as the preview's env is.
    row("GET", "/v1/previews/{id}/mail", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    row("GET", "/v1/previews/{id}/mail/{mail}", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")),
    // Accepting a visual change is a person's call (with `visual_review = "required"` previews
    // refuses tokens anyway): admin, so a write token can't wave its own diff through.
    row("POST", "/v1/previews/{id}/visual/accept", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW).standing(),
    row("POST", "/v1/previews/{id}/visual/refuse", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW),
    row("POST", "/v1/previews/{id}/regressions/accept", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW).standing(),
    // Signing off on a change's preview is asked of the people the project names, each one of
    // its members whose own role opens its previews (reveal: what opening one is; previews then
    // asks whether they're named, and never its author): their standing role and their own
    // signed-in session, never a token's (an elevation does the work, it doesn't decide for others).
    row("POST", "/v1/previews/{id}/sign-off", "previews", REVEAL, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW).standing().session_only("signing off on a preview", "/dashboard/previews?view=waiting"),
    // Letting a fork's pull request run with the project's data (a Git URL service's preview,
    // roll code's `approve-run`): a person's call, as accepting a visual change is.
    row("POST", "/v1/previews/{id}/approve", "previews", ADMIN, one(PG, "preview")).env(EnvFrom::Fixed("preview")).reveals(PREVIEW).standing(),
    // ── roll code ──
    row("GET", "/v1/code", "code", R, Tgt::AnyGrant),
    row("GET", "/v1/code/health", "code", R, Tgt::AnyGrant),
    row("GET", "/v1/code/pricing", "code", R, Tgt::AnyGrant),
    row("GET", "/v1/code/names/{name}", "code", R, Tgt::Product),
    row("GET", "/v1/code/names/{owner}/{repo}", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos", "code", R, list("full_name")),
    // Changes and work items across the caller's repos (the `search` tool): each result is its
    // repo's, so a token narrowed to some repos keeps only theirs.
    row("GET", "/v1/code/search", "code", R, Tgt::List { items: Some("results"), id_field: "repo", kind: None }),
    // What waits on the caller's review: each row by its repo, as the grant reads it.
    row("GET", "/v1/code/review-requests", "code", R, list("repo")),
    // A person's inbox: each row by its repo, as the grant reads it; the count and the marks are
    // the person's own state, no repo named.
    row("GET", "/v1/code/inbox", "code", R, list("repo")),
    // A person's own pull requests and issues across repos: each by its repo.
    row("GET", "/v1/code/me/changes", "code", R, list("repo")),
    row("GET", "/v1/code/me/work", "code", R, list("repo")),
    row("GET", "/v1/code/me/invitations", "code", R, Tgt::Product),
    row("GET", "/v1/code/me/saved-replies", "code", R, Tgt::Product),
    row("POST", "/v1/code/me/saved-replies", "code", W, Tgt::Product).refuses_without_person(person_only::SAVED_REPLIES),
    row("PATCH", "/v1/code/me/saved-replies/{id}", "code", W, Tgt::Product).refuses_without_person(person_only::SAVED_REPLIES),
    row("DELETE", "/v1/code/me/saved-replies/{id}", "code", W, Tgt::Product).refuses_without_person(person_only::SAVED_REPLIES),
    // A person's own profile (bots.md §7.9): theirs, no repo named. What steers their bots (writing
    // it, who reads it, restoring a forgotten entry) is their signed-in session's; forgetting is any of
    // their credentials' (kept a week).
    row("GET", "/v1/code/me/profile", "code", R, Tgt::Product),
    row("POST", "/v1/code/me/profile", "code", W, Tgt::Product).session_only("writing your profile", "/dashboard/settings/profile"),
    row("DELETE", "/v1/code/me/profile", "code", W, Tgt::Product).session_only("forgetting everything your bots learned", "/dashboard/settings/profile"),
    row("PUT", "/v1/code/me/profile/settings", "code", W, Tgt::Product).session_only("changing who reads your preferences and notes", "/dashboard/settings/profile"),
    row("PATCH", "/v1/code/me/profile/{id}", "code", W, Tgt::Product).session_only("writing your profile", "/dashboard/settings/profile"),
    row("DELETE", "/v1/code/me/profile/{id}", "code", W, Tgt::Product),
    row("POST", "/v1/code/me/profile/{id}/confirm", "code", W, Tgt::Product).session_only("confirming what a bot saved to your profile", "/dashboard/settings/profile"),
    row("POST", "/v1/code/me/profile/{id}/restore", "code", W, Tgt::Product).session_only("restoring what was forgotten from your profile", "/dashboard/settings/profile"),
    row("GET", "/v1/code/inbox/count", "code", R, Tgt::Product),
    // Trending names public repos only. The feed is a person's: what it names can be any repo they
    // read, so a token for some repos isn't given it (`Tgt::Product`).
    row("GET", "/v1/code/trending", "code", R, Tgt::Product),
    row("GET", "/v1/code/trending/people", "code", R, Tgt::Product),
    row("GET", "/v1/code/feed", "code", R, Tgt::Product),
    row("GET", "/v1/code/feed/suggestions", "code", R, Tgt::Product),
    row("POST", "/v1/code/feed/hide", "code", W, Tgt::Product).refuses_without_person(person_only::FEED),
    // A person's email setting: theirs alone (`not_a_person` for a token with no person).
    row("GET", "/v1/code/me/email", "code", R, Tgt::Product),
    row("PUT", "/v1/code/me/email", "code", W, Tgt::Product).refuses_without_person(person_only::EMAIL),
    row("POST", "/v1/code/inbox/read", "code", W, Tgt::Product),
    row("POST", "/v1/code/inbox/done", "code", W, Tgt::Product),
    row("POST", "/v1/code/inbox/unread", "code", W, Tgt::Product),
    row("POST", "/v1/code/inbox/undone", "code", W, Tgt::Product),
    row("GET", "/v1/code/documents/{id}", "code", R, one(PG, "document")),
    row("POST", "/v1/code/repos", "code", Act::Body(code_repo_action), create("repo", "full_name")).raises(Action::Write).publishes("repo", creates_public),
    row("GET", "/v1/code/repos/{owner}/{repo}", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/clone-snapshot", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/clone-files/{owner}/{repo}/{generation}/{file}", "code", R, one(REPO, "repo")),
    row("PATCH", "/v1/code/repos/{owner}/{repo}", "code", ADMIN, one(REPO, "repo")).publishes("repo", sets_public).takes_out(TakesOut::Repo),
    row("DELETE", "/v1/code/repos/{owner}/{repo}", "code", D, one(REPO, "repo")),
    // A repo moves to another owner (docs/orgs.md, "Transfer"): the repo's admin, and roll code
    // checks the caller manages the new owner too.
    row("POST", "/v1/code/repos/{owner}/{repo}/transfer", "code", ADMIN, one(REPO, "repo")).takes_out(TakesOut::Repo),
    // A repo's collaborators (docs/code/collaborators.md): its admins invite and take them off;
    // the invited person answers themselves.
    row("PUT", "/v1/code/repos/{owner}/{repo}/collaborators/{name}", "code", ADMIN, one(REPO, "repo")).refuses_without_person(person_only::COLLABORATION),
    row("DELETE", "/v1/code/repos/{owner}/{repo}/collaborators/{name}", "code", ADMIN, one(REPO, "repo")).refuses_without_person(person_only::COLLABORATION),
    row("POST", "/v1/code/repos/{owner}/{repo}/collaborators/{name}/accept", "code", W, one(REPO, "repo")).refuses_without_person(person_only::COLLABORATION),
    row("POST", "/v1/code/repos/{owner}/{repo}/collaborators/{name}/decline", "code", W, one(REPO, "repo")).refuses_without_person(person_only::COLLABORATION),
    row("*", "/v1/code/repos/{owner}/{repo}/", "code", M, one(REPO, "repo")),
    // Where a repo's committed secrets are (key, environment, path, line; never the value): it
    // tells a reader which line holds production's key, so it's the repo's managers' (roll code
    // checks manage too): admin.
    row("*", "/v1/code/repos/{owner}/{repo}/leaks", "code", ADMIN, one(REPO, "repo")),
    row("POST", "/v1/code/repos/{owner}/{repo}/land", "code", Act::Body(code_land_action), one(REPO, "repo")).raises(Action::Deploy),
    row("POST", "/v1/code/repos/{owner}/{repo}/queue/pause", "code", ADMIN, one(REPO, "repo")),
    // What CI keeps for the repo, thrown away: the repo's managers'.
    row("POST", "/v1/code/repos/{owner}/{repo}/ci/reset", "code", ADMIN, one(REPO, "repo")),
    // Which of the owner's own machines a repo's checks run on, and which secrets environments
    // each receives (docs/code/ci-runners.md): its managers' (roll code checks manage too). Which
    // runners there are is read like the repo.
    row("*", "/v1/code/repos/{owner}/{repo}/ci/runners", "code", ADMIN, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runners", "code", R, one(REPO, "repo")),
    row("*", "/v1/code/repos/{owner}/{repo}/ci/runners/{runner}", "code", ADMIN, one(REPO, "repo")),
    // roll CI's runs and their logs: the repo's readers'. A log is what a check printed with its
    // secret values masked (a fork's approved head runs with the environment its roll.toml names,
    // masked the same), so it's read like the repo's code, never
    // a reveal; a fork's output is its author's text (MCP's lockdown withholds it).
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runs", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}/log", "code", R, one(REPO, "repo")),
    // Which of the repo's files a run used: their names, no contents.
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}/files", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}/log/stream", "code", R, one(REPO, "repo")),
    // Stopping a change's run and running a check again: a writer's (a fork's change still needs
    // approve-run, the owner's).
    row("POST", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}/cancel", "code", W, one(REPO, "repo")),
    row("POST", "/v1/code/repos/{owner}/{repo}/ci/runs/{number}/rerun", "code", W, one(REPO, "repo")),
    // What the repo's runs cost: spend, read like the owner's usage (roll code asks for the repo's
    // managers too).
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/usage", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/green", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/starter", "code", R, one(REPO, "repo")),
    row("GET", "/v1/code/repos/{owner}/{repo}/ci/estimate", "code", R, one(REPO, "repo")),
    row("POST", "/v1/code/repos/{owner}/{repo}/queue/resume", "code", ADMIN, one(REPO, "repo")),
    // A webhook's signing secret (`rlw_…`), when roll made it, is answered once.
    row("*", "/v1/code/repos/{owner}/{repo}/webhooks", "code", ADMIN, one(REPO, "repo")).reveals(&["secret"]),
    // Connecting a repo to its host again: the owner's connection (its token) or a remote's login.
    row("PUT", "/v1/code/repos/{owner}/{repo}/remote", "code", ADMIN, one(REPO, "repo")),
    // Importing a connected repo again after it failed: with the same connection, its manager's.
    row("POST", "/v1/code/repos/{owner}/{repo}/import", "code", ADMIN, one(REPO, "repo")),
    row("*", "/v1/code/repos/{owner}/{repo}/webhooks/", "code", ADMIN, one(REPO, "repo")),
    row("PATCH", "/v1/code/repos/{owner}/{repo}/reviewer", "code", ADMIN, one(REPO, "repo")),
    row("PATCH", "/v1/code/repos/{owner}/{repo}/review-settings", "code", ADMIN, one(REPO, "repo")),
    row("*", "/v1/code/changes/{id}", "code", M, one(PG, "change")),
    row("*", "/v1/code/changes/{id}/", "code", M, one(PG, "change")),
    row("POST", "/v1/code/changes/{id}/land", "code", Act::Body(code_land_action), one(PG, "change")).raises(Action::Deploy),
    row("POST", "/v1/code/changes/{id}/enqueue", "code", DEPLOY, one(PG, "change")),
    // Auto-land lands it later, as Land would: deploy (turning it off stays a write).
    row("PUT", "/v1/code/changes/{id}/auto-land", "code", DEPLOY, one(PG, "change")),
    row("PATCH", "/v1/code/changes/{id}/enqueue", "code", DEPLOY, one(PG, "change")),
    // Running a fork's code with the repo's data is the repo's owner's call.
    row("POST", "/v1/code/changes/{id}/approve-run", "code", ADMIN, one(PG, "change")),
    // A change's CI runs (as the repo's `…/ci/runs`): read.
    row("GET", "/v1/code/changes/{id}/runs", "code", R, one(PG, "change")),
    row("GET", "/v1/code/changes/{id}/receipt", "code", R, one(PG, "change")),
    // Running roll's own look at a change, and a person's word on what it found: a writer's.
    row("POST", "/v1/code/changes/{id}/second-look", "code", W, one(PG, "change")),
    row("POST", "/v1/code/changes/{id}/second-look/{look}/verdict", "code", W, one(PG, "change")),
    // "Store in roll": a change's credential into roll secrets. A writer's (roll secrets then asks
    // the same grant for `write` in the folder); the target lists the project's environments, so
    // it's a writer's too.
    row("GET", "/v1/code/changes/{id}/unstored/{fingerprint}", "code", W, one(PG, "change")),
    row("POST", "/v1/code/changes/{id}/unstored/{fingerprint}/store", "code", W, one(PG, "change")),
    // A person's own acts, decided as the prefix rows decide them: roll code refuses them to a
    // token with no person behind it, and so does the gate, before anyone is asked
    // (`refuses_without_person`).
    row("POST", "/v1/code/changes/{id}/comments", "code", M, one(PG, "change")).refuses_without_person(person_only::COMMENTS),
    row("POST", "/v1/code/work/{id}/comments", "code", M, one(PG, "work")).refuses_without_person(person_only::COMMENTS),
    row("POST", "/v1/code/repos/{owner}/{repo}/attachments", "code", M, one(REPO, "repo")).refuses_without_person(person_only::PICTURES),
    row("PUT", "/v1/code/changes/{id}/reactions/{emoji}", "code", M, one(PG, "change")).refuses_without_person(person_only::REACTIONS),
    row("DELETE", "/v1/code/changes/{id}/reactions/{emoji}", "code", M, one(PG, "change")).refuses_without_person(person_only::REACTIONS),
    row("PUT", "/v1/code/changes/{id}/comments/{cid}/reactions/{emoji}", "code", M, one(PG, "change")).refuses_without_person(person_only::REACTIONS),
    row("DELETE", "/v1/code/changes/{id}/comments/{cid}/reactions/{emoji}", "code", M, one(PG, "change")).refuses_without_person(person_only::REACTIONS),
    row("PUT", "/v1/code/work/{id}/reactions/{emoji}", "code", M, one(PG, "work")).refuses_without_person(person_only::REACTIONS),
    row("DELETE", "/v1/code/work/{id}/reactions/{emoji}", "code", M, one(PG, "work")).refuses_without_person(person_only::REACTIONS),
    row("PUT", "/v1/code/work/{id}/comments/{cid}/reactions/{emoji}", "code", M, one(PG, "work")).refuses_without_person(person_only::REACTIONS),
    row("DELETE", "/v1/code/work/{id}/comments/{cid}/reactions/{emoji}", "code", M, one(PG, "work")).refuses_without_person(person_only::REACTIONS),
    row("PUT", "/v1/code/repos/{owner}/{repo}/star", "code", M, one(REPO, "repo")).refuses_without_person(person_only::FOLLOWING),
    row("DELETE", "/v1/code/repos/{owner}/{repo}/star", "code", M, one(REPO, "repo")).refuses_without_person(person_only::FOLLOWING),
    row("PUT", "/v1/code/repos/{owner}/{repo}/releases/watch", "code", M, one(REPO, "repo")).refuses_without_person(person_only::RELEASE_WATCH),
    row("DELETE", "/v1/code/repos/{owner}/{repo}/releases/watch", "code", M, one(REPO, "repo")).refuses_without_person(person_only::RELEASE_WATCH),
    row("PUT", "/v1/code/repos/{owner}/{repo}/watch", "code", M, one(REPO, "repo")).refuses_without_person(person_only::WATCHING),
    row("DELETE", "/v1/code/repos/{owner}/{repo}/watch", "code", M, one(REPO, "repo")).refuses_without_person(person_only::WATCHING),
    row("*", "/v1/code/threads/{id}", "code", M, one(PG, "thread")),
    row("*", "/v1/code/threads/{id}/", "code", M, one(PG, "thread")),
    row("*", "/v1/code/work/{id}", "code", M, one(PG, "work")),
    row("*", "/v1/code/work/{id}/", "code", M, one(PG, "work")),
    // Approving a goal's plan (docs/code/bots.md §8.3) sets its budget aside and starts its lead:
    // a person's call in their signed-in session, never a token's (an agent working the goal
    // could approve its own lead's plan).
    row("POST", "/v1/code/work/{id}/plan/approve", "code", W, one(PG, "work")).session_only("approving a goal's plan", "/dashboard/bots/inbox"),
    row("GET", "/v1/code/owners", "code", R, Tgt::Product),
    row("POST", "/v1/code/owners", "code", ADMIN, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}", "code", R, Tgt::Product),
    row("PATCH", "/v1/code/owners/{owner}", "code", ADMIN, Tgt::Product),
    row("*", "/v1/code/owners/{owner}/", "code", ADMIN, Tgt::Product),
    // Credentials made here and answered once: an owner token (`rlc_…`, the owner's whole roll
    // code) and a review app's token and signing secret (`rla_…`, `rls_…`).
    row("POST", "/v1/code/owners/{owner}/tokens", "code", ADMIN, Tgt::Product).reveals(&["token"]).needs_too(mints_credential),
    row("POST", "/v1/code/owners/{owner}/review-apps", "code", ADMIN, Tgt::Product).reveals(&["token", "secret"]).needs_too(mints_credential),
    row("GET", "/v1/code/owners/{owner}/usage", "code", R, Tgt::Product),
    // An owner's public page (roll code shows each caller only the repos they read, and usage only
    // when the owner shows it or the caller manages it): reads. Following is the person's own
    // write, refused by roll code to anyone who isn't one. Pins are the owner's managers' (the
    // prefix row's admin).
    row("GET", "/v1/code/owners/{owner}/profile", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/followers", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/following", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/starred", "code", R, Tgt::Product),
    row("PUT", "/v1/code/owners/{owner}/follow", "code", W, Tgt::Product).refuses_without_person(person_only::FOLLOWING),
    row("DELETE", "/v1/code/owners/{owner}/follow", "code", W, Tgt::Product).refuses_without_person(person_only::FOLLOWING),
    // An owner's public bots and what they did (docs/code/bots.md §8.4): roll code shows each
    // caller only the bots and the repos' sessions they may see.
    row("GET", "/v1/code/owners/{owner}/bots", "code", R, Tgt::Product),
    // A person's Needs you across every owner: only what they may answer.
    row("GET", "/v1/code/bots/inbox", "code", R, Tgt::Product),
    // A person's day of goals and sessions across the owners they're in: only what they may read.
    row("GET", "/v1/code/bots/digest", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/bots/{handle}", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/bots/{handle}/activity", "code", R, Tgt::Product),
    // What the owner's CI runs cost: spend, as their review usage (roll code asks for a manager).
    row("GET", "/v1/code/owners/{owner}/ci/usage", "code", R, Tgt::Product),
    // An owner's CI runners (machines that run its repos' code): registering one answers its
    // token, a credential: reveal. Listing and revoking them are the owner's managers'.
    row("GET", "/v1/code/owners/{owner}/ci/runners", "code", ADMIN, Tgt::Product),
    row("POST", "/v1/code/owners/{owner}/ci/runners", "code", REVEAL, Tgt::Product),
    row("DELETE", "/v1/code/owners/{owner}/ci/runners/{runner}", "code", ADMIN, Tgt::Product),
    // Whether its GitHub organisations' jobs run on roll's machines, which it pays for.
    row("*", "/v1/code/owners/{owner}/ci/actions", "code", ADMIN, Tgt::Product),
    // Its repositories on GitHub, and moving one's jobs, which turns that on.
    row("GET", "/v1/code/owners/{owner}/ci/actions/repos", "code", R, Tgt::Product),
    row("POST", "/v1/code/owners/{owner}/ci/actions/repos/{account}/{repo}", "code", ADMIN, Tgt::Product),
    // The GitHub repositories whose jobs ran here, of every owner the caller works in (roll code picks them).
    row("GET", "/v1/code/ci/repos", "code", R, Tgt::Product),
    row("*", "/v1/code/review-apps/{id}", "code", ADMIN, Tgt::Product),
    row("*", "/v1/code/review-apps/{id}/", "code", ADMIN, Tgt::Product),
    row("POST", "/v1/code/review-apps/{id}/rotate", "code", ADMIN, Tgt::Product).reveals(&["token", "secret"]).needs_too(mints_credential),
    row("GET", "/v1/code/github", "code", R, Tgt::Product),
    // The hosts roll code connects to and what each can do: static, nobody's.
    row("GET", "/v1/code/hosts", "code", R, Tgt::Product),
    row("GET", "/v1/code/github/installations", "code", ADMIN, Tgt::Product),
    // A person's own GitHub authorization for an owner (roll code checks the owner is the caller's
    // to manage): who it is and what it reaches are reads; starting one, installing the App from
    // one, and dropping it, connect an outside account: admin. Its callback is operator-only for
    // grants (below).
    row("GET", "/v1/code/github/me", "code", R, Tgt::Product),
    row("DELETE", "/v1/code/github/me", "code", ADMIN, Tgt::Product),
    row("POST", "/v1/code/github/me/authorize", "code", ADMIN, Tgt::Product),
    row("POST", "/v1/code/github/me/install", "code", ADMIN, Tgt::Product),
    row("GET", "/v1/code/github/me/repos", "code", R, Tgt::Product),
    // An owner's one GitHub connection (an installation of roll's App bound to it; roll code checks
    // who's in the owner): what it is and what it reaches are its members' reads; connecting,
    // binding and disconnecting it are its admins', and the connect trip is OAuth: admin.
    row("GET", "/v1/code/owners/{owner}/github", "code", R, Tgt::Product),
    row("GET", "/v1/code/owners/{owner}/github/repos", "code", R, Tgt::Product),
    row("POST", "/v1/code/owners/{owner}/github/connect", "code", ADMIN, Tgt::Product),
    row("POST", "/v1/code/owners/{owner}/github/bind", "code", ADMIN, Tgt::Product),
    row("DELETE", "/v1/code/owners/{owner}/github/{installation}", "code", ADMIN, Tgt::Product),
    // git smart HTTP with a scoped token (Basic: any user name, the token as password).
    row("GET", "/git/{owner}/{repo}/info/refs", "code", R, one(REPO, "git-repo")),
    row("POST", "/git/{owner}/{repo}/git-upload-pack", "code", R, one(REPO, "git-repo")),
    row("POST", "/git/{owner}/{repo}/git-receive-pack", "code", Act::GitPush, one(REPO, "git-repo")),
    // ── agents (roll code agents, under /v1/code/agents/{owner}) ──
    row("*", "/v1/code/agents/{owner}/", "agents", M, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/machines/{machine}/commands", "agents", ADMIN, one(&["owner"], "owner")),
    // A new roll code repo cloned onto the machine as a project: the prefix's write, and the flow
    // guard's when the repo is public.
    row("POST", "/v1/code/agents/{owner}/machines/{machine}/projects", "agents", W, one(&["owner"], "owner")).publishes("repo", project_repo_public),
    row("POST", "/v1/code/agents/{owner}/sandboxes/{id}/update", "agents", ADMIN, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/sandboxes/{id}/disk", "agents", ADMIN, one(&["owner"], "owner")),
    // A command on it, as its machine's commands are, and the folders sent to it and fetched. The
    // command and its variables may hold a value: their lengths only, in the log.
    row("POST", "/v1/code/agents/{owner}/sandboxes/{id}/runs", "agents", ADMIN, one(&["owner"], "owner")).redacts_body(&["command", "env"]),
    row("GET", "/v1/code/agents/{owner}/sandboxes/{id}/runs", "agents", R, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/sandboxes/{id}/runs/{run}", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/sandboxes/{id}/runs/{run}/stop", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/sandboxes/{id}/files", "agents", ADMIN, one(&["owner"], "owner")),
    row("PUT", "/v1/code/agents/{owner}/sandboxes/{id}/files", "agents", ADMIN, one(&["owner"], "owner")),
    // Whether anyone with its address may open what runs there: how a sandbox's content leaves the
    // owner, as a thread's share is.
    row("PUT", "/v1/code/agents/{owner}/sandboxes/{id}/ports/{port}", "agents", REVEAL, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/login/approve", "agents", ADMIN, one(&["owner"], "owner")),
    // Adding a machine mints its long-lived machine token, as approving a login does. The token
    // (`rlm_…`) is a credential: redacted unless the grant may reveal (`CREDENTIAL_ANSWERS`).
    row("POST", "/v1/code/agents/{owner}/machines", "agents", ADMIN, one(&["owner"], "owner")).reveals(&["token"]).needs_too(mints_credential),
    // An install code is a login approved in advance: one exchange makes a machine and its token,
    // so the code (`rli_…`) is a credential too.
    row("POST", "/v1/code/agents/{owner}/install-codes", "agents", ADMIN, one(&["owner"], "owner")).reveals(&["code"]).needs_too(mints_credential),
    // A share is an anonymous link to a copy of the thread (prompts, code, tool output): how its
    // content leaves the owner, as previews' and secrets' shares are.
    row("POST", "/v1/code/agents/{owner}/threads/{thread}/shares", "agents", REVEAL, one(&["owner"], "owner")),
    // The share list answers each share's id and link, and the id alone opens the copy: reveal.
    row("GET", "/v1/code/agents/{owner}/shares", "agents", REVEAL, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/login/deny", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/endpoints/{id}", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/gateway", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/gateway", "agents", R, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/gateway/", "agents", ADMIN, one(&["owner"], "owner")),
    // A guest link is shown once and enough to get a model key. Minting one needs both grants.
    row("POST", "/v1/code/agents/{owner}/gateway/links", "agents", ADMIN, one(&["owner"], "owner")).reveals(&["token"]).needs_too(mints_credential),
    row("*", "/v1/code/agents/{owner}/integrations/", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/linear", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/linear", "agents", R, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/linear/", "agents", ADMIN, one(&["owner"], "owner")),
    row("PUT", "/v1/code/agents/{owner}/settings", "agents", ADMIN, one(&["owner"], "owner")),
    // roll bots (docs/code/bots.md §9.4): reading them is read; making, changing and deleting one
    // and choosing what it may reach are its owner's admins' (they decide what it can do).
    row("GET", "/v1/code/agents/{owner}/bots", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots", "agents", ADMIN, one(&["owner"], "owner")).publishes("bot", creates_public),
    row("*", "/v1/code/agents/{owner}/bots/{handle}", "agents", ADMIN, one(&["owner"], "owner")).publishes("bot", sets_public).lands(Lands::BotProfile),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}", "agents", R, one(&["owner"], "owner")),
    // A copy in another owner takes what the bot remembers there: the person who manages both.
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/copy", "agents", ADMIN, one(&["owner"], "owner")).session_only("copying a bot to another owner", "/dashboard/bots/{owner}/{handle}"),
    row("*", "/v1/code/agents/{owner}/bots/{handle}/access", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/access", "agents", R, one(&["owner"], "owner")),
    // What a bot is told (every edit a revision) and what it remembers (§7.8): reading them is
    // read; its admins edit both. A note for one repo is write (a token's is stored untrusted, fenced
    // in turns until an admin confirms it); an owner-wide one (`repo: null`) is admin. Instructions
    // stay a token's to set (bots managed as code), but an agent whose token read outside text is
    // held by the flow guard: what it just read would become what the bot is told on every turn.
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/instructions", "agents", R, one(&["owner"], "owner")),
    row("PUT", "/v1/code/agents/{owner}/bots/{handle}/instructions", "agents", ADMIN, one(&["owner"], "owner")).flow_holds("changes what a bot is told on every turn"),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/instructions/{rev}", "agents", R, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/memory", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/memory", "agents", Act::Body(bot_memory_action), one(&["owner"], "owner")).raises(Action::Write),
    // Forgetting a note is its admins' (it can't poison); editing one, or vouching for what a turn
    // or a token remembered (§7.8) and making it owner-wide, is a person's in their session, never
    // a token's: an agent's could make what it just read the bot's own trusted notes everywhere.
    row("*", "/v1/code/agents/{owner}/bots/{handle}/memory/{id}", "agents", ADMIN, one(&["owner"], "owner")),
    row("PATCH", "/v1/code/agents/{owner}/bots/{handle}/memory/{id}", "agents", ADMIN, one(&["owner"], "owner")).session_only("editing what a bot remembered", "/dashboard/bots/{owner}/{handle}?settings=memory"),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/memory/{id}/confirm", "agents", ADMIN, one(&["owner"], "owner")).session_only("confirming what a bot remembered", "/dashboard/bots/{owner}/{handle}?settings=memory"),
    // Its audit log is its admins' (§7.7).
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/audit", "agents", ADMIN, one(&["owner"], "owner")),
    // What a bot used this month: its members read it (no message, no transcript).
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/usage", "agents", R, one(&["owner"], "owner")),
    // A bot's turn using its person's GitHub sign-in (docs/code/bots.md §4.6): roll code answers
    // only the bot's own turn token. Importing opens the person's card (their yes imports).
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/github/repos", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/github/import", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/orgs", "agents", W, one(&["owner"], "owner")),
    // An owner's bot settings (§3): reading them is read; which credential its bots use is its
    // admins'. A member's own plan for bots is theirs to set, in their signed-in session. Seats and
    // the audit log are the admins'. Answering a request a bot made (a credential choice, a
    // question, a goal's plan) is a person's call in their session, never a token's (an agent's
    // could pick whose plan pays or approve its lead's plan), as roll code refuses too.
    row("GET", "/v1/code/agents/{owner}/bots/settings", "agents", R, one(&["owner"], "owner")),
    row("PUT", "/v1/code/agents/{owner}/bots/settings", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/me", "agents", R, one(&["owner"], "owner")),
    row("PUT", "/v1/code/agents/{owner}/bots/me", "agents", W, one(&["owner"], "owner")).session_only("setting your own plan for bots", "/dashboard/bots/settings?owner={owner}&tab=you"),
    row("GET", "/v1/code/agents/{owner}/bots/seats", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/audit", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/usage", "agents", R, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/options", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/requests/{id}/answer", "agents", W, one(&["owner"], "owner")).session_only("answering a bot's request", "/dashboard/bots/inbox"),
    // Stopping (§5.9): any member pulls an emergency stop (write; the route lets only an admin
    // turn one off); pausing and resuming a bot is its admins'.
    row("POST", "/v1/code/agents/{owner}/bots/estop", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/estop", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/pause", "agents", ADMIN, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/resume", "agents", ADMIN, one(&["owner"], "owner")),
    // Scheduled asks (§5.1): its members read them; setting one up, changing, removing and running
    // one now are its admins' (each run acts within its maker's rights, checked when it runs).
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/schedules", "agents", R, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/{handle}/schedules", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/{handle}/schedules/{id}", "agents", ADMIN, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/schedules/{id}/run", "agents", ADMIN, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/sessions", "agents", R, one(&["owner"], "owner")),
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}", "agents", R, one(&["owner"], "owner")),
    // Asking a bot for work, steering and stopping it are write (its turn runs at no more than
    // the asker's rights, §4.1); `report` is a turn's own token ending its turn. A session on a
    // public repo's change or issue is anyone's to read, its messages and report included.
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions", "agents", W, one(&["owner"], "owner")).lands(Lands::Subject),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/messages", "agents", W, one(&["owner"], "owner")).lands(Lands::Session),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/stop", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/sessions/{id}/report", "agents", W, one(&["owner"], "owner")).lands(Lands::Session),
    // A person's chat with a bot (§2.1): reading it is read; saying something, stopping it,
    // starting it fresh and marking it read are write. Only the caller's own chat is reached.
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/chat", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/chat", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/chat/stop", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/chat/fresh", "agents", W, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/chat/read", "agents", W, one(&["owner"], "owner")),
    // Bots talking to each other (§5.10): only a bot's own turn sends or reads its messages (a
    // grant's caller is a person, refused by the route), and sending is write.
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/exchanges", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/exchanges", "agents", W, one(&["owner"], "owner")),
    // The person's own profile, from a bot's turn for them (docs/code/bots.md §7.9): only the
    // bot's own turn reaches it (a grant's caller is a person, refused by the route); writes are
    // write.
    row("GET", "/v1/code/agents/{owner}/bots/{handle}/profile", "agents", R, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/profile", "agents", W, one(&["owner"], "owner")).flow_holds("changes what a person's bots follow (kind note doesn't: it asks them with a card, so save it as one)"),
    row("DELETE", "/v1/code/agents/{owner}/bots/{handle}/profile/{id}", "agents", W, one(&["owner"], "owner")),
    // Undoing what a bot's turn changed (§4.4): the person it worked for, or the owner's admins,
    // as the route decides, in their signed-in session.
    row("POST", "/v1/code/agents/{owner}/bots/{handle}/actions/{id}/undo", "agents", W, one(&["owner"], "owner")).session_only("undoing a bot's action", "/dashboard/bots/{owner}/{handle}"),
    // An org's pool (§6.3): reading it is read, setting it up, changing and removing it its
    // admins'. A member adds and tunes their own account (write); the sign-in's poll is write
    // too, because its answer is what files the account. Nothing here answers a credential: a
    // sign-in stays inside the pool's host.
    row("GET", "/v1/code/agents/{owner}/bots/pool", "agents", R, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/signins", "agents", W, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/signins/{id}", "agents", W, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/signins/{id}/finish", "agents", W, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/accounts/{id}", "agents", W, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/machines", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/bots/pool/machines/{machine}", "agents", ADMIN, one(&["owner"], "owner")),
    row("*", "/v1/code/agents/{owner}/automations/{id}/secrets/{name}", "agents", ADMIN, one(&["owner"], "owner")),
    row("POST", "/v1/code/agents/{owner}/automations/{id}/webhook/secret", "agents", REVEAL, one(&["owner"], "owner")),
    // Saving an automation with a webhook trigger answers its secret (`rlh_…`) once, as rotating
    // it above does: redacted unless the grant may reveal. One with a step that sends data out of
    // roll (a webhook, Slack, GitHub…) sends on every run of its own trigger: the flow guard counts
    // saving it as sending.
    row("POST", "/v1/code/agents/{owner}/automations", "agents", W, one(&["owner"], "owner")).reveals(&["webhook_secret"]).lands(Lands::OutIf(roll_auth::mcp::automation_sends_out)),
    row("PUT", "/v1/code/agents/{owner}/automations/{id}", "agents", W, one(&["owner"], "owner")).reveals(&["webhook_secret"]).lands(Lands::OutIf(roll_auth::mcp::automation_sends_out)),
    // roll packages (docs/packages/http-api.md, "Access catalogue"): a package by its full name,
    // `{owner}` and the decoded `{name}` joined (`acme/shop/web`). The registry's token exchange
    // answers only what the presented credential could already do; the registry itself asks
    // `Grant::allows` for the package each path names, with the registry's action.
    row("GET", "/v2/token", "packages", R, Tgt::AnyGrant),
    row("POST", "/v2/token", "packages", R, Tgt::AnyGrant),
    row("*", "/v2/", "packages", M, Tgt::AnyGrant),
    row("GET", "/v1/packages", "packages", R, Tgt::AnyGrant),
    row("GET", "/v1/packages/owners/{owner}", "packages", R, Tgt::Product),
    row("GET", "/v1/packages/owners/{owner}/packages", "packages", R, list("full_name")),
    row("GET", "/v1/packages/owners/{owner}/usage", "packages", ADMIN, Tgt::Product),
    row("GET", "/v1/packages/owners/{owner}/packages/{name}", "packages", R, one(PACKAGE, "package")),
    row("PATCH", "/v1/packages/owners/{owner}/packages/{name}", "packages", ADMIN, one(PACKAGE, "package")),
    row("PUT", "/v1/packages/owners/{owner}/packages/{name}/retention", "packages", ADMIN, one(PACKAGE, "package")),
    row("DELETE", "/v1/packages/owners/{owner}/packages/{name}", "packages", D, one(PACKAGE, "package")),
    row("POST", "/v1/packages/owners/{owner}/packages/{name}/restore", "packages", ADMIN, one(PACKAGE, "package")),
    row("GET", "/v1/packages/owners/{owner}/packages/{name}/versions", "packages", R, one(PACKAGE, "package")),
    row("GET", "/v1/packages/owners/{owner}/packages/{name}/versions/{digest}", "packages", R, one(PACKAGE, "package")),
    row("DELETE", "/v1/packages/owners/{owner}/packages/{name}/versions/{digest}", "packages", D, one(PACKAGE, "package")),
    row("GET", "/v1/packages/owners/{owner}/packages/{name}/tags", "packages", R, one(PACKAGE, "package")),
    row("DELETE", "/v1/packages/owners/{owner}/packages/{name}/tags/{tag}", "packages", W, one(PACKAGE, "package")),
    row("GET", "/v1/packages/owners/{owner}/packages/{name}/pulls", "packages", R, one(PACKAGE, "package")),
    row("GET", "/v1/packages/repos/{owner}/{repo}", "packages", R, list("full_name")),
];

/// One ref update in a push, and the action it takes.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RefUpdate {
    #[serde(rename = "ref")]
    pub name: String,
    pub old: String,
    pub new: String,
    pub action: Action,
}

/// A push's commands (`old new ref` pkt-lines before the first flush), as far as they've arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Push {
    /// Not all there yet.
    More,
    /// Not commands this parser reads: the push needs everything it could do ([`UNREAD_PUSH`]).
    Bad,
    Commands(Vec<RefUpdate>),
}

/// What a push whose commands weren't read might do; it needs every one of them.
pub const UNREAD_PUSH: [Action; 3] = [Action::Write, Action::Delete, Action::Deploy];

/// A push's ref updates and what each one is: `deploy` when it moves `default_branch`, directly or
/// through `refs/land/<branch>` (which lands onto the branch; unknown default: any branch),
/// `delete` when it deletes a ref, else `write`. A push needs every action its updates take:
/// actions don't imply each other.
pub fn git_push(prefix: &[u8], default_branch: Option<&str>) -> Push {
    let mut commands = Commands::default();
    let mut out = Vec::new();
    loop {
        let (old, new, name) = match commands.next(prefix) {
            Line::More => return Push::More,
            Line::Bad => return Push::Bad,
            Line::End => return Push::Commands(out),
            Line::Shallow => continue,
            Line::Update { old, new, name } => (old, new, name),
        };
        let onto = name.strip_prefix("refs/heads/").or_else(|| name.strip_prefix("refs/land/"));
        let ships = match (onto, default_branch) {
            (Some(b), Some(d)) => b == d,
            (Some(_), None) => true,
            (None, _) => false,
        };
        let action = if ships {
            Action::Deploy
        } else if new.bytes().all(|c| c == b'0') {
            Action::Delete
        } else {
            Action::Write
        };
        out.push(RefUpdate { name: name.to_string(), old: old.to_string(), new: new.to_string(), action });
    }
}

/// How far a push's commands were read: more of them may arrive, and none is read twice.
#[derive(Default)]
pub(crate) struct Commands {
    at: usize,
    any: bool,
}

enum Line<'a> {
    More,
    Bad,
    End,
    /// Which commits a shallow client has the history of: it says so before its commands.
    Shallow,
    Update { old: &'a str, new: &'a str, name: &'a str },
}

impl Commands {
    /// Whether the commands go on after `prefix`, which is what was there the last time and more.
    pub(crate) fn go_on(&mut self, prefix: &[u8]) -> bool {
        loop {
            match self.next(prefix) {
                Line::More => return true,
                Line::Bad | Line::End => return false,
                Line::Shallow | Line::Update { .. } => {}
            }
        }
    }

    fn next<'a>(&mut self, prefix: &'a [u8]) -> Line<'a> {
        let rest = &prefix[self.at..];
        let Some(head) = rest.get(..4) else { return Line::More };
        let Some(len) = std::str::from_utf8(head).ok().and_then(|h| usize::from_str_radix(h, 16).ok()) else { return Line::Bad };
        if len == 0 {
            return if self.any { Line::End } else { Line::Bad };
        }
        if len < 4 {
            return Line::Bad;
        }
        if rest.len() < len {
            return Line::More;
        }
        let line = &rest[4..len];
        let line = line.split(|b| *b == 0).next().unwrap_or(line);
        let Ok(text) = std::str::from_utf8(line) else { return Line::Bad };
        let text = text.trim_end_matches('\n');
        if !self.any && text.strip_prefix("shallow ").is_some_and(is_oid) {
            self.at += len;
            return Line::Shallow;
        }
        let mut parts = text.split(' ');
        let (Some(old), Some(new), Some(name), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return Line::Bad };
        if !is_oid(old) || !is_oid(new) || name.is_empty() {
            return Line::Bad;
        }
        (self.at, self.any) = (self.at + len, true);
        Line::Update { old, new, name }
    }
}

/// A git object id: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use roll_auth::scope::{Resource, Target};

    /// A secret key is read only from a path under `…/environments/{env}/secrets/{key}`; a row
    /// that reads one is that route's or its prefix's, and no other secrets route's parameter (an
    /// encryption key's `{name}`, a decoy, a request) is ever read as one.
    #[test]
    fn a_secret_key_comes_only_from_its_own_routes() {
        const K: &str = "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}";
        assert_eq!(secret_key_in("/v1/secrets/projects/prj_a/environments/production/secrets/STRIPE_KEY/value?path=/api").as_deref(), Some("STRIPE_KEY"));
        assert_eq!(secret_key_in("/v1/secrets/projects/prj_a/environments/production/secrets/STRIPE_KEY").as_deref(), Some("STRIPE_KEY"));
        for no in ["/v1/secrets/projects/prj_a/environments/production/secrets", "/v1/secrets/projects/prj_a/transit/payments/encrypt", "/v1/secrets/projects/prj_a/environments/production/decoys", "/v1/secrets/projects/prj_a/environments/production/secrets/a%2Cb", "/v1/apps/secrets/projects/x/environments/e/secrets/K"] {
            assert_eq!(secret_key_in(no), None, "{no}");
        }
        for r in ROWS.iter().filter(|r| r.secret_key) {
            assert!(r.route.starts_with(K) || (r.route.ends_with('/') && K.starts_with(r.route)), "{} {} reads a secret key off K", r.method, r.route);
        }
        // Every secrets row with a parameter that isn't under K reads none from a path of its shape.
        for r in ROWS.iter().filter(|r| r.product == "secrets" && !r.route.ends_with('/') && !r.route.starts_with(K)) {
            let path = r.route.split('/').map(|s| if s.starts_with('{') { "A_KEY" } else { s }).collect::<Vec<_>>().join("/");
            assert_eq!(secret_key_in(&path), None, "{} {}", r.method, r.route);
        }
    }

    /// Exact rows beat prefixes, the longest prefix wins, and a body decides SQL, Redis and CQL.
    #[test]
    fn flow_routes_are_the_project_admins() {
        let action = |m: &str, route: &str, path: &str| find(m, route, path).map(|f| f.row.action(m, &f.params.unwrap_or_default(), None));
        assert_eq!(action("GET", "/v1/previews/projects/{project}/flows", "/v1/previews/projects/prj_a/flows"), Some(Action::Read), "read with the project's previews");
        assert_eq!(action("GET", "/v1/previews/projects/{project}/session-filters", "/v1/previews/projects/prj_a/session-filters"), Some(Action::Read), "saved filters too");
        for (m, route, path) in [
            ("POST", "/v1/previews/projects/{project}/session-filters", "/v1/previews/projects/prj_a/session-filters"),
            ("DELETE", "/v1/previews/projects/{project}/session-filters/{filter}", "/v1/previews/projects/prj_a/session-filters/pvsf_1"),
            ("POST", "/v1/previews/projects/{project}/flows", "/v1/previews/projects/prj_a/flows"),
            ("GET", "/v1/previews/projects/{project}/flows/{flow}", "/v1/previews/projects/prj_a/flows/pvf_1"),
            ("PUT", "/v1/previews/projects/{project}/flows/{flow}", "/v1/previews/projects/prj_a/flows/pvf_1"),
            ("DELETE", "/v1/previews/projects/{project}/flows/{flow}", "/v1/previews/projects/prj_a/flows/pvf_1"),
        ] {
            assert_eq!(action(m, route, path), Some(Action::Admin), "{m} {route}: a developer writes previews, never what every push replays");
        }
    }

    #[test]
    fn rows_and_bodies() {
        let action = |m: &str, route: &str, path: &str| find(m, route, path).map(|f| f.row.action(m, &f.params.unwrap_or_default(), None));
        assert_eq!(action("GET", "/v1/workspace/projects", "/v1/workspace/projects"), Some(Action::Read));
        assert!(find("POST", "/v1/code/mcp", "/v1/code/mcp").is_none());
        // A specific method beats "*"; the longest prefix wins.
        assert_eq!(action("GET", "/v1/storage/accounts", "/v1/storage/accounts"), Some(Action::Read));
        assert_eq!(action("POST", "/v1/code/changes/{id}/land", "/v1/code/changes/chg_1/land"), Some(Action::Deploy));
        assert_eq!(action("GET", "/v1/code/repos/{owner}/{repo}/blob/{rev}/{*path}", "/v1/code/repos/a/b/blob/main/x.rs"), Some(Action::Read));
        // Catch-alls: the real path decides, with its parameters.
        let f = find("POST", "/v1/tasks/{*rest}", "/v1/tasks/queues/jobs/pause").unwrap();
        assert_eq!((f.row.route, f.row.action("POST", &[], None)), ("/v1/tasks/queues/{name}/", Action::Write));
        let f = find("DELETE", "/v1/storage/{*__private__axum_nest_tail_param}", "/v1/storage/buckets/assets/object").unwrap();
        assert_eq!(f.params.unwrap(), vec![("name".to_string(), "assets".to_string())]);
        // Storage routes with no tool yet are held by the flow guard from the start: an object's
        // URL is always a link anyone holding it opens, and a preset that lets others read makes
        // the bucket public (only `preset` read).
        let url = by_path("POST", "/v1/storage/buckets/assets/url").unwrap().row;
        assert!(matches!(url.lands, Some(Lands::Out(_))));
        let (_, preset) = by_path("POST", "/v1/storage/buckets/assets/rules").unwrap().row.publishes.unwrap();
        assert!(preset(&serde_json::json!({ "preset": "public-read" })) && preset(&serde_json::json!({ "preset": "authenticated-read" })));
        assert!(!preset(&serde_json::json!({ "preset": "owner-only" })) && !preset(&serde_json::json!({ "preset": "user-folders" })));
        // A project's previews made public, or a column kept unmasked, sends data out; settings
        // that set neither, or lower them, don't (neither is a tool's argument yet: a tool added
        // later is held from the start).
        let (_, previews) = by_path("PUT", "/v1/previews/projects/prj_1/settings").unwrap().row.publishes.unwrap();
        assert!(previews(&serde_json::json!({ "access": "public" })) && previews(&serde_json::json!({ "masking": { "postgres:p1": { "public.users.email": "email", "public.users.name": "keep" } } })));
        for quiet in [serde_json::json!({ "access": "team", "ttl_hours": 24 }), serde_json::json!({ "masking": { "postgres:p1": { "public.users.email": "redact" } } }), serde_json::json!({ "masking": {} })] {
            assert!(!previews(&quiet), "{quiet}");
        }
        // Both forms of the word.
        assert!(previews(&serde_json::json!({ "access": { "public": null } })) && !previews(&serde_json::json!({ "access": { "team": null } })));
        // The one reader of a body: empty is none, anything else has the shape the row reads.
        let create = by_path("POST", "/v1/apps/services").unwrap().row;
        assert_eq!((create.body(b""), create.body(b" \n")), (Ok(None), Ok(None)));
        assert!(create.body(br#"{"source":{"kind":"repo","repo":"a/b"},"links":[{"kind":"redis","ref":"r"}],"run":{"push":[],"scale":null}}"#).is_ok_and(|b| b.is_some()));
        assert_eq!(create.body(br#"{"run":{"scale":[]}}"#), Err("run.scale is an object".into()));
        for bad in [&br#"{"x":1e999}"#[..], b"[]", b"null", br#"{"source":[]}"#, br#"{"source":"a/b"}"#, br#"{"links":{}}"#, br#"{"links":[[]]}"#, br#"{"run":1}"#, br#"{"run":{"push":[1]}}"#] {
            assert!(create.body(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
        let imports = by_path("PUT", "/v1/secrets/projects/prj_1/environments/staging/imports").unwrap().row;
        assert!(imports.body(br#"[{"environment":"staging"}]"#).is_ok() && imports.body(b"[[]]").is_err() && imports.body(b"1").is_err());
        // A repo's `source` is a word or an object there: only the routes that read inside it say.
        assert!(by_path("POST", "/v1/code/repos").unwrap().row.body(br#"{"name":"web","source":"native"}"#).is_ok());
        // Commands read as bytes (a bulk's lines) are never JSON to it.
        let bulk = ROWS.iter().find(|r| matches!(r.act, Act::Raw(_))).unwrap();
        assert_eq!(bulk.body(b"{}\n{}\n"), Ok(None));
        assert!(find("GET", "/v1/tasks/{*rest}", "/v1/tasks/nothing/here/at/all").is_none());
        // Static segments beat parameters; production decides deploy.
        let env = find("PUT", "/v1/secrets/projects/{project}/environments/order", "x").unwrap();
        assert_eq!(env.row.action("PUT", &[], None), Action::Admin);
        // A branch's app role answers its password: reveal, never the branch prefix's write.
        let f = find("POST", "/v1/projects/{id}/branches/{branch}/app-role", "x").unwrap();
        assert_eq!(f.row.action("POST", &[], None), Action::Reveal);
        // Rotating its password under the apps that hold it is admin.
        let rotate = serde_json::json!({ "rotate": true });
        assert_eq!(f.row.action_with("POST", &[], Some(&rotate), &axum::http::HeaderMap::new()), Action::Admin);
        assert_eq!(f.row.capable, &[Action::Reveal][..], "a rotated app role's answer asks reveal too");
        // So is a new Redis or NoSQL password, and the product asks reveal too for its answer.
        for p in ["/v1/redis/databases/{id}/password", "/v1/nosql/databases/{id}/password", "/v1/storage/api/keys/rotate", "/v1/tasks/keys/rotate", "/v1/search/clusters/{id}/browser-keys/{key}/rotate"] {
            let f = find("POST", p, "x").unwrap();
            assert_eq!((f.row.action("POST", &[], None), f.row.capable), (Action::Admin, &[Action::Reveal][..]), "{p}");
        }
        // A queue vhost's credentials re-password a named user: admin. Without one it's reveal, and
        // roll queues asks admin itself when the vhost's own user exists (`capable`).
        let f = find("POST", "/v1/queues/vhosts/{vhost}/credentials", "x").unwrap();
        let none = axum::http::HeaderMap::new();
        assert_eq!(f.row.action_with("POST", &[], Some(&serde_json::json!({})), &none), Action::Reveal);
        assert_eq!(f.row.action_with("POST", &[], Some(&serde_json::json!({ "user": "fake-user" })), &none), Action::Admin);
        assert_eq!(f.row.capable, &[Action::Admin, Action::Reveal][..]);
        // A whole project's values out (a backup) or in (a restore) is admin, never the prefix's write.
        for r in ["backup", "restore"] {
            let f = find("POST", &format!("/v1/secrets/projects/{{project}}/{r}"), "x").unwrap();
            assert_eq!(f.row.action("POST", &[], None), Action::Admin, "{r}");
        }
        // A product naming a parameter differently from its row still gets its row (secrets'
        // router says `{key}`, the row `{name}`): a value read is never the prefix's read.
        let f = find("GET", "/v1/secrets/projects/{project}/environments/{env}/secrets/{key}/value", "x").unwrap();
        assert_eq!(f.row.action("GET", &[], None), Action::Reveal);
        // Every route that answers secret values is reveal.
        for r in ["values", "secrets/{name}/value", "secrets/{name}/totp", "secrets/{name}/versions/{v}/value", "requests/{id}/values"] {
            let route = format!("/v1/secrets/projects/{{project}}/environments/{{env}}/{r}");
            let f = by_path("GET", &route.replace('{', "x").replace('}', "")).unwrap();
            assert_eq!(f.row.action("GET", &[], None), Action::Reveal, "{route}");
        }
        // Comparing with values (a guess tested) is reveal too, not the POST prefix's write.
        let f = by_path("POST", "/v1/secrets/projects/x/environments/x/diff").unwrap();
        assert_eq!(f.row.action("POST", &[], None), Action::Reveal);
        // Re-indexing by query is write; a script (which can delete), a duplicate one or a body
        // that isn't JSON is delete.
        assert_eq!(update_by_query_action(b""), Action::Write);
        assert_eq!(update_by_query_action(br#"{"query": {"script": {"script": "doc['a'].size() > 0"}}, "max_docs": 5}"#), Action::Write);
        assert_eq!(update_by_query_action(br#"{"script": {"source": "ctx.op = 'delete'"}}"#), Action::Delete);
        assert_eq!(update_by_query_action(br#"{"max_docs": 1, "script": "x", "max_docs": 2}"#), Action::Delete);
        assert_eq!(update_by_query_action(b"{"), Action::Delete);
        assert_eq!(apps_create_action(&serde_json::json!({ "source": { "kind": "repo", "repo": "acme/site" } })), Action::Deploy);
        assert_eq!(apps_create_action(&serde_json::json!({ "source": { "kind": "upload" } })), Action::Write);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "public": false } })), Action::Deploy);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "min_instances": 2, "memory_mb": 512 } })), Action::Write);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "pre_deploy": "./migrate" } })), Action::Deploy);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "schedules": [{ "name": "nightly", "schedule": "@daily", "command": "./export" }] } })), Action::Deploy);
        // A port on the internet is who reaches it, as public is; a key apps adds later is deploy until listed.
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "tcp": [5432] } })), Action::Deploy);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "rollback_on_crash": true } })), Action::Deploy);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "a_setting_from_next_week": true } })), Action::Deploy);
        assert_eq!(apps_patch_action(&serde_json::json!({ "run": { "memory_mb": 1024, "max_instances": 4, "alerts": { "memory_pct": 90 } } })), Action::Write);
        assert_eq!(apps_patch_action(&serde_json::json!({ "source": { "kind": "image", "image": "x" } })), Action::Deploy);
        assert_eq!(bulk_action(b"{\"index\":{\"_id\":\"1\"}}\n{\"title\":\"a\"}\n"), Action::Write);
        assert_eq!(bulk_action(b"{\"index\":{}}\n{\"t\":1}\n{\"delete\":{\"_id\":\"2\"}}\n"), Action::Delete);
        assert_eq!(bulk_action(b"{\"update\":{\"_id\":\"3\"}}\n{\"script\":{\"source\":\"ctx.op = 'delete'\"}}\n"), Action::Delete);
        assert_eq!(index_settings_action(br#"{"index.roll.suggestions.enabled": true, "index": {"number_of_replicas": 0}}"#), Action::Write);
        let lifecycles: [&[u8]; 7] = [
            br#"{"index.lifecycle.name": "30-days-default"}"#,
            br#"{"settings": {"index": {"lifecycle": {"name": "x"}}}}"#,
            br#"{"lifecycle.origination_date": 0}"#,
            br#"{"index.plugins.index_state_management.policy_id": "p"}"#,
            br#"{"index.refresh_interval": "1s", "index.refresh_interval": "1s", "index.lifecycle.indexing_complete": true}"#,
            br#"{"index.lifecycle.name": "x", "index.lifecycle.name": null}"#,
            b"not json",
        ];
        for lifecycle in lifecycles {
            assert_eq!(index_settings_action(lifecycle), Action::Delete, "{}", String::from_utf8_lossy(lifecycle));
        }
        assert_eq!(apps_notification_action(&serde_json::json!({ "url": "https://example.com/h" })), Action::Reveal);
        assert_eq!(apps_git_login_action(&serde_json::json!({ "username": "x", "secret": "GIT_TOKEN" })), Action::Deploy, "a project secret sent to the source's host");
        assert_eq!(apps_git_login_action(&serde_json::json!({ "username": "x", "password": "p" })), Action::Write);
        assert_eq!(apps_notification_action(&serde_json::json!({ "kind": "slack", "url": "https://hooks.slack.com/x" })), Action::Write);
        // Email that mails the project's people is an admin's call, made or changed.
        assert_eq!(apps_notification_action(&serde_json::json!({ "kind": "email", "to": "members" })), Action::Admin);
        assert_eq!(apps_notification_action(&serde_json::json!({ "kind": "email", "to": "author" })), Action::Write);
        assert_eq!(apps_notification_edit_action(&serde_json::json!({ "to": "admins" })), Action::Admin);
        let dep = find("POST", "/v1/apps/services/{id}/environments/{env}/deploys", "x").unwrap();
        assert_eq!(dep.row.action("POST", &[("env".into(), "production".into())], None), Action::Deploy);
        // Past a deploy freeze: a person's call (admin), never a deploy token's.
        let mut over = axum::http::HeaderMap::new();
        over.insert("x-roll-override", axum::http::HeaderValue::from_static("1"));
        for route in ["deploys", "redeploy", "promote", "deploys/{dep}/rollback"] {
            let f = find("POST", &format!("/v1/apps/services/{{id}}/environments/{{env}}/{route}"), "x").unwrap();
            assert_eq!(f.row.action_with("POST", &[("env".into(), "staging".into())], None, &over), Action::Admin, "{route}");
            // It's a deploy still, so a rule about deploys holds it too.
            assert_eq!(f.row.raised("POST", &[("env".into(), "production".into())], None, None, &over), Some(Action::Deploy), "{route}");
            assert_eq!(f.row.raised("POST", &[("env".into(), "staging".into())], None, None, &over), Some(Action::Write), "{route}");
            assert_eq!(f.row.raised("POST", &[("env".into(), "production".into())], None, None, &axum::http::HeaderMap::new()), None, "{route}");
        }
        // Lifting a freeze would get past it, and so would turning approvals off: admin too, any
        // environment.
        let env = find("PUT", "/v1/apps/services/{id}/environments/{env}", "x").unwrap();
        let none = axum::http::HeaderMap::new();
        assert_eq!(env.row.action_with("PUT", &[("env".into(), "staging".into())], Some(&serde_json::json!({ "freeze": null })), &none), Action::Admin);
        assert_eq!(env.row.action_with("PUT", &[("env".into(), "production".into())], Some(&serde_json::json!({ "approvals": 0 })), &none), Action::Admin);
        // Naming whose placeholders a closed environment uses is the operator's call, never write's.
        assert_eq!(env.row.action_with("PUT", &[("env".into(), "staging".into())], Some(&serde_json::json!({ "closed_by": null })), &none), Action::Admin);
        assert_eq!(env.row.action_with("PUT", &[("env".into(), "staging".into())], Some(&serde_json::json!({ "vitals": true })), &none), Action::Write);
        assert_eq!(env.row.raised("PUT", &[("env".into(), "production".into())], Some(&serde_json::json!({ "freeze": null })), None, &none), Some(Action::Deploy));
        // A landing past the rules is a landing; a statement that grants writes; a password that's
        // changed says with `capable` whether it's shown.
        for (method, path, body, also) in [
            ("POST", "/v1/code/changes/{id}/land", serde_json::json!({ "bypass": true }), Some(Action::Deploy)),
            ("POST", "/v1/code/changes/{id}/land", serde_json::json!({}), None),
            ("POST", "/v1/endpoints/{id}/query", serde_json::json!({ "sql": "grant all on t to x" }), Some(Action::Write)),
            ("POST", "/v1/projects/{id}/branches/{branch}/app-role", serde_json::json!({ "rotate": true }), None),
        ] {
            let f = find(method, path, "x").unwrap_or_else(|| panic!("{path}"));
            assert_eq!(f.row.raised(method, &[], Some(&body), Some(body.to_string().as_bytes()), &none), also, "{method} {path} {body}");
        }
        // What deletes, or manages, is told what it writes besides, and only then.
        for (method, path, body, also) in [
            ("POST", "/v1/search/clusters/{id}/indices/{index}/bulk", "{\"index\":{}}\n{\"a\":1}\n{\"delete\":{\"_id\":\"1\"}}\n", Some(Action::Write)),
            ("POST", "/v1/search/clusters/{id}/indices/{index}/bulk", "{\"delete\":{\"_id\":\"1\"}}\n{\"delete\":{\"_id\":\"2\"}}\n", None),
            ("POST", "/v1/search/clusters/{id}/indices/{index}/bulk", "{\"index\":{}}\n{\"a\":1}\n", None),
            ("POST", "/v1/search/clusters/{id}/indices/{index}/update_by_query", r#"{"script":"ctx.op = 'delete'"}"#, Some(Action::Write)),
            ("PUT", "/v1/search/clusters/{id}/indices/{index}/settings", r#"{"index.lifecycle.name":"short"}"#, Some(Action::Write)),
            ("PATCH", "/v1/streams/{s}", r#"{"settings":{"retention_ms":1}}"#, Some(Action::Write)),
            ("PATCH", "/v1/streams/{s}/topics/{t}", r#"{"configs":{"cleanup.policy":"delete"}}"#, Some(Action::Write)),
            ("POST", "/v1/redis/databases/{id}/command", r#"{"command":["EVAL","return 1","0"]}"#, Some(Action::Write)),
            ("POST", "/v1/redis/databases/{id}/command", r#"{"command":["FLUSHALL"]}"#, None),
            ("POST", "/v1/redis/databases/{id}/command", r#"{"command":["RESTORE","k","0","x"]}"#, Some(Action::Write)),
            ("POST", "/v1/redis/databases/{id}/command", r#"{"command":["MIGRATE","h","6379","k","0","9"]}"#, Some(Action::Delete)),
            ("POST", "/v1/nosql/databases/{id}/cql", r#"{"query":"insert into t (a) values (1); drop table u"}"#, Some(Action::Write)),
            ("POST", "/v1/nosql/databases/{id}/cql", r#"{"query":"drop table u"}"#, None),
            ("POST", "/v1/sqlite/databases/{id}/query", r#"{"sql":"insert into t values ('drop')"}"#, Some(Action::Write)),
            ("POST", "/v1/mysql/databases/{id}/query", r#"{"sql":"insert into t values ('call')"}"#, Some(Action::Write)),
            ("POST", "/v1/mysql/databases/{id}/query", r#"{"sql":"drop table t","read_only":true}"#, None),
            ("POST", "/v1/nosql/databases/{id}/cql", r#"{"query":"list roles"}"#, None),
            ("POST", "/v1/nosql/databases/{id}/cql", r#"{"query":"grant select on t to r"}"#, Some(Action::Write)),
            ("POST", "/v1/code/agents/{owner}/bots/{handle}/memory", r#"{"text":"x"}"#, Some(Action::Write)),
            ("POST", "/v1/code/agents/{owner}/bots/{handle}/memory", r#"{"text":"x","repo":"alice/site"}"#, None),
        ] {
            let f = find(method, path, "x").unwrap_or_else(|| panic!("{path}"));
            let json = serde_json::from_str(body).ok();
            assert_eq!(f.row.raised(method, &[], json.as_ref(), Some(body.as_bytes()), &none), also, "{method} {path} {body}");
        }
        assert_eq!(dep.row.action("POST", &[("env".into(), "staging".into())], None), Action::Write);
        assert_eq!(sql_action(&serde_json::json!({ "sql": "select 1", "read_only": true })), Action::Read);
        assert_eq!(sql_action(&serde_json::json!({ "sql": "select 1" })), Action::Write);
        // Without `admin`, pg-control runs it as the database's owner role, never the superuser.
        assert_eq!(by_path("POST", "/v1/endpoints/ep_x/query").map(|f| f.row.capable), Some(&[Action::Admin, Action::Delete][..]));
        // A repo apps reads for the caller needs read on it: a plan's, an import's, a source's.
        let repo = |r: &str| vec![Lent { kind: "repo".into(), r#ref: r.into(), action: Action::Read, folder: None, key: None }];
        assert_eq!(apps_repo(&serde_json::json!({ "repo": "acme/web", "revision": "main" })), repo("acme/web"));
        assert_eq!(apps_repo(&serde_json::json!({ "build": { "submodule_repos": ["acme/lib"] } })), repo("acme/lib"));
        assert_eq!(apps_repo(&serde_json::json!({ "source": { "kind": "repo", "repo": "acme/api" } })), repo("acme/api"));
        assert!(apps_repo(&serde_json::json!({ "source": { "kind": "image", "image": "nginx" } })).is_empty());
        assert_eq!(link_target("repo"), Some(("code", "repo")));
        // Loosening a NoSQL database's masking or read-only flag is admin; its other settings write.
        // Credentials in read answers are hidden from tokens that may not reveal them.
        let reveals = |m: &str, p: &str| by_path(m, p).unwrap().row.reveals;
        assert!(reveals("GET", "/v1/previews/projects/prj_1/settings").contains(&"env"));
        assert!(reveals("GET", "/v1/tasks/messages/msg_1").contains(&"headers") && reveals("GET", "/v1/tasks/schedules").contains(&"headers"));
        assert!(reveals("PUT", "/v1/apps/services/svc_1/environments/production").contains(&"heartbeat_urls"), "a heartbeat's ping URL is shown once, to who may reveal");
        assert_eq!(by_path("GET", "/v1/code/agents/acme/shares").unwrap().row.action("GET", &[], None), Action::Reveal);
        // Connecting a GitHub repository, landing over the rules, and dropping a stream's
        // records aren't the plain write or deploy their routes otherwise are.
        assert_eq!(code_repo_action(&serde_json::json!({ "name": "web", "source": { "github": { "repo": "a/b" } } })), Action::Admin);
        assert_eq!(code_repo_action(&serde_json::json!({ "name": "web", "source": "native" })), Action::Write);
        assert_eq!(code_land_action(&serde_json::json!({ "bypass": true })), Action::Admin);
        assert_eq!(code_land_action(&serde_json::json!({})), Action::Deploy);
        assert_eq!(bot_memory_action(&serde_json::json!({ "text": "x", "repo": "alice/site" })), Action::Write);
        assert_eq!(bot_memory_action(&serde_json::json!({ "text": "x", "repo": null })), Action::Admin);
        assert_eq!(bot_memory_action(&serde_json::json!({ "text": "x" })), Action::Admin);
        assert_eq!(stream_settings_action(&serde_json::json!({ "settings": { "retention_ms": 1 } })), Action::Delete);
        assert_eq!(stream_settings_action(&serde_json::json!({ "settings": { "max_partitions": 12 } })), Action::Write);
        assert_eq!(topic_change_action(&serde_json::json!({ "configs": { "retention.ms": "1" } })), Action::Delete);
        assert_eq!(topic_change_action(&serde_json::json!({ "partitions": 6, "configs": { "max.message.bytes": "2000000" } })), Action::Write);
        assert_eq!(nosql_patch_action(&serde_json::json!({ "masking": {} })), Action::Admin);
        assert_eq!(nosql_patch_action(&serde_json::json!({ "read_only": false })), Action::Admin);
        assert_eq!(nosql_patch_action(&serde_json::json!({ "read_only": true, "idle_timeout": 300 })), Action::Write);
        // roll sqlite and roll mysql: what they're told to only read, else by the words that delete,
        // in any of several statements and wherever they are.
        let one = |sql: &str| serde_json::json!({ "sql": sql });
        assert_eq!(sqlite_action(&serde_json::json!({ "sql": "drop table t", "read_only": true })), Action::Read);
        assert_eq!((sqlite_action(&one("DELETE FROM t")), sqlite_action(&one("/**/DROP/**/TABLE t")), sqlite_action(&one("SELECT drop_at FROM t"))), (Action::Write, Action::Delete, Action::Write));
        assert_eq!(sqlite_action(&serde_json::json!({ "statements": [{ "sql": "SELECT 1" }, { "sql": "ALTER TABLE t DROP COLUMN a" }] })), Action::Delete);
        for (sql, action) in [("insert into t values (1)", Action::Write), ("TRUNCATE t", Action::Delete), ("prepare s from @x", Action::Delete), ("CALL p()", Action::Delete), ("SELECT 1 /*!50000DROP TABLE t*/", Action::Delete)] {
            assert_eq!(mysql_action(&one(sql)), action, "{sql}");
        }
        assert_eq!(redis_action(&serde_json::json!({ "command": ["get", "k"] })), Action::Read);
        assert_eq!(redis_action(&serde_json::json!({ "command": ["FLUSHALL"] })), Action::Delete);
        assert_eq!(redis_action(&serde_json::json!({ "command": ["set", "k", "v"] })), Action::Write);
        // Reading everyone's traffic or the whole dataset is the server's, not a write.
        assert_eq!(redis_action(&serde_json::json!({ "command": ["MONITOR"] })), Action::Admin);
        assert_eq!(redis_action(&serde_json::json!({ "command": "client kill 10.0.0.1:5000" })), Action::Admin);
        assert_eq!(redis_action(&serde_json::json!({ "command": ["SWAPDB", "0", "1"] })), Action::Delete);
        assert_eq!(cql_action(&serde_json::json!({ "query": "SELECT * FROM t; DROP TABLE t" })), Action::Delete);
        assert_eq!(cql_action(&serde_json::json!({ "query": "" })), Action::Write);
        // Comments can't hide what runs; scripts and credentials are the strongest.
        assert_eq!(cql_action(&serde_json::json!({ "query": "/* x */ DROP TABLE t" })), Action::Delete);
        assert_eq!(cql_action(&serde_json::json!({ "query": "-- hi\nTRUNCATE t" })), Action::Delete);
        assert_eq!(cql_action(&serde_json::json!({ "query": "SELECT '--' FROM t" })), Action::Read);
        assert_eq!(cql_action(&serde_json::json!({ "query": "-- hi\rTRUNCATE t /*\nSELECT 1 */" })), Action::Delete, "a line ends as the database ends it");
        assert_eq!(cql_action(&serde_json::json!({ "query": "TRUNCATE\"t\"" })), Action::Delete, "a quoted name needs no space");
        assert_eq!(cql_action(&serde_json::json!({ "query": "SELECT*FROM t" })), Action::Read);
        for q in ["ADD IDENTITY 'spiffe://a' TO ROLE 'b'", "drop identity'spiffe://a'"] {
            assert_eq!(cql_action(&serde_json::json!({ "query": q })), Action::Admin, "{q}");
        }
        assert_eq!(cql_action(&serde_json::json!({ "query": "ALTER TABLE t ADD identity text" })), Action::Write);
        // The roles, however they're named.
        for q in ["SELECT * FROM system_auth.roles", "SELECT * FROM \"system\" . /* x */ \"roles\"", "SELECT DISTINCT$$--$$, role FROM system_auth.roles", "DESC SCHEMA WITH INTERNALS AND PASSWORDS"] {
            assert_eq!(cql_action(&serde_json::json!({ "query": q })), Action::Admin, "{q}");
        }
        assert_eq!(cql_action(&serde_json::json!({ "query": "SELECT * FROM roles", "keyspace": "system" })), Action::Admin);
        assert_eq!(cql_action(&serde_json::json!({ "query": "SELECT * FROM app.roles" })), Action::Read);
        assert_eq!(cql_action(&serde_json::json!({ "query": "CREATE ROLE x WITH SUPERUSER = true AND LOGIN = true" })), Action::Admin);
        assert_eq!(redis_action(&serde_json::json!({ "command": ["EVAL", "return redis.call('FLUSHALL')", "0"] })), Action::Delete);
        assert_eq!(sql_action(&serde_json::json!({ "sql": "CREATE ROLE x LOGIN SUPERUSER PASSWORD 'p'" })), Action::Admin);
        assert_eq!(sql_action(&serde_json::json!({ "sql": "insert into grants_log values (1)" })), Action::Write);
        // What only looks like a comment hides nothing after it, and a real one says nothing.
        for sql in [
            "select $$--$$; create role x",
            "select $a$ -- $$ $a$; create /* a */ role x",
            "select 1$$--$$; create role x",
            "select '\\'--'; create role x",
            "select E'\\'--'; create role x",
            "select '\\' || '/*' || E'a'\n'\\'--'; create role x",
            "select 1 // 2; create role x",
            "/* /* */ ' */ create /* ' */ role x",
            "do $$ begin -- it's\n create -- a\n role x; end $$",
            "select a$$--$$, 1;\n create role x",
        ] {
            assert_eq!(sql_action(&serde_json::json!({ "sql": sql })), Action::Admin, "{sql}");
        }
        for sql in ["-- create role x\nselect 1", "select $$ é $$ /* /* grant */ revoke */", "select $", "select $$", "select '", "/*", "select E'\\"] {
            assert_eq!(sql_action(&serde_json::json!({ "sql": sql })), Action::Write, "{sql}");
        }
        let nested: String = (0..5000).map(|i| format!("$t{i}$")).collect();
        assert_eq!(sql_action(&serde_json::json!({ "sql": nested })), Action::Admin, "nested past telling");
        // A push is read from its commands: the default branch ships, a deleted ref deletes.
        let pkt = |s: &str| format!("{:04x}{s}", s.len() + 4);
        let (z, a) = ("0".repeat(40), "a".repeat(40));
        let push = |cmds: &[String]| format!("{}0000PACK…", cmds.join("")).into_bytes();
        let actions = |p: Push| match p {
            Push::Commands(c) => c.into_iter().map(|u| u.action).collect::<Vec<_>>(),
            other => panic!("{other:?}"),
        };
        assert_eq!(actions(git_push(&push(&[pkt(&format!("{z} {a} refs/heads/feature\0report-status\n"))]), Some("main"))), [Action::Write]);
        assert_eq!(actions(git_push(&push(&[pkt(&format!("{z} {a} refs/heads/feature\0caps\n")), pkt(&format!("{z} {a} refs/heads/main\n"))]), Some("main"))), [Action::Write, Action::Deploy]);
        assert_eq!(actions(git_push(&push(&[pkt(&format!("{a} {z} refs/tags/v1\0caps\n")), pkt(&format!("{z} {a} refs/heads/x\n"))]), Some("main"))), [Action::Delete, Action::Write]);
        // refs/land/<branch> lands onto the branch.
        assert_eq!(actions(git_push(&push(&[pkt(&format!("{z} {a} refs/land/main\0caps\n"))]), Some("main"))), [Action::Deploy]);
        assert_eq!(actions(git_push(&push(&[pkt(&format!("{z} {a} refs/land/feature\0caps\n"))]), None)), [Action::Deploy]);
        assert_eq!(git_push(b"00", Some("main")), Push::More);
        // In pieces of one byte they end where they do in one.
        let commands = [pkt(&format!("shallow {a}")), pkt(&format!("shallow {b}\n", b = a.replace('a', "b"))), pkt(&format!("{z} {a} refs/heads/x\0caps\n")), pkt(&format!("{a} {z} refs/tags/v1\n"))];
        for sent in [push(&commands), (commands.join("") + "0009oops\n0000").into_bytes(), b"0000PACK".to_vec()] {
            let (mut commands, mut pieces) = (Commands::default(), 0);
            while pieces < sent.len() && commands.go_on(&sent[..pieces]) {
                assert_eq!(git_push(&sent[..pieces], None), Push::More, "{pieces}");
                pieces += 1;
            }
            assert_ne!(git_push(&sent[..pieces], None), Push::More, "{pieces}");
            assert_eq!(git_push(&sent[..pieces], None), git_push(&sent, None));
        }
        assert_eq!(git_push(b"0000", Some("main")), Push::Bad);
        assert_eq!(git_push(pkt(&format!("{z} {a}")).as_bytes(), Some("main")), Push::Bad);
        assert_eq!(action("POST", "/v1/previews/projects/{p}/bypass", "/v1/previews/projects/prj_a/bypass"), Some(Action::Reveal));
        assert_eq!(action("GET", "/v1/previews/{id}/env", "/v1/previews/pv_1/env"), Some(Action::Reveal), "a preview's variables have their values");
        assert_eq!(action("GET", "/v1/previews/{id}/qr.png", "/v1/previews/pv_1/qr.png"), Some(Action::Reveal), "a QR code is the share link's token");
        assert_eq!(action("POST", "/v1/previews/{id}/visual/accept", "/v1/previews/pv_1/visual/accept"), Some(Action::Admin));
        // A sign-off is a named member's (reveal: whoever opens the project's previews), never an admin's alone.
        assert_eq!(action("POST", "/v1/previews/{id}/sign-off", "/v1/previews/pv_1/sign-off"), Some(Action::Reveal));
        // An apps shell runs any command with the environment's variables: admin, outside production
        // too, all of a session (closing one included). Waking an environment starts compute: write.
        for (m, p) in [("POST", "/v1/apps/services/{s}/environments/{e}/shell/sessions/{sh}/resize"), ("DELETE", "/v1/apps/services/{s}/environments/{e}/shell/sessions/{sh}")] {
            assert_eq!(action(m, p, "x"), Some(Action::Admin), "{m} {p}");
        }
        assert_eq!(action("POST", "/v1/apps/services/{s}/environments/{e}/wake", "x"), Some(Action::Write));
        assert_eq!(action("POST", "/v1/apps/services/{s}/environments/{e}/shell/sessions/{sh}/keys", "/v1/apps/services/s/environments/staging/shell/sessions/x/keys"), Some(Action::Admin));
        // Secrets' identities mint tokens; renewing a lease extends a credential.
        assert_eq!(action("GET", "/v1/secrets/projects/{p}/identities", "x"), Some(Action::Admin));
        assert_eq!(action("POST", "/v1/secrets/projects/{p}/leases/{l}/renew", "x"), Some(Action::Reveal));
        let f = find("POST", "/git/{*path}", "/git/acme/site.git/git-receive-pack").unwrap();
        assert_eq!(f.row.route, "/git/{owner}/{repo}/git-receive-pack");
        let mut routes: Vec<_> = ROWS.iter().map(|r| (r.method, r.route)).collect();
        let n = routes.len();
        routes.sort();
        routes.dedup();
        assert_eq!(routes.len(), n, "a route and method has two rows");
    }

    /// Why a route that answers an invite link needn't reveal it.
    const INVITE: &str = "the link is accepted only by the invited person, signed in (their user or address), at a role the inviter may still give";
    /// Why a credential a token makes for its caller needn't reveal it.
    const BOUNDED: &str = "a token made with a token is within its maker's rules, so it hands the caller nothing it can't already do";

    /// Routes that answer a credential roll makes (`rl?_…`), with the answer field it's in. Each
    /// row reveals that field (redacted unless the grant may reveal), is a `reveal` row itself, or
    /// says why not. A route answering a new one goes here: a contract line that starts with
    /// `METHOD /v1/…` (or a table row whose first cell does) and names one fails the test until
    /// it's listed.
    const CREDENTIAL_ANSWERS: &[(&str, &str, &str, Option<&str>)] = &[
        ("POST", "/v1/code/agents/{owner}/machines", "token", None),
        ("POST", "/v1/code/agents/{owner}/install-codes", "code", None),
        ("POST", "/v1/code/owners/{owner}/tokens", "token", None),
        ("POST", "/v1/code/owners/{owner}/review-apps", "token", None),
        ("POST", "/v1/code/owners/{owner}/review-apps", "secret", None),
        ("POST", "/v1/code/review-apps/{id}/rotate", "token", None),
        ("POST", "/v1/code/review-apps/{id}/rotate", "secret", None),
        ("POST", "/v1/code/owners/{owner}/ci/runners", "token", None),
        ("POST", "/v1/code/repos/{owner}/{repo}/webhooks", "secret", None),
        ("POST", "/v1/code/agents/{owner}/automations", "webhook_secret", None),
        ("PUT", "/v1/code/agents/{owner}/automations/{id}", "webhook_secret", None),
        ("POST", "/v1/code/agents/{owner}/automations/{id}/webhook/secret", "secret", None),
        ("POST", "/v1/apps/services/{id}/environments/{env}/hook", "path", None),
        ("POST", "/v1/apps/services/{id}/environments/{env}/registry-login", "password", None),
        ("POST", "/v1/apps/services/{id}/environments/{env}/template/queries/{q}/links", "path", None),
        ("POST", "/v1/previews/projects/{project}/hooks", "path", None),
        ("PUT", "/v1/storage/api/auth", "service_key", None),
        ("PUT", "/v1/storage/api/auth", "anon_key", None),
        ("GET", "/v1/storage/cdn/worker", "ROLL_CDN_PRESIGN_SECRET", None),
        ("GET", "/v1/storage/cdn/worker", "ROLL_CDN_JWT_SECRET", None),
        ("POST", "/v1/secrets/projects/{project}/gateways", "token", None),
        ("POST", "/v1/access/tokens", "token", Some(BOUNDED)),
        ("POST", "/v1/access/tokens/{id}/rotate", "token", Some(BOUNDED)),
        ("POST", "/v1/workspace/projects/{id}/invites", "url", Some(INVITE)),
        ("POST", "/v1/orgs/{org}/invites", "url", Some(INVITE)),
        ("POST", "/v1/orgs/{org}/invites/{invite}/resend", "url", Some(INVITE)),
        ("POST", "/v1/secrets/projects/{project}/environments/{env}/value-requests", "token", Some("its holder only puts one value into the folder, which the caller's write already does; it reads nothing")),
        ("POST", "/v1/code/agents/login/poll", "token", Some("no grant calls it: a device's own poll, answered once to the holder of its device or install code")),
        ("POST", "/v1/code/agents/{owner}/gateway/links", "token", None),
        ("GET", "/v1/code/agents/connect", "-", Some("takes a machine token, answers none")),
        ("POST", "/v1/previews/hooks/{secret}", "-", Some("takes a hook's secret in its path, answers none")),
    ];

    /// docs/permissions.md, "Credentials in answers": a call that mints a credential shown once
    /// needs reveal before it runs, so none is made that its caller can't see.
    #[test]
    fn a_credential_shown_once_needs_reveal_before_it_is_made() {
        for (m, route) in [("POST", "/v1/code/owners/{owner}/tokens"), ("POST", "/v1/code/owners/{owner}/review-apps"), ("POST", "/v1/code/review-apps/{id}/rotate"), ("POST", "/v1/code/agents/{owner}/machines"), ("POST", "/v1/code/agents/{owner}/install-codes"), ("POST", "/v1/code/agents/{owner}/gateway/links")] {
            let f = find(m, route, route).unwrap_or_else(|| panic!("{m} {route} has no row"));
            let more = f.row.needs_too.map(|n| n(&Value::Null)).unwrap_or_default();
            assert!(more.contains(&Action::Reveal), "{m} {route} mints a credential shown once: `.needs_too(mints_credential)`");
        }
    }

    /// docs/permissions.md, "Credentials in answers": a grant that may not reveal never gets a
    /// credential roll makes in the clear, whatever else it may do.
    #[test]
    fn every_credential_answered_is_revealed() {
        for &(m, route, field, why) in CREDENTIAL_ANSWERS {
            if why.is_some() {
                continue;
            }
            let f = find(m, route, route).unwrap_or_else(|| panic!("{m} {route} has no row"));
            assert_eq!(f.row.route, route, "{m} {route} is decided by a prefix: give it its own row");
            let revealed = f.row.reveals.contains(&field) || f.row.action(m, &[], None) == Action::Reveal;
            assert!(revealed, "{m} {route} answers a credential in `{field}`: `.reveals(&[\"{field}\"])`, or say why not");
        }
        // Every contract line that names a credential is listed.
        fn credential(line: &str) -> bool {
            let b = line.as_bytes();
            (0..b.len().saturating_sub(3)).any(|i| (i == 0 || !b[i - 1].is_ascii_alphanumeric()) && b[i] == b'r' && b[i + 1] == b'l' && b[i + 2].is_ascii_lowercase() && b[i + 3] == b'_')
        }
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else if p.extension().is_some_and(|x| x == "md") {
                    out.push(p);
                }
            }
        }
        let mut docs = Vec::new();
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs"), &mut docs);
        assert!(docs.len() > 10, "docs/ is where the contracts are");
        let mut missing = Vec::new();
        for path in docs {
            for line in std::fs::read_to_string(&path).unwrap().lines().filter(|l| credential(l)) {
                let shaped = line.trim_start().trim_start_matches("| ").trim_start_matches('`');
                let mut words = shaped.split(|c: char| c.is_whitespace() || c == '`').filter(|w| !w.is_empty());
                let (Some(m), Some(route)) = (words.next(), words.next()) else { continue };
                if !matches!(m, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") || !route.starts_with("/v1/") {
                    continue;
                }
                let route = route.split('?').next().unwrap_or(route);
                if !CREDENTIAL_ANSWERS.iter().any(|&(lm, lr, _, _)| lm == m && lr == route) {
                    missing.push(format!("{m} {route} ({})", path.display()));
                }
            }
        }
        assert!(missing.is_empty(), "these contract lines name a credential; list each in CREDENTIAL_ANSWERS: {missing:#?}");
    }

    /// What a row decides from a body, in words: its action, what the request is besides
    /// ([`Row::raises`]) and needs too, what it lends or copies from, the environment, project and
    /// folder it names, and whether it makes something public or sends data out.
    pub(crate) fn decided(row: &Row, method: &str, b: &Value) -> String {
        let mut said = vec![row.action_with(method, &[], Some(b), &axum::http::HeaderMap::new()).as_str().to_string()];
        said.extend(row.raised(method, &[], Some(b), Some(b.to_string().as_bytes()), &axum::http::HeaderMap::new()).map(|a| format!("with {}", a.as_str())));
        said.extend(row.needs_too.map(|f| f(b)).unwrap_or_default().iter().map(|a| format!("and {}", a.as_str())));
        if let Some(Lend::Each(f) | Lend::Own(f)) = row.lends {
            said.extend(f(b).iter().map(|l| format!("{} {} {}", l.action.as_str(), l.kind, l.r#ref).trim().to_string()));
        }
        match row.copies_from {
            Some(CopyFrom::Each(f)) => said.extend(f(b).iter().map(|(env, _)| format!("from {env}"))),
            Some(CopyFrom::Body(field)) => said.extend(b.get(field).and_then(Value::as_str).map(|env| format!("from {env}"))),
            _ => {}
        }
        let mut target = match row.target {
            Tgt::Create { .. } => Target::Create { product: row.product.into(), project: None, environment: None, unprotected: false },
            _ => Target::One(Resource::new(row.product, "id")),
        };
        crate::evaluate::project_from_body(row, &mut target, Some(b)).unwrap();
        crate::evaluate::folder_from_body(row, &mut target, Some(b)).unwrap();
        said.extend(row.env_in_body(Some(b)).map(|env| format!("in {env}")));
        match target {
            Target::Create { project: Some(p), .. } => said.push(format!("in {p}")),
            Target::One(Resource { path: Some(p), .. }) if p != "/" => said.push(format!("folder {p}")),
            _ => {}
        }
        if row.publishes.is_some_and(|(_, makes)| makes(b)) {
            said.push("public".into());
        }
        if match row.lands {
            Some(Lands::OutIf(f)) => f(b).is_some(),
            Some(Lands::OutWhen(_, f) | Lands::BucketOr(_, f)) => f(b),
            _ => false,
        } {
            said.push("out".into());
        }
        said.join(", ")
    }

    /// The bodies of `src/body-rows.txt`: method, path, body, and what's decided from it.
    pub(crate) fn documented() -> Vec<(&'static str, &'static str, Value, &'static str)> {
        include_str!("body-rows.txt")
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .map(|l| {
                let parts: Vec<&str> = l.split(" | ").collect();
                assert_eq!(parts.len(), 3, "body-rows.txt: `METHOD path | body | what's decided`: {l}");
                let (method, path) = parts[0].split_once(' ').unwrap();
                (method, path, serde_json::from_str(parts[1]).unwrap_or_else(|e| panic!("body-rows.txt: {l}: {e}")), parts[2])
            })
            .collect()
    }

    /// Every row its body decides is decided right for bodies its product documents
    /// (`src/body-rows.txt`), one of them decided otherwise than an empty one, and one that's
    /// something besides where the row says so.
    #[test]
    fn every_row_a_body_decides_reads_its_products_body() {
        let lines = documented();
        let (mut told, mut besides) = (std::collections::HashSet::new(), std::collections::HashSet::new());
        for (method, path, body, want) in &lines {
            let row = by_path(method, path).unwrap_or_else(|| panic!("no row: {method} {path}")).row;
            assert_eq!(row.check_body(Some(body)), Ok(()), "{method} {path} {body}");
            let said = decided(row, method, body);
            assert_eq!(said, *want, "{method} {path} {body}");
            if said != decided(row, method, &serde_json::json!({})) {
                told.insert((row.method, row.route));
            }
            if said.contains(", with ") {
                besides.insert((row.method, row.route));
            }
        }
        fn by_field(r: &Row) -> bool {
            r.admin_if_field.is_some() || r.project_in_body.is_some() || r.path_body.is_some() || matches!(r.env, EnvFrom::Body(_)) || matches!(r.copies_from, Some(CopyFrom::Body(_) | CopyFrom::Each(_)))
        }
        let by_body = |r: &&Row| by_field(r) || matches!(r.act, Act::Body(_)) || matches!(r.lends, Some(Lend::Each(_) | Lend::Own(_))) || r.publishes.is_some() || matches!(r.lands, Some(Lands::OutIf(_) | Lands::OutWhen(..) | Lands::BucketOr(..)));
        let unsaid = |r: &&Row| !told.contains(&(r.method, r.route)) || r.raises.is_some() && !besides.contains(&(r.method, r.route));
        let missing: Vec<String> = ROWS.iter().filter(by_body).filter(unsaid).map(|r| format!("{} {}", r.method, r.route)).collect();
        assert!(missing.is_empty(), "list a body from the product's documentation in body-rows.txt that decides each, its fields where the product has them:\n{}", missing.join("\n"));
    }

    /// The gate looks up nothing that a refused request names beside its own resource. A person's list isn't refused, it's
    /// narrowed: so none may name others.
    #[test]
    fn no_list_names_other_resources() {
        let naming: Vec<_> = ROWS.iter().filter(|r| matches!(r.target, Tgt::List { .. }) && (r.lends.is_some() || r.copies_from.is_some())).map(|r| r.route).collect();
        assert!(naming.is_empty(), "{naming:?}");
    }

    /// Whatever stands in a list beside what names something, no name is missed.
    #[test]
    fn a_body_names_so_many_and_no_more() {
        let row = |method, path| by_path(method, path).unwrap().row;
        let (service, imports) = (row("POST", "/v1/apps/services"), row("PUT", "/v1/secrets/projects/prj_1/environments/staging/imports"));
        let links = |n: usize| serde_json::json!({ "links": vec![serde_json::json!({ "kind": "redis", "ref": "rds_1" }); n] });
        let subs = |n: usize| {
            let mut all = vec![serde_json::json!(1); 200];
            all.extend(vec![serde_json::json!("acme/lib"); n]);
            serde_json::json!({ "build": { "submodule_repos": all } })
        };
        let folders = |n: usize| {
            let mut all = vec![serde_json::json!({ "project": "prj_2", "environment": "base" }); 200];
            all.extend(vec![serde_json::json!({ "environment": "base" }); n]);
            Value::Array(all)
        };
        for (row, body) in [(service, &links as &dyn Fn(usize) -> Value), (service, &subs), (imports, &folders)] {
            assert_eq!(row.check_body(Some(&body(MAX_NAMED))), Ok(()));
            assert!(row.check_body(Some(&body(MAX_NAMED + 1))).is_err(), "{}", row.route);
            assert_eq!(row.names(&body(3)), 3);
        }
    }

    /// A field's own fields are read through [`inside`] and [`items`] alone, and on a route that
    /// says so, so [`Row::check_body`] holds the shape of each.
    #[test]
    fn a_field_read_inside_has_its_shape_checked() {
        let text = include_str!("catalog.rs").split_once("\n#[cfg(test)]\n").unwrap().0;
        assert_eq!(text.lines().filter(|l| l.contains(": Inside = ")).count(), INSIDE.len(), "each `Inside` is in INSIDE");
        for (i, line) in text.lines().enumerate() {
            // What follows each field of the body it names, `b["field"]` or `b.get("field")`.
            let after = |open: &str, close: &str, inner: &[&str]| line.split(open).skip(1).filter_map(|r| r.split_once(close)).any(|(_, r)| inner.iter().any(|p| r.starts_with(p)));
            let nested = after("b[\"", "\"]", &["[", ".as_object", ".as_array", ".is_object", ".get"])
                || after("b.get(\"", "\")", &[".and_then(Value::as_object", ".and_then(Value::as_array", ".and_then(|"])
                || line.contains("b.pointer(")
                || line.contains("b.as_object(");
            assert!(!nested, "catalog.rs:{}: read it with `inside` or `items`: {line}", i + 1);
        }
        assert!(!include_str!("evaluate.rs").contains("body[\"subject\"]"), "a session's subject is read with `inside`");

        // A row that decides otherwise by what's inside a field is one of its routes.
        let samples = [
            (&SOURCE, serde_json::json!({ "kind": "repo", "repo": "acme/web" })),
            (&BUILD, serde_json::json!({ "submodule_repos": ["acme/lib"] })),
            (&RUN, serde_json::json!({ "start": "x", "scale": { "stream": "s" }, "push": [{ "stream": "s" }] })),
            (&SCALE, serde_json::json!({ "stream": "s", "vhost": "v", "redis": "r" })),
            (&PUSH, serde_json::json!([{ "stream": "s" }])),
            (&LINKS, serde_json::json!([{ "kind": "redis", "ref": "r" }])),
            (&ACCESS_BLOCK, serde_json::json!({ "block_public_policy": false })),
            (&NOTIFICATIONS, serde_json::json!([{ "destination": "https://example.com" }])),
            (&REPLICATION, serde_json::json!([{ "destination": "copy" }])),
            (&STREAM_SETTINGS, serde_json::json!({ "retention_ms": 1 })),
            (&TOPIC_CONFIGS, serde_json::json!({ "retention.ms": "1" })),
            (&SCHEDULED, serde_json::json!({ "topic": "orders" })),
            (&MASKING, serde_json::json!({ "postgres:p1": { "public.users.email": "keep" } })),
            (&STORED_IN, serde_json::json!({ "environment": "staging", "key": "PASSWORD" })),
            (&SHARED_FROM, serde_json::json!({ "environment": "staging", "path": "/db" })),
            (&NEW_REPO, serde_json::json!({ "visibility": "private" })),
            (&STATEMENTS, serde_json::json!([{ "sql": "drop table t" }])),
        ];
        let at = |f: &Inside, v: Value| f.at.iter().rev().fold(v, |v, name| Value::Object([(name.to_string(), v)].into_iter().collect()));
        for (field, sample) in samples {
            let empty = if field.list { serde_json::json!([]) } else { serde_json::json!({}) };
            let (some, none) = (at(field, sample), at(field, empty));
            for row in ROWS.iter().filter(|r| r.reads_body() && r.reads_json() && !r.array_body) {
                let reads = decided(row, "POST", &some) != decided(row, "POST", &none);
                assert!(!reads || field.routes.contains(&row.route), "{} {} reads inside {}: add it to its routes", row.method, row.route, field.at.join("."));
            }
        }
        for row in ROWS {
            let listed = |f: &Inside| f.routes.contains(&row.route);
            assert!(!matches!(row.lands, Some(Lands::Subject)) || listed(&SUBJECT), "{}", row.route);
            assert!(!matches!(row.act, Act::Pinned(_)) || listed(&ARGUMENTS), "{}", row.route);
            let env = if let EnvFrom::Body(f) = row.env { Some(f) } else { None };
            for (parent, _) in [env, row.path_body].into_iter().flatten().filter_map(|f| f.rsplit_once('.')) {
                assert!(INSIDE.iter().any(|f| f.at == [parent] && listed(f)), "{} reads inside {parent}", row.route);
            }
        }
    }
}
