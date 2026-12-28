mod access;
mod accounts;
mod token_test;
mod mcp_install;
mod mcp_adopt;
mod mcp_code;
mod mcp_catalogue;
mod mcp_upstream;
mod agent;
mod agent_machines;
mod automation;
mod code;
mod connect;
mod sandbox;
mod skill;
mod gateway;
mod stream;
mod tasks;

use crate::login::RollAuth as _;
use anyhow::{Context, bail};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand, parser::ValueSource};
use serde_json::{Value, json};

mod nosql;
mod queues;
mod members;
mod orgs;
mod billing;
mod preview;
mod packages;
mod search;
mod search_chat;
mod search_crawler;
mod search_migrate;
mod storage;
mod databases;
mod redis;
mod seal;
mod mask;
mod secret_refs;
mod fallback;
mod managers;
mod import_tree;
mod secrets;
mod apps;
mod image_push;
mod fly;
mod heroku;
mod netlify;
mod platform_api;
mod railway;
mod cloudrun;
mod render;
mod vercel;
mod aws_login;
mod login;
mod sys;

/// roll — serverless infrastructure.
#[derive(Parser)]
#[command(version = agent_proto::VERSION)]
struct Cli {
    /// Control-plane API. When neither this nor `ROLL_API_URL` is set, commands go to your `roll
    /// login`'s (the last one, with several), else to a local rolld. roll has no hosted default yet.
    #[arg(long, env = "ROLL_API_URL", default_value = "http://127.0.0.1:7070", global = true)]
    api: String,
    /// Talk to a plain `http://` API on another machine, credentials in the clear (a network you
    /// trust, local development). Without it, only `https://` or loopback.
    #[arg(long, env = "ROLL_INSECURE_HTTP", global = true)]
    insecure_http: bool,
    /// A Tasks server's address, with or without its `/v1/tasks` (default: the API's own).
    #[arg(long, env = "ROLL_TASKS_URL", global = true)]
    tasks_url: Option<String>,
    /// roll tasks token (admin token or API key). For `roll code`, an owner or admin token
    /// (default: `ROLL_CODE_TOKEN`).
    #[arg(long, env = "ROLL_TASKS_TOKEN", global = true, hide_env_values = true)]
    token: Option<String>,
    /// Print raw JSON.
    #[arg(long, global = true)]
    json: bool,
    /// API key (`username:secret`) for streams that require one.
    #[arg(long, env = "ROLL_API_KEY", global = true, hide_env_values = true)]
    api_key: Option<String>,
    /// The operator token of a daemon that requires one (`ROLL_ADMIN_TOKEN`): every API takes it,
    /// and it's the default for `roll code` and `roll tasks`.
    #[arg(long, env = "ROLL_ADMIN_TOKEN", global = true, hide_env_values = true)]
    admin_token: Option<String>,
    /// A scoped token (`rlt_…`, `roll token create`): every API takes it, within its rules. It
    /// wins over the operator's token when both are set.
    #[arg(long = "roll-token", env = "ROLL_TOKEN", global = true, hide_env_values = true)]
    roll_token: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Deploy this directory to roll apps (makes the service the first time).
    Up(apps::Up),
    /// Deploy a service's source (a repo's branch head, a revision, or an image).
    Deploy(apps::Deploy),
    /// A service's runtime log, or a deployment's build log (`--build`).
    Logs(apps::Logs),
    /// A service's hostnames and custom domains.
    #[command(subcommand)]
    Domains(apps::Domains),
    /// roll apps: services, deploys, variables, links, scaling.
    #[command(subcommand, alias = "app")]
    Apps(Box<apps::AppsCmd>),
    /// Run coding agents on this machine and drive them from roll (`login`, `up`, `status`, `logout`).
    #[command(subcommand)]
    Agent(agent::Agent),
    /// Machines for builds, tests and agents: run one command on a new one with this folder
    /// (`roll sandbox run -- npm test`), or make one that stays.
    #[command(after_help = sandbox::HELP)]
    Sandbox(sandbox::Sandbox),
    /// Source control in a checkout (`clone`, `status`, `commit`, `push`, `pull`, `land`, `log`,
    /// `show`, `diff`) and a repo's changes (`change`).
    #[command(flatten)]
    Verb(code::Verb),
    /// Source control for agents: owners, repos, work items, the merge queue, reviews, webhooks.
    #[command(subcommand)]
    Code(code::Code),
    /// roll CI (`roll code ci`): runs, logs, usage, and runners on your own machines
    /// (`roll ci runner up`).
    #[command(subcommand)]
    Ci(code::ci::CiCmd),
    /// roll's model gateway from a config file, on a machine without `roll agent up` (`serve`,
    /// `client add|list|revoke`).
    Gateway(gateway::Gateway),
    /// Point this computer's coding tools (Claude Code, Codex, opencode) at an owner's model
    /// gateway with the key its Connect made: `roll connect` asks for it; `--undo` puts it all back.
    Connect(connect::Connect),
    /// Serverless Postgres.
    #[command(subcommand, alias = "pg")]
    Db(Db),
    /// Serverless Redis.
    #[command(subcommand, alias = "kv")]
    Redis(redis::Redis),
    /// Serverless SQLite: databases, branches, tokens and a shell.
    #[command(subcommand)]
    Sqlite(databases::Sqlite),
    /// Serverless MySQL: databases, branches and users.
    #[command(subcommand)]
    Mysql(databases::Mysql),
    /// Messages, queues, schedules and workflows.
    #[command(subcommand)]
    Tasks(Box<tasks::Cmd>),
    /// Kafka-compatible streams.
    #[command(subcommand, alias = "kafka")]
    Stream(stream::Stream),
    /// ScyllaDB / Cassandra-compatible databases (with a built-in cqlsh).
    #[command(subcommand, alias = "cql")]
    Nosql(Box<nosql::Nosql>),
    /// RabbitMQ-compatible message queues.
    #[command(alias = "q")]
    Queues(queues::Queues),
    /// Elasticsearch-compatible search.
    #[command(subcommand, alias = "es")]
    Search(search::Search),
    /// S3-compatible object storage.
    #[command(subcommand, alias = "s3")]
    Storage(storage::Storage),
    /// Container images, Helm charts and other OCI artifacts in roll's registry
    /// (`<host>/<owner>/<name>`): list, inspect, delete, visibility, retention, `login`.
    #[command(subcommand, alias = "pkg")]
    Packages(packages::Packages),
    /// Secrets and environment variables of a project's environments (`ROLL_TOKEN`: a scoped
    /// secrets token).
    #[command(alias = "env")]
    Secrets {
        #[command(flatten)]
        at: secrets::AtArgs,
        #[command(subcommand)]
        cmd: secrets::Secrets,
    },
    /// Run a command with an environment's secrets in its environment, without writing files:
    /// `roll run -p shop -e production -- npm start`.
    Run(secrets::Run),
    /// SSH with an environment's short-lived certificate (an SSH CA's `ssh` link): the key and
    /// certificate go to a private temporary directory for the session, then are deleted:
    /// `roll ssh -e production -- deploy@db1.example.com`.
    Ssh(secrets::Ssh),
    /// Preview environments: every service and a branch of every data resource of a project,
    /// per change or pull request.
    #[command(subcommand, alias = "previews")]
    Preview(preview::Preview),
    /// Workspace projects' members, invites and roles (docs/members.md).
    #[command(subcommand, alias = "project")]
    Projects(members::Projects),
    /// Invites to projects waiting for you (accepting one takes signing in, in the dashboard).
    #[command(subcommand, alias = "invite")]
    Invites(members::Invites),
    /// Orgs: their members and roles, invites, base permissions, and moving projects and repos
    /// into one (docs/orgs.md).
    #[command(subcommand, alias = "orgs")]
    Org(orgs::Org),
    /// Billing (docs/billing.md): an org's plan (`--org`; else your own), this month's usage
    /// against its included usage, statements, the spend cap, and the plans.
    Billing(billing::Billing),
    /// roll's own accounts: invite people to sign in (the operator's, or an admin's).
    #[command(subcommand, alias = "account")]
    Accounts(accounts::Accounts),
    /// Access: who can do something (`who-can`), what a change would do (`simulate`), the audit
    /// log (`audit`) and where it streams (`sinks`), roll's rules for every token (`policy`), and
    /// time-boxed elevation (`request`, `elevations`, `end`; docs/members-v1-1.md).
    #[command(subcommand)]
    Access(members::Access),
    /// Scoped tokens: what an agent, a CI job or a script may do (`create`, `list`, `revoke`, …).
    #[command(subcommand, alias = "tokens")]
    Token(access::Token),
    /// roll's MCP server: client config, approvals waiting for you, the gateway's upstreams.
    #[command(subcommand)]
    Mcp(access::Mcp),
    /// Teach the agents on this computer to use roll from the terminal: its commands, and when to
    /// use a sandbox (`roll skill install`).
    #[command(subcommand)]
    Skill(skill::Skill),
    /// Sign this CLI in to roll through your browser: you choose what it may do, and commands
    /// use it when no token is set (`roll logout` ends it).
    Login(login::Login),
    /// Revoke this CLI's login and forget it.
    Logout,
    /// Shell completions for every command and flag: `roll completions zsh > ~/.zfunc/_roll`
    /// (bash, zsh, fish, powershell, elvish), as `fly completion` and `railway completion`.
    #[command(visible_alias = "completion")]
    Completions { shell: clap_complete::Shell },
}

