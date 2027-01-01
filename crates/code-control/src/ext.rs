//! Extension points that run code: previews (branched Postgres and Redis plus a container) and
//! the checks runner. rolld plugs implementations in with [`crate::Code::set_preview_backend`]
//! and [`crate::Code::set_runner`]; without them previews and runner checks are unavailable.
//! [`SecretEnv`] is roll secrets, for checks, sandboxes and the `secret_leak` blocker
//! ([`crate::Code::set_secret_env`]).

use crate::model::{Change, Check, Preview, RepoRow};
use async_trait::async_trait;
use code_store::ChangesetId;
use std::path::Path;

/// What `@roll preview …` asks of a change's preview.
pub use code_review::commands::PreviewAction;

/// Whoever wrote an `@roll preview …` command, as roll code vouches for them beyond the change's
/// own repo (which the caller checked): a command that reaches another repo
/// (`@roll preview with acme/api#481`) asks here before it reads anything of that repo.
#[async_trait]
pub trait Commenter: Send + Sync {
    /// Whether they can push to `repo` (`owner/name`, a name roll kept: a rename is followed)
    /// too. `false` whenever roll code can't tell: no such repo, a repo on another host than
    /// the one their comment came from, a host that can't say.
    async fn can_push(&self, repo: &str) -> bool;
}

/// Creates and tears down a change's preview.
#[async_trait]
pub trait PreviewBackend: Send + Sync {
    /// Start (or update) the preview of `change` from the tree materialized at `dir`.
    async fn create(&self, repo: &RepoRow, change: &Change, dir: &Path) -> anyhow::Result<Preview>;
    async fn delete(&self, repo: &RepoRow, change: &Change) -> anyhow::Result<()>;
    /// `by` accepts how the change's preview's pages look at `head`'s screenshot (its visual
    /// review, `roll/visual`): a person, the caller has checked; refused when a newer screenshot
    /// came in. Backends without one can't.
    async fn accept_visual(&self, _change: &Change, _by: &str, _head: &str) -> anyhow::Result<()> {
        anyhow::bail!("this preview backend has no visual review")
    }
    /// A review was just made on `change` and stored (its event sent): a preview's notes and
    /// their replies are reviews, so the backend can tell people about them. Best effort: nothing
    /// waits on it, and it never fails the review.
    async fn reviewed(&self, _change: &Change, _review: &crate::review::Review) {}

    /// `by` (someone who can write to the change's repo: the caller checked) asks `action` of the
    /// change's preview (`@roll preview …`): what was done, said for the answer. `asker` is them
    /// for what the action reaches beyond that repo. Backends without one can't.
    async fn act(&self, _change: &Change, _action: PreviewAction, _by: &str, _asker: &dyn Commenter) -> anyhow::Result<String> {
        anyhow::bail!("this change's previews can't be acted on from a comment")
    }
}

/// The tree a check plans or runs on (docs/code/architecture.md, "The seam"): a changeset of a
/// repo, where the run happens, and whether all of its code is the repo's own. A runner reads
/// files from the store ([`Tree::read`]) and leases a work tree ([`Tree::checkout`]) only while
/// it copies it: work trees are few and shared, so no lease is held while a check runs.
pub struct Tree<'a> {
    pub code: &'a crate::Code,
    pub repo: &'a str,
    pub cs: ChangesetId,
    pub stage: Stage,
    /// `false` when anything in it was written outside the repo (a fork's change approved to run,
    /// or a queue batch or bisect step holding one). Every caller sets it from the change records;
    /// it never defaults to trusted.
    pub trusted: bool,
}

/// Where a tree's checks run: before anything decided the change may land, or for what decides
/// or guards the default branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Stage {
    /// A change's head.
    Change,
    /// Queue batch tips, their baselines and bisects, post-merge runs on the default branch and
    /// finding the culprit of a red one.
    Landing,
}

impl Tree<'_> {
    /// A file of the tree (`None` when it isn't one): a small one, of settings. A longer one is an error, and isn't read.
    pub async fn read(&self, path: &str) -> anyhow::Result<Option<bytes::Bytes>> {
        const MOST: u64 = 1 << 20;
        match self.code.store.read_file_within(self.repo, &self.cs, path, MOST).await? {
            code_store::Within::File(f) => Ok(Some(f.data)),
            code_store::Within::Longer(size) => anyhow::bail!("{path} is {} MiB, and {} MiB is the most here", size.div_ceil(1 << 20), MOST >> 20),
            code_store::Within::None => Ok(None),
        }
    }

    /// A leased work tree of it: drop it as soon as its files are copied.
    pub async fn checkout(&self) -> anyhow::Result<crate::checkout::Checkout> {
        self.code.checkout(self.repo, &self.cs).await
    }
}