#[derive(Subcommand)]
enum Db {
    /// List databases.
    #[command(alias = "ls")]
    List,
    /// Create a database (a project with a `main` branch).
    Create {
        name: String,
        #[arg(long)]
        pg_version: Option<u32>,
        /// Make it in this workspace project (id or name): your role there decides. Without it, in
        /// the project of the app this directory is linked to, if it is to one.
        #[arg(long = "project", value_name = "PROJECT")]
        place: Option<String>,
    },
    /// Show branches, endpoints and connection strings.
    Show { project: String },
    /// Delete a database and all branches.
    Delete { project: String },
    /// Create a branch (instant copy of data and schema).
    Branch {
        project: String,
        name: String,
        /// Parent branch name or id (default: main).
        #[arg(long)]
        from: Option<String>,
        /// Branch from a point in the parent's history: unix seconds or RFC 3339.
        #[arg(long)]
        at: Option<String>,
        /// …or from a WAL position (e.g. 0/16B3748).
        #[arg(long, conflicts_with = "at")]
        lsn: Option<String>,
    },
    /// Restore a branch in place to a point in time; the current state is kept as a new branch.
    Restore {
        project: String,
        branch: String,
        /// Unix seconds or RFC 3339.
        #[arg(long)]
        at: Option<String>,
        #[arg(long, conflicts_with = "at")]
        lsn: Option<String>,
    },
    /// Show a branch's restore window and base images.
    History {
        project: String,
        #[arg(default_value = "main")]
        branch: String,
    },
    /// Add a read replica to a branch.
    Replica {
        project: String,
        #[arg(default_value = "main")]
        branch: String,
    },
    /// Delete a read replica.
    ReplicaDelete { endpoint: String },
    /// Move a branch's data to object storage now (it's restored on the next connection).
    Evict { project: String, branch: String },
    /// Take a base backup now.
    Backup {
        project: String,
        #[arg(default_value = "main")]
        branch: String,
    },
    /// Set the point-in-time restore window.
    Retention {
        project: String,
        /// e.g. 24h, 7d, 30d
        window: String,
    },
    /// Delete a branch.
    BranchDelete { project: String, branch: String },
    /// Print the connection string for a branch.
    Url {
        project: String,
        #[arg(default_value = "main")]
        branch: String,
    },
    /// Start an endpoint's compute now.
    Start { endpoint: String },
    /// Suspend an endpoint's compute (scale to zero).
    Suspend { endpoint: String },
    /// Set autoscaling limits and the idle suspend timeout.
    Scale {
        endpoint: String,
        #[arg(long)]
        min: Option<f64>,
        #[arg(long)]
        max: Option<f64>,
        /// Seconds idle before suspending; 0 = never.
        #[arg(long)]
        suspend_after: Option<i64>,
    },
    /// Usage and AWS cost estimate.
    Usage {
        project: String,
        #[arg(long, default_value_t = 30)]
        days: i64,
    },
    /// Run SQL on an endpoint.
    Sql {
        endpoint: String,
        sql: String,
        /// Run it read-only: as a role that can only read, so Postgres refuses any write. What a
        /// token that may only read needs (never switched on for you).
        #[arg(long)]
        read_only: bool,
    },
}

/// An answer that wasn't a success: its message, its status for whoever needs to tell a
/// refusal from a failing server (`roll run --fallback`), and the `code` a product gave for why
/// (roll apps' "Error codes"), for whoever acts on it.
#[derive(Debug)]
pub(crate) struct ApiStatus {
    pub status: reqwest::StatusCode,
    pub message: String,
    pub code: Option<String>,
}

impl ApiStatus {
    /// The code of the refusal `e` is, when it's one and it said one.
    pub(crate) fn code_of(e: &anyhow::Error) -> Option<&str> {
        e.chain().find_map(|c| c.downcast_ref::<ApiStatus>())?.code.as_deref()
    }

    /// The status of the refusal `e` is.
    pub(crate) fn status_of(e: &anyhow::Error) -> Option<reqwest::StatusCode> {
        Some(e.chain().find_map(|c| c.downcast_ref::<ApiStatus>())?.status)
    }
}

/// A refusal that names an elevation the project's policy would let the person ask for (its
/// `request`, docs/members-v1-1.md): the `roll access request` that asks for it.
fn elevation_hint(refusal: &Value) -> Option<String> {
    let r = &refusal["request"];
    let (project, role) = (r["project"].as_str()?, r["role"].as_str()?);
    let ok = |s: &str| !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if !ok(project) || !ok(role) {
        return None;
    }
    let env = r["environments"][0].as_str().filter(|e| ok(e)).map(|e| format!(" --env {e}")).unwrap_or_default();
    Some(format!("\nYou may ask for it for a while: roll access request -p {project} --role {role}{env} --for 1h --reason \"…\""))
}

/// A person's own call a token can't make (`needs_session`: reviewing a change request): the
/// dashboard page where they make it, signed in.
fn session_hint(refusal: &Value) -> Option<String> {
    let url = refusal["url"].as_str().filter(|_| refusal["code"] == "needs_session")?;
    let ok = (url.starts_with("https://") || url.starts_with("http://")) && url.len() <= 500 && !url.chars().any(char::is_control);
    ok.then(|| format!("\nDo it signed in, in the dashboard: {url}"))
}

/// A refusal that asks a signed-in session for a recent proof (`step_up_required`: a protected
/// environment's step-up, docs/secrets.md; `reauth_required`: sudo mode, docs/accounts.md). roll
/// has no reauth in the CLI, and the CLI's own login never gets one (a token was made from a fresh
/// session): it's a session's, which the dashboard asks for in place.
fn step_up_hint(refusal: &Value) -> Option<String> {
    matches!(refusal["code"].as_str(), Some("step_up_required" | "reauth_required"))
        .then(|| "\nThis asks a signed-in session to have confirmed it's you in the last two hours: do it in the dashboard, which asks you to confirm (a passkey, your authenticator app or an email code) and then does it".to_string())
}

/// A registration that waits on a lasting approval in roll secrets (`lasting_approval_required`,
/// from any product): the command that asks for exactly it.
fn lasting_refusal_hint(refusal: &Value) -> Option<String> {
    (refusal["code"] == "lasting_approval_required").then(|| lasting_hint(&refusal["lasting"], refusal["project"].as_str())).flatten()
}

/// How to ask roll secrets for lasting access to `lasting` (a refusal's or `lasting_needed`'s), in
/// `project` when the answer named it. Quoted for a POSIX shell: the answer's words, not roll's.
pub(crate) fn lasting_hint(lasting: &Value, project: Option<&str>) -> Option<String> {
    let quote = |s: &str| format!("'{}'", s.replace('\'', r"'\''"));
    let env = lasting["environment"].as_str()?;
    let project = project.map(|p| format!(" --project {}", quote(p))).unwrap_or_default();
    let json = serde_json::to_string(lasting).ok()?;
    Some(format!("\nIt waits on a lasting approval in roll secrets. Ask for exactly it with\n\n  roll secrets reveal-requests open{project} --env {} --lasting {} --reason '…'\n\nand run this again once another person approves it", quote(env), quote(&json)))
}

impl std::fmt::Display for ApiStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ApiStatus {}

struct Api {
    base: String,
    http: reqwest::Client,
    key: Option<String>,
    /// Sent with every request (`roll storage` sends the account it acts in).
    headers: Vec<(String, String)>,
    /// A workload identity's login, renewed before it ends (then `key` is only its first token).
    login: Option<std::sync::Arc<secrets::Relogin>>,
}