/// How long a run took, by part: what metering bills.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timings {
    /// Waiting for room on the node.
    pub queued: std::time::Duration,
    /// Getting the sandbox ready: the image, the container, the tree copied in.
    pub sync: std::time::Duration,
    /// The check's own command.
    pub run: std::time::Duration,
    /// From the run's start (before `queued`) to the check's first output, when it printed any.
    pub first_output: Option<std::time::Duration>,
    pub cpus: f64,
    pub memory_mb: u32,
    /// What the run's size costs where it ran, as its provider counts it; `None` where nobody
    /// said (a Docker node without `ROLL_CODE_RUNNER_RATES`): then it costs nothing.
    pub billing: Option<Billing>,
}

/// What an hour of a run's size costs its provider (nano-dollars, [`crate::pricing`]) and how the
/// provider counts time: Fargate by the second, a minute at least; an operator's own node by the
/// millisecond. That's roll's side; the owner pays the list price for the time itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Billing {
    pub hourly_cost: i64,
    pub step: std::time::Duration,
    pub minimum: std::time::Duration,
    /// The size roll charges for, in thousandths of a vCPU (`roll_billing::ci::billed_millicpus`).
    pub millicpus: i64,
}

impl Billing {
    /// The time the provider charges for `used` (preparing and running).
    pub fn billed(&self, used: std::time::Duration) -> std::time::Duration {
        let step = self.step.as_millis().max(1);
        let ms = used.as_millis().div_ceil(step) * step;
        std::time::Duration::from_millis(ms as u64).max(self.minimum)
    }
}

/// Whether a run started on the repo's kept state (warm) or from a copy of its tree (cold), and
/// why, as the runner says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Warmth {
    pub warm: bool,
    pub why: String,
}

/// A finished run: the check as it ended, its [`Timings`] when it got room on the node, and
/// whether its job ran at all.
#[derive(Clone, Debug)]
pub struct Ran {
    pub check: Check,
    pub timings: Option<Timings>,
    pub outcome: RunOutcome,
    /// How it got its workspace, when it got one.
    pub warmth: Option<Warmth>,
    /// How its job ended, when it ran: its exit code, or why there is none.
    pub end: Option<JobEnd>,
    /// The owner's own runner it ran on (docs/code/ci-runners.md); `None`: roll's own.
    pub runner: Option<RanOn>,
    /// What it used of its workspace, when it passed and was watched (docs/code/proofs.md).
    pub used: Option<ci_watch::Report>,
}

/// A customer's runner a run went to: its id (what passes are kept under) and its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RanOn {
    pub id: String,
    pub name: String,
}

/// How a job that started ended ([`RunOutcome::Ran`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobEnd {
    Exited(i32),
    TimedOut,
    OutOfMemory,
}

/// Whether a run says anything about its tree.
///
/// The runner reports facts. `about` names the part of the check's own `roll.toml` table the
/// failure concerns, when it concerns one, and then `cause` is [`Cause::Spec`]. The caller, which
/// has the default branch's table, may downgrade a `Spec` to [`Cause::Roll`] when that part of
/// the table is identical to the default branch's (the tree didn't introduce it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunOutcome {
    /// The job's process started: whatever it ended as (its exit code, its timeout, its
    /// out-of-memory kill) is the tree's.
    Ran,
    /// It never started; the check is a failure that says nothing about the tree's code.
    CouldntRun { cause: Cause, about: Option<About> },
}

/// Whose a [`RunOutcome::CouldntRun`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// roll's side: Docker or ECS unreachable or erroring, a registry or roll secrets unreachable
    /// or starting, a store or I/O error, preparing past its own limit. Retrying may help.
    Roll,
    /// What the check's own table asks for can't run ([`About`] says which part). Retrying won't
    /// help.
    Spec,
    /// The owner's plan: its free minutes are used up, or its spend cap is reached
    /// ([`crate::ci::bill::Refused`]). Nothing ran, and nobody's code is to blame.
    Plan,
}

/// The part of a check's `roll.toml` table a [`Cause::Spec`] failure is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum About {
    /// `image`: the registry says it doesn't exist or denies it, or it has no `sh` to run.
    Image,
    /// `secrets`: an environment roll secrets says doesn't exist, is protected, or the repo may
    /// not read.
    Secrets,
    /// `cpus` or `memory`: more than the node (or Fargate) can ever give one run.
    Size,
    /// The `roll.toml` itself doesn't load.
    Table,
}

impl From<Check> for Ran {
    fn from(check: Check) -> Ran {
        Ran { check, timings: None, outcome: RunOutcome::Ran, warmth: None, end: None, runner: None, used: None }
    }
}