/// An `approval_pending` answer's approval and where a person approves it.
fn approval_pending(text: &str) -> Option<(String, String)> {
    let v: Value = serde_json::from_str(text).ok()?;
    if v["code"] != "approval_pending" {
        return None;
    }
    let id = v["approval"].as_str()?.to_string();
    let url = v["url"].as_str().filter(|u| !u.is_empty()).map(str::to_string).unwrap_or_else(|| format!("roll's approvals page (`roll mcp approvals`), {id}"));
    Some((id, url))
}

/// Every HTTP client roll builds: it follows no redirect (docs/secrets.md, "No client follows a
/// redirect"). A followed 307 or 308 sends the request's body again wherever it points (a value, a
/// workload's OIDC token), to any host and in the clear to an `http://` one; [`refuse_redirect`]
/// turns one into an error instead.
pub(crate) fn http() -> reqwest::ClientBuilder {
    reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
}

/// A 301, 302, 303, 307 or 308 from `base` (rolld, or a proxy or ingress in front of it), as an
/// error with the code `redirect` naming the status and where it pointed: roll follows none.
pub(crate) fn refuse_redirect(base: &str, res: &reqwest::Response) -> anyhow::Result<()> {
    use reqwest::StatusCode as S;
    let status = res.status();
    if ![S::MOVED_PERMANENTLY, S::FOUND, S::SEE_OTHER, S::TEMPORARY_REDIRECT, S::PERMANENT_REDIRECT].contains(&status) {
        return Ok(());
    }
    let to = res.headers().get(reqwest::header::LOCATION).and_then(|l| l.to_str().ok()).filter(|l| l.len() <= 300 && !l.chars().any(char::is_control)).map(|l| format!(" to {l}")).unwrap_or_default();
    let message = format!("{base} answered {status}{to}, and roll doesn't follow redirects (a followed one sends the request, its token or body, wherever it points): set ROLL_API_URL, or `roll login <url>`, to the address it should use");
    Err(ApiStatus { status, message, code: Some("redirect".into()) }.into())
}

/// No answer from `base`: how to point the CLI at another roll.
pub(crate) fn unreachable(base: &str) -> String {
    format!("can't reach {base} (is it running?). To use another roll, set ROLL_API_URL or run `roll login <url>`")
}

/// Once a run: the token used expires within a week (`Roll-Token-Expiration`, as GitHub's), so
/// its holder renews it before scripts start failing.
fn warn_expiry(h: &reqwest::header::HeaderMap) {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let Some(at) = h.get("roll-token-expiration").and_then(|v| v.to_str().ok()).and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok()) else { return };
    let left = at.with_timezone(&chrono::Utc) - chrono::Utc::now();
    if left < chrono::Duration::days(7) {
        WARNED.call_once(|| eprintln!("note: this token expires in {} ({}): roll token edit <id> --expires 30d, or make a new one", human_left(left), at.format("%Y-%m-%d %H:%M UTC")));
    }
}

/// Once a run: the answer goes on without what roll's policy keeps (`Roll-Policy-Left-Out`), so a
/// short list isn't taken for all there is.
fn note_left_out(h: &reqwest::header::HeaderMap) {
    static NOTED: std::sync::Once = std::sync::Once::new();
    if let Some(what) = h.get("roll-policy-left-out").and_then(|v| v.to_str().ok()) {
        NOTED.call_once(|| eprintln!("note: some of it is left out by roll's policy ({what})"));
    }
}

fn human_left(d: chrono::Duration) -> String {
    match d.num_hours() {
        h if h >= 48 => format!("{} days", h / 24),
        h if h >= 1 => format!("{h} hours"),
        _ => format!("{} minutes", d.num_minutes().max(0)),
    }
}

impl Api {
    /// A GET whose body is read as it comes (server-sent events): the response, once its
    /// status is a success.
    async fn open_stream(&self, path: &str) -> anyhow::Result<reqwest::Response> {
        let mut req = self.http.get(format!("{}{path}", self.base));
        if let Some(k) = &self.bearer().await? {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = self.seq(path, req).send().await.with_context(|| unreachable(&self.base))?;
        refuse_redirect(&self.base, &res)?;
        secrets::seen::saw(&self.base, path, res.headers());
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            match value["error"].as_str() {
                Some(e) => bail!("{e}"),
                None => bail!("{status}"),
            }
        }
        Ok(res)
    }