impl Ran {
    /// A failure because the check couldn't run.
    pub fn couldnt_run(check: Check, cause: Cause, about: Option<About>) -> Ran {
        Ran { check, timings: None, outcome: RunOutcome::CouldntRun { cause, about }, warmth: None, end: None, runner: None, used: None }
    }
}

/// Runs the checks a repo's `roll.toml` declares against a tree.
#[async_trait]
pub trait Runner: Send + Sync {
    /// The checks to run for this tree, as queued [`Check`]s.
    async fn plan(&self, repo: &RepoRow, tree: &Tree<'_>) -> anyhow::Result<Vec<Check>>;
    /// Run one check to completion, its whole output written to `log` as it comes (with the
    /// check's secret values given to [`crate::ci::RunLog::mask`] before the job starts). An `Err`
    /// is a failure of roll's, as a [`RunOutcome::CouldntRun`] with [`Cause::Roll`] would be.
    /// Dropping the future stops the run and frees its room (a cancel, the queue's timeout).
    async fn run(&self, repo: &RepoRow, change: Option<&Change>, tree: &Tree<'_>, check: &Check, log: &crate::ci::RunLog) -> anyhow::Result<Ran>;
    /// Why the runner can't use this `roll.toml` text (its `[checks.*]` tables), if it can't.
    /// The landing settings only read `[queue]` and `[main]`, so without this a broken check
    /// table would look healthy in the queue's settings until a run failed.
    fn validate(&self, _text: &str) -> Option<String> {
        None
    }
    /// Remove what a previous process of this node left running; called before checks resume.
    async fn remove_leftovers(&self) {}
    /// The repo was deleted, this node no longer owns it, or someone who manages it reset its CI
    /// state (`POST …/ci/reset`): remove what is kept for it here.
    async fn drop_repo(&self, _repo: &str) {}
}

/// Which repos the grant rolld's gate put on a request may read, as the gate's filter of a list's
/// items decides it (roll-access: the grant's rules and the policy's guardrails, the repo's
/// workspace projects resolved): a request that reads many repos at once (`GET /v1/code/search`)
/// keeps only those before it cuts to a page, so the gate's filter afterwards never empties a page
/// that had answers. roll code isn't a member product, so a person's token is never held within
/// their session here: its rules decide, and roll code asks the person (the caller) itself.
/// A request's per-repo read check ([`GrantReach::reader`]), asked by a repo's full name.
pub type RepoCheck = Box<dyn Fn(&str) -> bool + Send + Sync>;

pub trait GrantReach: Send + Sync {
    /// The request's decision, made once (the policy read once), asked per repo by its full name.
    /// `None`: the request has no grant (the operator, a person's session), so every repo the
    /// caller reaches counts.
    fn reader(&self, ext: &axum::http::Extensions) -> Option<RepoCheck>;
}

/// A flow guard mark: when it was set (unix ms) and by what; `None`: not live.
pub type Marked = Option<(i64, String)>;

/// What a turn's grant is made of ([`Platform::mint`]).
pub struct TurnGrant<'a> {
    pub name: &'a str,
    /// Its rules: a scope's JSON.
    pub rules: &'a serde_json::Value,
    /// When it ends (unix ms).
    pub until: i64,
    /// The person's own (`usr_…`); `None`: the operator's.
    pub user: Option<&'a str>,
    pub bot: &'a str,
    /// Someone waits on the turn. Its asks park either way (bots.md §5.14, "Parked steps").
    pub attended: bool,
    /// The workspace namespace of the turn's space (its changes elsewhere ask), empty while it has
    /// no place, `None` for no limit.
    pub space: Option<&'a str>,
    /// The grant that asked the turn (a person's `rlt_`/`rlo_` token or connection), which the
    /// turn's grant is never wider than; `None`: asked in person or by the operator.
    pub within: Option<&'a str>,
}

/// roll's platform for a bot's turn (docs/code/bots.md §5.14): roll-access's grants, the
/// deployment's products and the workspace, as rolld plugs them in ([`crate::Code::set_platform`]).
/// Without it, a bot's turn has roll code's MCP server alone.
#[async_trait]
pub trait Platform: Send + Sync {
    /// The products a bot's grant may name that this deployment serves (`roll_auth::scope`'s
    /// names), sorted.
    fn products(&self) -> Vec<String>;
    /// The roll account (`usr_…`) of a person's roll code owner (`own_…`); `None`: none.
    fn account_of(&self, owner_id: &str) -> Option<String>;
    /// The roll code owner (`own_…`) of a roll account (`usr_…`); `None`: none.
    fn owner_of(&self, account: &str) -> Option<String>;
    /// A turn's grant (roll-access's `Access::mint_turn`): its id and secret.
    async fn mint(&self, grant: TurnGrant<'_>) -> Result<(String, String), String>;
    /// The workspace namespace of a roll code owner: a person's `usr_…`, an org's `org_…`.
    fn namespace_of(&self, owner_id: &str) -> Option<String>;
    /// The roll code owner of a workspace namespace.
    fn owner_of_namespace(&self, namespace: &str) -> Option<String>;
    /// The turn ended: its secret goes, and the grant with it unless a person's approval of it
    /// waits. `Err`: it couldn't be done now (tried again by the sweep).
    fn retire(&self, grant: &str) -> Result<(), String>;
    /// Whether something uses a resource a turn made (a service links it, a project holds
    /// resources): then its receipt has no Undo. `true` when it can't be told.
    fn in_use(&self, product: &str, kind: &str, id: &str, name: Option<&str>) -> bool;
    /// Whether `DELETE path` is `product`'s delete of one resource, as roll's permission catalogue
    /// classifies it (a receipt's Undo).
    fn deletes(&self, product: &str, path: &str) -> bool;
    /// A later turn's grant takes over earlier turns' approvals still waiting or just approved.
    fn rebind(&self, from: &[String], to: &str) -> Result<usize, String>;
    /// Its rules now (a scope's JSON): a turn that read outside text loses `reveal`.
    fn set_rules(&self, grant: &str, rules: &serde_json::Value) -> Result<(), String>;
    /// The flow guard's marks on the grant: `untrusted` and `private`, each by what.
    fn mark(&self, grant: &str, untrusted: Option<&str>, private: Option<&str>);
    /// Its live marks (`untrusted`, `private`). An error: they can't be read just now.
    fn marks(&self, grant: &str) -> Result<(Marked, Marked), String>;
    /// Decide approval `id` as the person `by` (`usr_…`, or `operator`). The approval as roll-access
    /// answers it, or (status, code, message).
    fn decide(&self, id: &str, approve: bool, by: &str) -> Result<serde_json::Value, (u16, String, String)>;
    /// An approval as it is now, as its card shows it: `partial` says whether that's less than the
    /// request does.
    fn approval(&self, id: &str) -> Option<serde_json::Value>;
    /// The approvals roll-access holds pending for a grant (docs/code/bots.md §5.12): a turn's
    /// end gives each its card, whatever roll code was told.
    fn pending(&self, _grant: &str) -> Vec<serde_json::Value> {
        Vec::new()
    }
    /// A routine's standing approvals on a turn's grant (roll-access's `flow::Standing`, JSON):
    /// its person's yes to the service's own deploy, never a rule (docs/code/bots.md §5.12).
    fn set_standing(&self, _grant: &str, _standing: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }
    /// The workspace project a turn's new resources go in when the bot names none (the
    /// `X-Roll-Project` of its platform MCP server): its repo's project (`repo`: id and full name),
    /// for `person` (`usr_…`). `None`: none.
    fn home_project(&self, repo: Option<(&str, &str)>, person: Option<&str>) -> Option<String>;
    /// A workspace project's name, for a receipt and the prompt.
    fn project_name(&self, id: &str) -> Option<String>;
    /// A workspace project's namespace (`usr_…`, `org_…`).
    fn project_owner(&self, id: &str) -> Option<String>;
    /// The MCP gateway's upstreams person `account`'s own bots may use as them (docs/mcp.md, "A
    /// person's own connections"): `(id, name)`, each while they're connected to it. None by
    /// default.
    fn connections(&self, _account: &str) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Whether person `account` is connected now to the upstream they reach by `name` (their own,
    /// or the deployment's).
    fn connected(&self, _account: &str, _name: &str) -> bool {
        false
    }
    /// Whether roll knows the service `name` by name (the MCP gateway's catalogue: linear,
    /// notion…): a connection card names only one of those, or an MCP server's URL.
    fn known_service(&self, _name: &str) -> bool {
        false
    }
}

/// The deployment's MCP policy (docs/permissions.md, "MCP policy"; docs/mcp.md, "Flow guard") as
/// roll-access's policy and permission catalogue decide it, for roll code's own MCP server
/// (`crate::mcp_flow`, `crate::mcp_policy`): rolld plugs it in ([`crate::Code::set_flow_policy`]),
/// read from the policy as `/v1/mcp` reads it (at most 10 s old), so `/v1/code/mcp` holds agents
/// as `/v1/mcp` does and refuses what `/v1/mcp` would ask about. Without it, the policy's defaults
/// hold (the flow guard on, `flow_guard_acts` `delete`, nothing else) and a request's action is
/// its method's.
pub trait FlowPolicy: Send + Sync {
    /// Whether this server has the policy at all: `false` while it never could read it, and then
    /// the MCP server answers 503 rather than guess what it says.
    fn known(&self) -> bool {
        true
    }
    /// The policy's `flow_guard` isn't `off`.
    fn on(&self) -> bool;
    /// `action` is one of the policy's `flow_guard_acts`.
    fn holds(&self, action: roll_auth::scope::Action) -> bool;
    /// The product and the actions (one, or every one it needs) roll's permission catalogue gives a
    /// request (`None`: it has no row).
    fn about(&self, method: &str, path: &str, body: Option<&serde_json::Value>) -> Option<(&'static str, Vec<roll_auth::scope::Action>)>;
    /// The policy's `mcp_lockdown`: every agent connection withholds outsiders' text.
    fn lockdown(&self) -> bool;
    /// The policy's `mcp_read_only`: every agent connection only reads.
    fn read_only(&self) -> bool;
    /// The policy's `mcp_require_grant`: agents connect only as scoped tokens or OAuth.
    fn require_grant(&self) -> bool;
    /// The policy's `agents_ask` covers an agent's request about this product and action now.
    fn agents_ask(&self, product: &str, action: roll_auth::scope::Action) -> bool;
}

/// Who asks for an environment's values, as rolld's gate put them on the request: roll secrets
/// answers as it would a request of theirs to it.
#[derive(Clone, Copy, Default)]
pub struct Asker<'a> {
    pub operator: bool,
    pub user: Option<&'a roll_auth::SignedIn>,
    pub grant: Option<&'a roll_auth::Grant>,
    /// The request came through roll's MCP server ([`roll_auth::mcp::through_mcp_server`]): roll
    /// secrets never lets it use a person's approved reveal.
    pub mcp: bool,
}

impl<'a> Asker<'a> {
    pub fn on(ext: &'a axum::http::Extensions) -> Asker<'a> {
        Asker { operator: roll_auth::Operator::on(ext), user: ext.get::<roll_auth::SignedIn>(), grant: roll_auth::Grant::on(ext), mcp: roll_auth::mcp::through_mcp_server(ext) }
    }
}

/// A copied environment read again ([`SecretEnv::reveal_as`]): its values, and the keys that
/// didn't resolve for this reader with why (names and reasons only, never a value). The reader
/// decides which of them matter: a sandbox, only the ones it copied.
#[derive(Default)]
pub struct Reread {
    pub values: Vec<(String, String)>,
    pub unresolved: Vec<(String, String)>,
}

/// An environment's values, who revealed them (who made the copy, as roll secrets records a
/// maker: `usr_…`, `token:…`, `operator`), and the project they're from (its id).
pub struct Revealed {
    pub by: String,
    pub project: String,
    pub values: Vec<(String, String)>,
}

/// The asker may not reveal what they asked for (a 403).
#[derive(Debug)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refused {}

/// A stored value found among some candidates ([`SecretEnv::leaks`]): where it is, never what.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundLeak {
    /// The candidate's index.
    pub index: usize,
    pub key: String,
    pub environment: String,
    pub folder: String,
    /// A person may rotate it from the leak's notice: a managed credential roll rotates, in a
    /// project that doesn't rotate leaked keys on its own (`leaks.rotate` is `off`).
    pub rotatable: bool,
}

/// A push to a connected repo that roll code checks ([`SecretEnv::scan_push`]): who asks (the
/// GitHub App's installation, `github:<id>`, or a host connection, `<kind>:<connection>`), who
/// pushed (their login on the host) and the ref, for roll secrets' audit log.
#[derive(Clone, Debug)]
pub struct PushScan {
    pub principal: String,
    pub pusher: Option<String>,
    pub r#ref: String,
}

/// roll apps and roll-access as a bot's routine reads them (docs/code/bots.md §5.12, "Unattended to
/// the end"), always as the routine's maker, now. Without one plugged in ([`crate::Code::set_apps_reach`]),
/// roll asks through rolld's gate as that person ([`crate::Code::as_person`]); tests plug in a fake.
#[async_trait]
pub trait AppsReach: Send + Sync {
    /// `GET /v1/apps/services/{service}/environments/{env}` as `person` (`own_…`): the
    /// `Environment`, or why they can't read it.
    async fn environment(&self, person: &str, service: &str, env: &str) -> std::result::Result<serde_json::Value, String>;
    /// `GET /v1/apps/services/{service}` as `person`: the `Service`, or why they can't read it.
    async fn service(&self, person: &str, service: &str) -> std::result::Result<serde_json::Value, String>;
    /// The name `GET /v1/workspace/projects/{project}` answers `person`, when they can read it.
    async fn project_name(&self, person: &str, project: &str) -> Option<String>;
    /// How roll-access decides `rules` for a request of `person`'s (`POST /v1/access/check` with
    /// those rules, held within their session): `allow`, `ask` or `deny`.
    async fn check(&self, person: &str, rules: &serde_json::Value, method: &str, path: &str) -> std::result::Result<String, String>;
}

/// roll previews' way in for a check that runs on its change's preview (`preview = true` in
/// `roll.toml`; docs/previews.md, "Your own tests on the preview"). Where the preview stands and
/// answers is the change's own record ([`crate::model::PreviewEnvironment`], which roll previews
/// reports); this is only its key, which the caller puts in the job's environment and nowhere
/// else (no records, no logs, masked in its output).
pub trait PreviewKeys: Send + Sync {
    /// A key that opens preview `preview` (`pv_…`), and nothing else, to one run of a check: good
    /// for `ttl` at most, or until [`PreviewKeys::end`]. `None`: the preview runs code from
    /// outside the repo, which never gets one (whatever the caller says of its tree), or it's
    /// gone.
    fn mint(&self, preview: &str, ttl: std::time::Duration) -> anyhow::Result<Option<String>>;
    /// The run is over, however it ended: its key opens nothing from now on.
    fn end(&self, key: &str);
}

/// An environment's secrets from roll secrets (docs/secrets.md, "Consumption"). Values come back
/// resolved; the caller puts them in a process's environment and nowhere else (no records, no
/// logs). Every read is in the project's audit log as `consumer`.
#[async_trait]
pub trait SecretEnv: Send + Sync {
    /// `environment` (`env`, or `env:/folder`) of the workspace project that has repo
    /// `owner/name` on its canvas. Refuses a protected environment and unresolved references.
    async fn for_repo(&self, repo: &str, environment: &str, consumer: &str) -> anyhow::Result<Vec<(String, String)>>;
    /// The same for workspace project `project` (an id or a name), which must have one of
    /// `owner`'s repos on its canvas (sandboxes), copied by `who`: they must be able to reveal
    /// `environment` themselves ([`Refused`] when they can't). The audit row is `consumer` for
    /// [`Revealed::by`].
    async fn for_owner(&self, owner: &str, project: &str, environment: &str, consumer: &str, who: Asker<'_>) -> anyhow::Result<Revealed>;
    /// Whether what `by` copied out of `environment` of `project` (a [`Revealed`]'s) may still be
    /// in a sandbox: they still reach the project and may reveal it. Asked before each start;
    /// [`Refused`] when they can't. `None`: a sandbox from before its source was kept, whose
    /// copier must still be able to act at all.
    async fn still_reveals(&self, by: &str, source: Option<(&str, &str)>) -> anyhow::Result<()> {
        let _ = (by, source);
        Err(Refused("roll secrets can't tell whether its copier still may".into()).into())
    }
    /// `asker` lets a CI runner on the owner's machines receive `environment` of the project that
    /// has repo `owner/name` on its canvas (docs/code/ci-runners.md, "Secrets"), registered as
    /// roll secrets registers anything that acts later: they may reveal it now, and the answer is
    /// who to keep as its enabler (the person, never their token).
    /// [`crate::Error::Forbidden`] when they may not.
    async fn enable_for_runner(&self, repo: &str, environment: &str, asker: &SecretsAsker) -> crate::Result<String> {
        let _ = (repo, environment, asker);
        Err(crate::Error::Unprocessable("a runner receives secrets environments only with roll secrets on this server".into()))
    }
    /// Whether `enabler` (what [`SecretEnv::enable_for_runner`] answered) may still reveal
    /// `environment` of repo `owner/name`'s project, as roll secrets answers a registration now:
    /// asked at each start of a runner's attempt. [`Refused`] when they may not (the runner
    /// receives nothing of it); any other error leaves the answer open.
    async fn enabler_reveals(&self, repo: &str, environment: &str, enabler: &str) -> anyhow::Result<()> {
        let _ = (repo, environment, enabler);
        Err(Refused("roll secrets can't tell whether the runner's enabler still may".into()).into())
    }
    /// `environment` of `project` (a [`Revealed`]'s) read again as `by` (its copier) may now, for
    /// `consumer` (`sandbox:<id>`), as code nobody vetted reads it: asked at each create and start
    /// of a sandbox, so a rotated value reaches it. A key that doesn't resolve for that reader (a
    /// reference to a protected or deleted environment) is in [`Reread::unresolved`], not an
    /// error. [`Refused`] when they may no longer reveal it, or the environment is gone for good;
    /// any other error (one deleted but still recoverable) leaves the answer open. The check and
    /// the read are one call.
    async fn reveal_as(&self, by: &str, project: &str, environment: &str, consumer: &str) -> anyhow::Result<Reread> {
        let _ = (by, project, environment, consumer);
        Err(Refused("roll secrets can't read as its copier".into()).into())
    }
    /// Every secret, in any environment of the projects that have repo `owner/name` on their
    /// canvas, whose value is one of `candidates` (matched by fingerprint; values never come
    /// back). Empty for a repo on no project's canvas. roll secrets answers it as a leak (its
    /// event, and the project's `leaks.rotate`).
    async fn leaks(&self, repo: &str, candidates: Vec<String>) -> anyhow::Result<Vec<FoundLeak>>;
    /// Whether pushes to repo `owner/name` on GitHub are checked for values ([`SecretEnv::scan_push`]):
    /// a project roll secrets trusts the repo for has it on its canvas. Names nothing.
    async fn scans_pushes(&self, repo: &str) -> anyhow::Result<bool> {
        let _ = repo;
        Ok(false)
    }
    /// Which of `candidates` (the lines a push to GitHub adds, in repo `owner/name`) are values of
    /// the projects roll secrets trusts the repo for, asked as `push`'s GitHub App installation, a
    /// scanner of each project (the `scan` right only: whole candidates, its floor and its limits,
    /// never a sensitive or personal value). A value found already left: roll secrets answers it
    /// as a leak (`secret.leaked`, rotated under the project's `leaks.rotate`). Over the scan's
    /// limits it's an error: try again later.
    async fn scan_push(&self, repo: &str, push: &PushScan, candidates: Vec<String>) -> anyhow::Result<Vec<FoundLeak>> {
        let _ = (repo, push, candidates);
        Ok(Vec::new())
    }
    /// Of `keys`, the ones a standard environment of the project that has repo `owner/name` on its
    /// canvas doesn't define, with those environments: (key, [environment]). Names only.
    async fn missing(&self, repo: &str, keys: Vec<String>) -> anyhow::Result<Vec<(String, Vec<String>)>> {
        let _ = (repo, keys);
        Ok(Vec::new())
    }
    /// Where a credential found in a change of repo `owner/name` would be stored ("Store in
    /// roll"): the project roll secrets trusts the repo for, as `asker` sees it, and its
    /// environments, suggesting `prefer` (what the repo's `roll.toml` names) when it has it.
    async fn store_target(&self, repo: &str, asker: &SecretsAsker, prefer: Option<&str>) -> crate::Result<StoreTarget> {
        let _ = (repo, asker, prefer);
        Err(crate::Error::Unprocessable("roll secrets isn't on this server".into()))
    }
    /// Store a credential read from a change as a new key, as `asker` (who needs `write` in the
    /// folder): one change, or a change request where the folder needs approval.
    async fn store(&self, repo: &str, asker: &SecretsAsker, credential: StoreCredential) -> crate::Result<StoredCredential> {
        let _ = (repo, asker, credential);
        Err(crate::Error::Unprocessable("roll secrets isn't on this server".into()))
    }
    /// Whether credentials a change of repo `owner/name` adds work, asked of their providers when
    /// a project with the repo on its canvas has roll secrets' validity checks on (docs/secrets.md,
    /// "Is it live?"): (value, the AWS secret access key next to an access key id) in, an answer
    /// per credential (by fingerprint) out; empty when checks are off. Waits for the answers: call
    /// it from background work. The values go nowhere but the providers.
    async fn validity(&self, repo: &str, found: Vec<(String, Option<String>)>) -> anyhow::Result<Vec<crate::model::CredentialValidity>> {
        let _ = (repo, found);
        Ok(Vec::new())
    }
    /// `asker` sets owner `owner`'s (its name) reviewer provider key to `reference`, a `roll://`
    /// reference (`roll_secrets::Reference::parse` said so): roll secrets checks they may reveal it
    /// for `code:review:<owner>` (the project whose canvas holds one of the owner's repositories
    /// and stands for it) and answers who to keep as its maker. [`crate::Error::Forbidden`] when
    /// they may not, [`crate::Error::Invalid`] when it can't resolve.
    async fn bind_owner_key(&self, owner: &str, reference: &str, asker: &SecretsAsker) -> crate::Result<String> {
        let _ = (owner, reference, asker);
        Err(crate::Error::Unprocessable("roll:// keys need roll secrets on this server".into()))
    }
    /// That key's value now, read as `maker` may (re-checked on every read, audited as
    /// `code:review:<owner>`). The error says why it can't be read (its maker can't reveal it any
    /// more, it's gone…), never a value.
    async fn owner_key(&self, owner: &str, reference: &str, maker: &str) -> anyhow::Result<CredentialValue> {
        let _ = (owner, reference, maker);
        anyhow::bail!("roll secrets isn't on this server")
    }
    /// `asker` sets an endpoint's key on owner `owner`'s agent machine `machine` (its name) to
    /// `reference`, a `roll://` reference: roll secrets checks they may reveal it for
    /// `agent:<machine>` (through the same project as [`SecretEnv::bind_owner_key`]) and answers
    /// who to keep as its maker. Errors as there.
    async fn bind_machine_key(&self, owner: &str, machine: &str, reference: &str, asker: &SecretsAsker) -> crate::Result<String> {
        let _ = (owner, machine, reference, asker);
        Err(crate::Error::Unprocessable("roll:// keys need roll secrets on this server".into()))
    }
    /// That key's value now, read as `maker` may (re-checked, audited as `agent:<machine>`), to
    /// seal to the machine's daemon. The error says why, never a value: [`Refused`] when roll
    /// secrets refuses it (the daemon drops the key it held); any other error (roll secrets
    /// starting, a database that didn't answer) leaves the answer open.
    async fn machine_key(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<CredentialValue> {
        let _ = (owner, machine, reference, maker);
        Err(Refused("roll secrets isn't on this server".into()).into())
    }
    /// The digest of what [`SecretEnv::machine_key`] would read, refused exactly as it would be
    /// (no value, not audited): checked often, the value read only when it moves.
    async fn machine_key_digest(&self, owner: &str, machine: &str, reference: &str, maker: &str) -> anyhow::Result<String> {
        let _ = (owner, machine, reference, maker);
        Err(Refused("roll secrets isn't on this server".into()).into())
    }
}

/// Who asks roll secrets, as rolld's gate put them on the request: roll secrets decides with them
/// as it would a request of its own (a roll-access grant first, then a signed-in person, then the
/// operator).
#[derive(Clone, Debug, Default)]
pub struct SecretsAsker {
    pub operator: bool,
    pub user: Option<roll_auth::SignedIn>,
    pub grant: Option<roll_auth::Grant>,
    /// The request came through roll's MCP server ([`roll_auth::mcp::through_mcp_server`]): roll
    /// secrets never lets it use a person's approved reveal.
    pub mcp: bool,
}

impl SecretsAsker {
    pub fn of(ext: &axum::http::Extensions) -> SecretsAsker {
        SecretsAsker { operator: roll_auth::Operator::on(ext), user: ext.get::<roll_auth::SignedIn>().cloned(), grant: roll_auth::Grant::on(ext).cloned(), mcp: roll_auth::mcp::through_mcp_server(ext) }
    }
}

/// Where a found credential would go ([`SecretEnv::store_target`]).
#[derive(Clone, Debug, PartialEq)]
pub struct StoreTarget {
    pub project: String,
    pub project_name: String,
    pub environments: Vec<String>,
    /// The one to suggest; none when the project has neither `roll.toml`'s nor `development`.
    pub environment: Option<String>,
}

/// A credential to store ([`SecretEnv::store`]).
#[derive(Debug)]
pub struct StoreCredential {
    pub key: String,
    /// None: [`StoreTarget::environment`].
    pub environment: Option<String>,
    pub prefer: Option<String>,
    pub path: String,
    pub value: CredentialValue,
    pub message: String,
}

/// A credential's value on its way to roll secrets: never printed (`Debug` redacts it).
pub struct CredentialValue(pub String);

impl std::fmt::Debug for CredentialValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CredentialValue(<redacted>)")
    }
}

/// What [`SecretEnv::store`] did.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredCredential {
    pub project: String,
    pub environment: String,
    pub path: String,
    /// The change's number in the environment.
    pub change: Option<i64>,
    /// The change request opened instead (where the folder needs approval).
    pub request: Option<String>,
}

/// A person's profile secrets in roll secrets (docs/code/bots.md §7.9): the project they're kept
/// in, the person's own, and whether a key is there. roll code never reads or writes a value.
#[async_trait]
pub trait ProfileSecrets: Send + Sync {
    /// The roll secrets project of the person's (`own_…`) profile, with its environment
    /// `environment`: `known` (the one kept for them, by id) while it's still theirs alone; a new
    /// one in their own namespace when there's none or it's gone. [`Refused`] when `known` has
    /// another member or owner: it's never written into, and never replaced unasked.
    async fn ensure_project(&self, person: &str, known: Option<&str>, environment: &str) -> anyhow::Result<String>;
    /// Whether `key` is set in `environment` of `project`.
    async fn has_key(&self, project: &str, environment: &str, key: &str) -> anyhow::Result<bool>;
}