    /// A POST of `body` whose answer is read as it comes (server-sent events): the response, once
    /// its status is a success; else the error the answer names.
    async fn open_post_stream(&self, path: &str, body: &Value) -> anyhow::Result<reqwest::Response> {
        let mut req = self.http.post(format!("{}{path}", self.base)).json(body);
        if let Some(k) = &self.bearer().await? {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = self.seq(path, req).send().await.with_context(|| unreachable(&self.base))?;
        refuse_redirect(&self.base, &res)?;
        secrets::seen::saw(&self.base, path, res.headers());
        if !res.status().is_success() {
            let status = res.status();
            let text = res.text().await.unwrap_or_default();
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            match value["error"].as_str().or_else(|| value.pointer("/error/reason").and_then(Value::as_str)) {
                Some(e) => bail!("{e} ({})", status.as_u16()),
                None => bail!("{status}"),
            }
        }
        Ok(res)
    }

    /// A PUT of raw bytes (a tar) with its content type: the JSON answer, once its status is a
    /// success.
    async fn put_bytes(&self, path: &str, content_type: &str, body: Vec<u8>) -> anyhow::Result<Value> {
        let mut req = self.http.put(format!("{}{path}", self.base)).header("content-type", content_type).body(body);
        if let Some(k) = &self.bearer().await? {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = req.send().await.with_context(|| format!("can't reach {} (is it running?)", self.base))?;
        refuse_redirect(&self.base, &res)?;
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if !status.is_success() {
            bail!("{}", value["error"].as_str().map(str::to_string).unwrap_or_else(|| status.to_string()));
        }
        Ok(value)
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Value> {
        self.refusal(method, path, body).await?.map_err(anyhow::Error::new)
    }

    /// What `call` answers, telling no answer at all (the outer error: rolld unreachable) from an
    /// answer that wasn't a success (its status and message).
    async fn answer(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Result<Value, (reqwest::StatusCode, String)>> {
        Ok(self.refusal(method, path, body).await?.map_err(|r| (r.status, r.message)))
    }

    /// `answer`, with an answer that wasn't a success whole: its `code` too.
    async fn refusal(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Result<Value, ApiStatus>> {
        Ok(self.refusal_paged(method, path, body).await?.map(|(v, _)| v))
    }

    /// A page of a list and where the next one starts (`X-Roll-Next-After`; none: the last page).
    /// The gate drops the rows a token can't read after the page is cut, so a short page, or an
    /// empty one, isn't the end.
    async fn get_page(&self, path: &str) -> anyhow::Result<(Value, Option<String>)> {
        self.refusal_paged(reqwest::Method::GET, path, None).await?.map_err(anyhow::Error::new)
    }

    /// `refusal`, with the answer's `X-Roll-Next-After`.
    async fn refusal_paged(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> anyhow::Result<Result<(Value, Option<String>), ApiStatus>> {
        let (mut status, mut text, used, mut next) = self.send(method.clone(), path, body.as_ref(), None).await?;
        // A workload identity's login the server no longer takes (its clock ran ahead of ours, or
        // it was revoked): log in again, once.
        if status == reqwest::StatusCode::UNAUTHORIZED
            && let Some(l) = &self.login
        {
            l.refused(used.as_deref().unwrap_or_default()).await;
            (status, text, _, next) = self.send(method.clone(), path, body.as_ref(), None).await?;
        }
        // The token's rules ask a person about this request (docs/permissions.md, "Approvals"):
        // say where to approve it, then send it again with its approval, which waits on it once
        // more, until it runs, is denied, or its ten minutes are up.
        let started = std::time::Instant::now();
        let mut asked: Option<(String, String)> = None;
        while status == reqwest::StatusCode::FORBIDDEN
            && let Some((id, url)) = approval_pending(&text)
        {
            if started.elapsed() > std::time::Duration::from_secs(11 * 60) {
                bail!("no one approved {id} in time: approve it at {url}, then run this again");
            }
            match &asked {
                // A remembered approval (docs/permissions.md, "Remembered approvals"): the approvals
                // page's menu beside Approve, "Once" by default, then "For an hour" … "For 30 days",
                // "Always". It covers this action in this environment and folder, for this login's
                // grant only.
                None => eprintln!("roll: this request waits for a person to approve it ({id}). Approve it at\n\n  {url}\n\nor, as the operator, with `roll mcp approve {id}`. So later runs in this environment don't ask again, change \"Once\" in the menu beside Approve to \"For 30 days\" (`--remember 30d`), or \"Always\" (no longer than this login lasts; `--remember always`). It covers only this action, here, for this login, and can be taken back on the token's page. Waiting (up to 10 minutes; Ctrl-C stops)…"),
                Some(_) => eprintln!("roll: still waiting for {id} to be approved ({}m so far): {url}", started.elapsed().as_secs() / 60),
            }
            asked = Some((id.clone(), url));
            (status, text, _, next) = self.send(method.clone(), path, body.as_ref(), Some(&id)).await?;
        }
        if let Some((id, url)) = &asked
            && serde_json::from_str::<Value>(&text).is_ok_and(|v| v["code"] == "approval_expired")
        {
            bail!("no one approved {id} in its 10 minutes ({url}): run this again, and approve the new request on roll (or `roll mcp approvals`)");
        }
        if !status.is_success() {
            // Errors are `{"error": ...}`, but whatever answered may not be the roll API at all.
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            // Batch endpoints report per-record errors.
            let per_record = value["offsets"].as_array().and_then(|o| o.iter().find_map(|r| r["error"].as_str()));
            let mut message = match value["error"].as_str().or(per_record) {
                Some(e) => e.to_string(),
                None if text.trim().is_empty() => status.to_string(),
                None => format!("{status}: {}", text.trim()),
            };
            if let Some(hint) = elevation_hint(&value).or_else(|| session_hint(&value)).or_else(|| step_up_hint(&value)).or_else(|| lasting_refusal_hint(&value)) {
                message.push_str(&hint);
            }
            return Ok(Err(ApiStatus { status, message, code: value["code"].as_str().map(str::to_string) }));
        }
        if text.is_empty() {
            return Ok(Ok((Value::Null, next)));
        }
        Ok(Ok((serde_json::from_str(&text).with_context(|| format!("{} didn't answer with JSON: {}", self.base, text.chars().take(200).collect::<String>()))?, next)))
    }
    /// One request (waiting on `approval`, when it's sent again for one); its status, its body,
    /// the token it carried, and its `X-Roll-Next-After` (a list's next page).
    async fn send(&self, method: reqwest::Method, path: &str, body: Option<&Value>, approval: Option<&str>) -> anyhow::Result<(reqwest::StatusCode, String, Option<String>, Option<String>)> {
        let mut req = self.http.request(method, format!("{}{path}", self.base));
        let used = self.bearer().await?;
        if let Some(k) = &used {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let Some(a) = approval {
            req = req.header("x-roll-approval", a);
        }
        if let Some(b) = body {
            req = req.json(b);
        }
        let req = self.seq(path, req);
        // Only a scoped or signed-in token can be asked about, and the gate holds such a request
        // up to a minute before it answers: say so rather than sit silent (a long poll waits anyway).
        let may_ask = approval.is_none() && !path.contains("wait=") && used.as_deref().is_some_and(|t| t.starts_with("rlt_") || t.starts_with("rlo_"));
        let res = req.send();
        tokio::pin!(res);
        let res = tokio::select! {
            r = &mut res => r,
            _ = tokio::time::sleep(std::time::Duration::from_secs(5)), if may_ask => {
                let sleeper = if path.contains("/sandboxes/") { "a sandbox that sleeps wakes first; " } else { "" };
                eprintln!("roll: still waiting on {} ({sleeper}a request your token's rules ask a person about is held up to a minute, then roll says where to approve it)…", self.base);
                res.await
            }
        };
        let res = res.with_context(|| unreachable(&self.base))?;
        refuse_redirect(&self.base, &res)?;
        let status = res.status();
        warn_expiry(res.headers());
        note_left_out(res.headers());
        secrets::seen::saw(&self.base, path, res.headers());
        let next = res.headers().get("x-roll-next-after").and_then(|v| v.to_str().ok()).map(str::to_string);
        Ok((status, res.text().await?, used, next))
    }
    /// `req` to roll secrets with the newest `seq` this machine saw for its project
    /// (`X-Roll-Min-Seq`): a read region answers it no older than that.
    fn seq(&self, path: &str, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match secrets::seen::min_seq(&self.base, path) {
            Some(s) => req.header("x-roll-min-seq", s),
            None => req,
        }
    }
    /// The token to send: a workload identity's login, logging in again when it's near its end.
    async fn bearer(&self) -> anyhow::Result<Option<String>> {
        match &self.login {
            Some(l) => Ok(Some(l.token(self).await?)),
            None => Ok(self.key.clone()),
        }
    }
    /// The cell's root (for `/_roll/…`), from a tasks URL that may name a tenant
    /// (`…/t/<tenant>/v1/tasks`).
    fn cell(&self) -> Api {
        let mut base = self.base.trim_end_matches("/v1/tasks");
        if let Some((root, tenant)) = base.rsplit_once("/t/")
            && !tenant.contains('/')
        {
            base = root;
        }
        Api { base: base.to_string(), http: self.http.clone(), key: self.key.clone(), headers: self.headers.clone(), login: self.login.clone() }
    }
    /// The same API, with one more header on each request when given (apps' `X-Roll-Override`).
    fn with_header(&self, header: Option<(&str, &str)>) -> Api {
        let mut headers = self.headers.clone();
        headers.extend(header.map(|(n, v)| (n.to_string(), v.to_string())));
        Api { base: self.base.clone(), http: self.http.clone(), key: self.key.clone(), headers, login: self.login.clone() }
    }
    async fn get(&self, p: &str) -> anyhow::Result<Value> {
        self.call(reqwest::Method::GET, p, None).await
    }
    /// A `GET` whose answer isn't JSON (an export), as text.
    async fn get_text(&self, p: &str) -> anyhow::Result<String> {
        let mut req = self.http.get(format!("{}{p}", self.base));
        if let Some(k) = &self.key {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = self.seq(p, req).send().await.with_context(|| unreachable(&self.base))?;
        refuse_redirect(&self.base, &res)?;
        secrets::seen::saw(&self.base, p, res.headers());
        let status = res.status();
        let text = res.text().await?;
        if !status.is_success() {
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            bail!("{}", value["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("{status}")));
        }
        Ok(text)
    }
    /// A `GET` whose answer is a file (a pprof), as its bytes.
    async fn get_bytes(&self, p: &str) -> anyhow::Result<Vec<u8>> {
        let mut req = self.http.get(format!("{}{p}", self.base));
        if let Some(k) = &self.key {
            req = req.roll_auth(k);
        }
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        let res = req.send().await.with_context(|| unreachable(&self.base))?;
        refuse_redirect(&self.base, &res)?;
        let status = res.status();
        let bytes = res.bytes().await?;
        if !status.is_success() {
            let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            bail!("{}", value["error"].as_str().map(str::to_string).unwrap_or_else(|| format!("{status}")));
        }
        Ok(bytes.to_vec())
    }
    async fn post(&self, p: &str, b: Value) -> anyhow::Result<Value> {
        self.call(reqwest::Method::POST, p, Some(b)).await
    }
}

/// The API as roll secrets is called: with `ROLL_TOKEN` (a scoped secrets token) if it's set,
/// else a workload identity's login (`ROLL_IDENTITY`), else the operator token.
async fn secrets_api(api: &Api) -> anyhow::Result<Api> {
    let env = |k: &str| std::env::var(k).ok().filter(|t| !t.trim().is_empty());
    let (token, login) = match (env("ROLL_TOKEN"), env("ROLL_IDENTITY")) {
        (Some(t), _) => (Some(t), None),
        (None, Some(identity)) => {
            let l = secrets::Relogin::new(api, identity.trim()).await?;
            (Some(l.first.clone()), Some(std::sync::Arc::new(l)))
        }
        (None, None) => (api.key.clone(), None),
    };
    Ok(Api { base: api.base.clone(), http: api.http.clone(), key: token, headers: api.headers.clone(), login })
}

/// [`secrets_api`] for a command that starts from a fallback file in an outage (`name`, for its
/// line on stderr): a workload identity's login that gets no answer goes on to the fallback (whose
/// key is ROLL_FALLBACK_KEY then), and logs in at the first request rolld answers, so a watch
/// started from the fallback reloads then, as with a token.
async fn outage_api(api: Api, name: &str) -> anyhow::Result<Api> {
    match secrets_api(&api).await {
        Ok(a) => Ok(a),
        Err(e) if secrets::no_answer(&e) => {
            eprintln!("{name}: logging in: {e}");
            let identity = std::env::var("ROLL_TOKEN").ok().filter(|t| !t.trim().is_empty()).is_none().then(|| std::env::var("ROLL_IDENTITY").ok()).flatten().filter(|i| !i.trim().is_empty());
            let login = identity.map(|i| std::sync::Arc::new(secrets::Relogin::pending(i.trim())));
            Ok(Api { key: None, login, ..api })
        }
        Err(e) => Err(e),
    }
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".into(),
        v => v.to_string(),
    }
}

fn bytes(n: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut n = n;
    let mut i = 0;
    while n >= 1024.0 && i < units.len() - 1 {
        n /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n:.0} B") } else { format!("{n:.1} {}", units[i]) }
}

fn print_project(p: &Value) {
    println!("{}  {}  postgres {}", s(&p["id"]), s(&p["name"]), s(&p["pg_version"]));
    for b in p["branches"].as_array().into_iter().flatten() {
        let ep = &b["endpoint"];
        println!(
            "  {:<20} {:<18} {:<18} {:<10} {}-{} CU (now {})  {} conns  {}",
            s(&b["name"]),
            s(&b["id"]),
            s(&ep["id"]),
            s(&ep["state"]),
            s(&ep["min_cu"]),
            s(&ep["max_cu"]),
            s(&ep["cu"]),
            s(&ep["connections"]),
            b["storage_bytes"].as_f64().map(bytes).unwrap_or_else(|| "-".into()),
        );
    }
}

/// `--at` values: unix seconds stay numbers, anything else is sent as RFC 3339.
fn point(at: String) -> Value {
    at.parse::<i64>().map(Value::from).unwrap_or(Value::String(at))
}

fn parse_window(w: &str) -> anyhow::Result<i64> {
    let (n, unit) = w.split_at(w.find(|c: char| !c.is_ascii_digit()).unwrap_or(w.len()));
    let n: i64 = n.parse().with_context(|| format!("bad window {w:?}"))?;
    Ok(n * match unit {
        "h" => 3600,
        "d" | "" => 86_400,
        _ => bail!("use h or d, e.g. 24h or 7d"),
    })
}

fn dur(secs: i64) -> String {
    if secs % 86_400 == 0 { format!("{}d", secs / 86_400) } else { format!("{}h", secs / 3600) }
}

fn ago(ts: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let d = (now - ts).max(0);
    match d {
        0..60 => format!("{d}s ago"),
        60..3600 => format!("{}m ago", d / 60),
        3600..86400 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

/// A connection address or token out of an answer, or why it isn't there: roll hides the password
/// from whoever can't reveal it (their role in the database's project, or their token) and leaves
/// the rest of the address (`redis://default:redacted@…`), which would connect nowhere.
pub(crate) fn revealed(v: &Value) -> anyhow::Result<String> {
    let text = s(v);
    let hidden = text == "[redacted]" || url::Url::parse(&text).is_ok_and(|u| matches!(u.password(), Some("redacted" | "[redacted]")));
    anyhow::ensure!(!hidden, "its password is hidden from you: your role in its project, or the token you use, can't reveal it. Ask one of the project's admins");
    Ok(text)
}

/// [`revealed`] for a command that did more than print it: the address, or a line saying why not.
pub(crate) fn revealed_or_why(v: &Value) -> String {
    revealed(v).unwrap_or_else(|e| format!("({e})"))
}

/// Resolve a project by id or name.
/// The URL code connects to `uri`'s endpoint with (a branch's or one of its replicas'
/// `connection_uri`): `uri` itself where the project's superuser signs in from outside, else the
/// branch's own role there, made first if it has none (roll's hosted fleet: its `connection_uri`
/// names no role, and the proxy refuses the superuser's).
async fn connect_uri(api: &Api, p: &Value, branch: &Value, uri: &str) -> anyhow::Result<String> {
    if p["tenant_superuser"] != false {
        return revealed(&json!(uri));
    }
    let app = match &branch["app_connection_uri"] {
        Value::String(_) => revealed(&branch["app_connection_uri"])?,
        _ => s(&api.post(&format!("/v1/projects/{}/branches/{}/app-role", s(&p["id"]), s(&branch["id"])), json!({})).await?["app_connection_uri"]),
    };
    let (app, mut url) = (url::Url::parse(&app).context("the branch's URL")?, url::Url::parse(uri).context("the endpoint's URL")?);
    url.set_username(app.username()).ok().and(url.set_password(app.password()).ok()).context("the endpoint's URL takes no login")?;
    Ok(url.to_string())
}

async fn project(api: &Api, key: &str) -> anyhow::Result<Value> {
    let all = api.get("/v1/projects").await?;
    all.as_array()
        .into_iter()
        .flatten()
        .find(|p| p["id"] == key || p["name"] == key)
        .cloned()
        .with_context(|| format!("no database named {key}"))
}

/// Exit quietly when the reader goes away (`roll code queue … | head`) instead of panicking in
/// `println!`: Rust ignores SIGPIPE by default, which turns a closed pipe into a write error.
fn reset_sigpipe() {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// The subcommand `roll` was asked for (`code`, `db`, …): the first argument that isn't a
/// global flag or a global flag's value.
fn subcommand_name() -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a.starts_with('-') {
            if matches!(a.as_str(), "--api" | "--tasks-url" | "--token" | "--api-key") {
                args.next();
            }
            continue;
        }
        return Some(a);
    }
    None
}

fn main() -> anyhow::Result<()> {
    // roll's agent sandbox image starts `roll agent up` as root to run agents as their own user:
    // it drops to the daemon's user here, before the runtime's threads exist (agent_host::user).
    #[cfg(unix)]
    if subcommand_name().as_deref() == Some("agent") {
        agent_host::user::enter()?;
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    reset_sigpipe();
    // A FIPS build refuses to run unless aws-lc's FIPS module is in FIPS mode (roll-tls).
    roll_tls::require_fips().map_err(anyhow::Error::msg)?;
    // The local agent as a Windows service: its login, from the file only it and the
    // Administrators may open, before the flags read the environment.
    #[cfg(windows)]
    secrets::service::load_login()?;
    let matches = match Cli::command().mut_subcommand("secrets", secrets::grouped_help).try_get_matches() {
        Ok(m) => m,
        // `roll code` and the source-control verbs promise agents 2 = a conflict and 3 = no work,
        // so their usage errors exit 1 like every other failure instead of clap's 2. Help and
        // --version still exit 0.
        Err(e) if e.use_stderr() && subcommand_name().is_some_and(|n| n == "code" || code::is_verb(&n)) => {
            let _ = e.print();
            std::process::exit(1);
        }
        Err(e) => e.exit(),
    };
    let token_flag = matches.value_source("token") == Some(ValueSource::CommandLine);
    let api_named = matches.value_source("api") != Some(ValueSource::DefaultValue);
    let cli = match Cli::from_arg_matches(&matches)? {
        // It asks roll nothing.
        Cli { cmd: Cmd::Skill(cmd), .. } => return skill::run(cmd),
        cli => cli,
    };
    // A scoped token, when set, is what everything uses: the narrower credential wins.
    let admin = cli.roll_token.clone().filter(|t| !t.trim().is_empty()).or(cli.admin_token.clone().filter(|t| !t.trim().is_empty()));
    let base = match &cli.cmd {
        Cmd::Login(login::Login { url: Some(url), .. }) => url.clone(),
        Cmd::Completions { .. } | Cmd::Gateway(_) | Cmd::Connect(_) => cli.api,
        _ if api_named => cli.api,
        _ => login::chosen()?.unwrap_or(cli.api),
    };
    let base = base.trim_end_matches('/').to_string();
    if plain_http_elsewhere(&base) && !cli.insecure_http && !matches!(cli.cmd, Cmd::Completions { .. }) {
        bail!("{base} is plain http:// to another machine: roll's token would cross the network in the clear. Use https://, or --insecure-http (ROLL_INSECURE_HTTP=1) on a network you trust");
    }
    let http = http().build()?;
    // `roll login`'s, last: any credential set for this run wins over it (a workload's identity, a
    // streams key too).
    let identity = std::env::var("ROLL_IDENTITY").is_ok_and(|v| !v.trim().is_empty());
    let signed_in = if admin.is_none() && cli.api_key.is_none() && !identity && !matches!(cli.cmd, Cmd::Login(_) | Cmd::Logout) { login::token(&base).await } else { None };
    // What this run uses, and what's set but loses to it (`roll token whoami` says both): the set
    // ones in the order `key` takes them, then a kept login it didn't use.
    let credential = {
        let set = |v: &Option<String>| v.as_ref().is_some_and(|t| !t.trim().is_empty());
        let mut order: Vec<String> = [(&cli.roll_token, "ROLL_TOKEN"), (&cli.admin_token, "ROLL_ADMIN_TOKEN"), (&cli.api_key, "ROLL_API_KEY")].into_iter().filter(|(v, _)| set(v)).map(|(_, n)| n.to_string()).collect();
        if let Some(path) = login::kept(&base) {
            order.push(format!("roll login ({})", path.display()));
        }
        let mut order = order.into_iter();
        access::Credential { source: order.next(), unused: order.collect() }
    };
    let admin = admin.or(signed_in);
    let api = Api { base, http, key: admin.clone().or(cli.api_key), headers: Vec::new(), login: None };
    let cmd = match cli.cmd {
        Cmd::Completions { shell } => {
            clap_complete::generate(shell, &mut Cli::command(), "roll", &mut std::io::stdout());
            return Ok(());
        }
        Cmd::Db(cmd) => cmd,
        Cmd::Agent(cmd) => return agent::run(&api.base, cli.json, cmd).await,
        Cmd::Gateway(cmd) => return gateway::run(cli.json, cmd).await,
        Cmd::Connect(cmd) => return connect::run(cli.json, cmd).await,
        Cmd::Sandbox(cmd) => {
            // As `roll code`.
            let token = if token_flag { cli.token } else { std::env::var("ROLL_CODE_TOKEN").ok() };
            let code_api = Api { base: api.base.clone(), http: api.http.clone(), key: token.filter(|t| !t.is_empty()).or(admin), headers: api.headers.clone(), login: None };
            return sandbox::run(&code_api, cli.json, cmd).await;
        }
        Cmd::Ci(cmd) => {
            // As `roll code ci`.
            let token = if token_flag { cli.token } else { std::env::var("ROLL_CODE_TOKEN").ok() };
            let code_api = Api { base: api.base.clone(), http: api.http.clone(), key: token.filter(|t| !t.is_empty()).or(admin), headers: api.headers.clone(), login: None };
            return code::run(&code_api, cli.json, code::Code::Ci(cmd)).await;
        }
        cmd @ (Cmd::Code(_) | Cmd::Verb(_)) => {
            // `--token` on the command line wins; otherwise ROLL_CODE_TOKEN (not the tasks token).
            let token = if token_flag { cli.token } else { std::env::var("ROLL_CODE_TOKEN").ok() };
            let code_api = Api { base: api.base.clone(), http: api.http.clone(), key: token.filter(|t| !t.is_empty()).or(admin), headers: api.headers.clone(), login: None };
            return match cmd {
                Cmd::Verb(v) => code::verb(&code_api, cli.json, v).await,
                Cmd::Code(cmd) => code::run(&code_api, cli.json, cmd).await,
                _ => unreachable!("matched above"),
            };
        }
        Cmd::Redis(cmd) => return redis::run(&api, cli.json, cmd).await,
        Cmd::Sqlite(cmd) => return databases::sqlite(&api, cli.json, cmd).await,
        Cmd::Mysql(cmd) => return databases::mysql(&api, cli.json, cmd).await,
        Cmd::Up(u) => return apps::hinted(apps::up(&api, cli.json, u).await),
        Cmd::Deploy(d) => return apps::hinted(apps::deploy(&api, cli.json, d).await),
        Cmd::Logs(l) => return apps::logs(&api, cli.json, l).await,
        Cmd::Domains(d) => return apps::hinted(apps::domains(&api, cli.json, d).await),
        Cmd::Apps(cmd) => return apps::hinted(apps::run(&api, cli.json, *cmd).await),
        Cmd::Stream(cmd) => {
            if let Some(out) = stream::run(&api, cli.json, cmd).await? {
                println!("{}", serde_json::to_string_pretty(&out)?);
            }
            return Ok(());
        }
        Cmd::Tasks(cmd) => {
            // `roll tasks servers create` and a service's variables give it without `/v1/tasks`.
            let at = cli.tasks_url.as_deref().unwrap_or(&api.base).trim_end_matches('/');
            let base = format!("{}/v1/tasks", at.strip_suffix("/v1/tasks").unwrap_or(at));
            let tasks_api = Api { base, http: api.http.clone(), key: cli.token.filter(|t| !t.is_empty()).or(admin), headers: Vec::new(), login: None };
            return tasks::run(&tasks_api, *cmd, cli.json).await;
        }
        Cmd::Queues(q) => return queues::run(&api, cli.json, q).await,
        Cmd::Search(cmd) => return search::run(&api, cli.json, cmd).await,
        Cmd::Storage(cmd) => return storage::run(&api, cli.json, cmd).await,
        Cmd::Packages(cmd) => return packages::run(&api, cli.json, cmd).await,
        // `roll secrets agent --health` (a sidecar's exec probe, every second while it starts)
        // only asks the running agent: it never logs in.
        Cmd::Secrets { at, cmd: secrets::Secrets::Agent(a) } if a.health => return secrets::run(&api, cli.json, at, secrets::Secrets::Agent(a)).await,
        // `roll secrets agent --fallback` starts through an outage as `roll run --fallback` does.
        Cmd::Secrets { at, cmd: secrets::Secrets::Agent(a) } if a.fallback.is_some() => {
            let timed = Api { http: crate::http().connect_timeout(std::time::Duration::from_secs(5)).build()?, ..api };
            return secrets::run(&outage_api(timed, "roll secrets agent").await?, cli.json, at, secrets::Secrets::Agent(a)).await;
        }
        Cmd::Secrets { at, cmd } => return secrets::run(&secrets_api(&api).await?, cli.json, at, cmd).await,
        Cmd::Run(mut r) => {
            r.settle_fallback();
            if r.fallback.is_none() {
                return secrets::run_command(&secrets_api(&api).await?, r).await;
            }
            // Through an outage: don't wait on a hung rolld.
            let timed = Api { http: crate::http().connect_timeout(std::time::Duration::from_secs(5)).timeout(std::time::Duration::from_secs(30)).build()?, ..api };
            return secrets::run_command(&outage_api(timed, "roll run").await?, r).await;
        }
        Cmd::Ssh(a) => return secrets::ssh_command(&secrets_api(&api).await?, a).await,
        Cmd::Preview(cmd) => return preview::run(&api, cli.json, cmd).await,
        Cmd::Projects(cmd) => return members::projects(&api, cli.json, cmd).await,
        Cmd::Invites(cmd) => return members::invites(&api, cli.json, cmd).await,
        Cmd::Org(cmd) => return orgs::org(&api, cli.json, cmd).await,
        Cmd::Billing(b) => return billing::billing(&api, cli.json, b).await,
        Cmd::Accounts(cmd) => return accounts::run(&api, cli.json, cmd).await,
        Cmd::Access(cmd) => return members::access(&api, cli.json, cmd).await,
        Cmd::Token(cmd) => return access::token(&api, cli.json, cmd, &credential).await,
        Cmd::Mcp(cmd) => return access::mcp(&api, cli.json, cmd).await,
        Cmd::Skill(cmd) => return skill::run(cmd),
        Cmd::Login(l) => return login::login(&api.base, cli.json, l).await,
        Cmd::Logout => return login::logout(&api.base, cli.json).await,
        Cmd::Nosql(cmd) => {
            let r = nosql::run(&api, cli.json, *cmd).await;
            if let Err(e) = &r
                && let Some(nosql::Exit(code)) = e.downcast_ref::<nosql::Exit>()
            {
                std::process::exit(*code);
            }
            return r;
        }
    };
    let out = match cmd {
        Db::List => {
            let v = api.get("/v1/projects").await?;
            if !cli.json {
                for p in v.as_array().into_iter().flatten() {
                    print_project(p);
                }
                return Ok(());
            }
            v
        }
        Db::Create { name, pg_version, place } => {
            let place = match place {
                Some(p) => Some(p),
                None => apps::project_here(&api).await,
            };
            let v = apps::create_in(&api, place.as_deref(), "/v1/projects", "postgres", json!({ "name": name, "pg_version": pg_version })).await?;
            if !cli.json {
                print_project(&v);
                let b = &v["branches"][0];
                println!("\n{}", connect_uri(&api, &v, b, s(&b["connection_uri"]).as_str()).await.unwrap_or_else(|e| format!("({e:#})")));
                return Ok(());
            }
            v
        }
        Db::Show { project: key } => {
            let p = project(&api, &key).await?;
            if !cli.json {
                print_project(&p);
                return Ok(());
            }
            p
        }
        Db::Delete { project: key } => {
            let p = project(&api, &key).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/projects/{}", s(&p["id"])), None).await?;
            println!("deleted {}", s(&p["name"]));
            return Ok(());
        }
        Db::Branch { project: key, name, from, at, lsn } => {
            let p = project(&api, &key).await?;
            // Where the superuser doesn't sign in from outside, the branch gets its own role at once.
            let app_role = p["tenant_superuser"] == false;
            let body = json!({ "name": name, "parent": from, "at": at.map(point), "lsn": lsn, "app_role": app_role });
            let v = api.post(&format!("/v1/projects/{}/branches", s(&p["id"])), body).await?;
            if !cli.json {
                println!("branch {} ({}) in {} ms", s(&v["branch"]["name"]), s(&v["branch"]["id"]), s(&v["took_ms"]));
                println!("{}", revealed_or_why(&v[if app_role { "app_connection_uri" } else { "connection_uri" }]));
                return Ok(());
            }
            v
        }
        Db::Restore { project: key, branch, at, lsn } => {
            let p = project(&api, &key).await?;
            let body = json!({ "at": at.map(point), "lsn": lsn });
            let v = api.post(&format!("/v1/projects/{}/branches/{branch}/restore", s(&p["id"])), body).await?;
            if !cli.json {
                println!(
                    "restored {branch} in {} ms; previous state kept as branch {}",
                    s(&v["took_ms"]),
                    s(&v["backup_branch"]["name"])
                );
                return Ok(());
            }
            v
        }
        Db::History { project: key, branch } => {
            let p = project(&api, &key).await?;
            let h = api.get(&format!("/v1/projects/{}/branches/{branch}/history", s(&p["id"]))).await?;
            if !cli.json {
                let t = |v: &Value| v.as_i64().map(ago).unwrap_or_else(|| "-".into());
                println!("restore window: {} → {}  (retention {})", t(&h["start"]), t(&h["end"]), dur(h["retention_s"].as_i64().unwrap_or(0)));
                println!("timeline {}  durable up to {}", s(&h["timeline"]), s(&h["flush_lsn"]));
                for b in h["bases"].as_array().into_iter().flatten() {
                    println!("  {:<9} {:>10}  tl {}  {}  {}", s(&b["kind"]), bytes(b["bytes"].as_f64().unwrap_or(0.0)), s(&b["timeline"]), t(&b["created_at"]), s(&b["id"]));
                }
                return Ok(());
            }
            h
        }
        Db::Replica { project: key, branch } => {
            let p = project(&api, &key).await?;
            let v = api.post(&format!("/v1/projects/{}/branches/{branch}/replicas", s(&p["id"])), json!({})).await?;
            if !cli.json {
                let b = p["branches"].as_array().into_iter().flatten().find(|b| b["name"] == branch.as_str() || b["id"] == branch.as_str()).cloned().unwrap_or_default();
                let uri = connect_uri(&api, &p, &b, s(&v["connection_uri"]).as_str()).await.unwrap_or_else(|e| format!("({e:#})"));
                println!("replica {} (read-only)\n{uri}", s(&v["id"]));
                return Ok(());
            }
            v
        }
        Db::ReplicaDelete { endpoint } => {
            api.call(reqwest::Method::DELETE, &format!("/v1/endpoints/{endpoint}"), None).await?;
            println!("deleted replica {endpoint}");
            return Ok(());
        }
        Db::Evict { project: key, branch } => {
            let p = project(&api, &key).await?;
            api.post(&format!("/v1/projects/{}/branches/{branch}/evict", s(&p["id"])), json!({})).await?
        }
        Db::Backup { project: key, branch } => {
            let p = project(&api, &key).await?;
            api.post(&format!("/v1/projects/{}/branches/{branch}/backup", s(&p["id"])), json!({})).await?
        }
        Db::Retention { project: key, window } => {
            let p = project(&api, &key).await?;
            let secs = parse_window(&window)?;
            let body = json!({ "history_retention_s": secs });
            api.call(reqwest::Method::PATCH, &format!("/v1/projects/{}", s(&p["id"])), Some(body)).await?;
            println!("restore window for {} is now {}", s(&p["name"]), dur(secs));
            return Ok(());
        }
        Db::BranchDelete { project: key, branch } => {
            let p = project(&api, &key).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/projects/{}/branches/{branch}", s(&p["id"])), None).await?;
            println!("deleted branch {branch}");
            return Ok(());
        }
        Db::Url { project: key, branch } => {
            let p = project(&api, &key).await?;
            let b = p["branches"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|b| b["name"] == branch.as_str() || b["id"] == branch.as_str())
                .with_context(|| format!("no branch {branch}"))?;
            println!("{}", connect_uri(&api, &p, b, s(&b["connection_uri"]).as_str()).await?);
            return Ok(());
        }
        Db::Start { endpoint } => api.post(&format!("/v1/endpoints/{endpoint}/start"), json!({})).await?,
        Db::Suspend { endpoint } => api.post(&format!("/v1/endpoints/{endpoint}/suspend"), json!({})).await?,
        Db::Scale { endpoint, min, max, suspend_after } => {
            let body = json!({ "min_cu": min, "max_cu": max, "suspend_timeout_s": suspend_after });
            api.call(reqwest::Method::PATCH, &format!("/v1/endpoints/{endpoint}"), Some(body)).await?
        }
        Db::Usage { project: key, days } => {
            let p = project(&api, &key).await?;
            let u = api.get(&format!("/v1/projects/{}/usage?days={days}", s(&p["id"]))).await?;
            if !cli.json {
                let f = |v: &Value| v.as_f64().unwrap_or(0.0);
                println!("{} — last {days} days", s(&p["name"]));
                println!("  compute   {:>10.3} CU-h   ${:.4}", f(&u["compute"]["cu_hours"]), f(&u["compute"]["usd"]));
                println!(
                    "  storage   {:>10}        ${:.4}",
                    bytes(f(&u["storage"]["current_bytes"])),
                    f(&u["storage"]["usd"])
                );
                println!("  total                    ${:.4}", f(&u["total_usd"]));
                println!("  projected / month        ${:.2}", f(&u["projected_month_usd"]));
                println!("  same size, always on     ${:.2} / month", f(&u["always_on_month_usd"]));
                return Ok(());
            }
            u
        }
        Db::Sql { endpoint, sql, read_only } => {
            let mut body = json!({ "sql": sql });
            if read_only {
                body["read_only"] = json!(true);
            }
            let v = api.post(&format!("/v1/endpoints/{endpoint}/query"), body).await?;
            if !cli.json {
                // What roll did to the database before the SQL ran (an event trigger it disabled).
                for n in v["notices"].as_array().into_iter().flatten() {
                    eprintln!("roll: {}", s(n));
                }
                for r in v["results"].as_array().into_iter().flatten() {
                    let cols: Vec<String> = r["columns"].as_array().into_iter().flatten().map(s).collect();
                    if !cols.is_empty() {
                        println!("{}", cols.join(" | "));
                        for row in r["rows"].as_array().into_iter().flatten() {
                            let cells: Vec<String> = row.as_array().into_iter().flatten().map(s).collect();
                            println!("{}", cells.join(" | "));
                        }
                    }
                    println!("({} rows)", s(&r["affected"]));
                }
                println!("{} ms", s(&v["took_ms"]));
                return Ok(());
            }
            v
        }
    };
    println!("{}", serde_json::to_string_pretty(&out)?);
    Ok(())
}

/// Whether `base` is plain `http://` to anything but this machine (loopback): a token sent there
/// crosses the network in the clear.
fn plain_http_elsewhere(base: &str) -> bool {
    let Some(rest) = base.get(..7).filter(|s| s.eq_ignore_ascii_case("http://")).map(|_| &base[7..]) else { return false };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    !(host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_http_is_refused_unless_it_stays_on_this_machine() {
        assert!(plain_http_elsewhere("http://api.roll.example:7070"));
        assert!(plain_http_elsewhere("HTTP://10.0.0.5"));
        assert!(!plain_http_elsewhere("http://127.0.0.1:7070") && !plain_http_elsewhere("http://localhost/x") && !plain_http_elsewhere("http://[::1]:7070"));
        assert!(!plain_http_elsewhere("https://api.roll.example"));
    }

    /// Every runnable command under `c`, as `<path> <sub> …`. A group that needs a subcommand
    /// (`roll code change`) runs nothing itself, so it isn't one.
    fn walk(c: &clap::Command, path: String, out: &mut Vec<String>) {
        for s in c.get_subcommands().filter(|s| s.get_name() != "help") {
            let p = format!("{path} {}", s.get_name());
            if !s.is_subcommand_required_set() || !s.has_subcommands() {
                out.push(p.clone());
            }
            walk(s, p, out);
        }
    }

    /// The whole command tree, built as `roll` builds it on its main thread's stack (a test
    /// thread's 2 MiB is too little for it in a debug build).
    fn with_cli(read: impl FnOnce(&clap::Command) -> Vec<String> + Send + 'static) -> Vec<String> {
        std::thread::Builder::new().stack_size(16 << 20).spawn(move || read(&Cli::command())).expect("a thread").join().expect("the walk")
    }

    /// Every runnable command under `roll <product>`, as `roll <product> <sub> …`.
    fn commands_of(product: &'static str) -> Vec<String> {
        with_cli(move |cli| {
            let mut commands = Vec::new();
            walk(cli.find_subcommand(product).expect(product), format!("roll {product}"), &mut commands);
            commands
        })
    }

    /// Every source-control verb at the top level (`roll push`, `roll change land`, …).
    fn verbs() -> Vec<String> {
        with_cli(|cli| {
            let mut commands = Vec::new();
            for verb in cli.get_subcommands().filter(|s| code::is_verb(s.get_name())) {
                let name = format!("roll {}", verb.get_name());
                if !verb.is_subcommand_required_set() || !verb.has_subcommands() {
                    commands.push(name.clone());
                }
                walk(verb, name, &mut commands);
            }
            commands
        })
    }

    /// Every `roll code` command (and subcommand), and every source-control verb at the top level,
    /// has a row with tests in docs/code/test-coverage.md, like the routes and MCP tools do
    /// (code-control's `tests/coverage_map.rs`).
    #[test]
    fn every_code_command_is_in_the_coverage_map() {
        let mut commands = commands_of("code");
        commands.extend(verbs());
        assert!(commands.iter().any(|c| c == "roll push") && commands.iter().any(|c| c == "roll change land"), "{commands:?}");
        assert!(commands.len() > 60, "{commands:?}");
        let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/code/test-coverage.md")).unwrap();
        let missing: Vec<&String> = commands
            .iter()
            .filter(|c| !doc.lines().any(|l| l.starts_with(&format!("| `{c}`")) && l.contains("::")))
            .collect();
        assert!(missing.is_empty(), "no row with tests in docs/code/test-coverage.md for: {missing:?}");
    }

    /// Every `roll search` command has one row in docs/search/test-coverage.md, naming tests in
    /// `tests/search.rs` that exist or saying it's a **gap**, and no row names a command `roll`
    /// doesn't have.
    #[test]
    fn every_search_command_is_in_the_coverage_map() {
        let commands = commands_of("search");
        assert!(commands.len() > 60, "{commands:?}");
        let doc = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/search/test-coverage.md")).unwrap();
        let tests = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/search.rs")).unwrap();
        // `| `roll search x y` | `test`, `test` |` → ("roll search x y", ["test", "test"])
        let rows: Vec<(&str, Vec<&str>)> = doc
            .lines()
            .filter_map(|l| l.strip_prefix("| `roll search "))
            .filter_map(|l| {
                let (cmd, rest) = l.split_once('`')?;
                let cell = rest.trim_start().strip_prefix('|')?.split('|').next()?;
                Some((cmd, cell.split(',').map(|t| t.trim().trim_matches('`')).collect()))
            })
            .collect();
        let missing: Vec<&String> =
            commands.iter().filter(|c| rows.iter().filter(|(r, _)| format!("roll search {r}") == **c).count() != 1).collect();
        assert!(missing.is_empty(), "not exactly one row in docs/search/test-coverage.md for: {missing:?}");
        let stale: Vec<&str> = rows.iter().map(|(r, _)| *r).filter(|r| !commands.iter().any(|c| *c == format!("roll search {r}"))).collect();
        assert!(stale.is_empty(), "rows in docs/search/test-coverage.md for no `roll search` command: {stale:?}");
        let unknown: Vec<(&str, &str)> = rows
            .iter()
            .flat_map(|(r, ts)| ts.iter().map(move |t| (*r, *t)))
            .filter(|(_, t)| *t != "**gap**" && (t.is_empty() || !tests.contains(&format!("fn {t}()"))))
            .collect();
        assert!(unknown.is_empty(), "rows in docs/search/test-coverage.md naming no test in tests/search.rs: {unknown:?}");
    }

    /// A refusal that names an elevation (docs/members-v1-1.md, "A refusal offers it") says the
    /// `roll access request` that asks for it; one that doesn't, or names something odd, says nothing.
    #[test]
    fn a_refusal_names_the_elevation_to_ask_for() {
        let r = serde_json::json!({ "error": "your role can't reveal", "request": { "project": "prj_abc", "role": "developer", "environments": ["production"] } });
        assert_eq!(super::elevation_hint(&r).as_deref(), Some("\nYou may ask for it for a while: roll access request -p prj_abc --role developer --env production --for 1h --reason \"…\""));
        assert_eq!(super::elevation_hint(&serde_json::json!({ "error": "no" })), None);
        assert_eq!(super::elevation_hint(&serde_json::json!({ "request": { "project": "prj_a; rm -rf", "role": "admin" } })), None);
    }

    /// `roll secrets --help` lists every subcommand once, under a heading of its own.
    #[test]
    fn every_secrets_command_has_a_help_heading() {
        let help = std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(|| {
                let mut cli = Cli::command().mut_subcommand("secrets", secrets::grouped_help);
                let secrets = cli.find_subcommand_mut("secrets").expect("roll secrets");
                let names: Vec<String> = secrets.get_subcommands().map(|s| s.get_name().to_string()).collect();
                (names, secrets.render_help().to_string())
            })
            .expect("a thread")
            .join()
            .expect("the help");
        let (names, help) = help;
        assert!(names.len() > 60, "{names:?}");
        assert!(!help.contains("Other:"), "a subcommand with no heading in secrets::HELP_GROUPS:\n{help}");
        for name in names.iter().filter(|n| *n != "help") {
            let lines = help.lines().filter(|l| l.split_whitespace().next() == Some(name.as_str())).count();
            assert_eq!(lines, 1, "{name} is listed {lines} times:\n{help}");
        }
        let stale: Vec<&&str> = secrets::HELP_GROUPS.iter().flat_map(|(_, n)| n.iter()).filter(|n| !names.iter().any(|m| m == **n)).collect();
        assert!(stale.is_empty(), "secrets::HELP_GROUPS names no such subcommand: {stale:?}");
    }

    /// Every client roll builds is [`http`]'s, which follows no redirect (the 74th review: two of
    /// them followed up to ten, re-sending values and OIDC tokens wherever a 307 pointed).
    #[test]
    fn every_http_client_comes_from_the_one_that_follows_no_redirect() {
        fn walk(dir: &std::path::Path, found: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, found);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    // Spelled in pieces, so this test's own lines aren't one.
                    let made = ["Client::new(", "Client::builder(", "Client::default(", "ClientBuilder::new("].map(|c| format!("reqwest::{c}"));
                    let ours = format!("{}::builder().redirect(reqwest::redirect::Policy::none())", "reqwest::Client");
                    for (i, line) in text.lines().enumerate() {
                        if made.iter().any(|c| line.contains(c.as_str())) && line.trim() != ours {
                            found.push(format!("{}:{}", p.display(), i + 1));
                        }
                    }
                }
            }
        }
        let mut found = vec![];
        walk(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut found);
        assert!(found.is_empty(), "build HTTP clients with crate::http() (no redirects): {found:?}");
    }
}
