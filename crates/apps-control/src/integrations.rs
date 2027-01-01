//! What roll apps needs from the rest of roll, each behind a trait rolld implements
//! (`crates/rolld/src/apps.rs`): source trees from roll code, project secrets from roll secrets,
//! connection variables from the data products, and DNS answers and certificates for custom
//! domains.

use crate::model::{LinkKind, TlsStatus};
use async_trait::async_trait;
use std::path::Path;

/// A Postgres link's parts as their own variables (Railway's `PGHOST`, `PGPORT`, `PGUSER`,
/// `PGPASSWORD`, `PGDATABASE`, and libpq's `PGOPTIONS` and `PGSSLMODE` from the URL's query: a
/// local endpoint is chosen by `options=endpoint=…`), read from its `DATABASE_URL` as the link
/// gives it, for apps that take no URL. Nothing for another kind, or a URL that doesn't parse; a
/// name the link already sets keeps its value. Returns the names added.
pub fn pg_parts(kind: LinkKind, vars: &mut Vec<(String, String)>) -> Vec<String> {
    if kind != LinkKind::Postgres {
        return Vec::new();
    }
    let Some(u) = vars.iter().find(|(k, _)| k == "DATABASE_URL").and_then(|(_, v)| url::Url::parse(v).ok()) else { return Vec::new() };
    let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned();
    let host = u.host_str().unwrap_or_default().trim_start_matches('[').trim_end_matches(']').to_string();
    let mut parts = vec![
        ("PGHOST", host),
        ("PGPORT", u.port().unwrap_or(5432).to_string()),
        ("PGUSER", dec(u.username())),
        ("PGPASSWORD", u.password().map(dec).unwrap_or_default()),
        ("PGDATABASE", dec(u.path().trim_start_matches('/'))),
    ];
    for (k, v) in u.query_pairs() {
        match k.as_ref() {
            "options" => parts.push(("PGOPTIONS", v.into_owned())),
            "sslmode" => parts.push(("PGSSLMODE", v.into_owned())),
            _ => {}
        }
    }
    let mut added = Vec::new();
    for (k, v) in parts {
        if !v.is_empty() && !vars.iter().any(|(have, _)| have == k) {
            vars.push((k.to_string(), v));
            added.push(k.to_string());
        }
    }
    added
}

#[derive(Clone, Debug, PartialEq)]
pub struct Revision {
    /// The git commit.
    pub sha: String,
    pub message: String,
}

/// One commit of a range ([`Sources::commits`]).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct CommitInfo {
    pub sha: String,
    /// Its message's first line.
    pub summary: String,
    pub author: String,
}

/// A landing on a branch (roll code's durable land log).
#[derive(Clone, Debug, PartialEq)]
pub struct Landing {
    pub seq: i64,
    /// `owner/name`
    pub repo: String,
    pub branch: String,
    pub revision: Revision,
    /// The landed commit's author (the deployment's actor).
    pub author: Option<String>,
}

/// Who pays for a project's services (rolld: the workspace's owner of it, and roll billing).
#[async_trait]
pub trait Payers: Send + Sync {
    /// Asked on every pass, never kept: a project moves, and so does who is roll's own.
    fn payer(&self, project: &str) -> Result<Payer, String>;
    /// Whether anyone is billed here. Without it every account has the allowance
    /// (`AppsConfig::account_usd`), and [`Payers::used`] isn't told anything.
    fn bills(&self) -> bool {
        false
    }
    /// Whether what `account` uses goes on its bill, and then whether its plan covers more:
    /// `Some(false)` stops its services. `None`: it has the allowance.
    fn billed(&self, _account: &str) -> Result<Option<bool>, String> {
        Ok(None)
    }
    /// What each project used on each of the last days so far, said on every pass: what it grew by
    /// since is billed.
    async fn used(&self, _days: Vec<UsedDay>, _prices: crate::metrics::Prices) -> Result<(), String> {
        Ok(())
    }
}

/// What a project used on a day (UTC) so far.
#[derive(Clone, Debug, PartialEq)]
pub struct UsedDay {
    pub project: String,
    pub name: String,
    /// Days since 1970.
    pub day: i64,
    /// Who pays for it now. (roll's own isn't told.)
    pub account: String,
    /// Whether it goes on that account's bill.
    pub billed: bool,
    pub used: crate::store::UsageAdd,
}

/// Whose use a project's is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Payer {
    /// `usr_…` or `org_…`.
    Account(String),
    /// roll's own: nothing limits it.
    Roll,
    /// The project isn't there any more.
    Gone,
}

/// roll packages: roll's own OCI registry (docs/packages/README.md, "roll apps"). An image whose
/// registry is exactly [`Packages::host`] is resolved in process (no HTTP: no SSRF question, no
/// private-host refusal) and pulled with a login minted for its one service.
#[async_trait]
pub trait Packages: Send + Sync {
    /// The registry's host (`roll.sh`, `localhost:7070`).
    fn host(&self) -> &str;
    /// `image` for `service` of workspace project `project`: its digest (a tag resolved now) and
    /// the login a pull uses (none for a public package; a registry token for this service and
    /// package, an hour long, when the project owns the package's owner). `None`: `image`
    /// isn't in roll's registry. `Err`: it is, and this service can't pull it (no such image, or
    /// a private one its project doesn't own), said so a person can act.
    async fn pull(&self, project: &str, service: &str, image: &str) -> anyhow::Result<Option<Pull>>;
    /// A push login for `service` of workspace project `project` (`roll deploy --local-image`):
    /// its own package, `<host>/<owner>/<project>/<service>` under the roll code owner its
    /// project's namespace stands for (the owner [`Packages::pull`] trusts), and a registry token
    /// that pushes there only, five minutes long, naming `actor` (who asked for it) so what it
    /// pushes is theirs in the package. `Ok(Err(why))`: there's no such package to push to (an
    /// operator's project stands for no owner), said so a person can act.
    async fn push_login(&self, _project: &str, _service: &str, _actor: Option<&str>) -> anyhow::Result<std::result::Result<PushLogin, String>> {
        Ok(Err("roll's registry here takes no images from roll apps".into()))
    }
}

/// What [`Packages::push_login`] answers.
#[derive(Clone)]
pub struct PushLogin {
    /// `<host>/<owner>/<project>/<service>`: the image's name.
    pub repository: String,
    /// The registry's base URL (`https://roll.sh`): `/v2/…` goes under it.
    pub url: String,
    /// Seconds the token lasts.
    pub expires_in: u64,
    pub login: crate::runtime::RegistryLogin,
}

/// What [`Packages::pull`] answers.
#[derive(Clone, Debug)]
pub struct Pull {
    /// `<host>/<owner>/<name>@sha256:…`
    pub pinned: String,
    pub login: Option<crate::runtime::RegistryLogin>,
}

/// roll code repos (GitHub repos are mirrored into roll code, so they come this way too).
#[async_trait]
pub trait Sources: Send + Sync {
    /// A hint to read the durable land log from the stored cursor.
    fn listen_landings(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        None
    }

    /// The head of `branch` (the default branch when `None`).
    async fn resolve(&self, repo: &str, branch: Option<&str>) -> anyhow::Result<Revision>;
    /// The branch `resolve(repo, None)` follows.
    async fn default_branch(&self, repo: &str) -> anyhow::Result<String>;
    /// The commit `rev` names (a full or short sha, or a branch).
    async fn revision(&self, repo: &str, rev: &str) -> anyhow::Result<Revision>;
    /// Write the tree at `revision` into `dir` (empty), with the hostile-tree rules.
    async fn materialize(&self, repo: &str, revision: &str, dir: &Path) -> anyhow::Result<()>;
    /// Landings after `after`, oldest first.
    async fn landings(&self, after: i64, limit: usize) -> anyhow::Result<Vec<Landing>>;
    /// The newest landing's sequence number.
    async fn head(&self) -> anyhow::Result<i64>;
    /// The commit the gitlink at `path` pins (a submodule), or `None` when something else is there.
    async fn gitlink(&self, _repo: &str, _revision: &str, _path: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// roll code's own Git address (`https://roll.sh`): a submodule URL on it is one of its repos.
    fn git_base(&self) -> Option<String> {
        None
    }
    /// Whether anyone can read `repo` (a public repo); a missing one isn't.
    async fn public(&self, _repo: &str) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// A file at `revision` (at most 64 KiB; a larger one or a symlink is `None`).
    async fn read_file(&self, _repo: &str, _revision: &str, _path: &str) -> anyhow::Result<Option<Vec<u8>>> {
        Ok(None)
    }
    /// Whether a path that differs between `from` and `to` matches one of `patterns`
    /// (gitignore-style, from the repo's root). A source that can't tell says yes.
    /// Whether any of `paths` matches any of `patterns` (gitignore-style: roll code's matcher, so
    /// a watch path means the same for a repo and a Git URL). Yes when it can't tell.
    fn any_path_matches(&self, _patterns: &[String], _paths: &[String]) -> bool {
        true
    }
    async fn touches(&self, _repo: &str, _from: &str, _to: &str, _patterns: &[String]) -> anyhow::Result<bool> {
        Ok(true)
    }
    /// The commits `to` has that `from` doesn't, newest first, along `to`'s first parents: at
    /// most `limit`, and whether that's all of them (`from` reached). None: a source that can't
    /// tell.
    async fn commits(&self, _repo: &str, _from: &str, _to: &str, _limit: usize) -> anyhow::Result<Option<(Vec<CommitInfo>, bool)>> {
        Ok(None)
    }
    /// Report a deploy on its commit (roll code's commit statuses; mirrored to GitHub):
    /// `state` is `pending`, `success` or `failure`.
    async fn set_status(&self, _repo: &str, _sha: &str, _status: &CommitStatus) -> anyhow::Result<()> {
        Ok(())
    }
    /// What the commit's checks say, roll apps' own statuses (`roll/apps…`) left out: roll CI's
    /// post-merge run on the default branch's landings, and outside CI's commit statuses.
    async fn ci(&self, _repo: &str, _sha: &str) -> anyhow::Result<Ci> {
        Ok(Ci::None)
    }
    /// What outside CI's commit statuses alone say of the commit (roll's deploy statuses left
    /// out): a landing on another branch, which roll CI's post-merge run never checks.
    async fn statuses(&self, _repo: &str, _sha: &str) -> anyhow::Result<Ci> {
        Ok(Ci::None)
    }
}

/// A commit status roll apps reports for a deploy.
#[derive(Clone, Debug, PartialEq)]
pub struct CommitStatus {
    /// `roll/apps/<service>/<env>`.
    pub context: String,
    pub state: &'static str,
    pub description: String,
    pub target_url: Option<String>,
}

/// A commit's checks (its statuses but roll apps' own).
#[derive(Clone, Debug, PartialEq)]
pub enum Ci {
    /// None reported: nothing to wait for.
    None,
    Pending,
    /// Not decided yet, and why (roll CI: a landing with no run of its own whose checked head
    /// failed; a later head that passes decides it). Waited on as `Pending` is.
    Held(String),
    Passed,
    /// Passed as part of this later commit, which contains it (roll CI checked only that head):
    /// it's that commit that deploys, the tree that ran the checks, never the push's own.
    PassedAt(String),
    /// Which failed.
    Failed(String),
}

/// When people were cut off, as roll-access records it in the cut-off's own write
/// (`person_cut_offs`, `POST /v1/access/people/{user}/revoke` on any node, one with roll apps or
/// not): what [`crate::Apps::cut_offs_pass`] ends on this node.
#[async_trait]
pub trait CutOffs: Send + Sync {
    /// The people cut off at `since` (unix ms) or later, and when.
    async fn since(&self, since: i64) -> anyhow::Result<Vec<(String, i64)>>;
}

/// roll secrets' 403 `step_up_required` (docs/secrets.md, "Step-up"), carried in a
/// [`SecretSource`] method's error when it acted as a person's stale session: roll apps answers
/// its own [`crate::Error::StepUpRequired`] for it, so the person is asked to confirm it's them
/// and the call runs again, never a plain refusal. What it says holds no value.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StepUp(pub String);

/// roll secrets' 403 `reveal_approval_required` or `lasting_approval_required` (docs/secrets.md,
/// "Approved reveals"), carried in a [`SecretSource`] method's error when it acted as a person whose
/// reveals in a protected environment wait on another person's approval: roll apps answers 403 with
/// the same code (and a lasting one's registration, `lasting`), so the person is told to ask, never
/// a plain refusal. Names and places only, never a value.
#[derive(Debug, thiserror::Error)]
#[error("{why}")]
pub struct Approval {
    pub code: &'static str,
    pub why: String,
    pub lasting: Option<serde_json::Value>,
    /// Where the person asks for it: the environment's requests in the dashboard
    /// (`crate::reveal_request_link`), with the folder and keys refused when the source knows
    /// them, else filled in by roll apps from the project and environment.
    pub link: Option<String>,
}

impl StepUp {
    /// `e` as [`crate::Error::StepUpRequired`] when it carries a [`StepUp`] (or as
    /// [`crate::Error::ApprovalRequired`] when it carries an [`Approval`]), else `other(e)`.
    pub fn or(e: anyhow::Error, other: impl FnOnce(anyhow::Error) -> crate::Error) -> crate::Error {
        if let Some(a) = e.chain().find_map(|c| c.downcast_ref::<Approval>()) {
            return crate::Error::ApprovalRequired(Box::new(Approval { code: a.code, why: a.why.clone(), lasting: a.lasting.clone(), link: a.link.clone() }));
        }
        match Self::of(&e) {
            Some(why) => crate::Error::StepUpRequired(why),
            None => other(e),
        }
    }

    /// What a [`StepUp`] in `e` says, if one is.
    pub fn of(e: &anyhow::Error) -> Option<String> {
        e.chain().find_map(|c| c.downcast_ref::<StepUp>()).map(|s| s.0.clone())
    }
}

/// Project secrets per environment: roll secrets (feature/roll-secrets, docs/secrets.md).
/// Methods that act as a person (`who`: a write into a folder, a rotation, binding or using a
/// reference) fail with a [`StepUp`] where roll secrets asks their session to confirm it's them.
#[async_trait]
pub trait SecretSource: Send + Sync {
    fn name(&self) -> &'static str;
    /// The project's secrets in `env`, as variables, for `service` (`svc_…`: the consumer the
    /// audit names, `app:<service>`). An unresolved reference or a missing required key is an
    /// error: the deploy fails rather than start without it.
    async fn resolve(&self, project: &str, env: &str, service: &str) -> anyhow::Result<Vec<SecretVar>>;
    /// A closed environment's (`egress: roll`) secrets: a key bound to hosts comes as a roll
    /// secrets placeholder (`rlph_…`) its egress proxy swaps on the way out to those hosts
    /// ([`SecretSource::intercept`]; docs/secrets.md, "Using a key without seeing it"), the rest as
    /// [`SecretSource::resolve`] gives them. `maker`: who closed the environment (its placeholders
    /// swap only while they may reveal there; none, the project's owner). When they can't, the
    /// keys bound to hosts are withheld and `notice` says so.
    /// `mint`: placeholders made for instances (a deploy); else (a listing, a staleness check) a
    /// key bound to hosts comes as a marker with its binding, and nothing is made or read.
    async fn resolve_closed(&self, project: &str, env: &str, service: &str, _maker: Option<&str>, _mint: bool) -> anyhow::Result<ClosedSecrets> {
        Ok(ClosedSecrets { vars: self.resolve(project, env, service).await?, notice: None })
    }
    /// A closed environment's interception, when its secrets have placeholders: the CA its
    /// instances trust and the step its egress proxy runs for a host the keys are bound to. One
    /// a project environment (the consumer `apps:<project>/<env>`), the same one while it stands.
    /// `hosts`: what its placeholders are bound to now (a CA that names fewer is made again).
    async fn intercept(&self, _project: &str, _env: &str, _hosts: &[String]) -> anyhow::Result<Option<Intercept>> {
        Ok(None)
    }
    /// The project environment's placeholders and interception ended (it's deleted or opened).
    async fn end_intercept(&self, _project: &str, _env: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Whether `who` may see what `ask` names of `service`'s variables from roll secrets in `env`
    /// in the clear: each key resolves for them read as roll secrets' own reveal would read it
    /// (the environment's base, imports and references only as far as they may reveal; a token's
    /// scope; protected environments), and so does each `roll://` reference. `…/variables/values`,
    /// a shell and a job's output answer only then, never in part. No: the safe default. A
    /// [`StepUp`] when roll secrets asks `who`'s session to confirm it's them first; an
    /// [`Approval`] when their reveals there wait on another person's.
    /// `asks`: each service's (`svc_…`) ask, all of one request, decided as one: an approved
    /// reveal covers the whole answer.
    async fn may_reveal(&self, _who: Asker<'_>, _project: &str, _env: &str, _asks: &[(&str, Reveal<'_>)]) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// What the project's secrets in `env` are, as a digest with no value in it (roll secrets'
    /// versions and keyed fingerprints): it changes when one of them does. Kept with each
    /// deployment that goes live, so an environment can say its secrets changed since. None: no
    /// such digest.
    async fn digest(&self, _project: &str, _env: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }

    /// [`SecretSource::digest`] of what `service` reads: the environment's root and its own
    /// folder (`/services/<id>`). The root's alone while the folder holds nothing, so a service
    /// that never used one keeps the digest its deployments went live with.
    async fn digest_for(&self, project: &str, env: &str, _service: &str) -> anyhow::Result<Option<String>> {
        self.digest(project, env).await
    }

    /// The digest once it differs from `since`, or as it is after `wait` (at most 25 s): roll
    /// secrets long-polls it, so a redeploy can follow a change within a second or two. By
    /// default, the digest at once.
    async fn wait_digest(&self, project: &str, env: &str, _since: &str, _wait: std::time::Duration) -> anyhow::Result<Option<String>> {
        self.digest(project, env).await
    }

    /// [`SecretSource::wait_digest`] of [`SecretSource::digest_for`]: either folder moving wakes it.
    async fn wait_digest_for(&self, project: &str, env: &str, _service: &str, since: &str, wait: std::time::Duration) -> anyhow::Result<Option<String>> {
        self.wait_digest(project, env, since, wait).await
    }

    /// Whether `service`'s variables in `env` can live in roll secrets: roll secrets is on, has
    /// the project's `env`, and the project stands for the service. No: they stay roll apps' own.
    async fn folder_available(&self, _project: &str, _env: &str, _service: &str) -> bool {
        false
    }

    /// Write `set` and delete `unset` in `service`'s own folder of `env` (`/services/<id>`), as
    /// one change made as `who` (their grant: never the operator for them), so it's audited as
    /// theirs and approved wherever a protected environment or a folder policy asks (then a change
    /// request is opened as them, [`FolderWrite::Requested`]). An error says why in words that
    /// hold no value. `retire_now`: the deleted keys' issued credentials (a link's managed keys)
    /// end at once, a previous version still in its grace too, unless a key that stays holds them
    /// (an unlink, a deleted service, a prefix's old names); never for a rotation, whose grace
    /// is for what still runs.
    #[allow(clippy::too_many_arguments)]
    async fn write_folder(&self, _who: Asker<'_>, _project: &str, _env: &str, _service: &str, _set: Vec<FolderVar>, _unset: Vec<String>, _retire_now: bool, _message: &str) -> anyhow::Result<FolderWrite> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// The keys `service` reads in `env` (the root's and its own folder's), no value read: what a
    /// link's move leaves alone (a name roll secrets holds already wins over the link) and which
    /// of the folder's an unlink deletes. Listed as roll apps, not as anyone: its names never go
    /// to a person (an answer, a log line, an audit row) unless they may read `env` themselves.
    async fn service_keys(&self, _project: &str, _env: &str, _service: &str) -> anyhow::Result<Vec<ServiceKey>> {
        Ok(Vec::new())
    }

    /// Delete `service`'s own folder (`/services/<id>`) in each of the project's environments that
    /// has one, through roll secrets' folder delete, as `who` (never the operator for them): a
    /// service deleted for good. Its syncs pause and their targets keep what they were pushed. A
    /// folder `who` can't delete (their rights, a protected environment, a folder policy) stays,
    /// with why in words that hold no value; it never stops the purge.
    async fn delete_folders(&self, _who: Deleter<'_>, _project: &str, _service: &str) -> anyhow::Result<Vec<FolderGone>> {
        Ok(Vec::new())
    }

    /// Delete `keys` from `service`'s own folder of `env` in `project` as `maker` (as roll secrets
    /// records one: `operator`, `usr_…`, `token:<id>`), at their rights now, their issued
    /// credentials ending at once: a moved service's link keys taken out of a project it left, as
    /// whoever offered or made the move. Asked whether or not that project still stands for the
    /// service (after a transfer it doesn't): it's the maker's own project, at their own rights,
    /// and only deletes. Keys already gone are skipped, so a retry is safe. `Ok(Ok(n))`: how many
    /// went. `Ok(Err(why))`: none went (their rights, or a change request it would need), in words
    /// that hold no value.
    async fn delete_keys_as_maker(&self, _maker: &str, _project: &str, _env: &str, _service: &str, _keys: Vec<String>) -> anyhow::Result<std::result::Result<usize, String>> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// Rotate the managed link key `key` in `service`'s own folder of `env` (with every key that
    /// shares its credential), as `who`: roll secrets issues a new credential and keeps the
    /// previous one through the key's grace. The key's version before the rotation, and who
    /// asked as roll secrets names a maker ([`SecretSource::retire_previous`] acts as them).
    async fn rotate_key(&self, _who: Asker<'_>, _project: &str, _env: &str, _service: &str, _key: &str) -> anyhow::Result<RotatedKey> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// Whether `who` may rotate the managed link key `key` in `service`'s folder of `env`, asked
    /// before any of a link's environments rotates: an error says why not.
    async fn may_rotate_key(&self, _who: Asker<'_>, _project: &str, _env: &str, _service: &str, _key: &str) -> anyhow::Result<()> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// End `key`'s previous `version`'s credential in `service`'s folder of `env` now, before its
    /// grace (roll secrets' `retire_previous_now`), as `by`, who rotated it: once nothing that may
    /// hold it runs. Whether it's revoked (false: roll secrets' sweeper retries).
    async fn retire_previous(&self, _project: &str, _env: &str, _service: &str, _key: &str, _version: i64, _by: &str) -> anyhow::Result<bool> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// Where a change request [`SecretSource::write_folder`] opened stands (read as roll apps).
    async fn folder_request(&self, _project: &str, _env: &str, _id: &str) -> anyhow::Result<RequestState> {
        anyhow::bail!("roll secrets isn't on this node")
    }

    /// A variable's `roll://ENV[/folder…]/KEY` value (`env`'s own) for `service`: read as the
    /// service each deploy (roll secrets' `resolve_for`, audited as it), never kept. Only for a
    /// reference nobody is bound to that was kept before roll apps bound them, inside
    /// [`crate::store::UNBOUND_REF_WINDOW_MS`]: a person's is read as them
    /// ([`SecretSource::resolve_as`]). An error fails the deploy (a preview's is left out). By
    /// default there's nothing to read it from.
    async fn resolve_ref(&self, _project: &str, _env: &str, _service: &str, reference: &str) -> anyhow::Result<String> {
        anyhow::bail!("{reference}: no roll secrets here to read it from")
    }

    /// The project's `env` made in the store if it's missing (an apps environment named
    /// something roll secrets doesn't start with, `qa`), so its secrets have somewhere to go.
    /// Idempotent; never called for a preview's (previews make those, with their base).
    async fn ensure(&self, _project: &str, _env: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// A token of roll's OIDC issuer for one instance of `service` in `env` (`sub =
    /// roll-apps:<project>:<service>:<env>`), for `aud`, living `ttl` (an hour at most): what
    /// clouds' federation and roll secrets' workload logins trust (docs/secrets.md, "roll's tokens
    /// for other products"). An error when the project doesn't stand for the service. None: no
    /// issuer here.
    async fn issue(&self, _project: &str, _service: &str, _env: &str, _aud: &str, _ttl: std::time::Duration) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// A token of roll's issuer, checked (its signature against roll's keys, `iss`, `aud`, its
    /// times): its `sub`. None: it isn't one, or there's no issuer here.
    async fn verify_issued(&self, _token: &str, _aud: &str) -> Option<String> {
        None
    }
    /// Bind `reference` (a `roll://` of another environment) to `who`, who writes it into
    /// `service`'s variables: refused unless they may reveal it there now. What to keep beside it
    /// (roll secrets' maker: who chose it, never a credential).
    async fn bind_ref(&self, _who: Asker<'_>, _project: &str, _service: &str, _reference: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
    /// [`SecretSource::bind_ref`] for a reference the service's runtime reads in `runtime_env` (a Git
    /// login's token): a sensitive key there is allowed. The caller's `deploy` on the service is
    /// the gate's (roll-access: a Git login naming a secret is deploy).
    async fn bind_ref_runtime(&self, _who: Asker<'_>, _project: &str, _service: &str, _reference: &str, _runtime_env: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
    /// A same-environment reference kept before roll apps bound them, bound as `user` (the
    /// person apps' audit log says last set it, `usr_…`) would be if they set it now: as
    /// [`SecretSource::bind_ref_runtime`] for `env` when they may deploy the service there, else
    /// [`SecretSource::bind_ref`]; refused unless they can sign in and may reveal it now.
    async fn bind_ref_person(&self, _user: &str, _project: &str, _service: &str, _reference: &str, _env: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
    /// The digest of the folder a bound reference reads, as `maker` may now (no value, not
    /// audited): what marks the environment as needing a deploy when it changes.
    async fn digest_as(&self, _project: &str, _env: &str, _service: &str, _reference: &str, _maker: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
    /// `reference`'s value for `service` deployed in `env`, read as `maker` may now (each read
    /// checks again that they can sign in, reach the project and reveal the folder).
    async fn resolve_as(&self, _project: &str, _env: &str, _service: &str, _reference: &str, _maker: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
    /// `reference`'s value for one request of `who`'s on `service` in `env` (a domain's
    /// Cloudflare token), read as them that once and kept by nothing: refused unless they may
    /// reveal it now (an approval of an `ask` there is enough), and a sensitive key only when its
    /// folder's admin opted it in for `use_id` (a fixed id, one for each host a token goes to:
    /// [`DNS_USE`], [`DNS_USE_DIGITALOCEAN`]) and `to` is set. Audited
    /// as their use, for `purpose`, sent only to `to`.
    #[allow(clippy::too_many_arguments)]
    async fn use_once(&self, _who: Asker<'_>, _project: &str, _env: &str, _service: &str, _reference: &str, _use_id: &'static str, _purpose: &str, _to: Option<&'static str>) -> anyhow::Result<String> {
        anyhow::bail!("roll secrets isn't on this node")
    }
}

/// What's been said about a preview's page (roll previews' notes: docs/previews.md, "Feedback on
/// the preview page"), as its feedback button lists them.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Note {
    pub path: String,
    pub selector: String,
    pub note: String,
    pub by: String,
    pub at: i64,
}

/// roll previews' snapshots from a team's own tests (a Playwright test's PNG for the visual
/// review): `POST /__roll/snapshot?name=&head=` on a preview's host, with the project's bypass
/// secret. rolld fills it with roll previews' engine, which checks the preview (`env`, `pv-<id>`)
/// runs on `service` before taking anything. `head` is the head the test ran against: a picture of
/// a head the preview doesn't serve is a `Conflict`. Its answer is the snapshot's (`{page, head}`);
/// a bad name is a `BadRequest`, a preview that can't take one (full, going, another service's, at
/// another head) a `Conflict`.
#[async_trait]
pub trait PreviewSnapshots: Send + Sync {
    async fn snapshot(&self, service: &str, env: &str, name: &str, head: Option<&str>, png: bytes::Bytes) -> crate::Result<serde_json::Value>;
}

/// roll apps' use of a customer's Cloudflare DNS token (`SecretSource::use_once`): a sensitive
/// token is read for it only when its folder's admin opted it in (roll secrets' tag
/// `use-apps-dns`), and it goes to Cloudflare's API alone.
pub const DNS_USE: &str = "apps.dns";
/// The same for a DigitalOcean API token (the tag `use-apps-dnsdigitalocean`), sent to
/// DigitalOcean's API alone. A use of its own, since a use is one fixed host: a key opted in for
/// Cloudflare's is never sent to DigitalOcean, nor the other way.
pub const DNS_USE_DIGITALOCEAN: &str = "apps.dnsdigitalocean";

/// Writes a custom domain's records at the customer's DNS provider (rolld: Cloudflare, through
/// roll-edge's client; Route 53, Cloud DNS and DigitalOcean: [`crate::dns`]) with a token used for
/// one call and never kept: the customer's own (Cloudflare, DigitalOcean), or roll's issuer token
/// for the service, which a keyless provider swaps for a session of the customer's.
#[async_trait]
pub trait DnsWriter: Send + Sync {
    /// Make `name`'s `kind` record (`CNAME` or `TXT`) say `content`. A CNAME beside the name's A or
    /// AAAA records: with `replace` they're deleted, else nothing is written and they're answered.
    async fn put_record(&self, token: &str, kind: &str, name: &str, content: &str, replace: bool) -> anyhow::Result<Vec<String>>;
    /// The one API it sends a customer's token to (rolld: `roll_edge::acme::Cloudflare::API`),
    /// fixed in code.
    fn api(&self) -> &'static str;
}

/// What answers a name under a project's preview domain that no roll apps environment holds (a
/// preview on roll's own runtime, from roll.toml's `[preview]`): rolld fills it with roll
/// previews' router, called in process with the request as it came (its Host unchanged).
/// Unset: those names are a 404.
#[async_trait]
pub trait PreviewRouter: Send + Sync {
    async fn serve(&self, req: axum::extract::Request) -> axum::response::Response;
}

/// roll previews' notes, for a preview environment's own host (rolld fills it with
/// `roll_previews::Engine::notes_for`). Unset: no list, only the button.
#[async_trait]
pub trait FeedbackNotes: Send + Sync {
    /// `env` (`pv-<id>`)'s notes on `path`, oldest first; none for a name that isn't a live
    /// preview's, or one that doesn't run on `service` (roll apps' service id: a preview found by
    /// its environment's name alone could be someone else's).
    async fn notes(&self, service: &str, env: &str, path: &str) -> anyhow::Result<Vec<Note>>;
    /// Whether roll previews keeps notes' session replays here (only sealed: roll previews'
    /// `Store::keeps_recordings`). Until it does, the button's script records nothing.
    fn keeps_recordings(&self) -> bool;
    /// A team visitor's session replay from `env` (`pv-<id>`)'s page (`POST /__roll/recording`),
    /// at most [`crate::feedback::RECORDING_MAX`] bytes, cleaned and kept sealed by roll previews
    /// (`Engine::keep_recording`) for the note `visitor` (who sent it, counted per visitor) is
    /// leaving: the token the note claims, `None` where nothing is kept, or why not (an HTTP
    /// status and a line). Refused for a preview that doesn't run on `service`.
    async fn keep_recording(&self, service: &str, env: &str, visitor: &str, bytes: Vec<u8>) -> Result<Option<String>, (u16, String)>;
    /// How many days roll previews keeps a team visitor's sessions without a note on `env`
    /// (`pv-<id>`)'s pages ("Sessions kept without a note": the project's `sessions` rule on,
    /// recordings kept sealed, a head nobody needs to approve or one a writer approved), or
    /// `None` where it keeps none. Refused (`None`) for a preview that doesn't run on `service`.
    async fn session_days(&self, _service: &str, _env: &str) -> Option<u32> {
        None
    }
    /// A team visitor's session from `env`'s page (`POST /__roll/session?why=`), at most
    /// [`crate::feedback::RECORDING_MAX`] bytes, kept by roll previews as its own proxy keeps one
    /// (`Engine::keep_session`): `user` the roll person (`usr_…`) roll apps let in by their
    /// session, `visitor` their visit (counted as a note's uploads are), `why` the page's word.
    /// `lines`: the requests apps' proxy answered on the preview's hosts in the last
    /// [`crate::feedback::REQUEST_LINES_MS`] (for its waterfall, joined by the id each answer's
    /// `Server-Timing` named). The session's id, `None` where nothing is kept, or why not (an
    /// HTTP status and a line).
    #[allow(clippy::too_many_arguments)]
    async fn keep_session(&self, _service: &str, _env: &str, _user: &str, _visitor: &str, _why: &str, _bytes: Vec<u8>, _lines: RequestLines) -> Result<Option<String>, (u16, String)> {
        Err((404, "roll previews keeps no sessions here".into()))
    }
    /// A 3xx `Location` the app on `env` (`pv-<id>`) answered with, its `state` wrapped for the
    /// project's OAuth callback (roll previews' `Engine::oauth_wrap`, docs/previews.md "OAuth
    /// callbacks"): only for a trusted preview that runs on `service`, and only an authorize URL
    /// naming the project's callback. None: the answer passes as it came.
    async fn oauth_wrap(&self, _service: &str, _env: &str, _location: &str) -> Option<String> {
        None
    }
    /// `/_roll/oauth/start?to=…` on `env` (`pv-<id>`)'s host, from a visitor its gate let in: the
    /// authorize URL to send the browser to (roll previews' `Engine::oauth_start`), or why not,
    /// for a 400 page. Refused for a preview that doesn't run on `service` or isn't trusted.
    async fn oauth_start(&self, _service: &str, _env: &str, _query: Option<&str>) -> Result<String, String> {
        Err("roll previews doesn't start sign-ins here.".into())
    }
}

/// One answer apps' proxy gave a session-keeping visitor on a `pv-` host (docs/apps/README.md,
/// "A waterfall"), as roll previews' proxy keeps its request lines: never a query, a header or a
/// body, only in this node's memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestLine {
    /// When it was answered (ms since the epoch).
    pub at: i64,
    /// The roll apps service whose host it came to.
    pub service: String,
    pub method: String,
    /// Its path as it came (at most 300 characters; previews masks it), never its query.
    pub path: String,
    pub status: u16,
    /// How long until its answer's head (ms).
    pub ms: u64,
    /// Its id, said to the browser in the answer's `Server-Timing: roll;desc="<id>"` (16 random
    /// hex digits): what a kept session joins the browser's timing of it by.
    pub id: String,
}

/// A session's requests through apps' proxy, handed to roll previews with its upload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestLines {
    /// The uploading visitor's own, newest first.
    pub own: Vec<RequestLine>,
    /// The preview's others then (another team member's, on any of its services), newest first:
    /// kept only where the page's browser names one by its id.
    pub named: Vec<RequestLine>,
    /// When apps got the upload (ms since the epoch), before its body's trip.
    pub received: i64,
}

/// roll previews' share links (someone outside the team, until the link ends) for a preview
/// environment's own host (rolld fills it from `roll_previews::Engine`). Unset: none taken. Every
/// call checks the link again, so a revoked or ended one stops at once. Each is told the roll apps
/// service the request came to, and refuses a preview that doesn't run on it.
#[async_trait]
pub trait PreviewShares: Send + Sync {
    /// Link `token` to `env` (`pv-<id>`)'s preview, if it's live. `followed`: the link itself was
    /// followed (previews counts that once a day). An error: whether it's live couldn't be read
    /// (its maker's rights included), so nobody gets in and the link stays as it was.
    async fn live(&self, service: &str, env: &str, token: &str, followed: bool) -> anyhow::Result<Option<Share>>;
    /// A guest's note from the page's button (its JSON body) through link `token`: the note's id,
    /// or why not (an HTTP status and a line).
    async fn note(&self, service: &str, env: &str, token: &str, body: &[u8]) -> Result<String, (u16, String)>;
    /// The notes on `path` left through link `token`: all its guests see.
    async fn notes(&self, service: &str, env: &str, token: &str, path: &str) -> Vec<Note>;
}

/// Whether whoever made a saved query's link (`crate::template_saved`) may still make it: asked on
/// every read of the link, never cached, so a revoked token, a person who can't sign in any more,
/// or rules that no longer give `admin` on the service end every link they made at once (as roll
/// secrets' `maker_reaches`). rolld answers it through roll-access's evaluator, as it would the
/// maker's own request to list the query's links; roll apps never reads a scope itself.
#[async_trait]
pub trait LinkMakers: Send + Sync {
    async fn reaches(&self, maker: &Acting, service: &str, env: &str, saved: &str) -> bool;
    /// Whether `person` (`usr_…`) may deploy `service` in `env` now, as rolld's gate would decide
    /// their own deploy there: what a person deployed gets the environment's variables only at
    /// their rights now (docs/members.md). `Err`: it couldn't be decided now, which is no refusal.
    /// Default: yes (no one to ask).
    async fn deploys(&self, _person: &str, _service: &str, _env: &str) -> anyhow::Result<bool> {
        Ok(true)
    }
}

/// A live share link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// When it ends (ms since the epoch).
    pub ends_ms: i64,
    /// Its guests may leave notes.
    pub notes: bool,
}

/// A push to a Git URL service's repository, to a branch none of its environments follows: roll
/// previews makes (or moves, or tears down) that branch's preview. Checked against the
/// repository before it's handed on: `sha` is where the branch is now, and a deletion is a branch
/// the repository no longer has, so a hook's body alone can't name another commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitPush {
    /// The service (`svc_…`).
    pub service: String,
    pub url: String,
    pub branch: String,
    /// None: the branch was deleted.
    pub sha: Option<String>,
    /// The pushed commit's message, as the push said it (`[skip ci]` is the receiver's to read).
    pub message: String,
    /// Who pushed or acted, as the event says (GitHub's and Gitea's `sender.login`, GitLab's
    /// `user_username` or `user.username`, Bitbucket's `actor.nickname`): untrusted text, at
    /// most 100 characters, for rules like roll previews' `skip_authors`, never for trust.
    pub pusher: Option<String>,
    /// A pull request's (or merge request's) push, opening or closing: `branch` is its own for a
    /// same-repository one, `pull/<number>` for a fork's.
    pub pull: Option<GitPull>,
}

/// The pull request a [`GitPush`] is for. `sha` was checked against its head ref (a fork's
/// `refs/pull/N/head`, GitLab's `refs/merge-requests/N/head`; a same-repository one's branch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitPull {
    pub number: u64,
    /// As the event says it: untrusted text.
    pub title: String,
    /// Its page, made from the service's own URL and the number (never the event's link).
    pub url: String,
    /// From another repository (head and base repository ids differ): its code is untrusted.
    pub fork: bool,
    /// Who opened it, as the event says (GitHub's `pull_request.user.login`; GitLab's
    /// `user.username` only when that actor is the opener, `author_id`, since GitLab's hook names
    /// no opener otherwise: None on another person's push to it): untrusted text, for rules like
    /// roll previews' `skip_authors` (`*[bot]`), never for trust.
    pub author: Option<String>,
}

/// Where pushes to branches roll apps doesn't follow go (rolld fills it with roll previews).
/// Unset: they're ignored.
#[async_trait]
pub trait GitPushes: Send + Sync {
    /// Called once per delivery (a redelivery, or a second environment's hook, calls it again:
    /// idempotent on `sha`). Quick: record it and return, the hook is waiting.
    async fn pushed(&self, push: GitPush);
    /// Whether it reads [`GitPush::pull`]. Until it says so, no pull request is handed on: one
    /// that dropped `pull` would take a fork's head for a branch's and trust it.
    fn takes_pulls(&self) -> bool {
        false
    }
}

/// roll's GitHub App, for a Git URL service on its host (rolld fills it with roll code's App):
/// which installation sees a repository, short-lived git credentials through it, commit statuses.
/// Installations span tenants: connecting one is the operator's (an `admin` route).
#[async_trait]
pub trait GitHubApp: Send + Sync {
    /// The App's host (`github.com`, a GitHub Enterprise Server's), lowercase, with a port if
    /// any; none while the App isn't set up.
    fn host(&self) -> Option<String>;
    /// The installation that sees `owner/repo`, if one does.
    async fn installation_for(&self, owner: &str, repo: &str) -> anyhow::Result<Option<u64>>;
    /// A username and short-lived token for fetching `owner/repo` (never stored).
    async fn git_login(&self, installation: u64, owner: &str, repo: &str) -> anyhow::Result<(String, String)>;
    async fn status(&self, installation: u64, owner: &str, repo: &str, sha: &str, status: &CommitStatus) -> anyhow::Result<()>;
    /// A GitHub Deployment of `sha` to `environment` (`production` or not; `transient`: a
    /// preview's, which GitHub lets go). Its id.
    #[allow(clippy::too_many_arguments)]
    async fn deployment(&self, installation: u64, owner: &str, repo: &str, sha: &str, environment: &str, production: bool, transient: bool) -> anyhow::Result<u64>;
    /// That deployment's state (`in_progress`, `success`, `failure`), with where it answers.
    #[allow(clippy::too_many_arguments)]
    async fn deployment_status(&self, installation: u64, owner: &str, repo: &str, deployment: u64, state: &str, url: Option<&str>, description: &str) -> anyhow::Result<()>;
    /// What a commit's checks on GitHub say (roll's own left out), for `wait_for_ci`.
    async fn ci(&self, _installation: u64, _owner: &str, _repo: &str, _sha: &str) -> anyhow::Result<Ci> {
        Ok(Ci::None)
    }
}

/// Whether a person may still open a project's environments (rolld answers from roll-accounts:
/// the account still signs in, and may use roll apps). A sign-in-gated environment asks when it
/// gives a ticket and again every few minutes of a visitor's session. Unset: a session lasts.
pub trait Visitors: Send + Sync {
    fn may_open(&self, user: &str, project: &str) -> bool;
    /// Whether the roll login `session` (`ses_…`, the one that asked for the ticket) is still
    /// live: signing out of roll, or a person revoking their sessions, ends what it opened.
    fn session_live(&self, user: &str, session: &str) -> bool;
}

/// The tokens that name a service by its id (rolld answers from roll-access, the one place
/// tokens are decided). A rule on an id matches the service in whatever project it's in, so such
/// a token would follow it to another owner: an offer and an accept are held while there are any,
/// and what was made in between is revoked as the service lands. Unset: there are no scoped
/// tokens here. Both read and write the access store: call them off the async threads.
pub trait ServiceGrants: Send + Sync {
    /// Each live one, as its owner reads it (`ci (tok_…)`).
    fn naming(&self, service: &str) -> anyhow::Result<Vec<String>>;
    /// Revoke each, with why: how many.
    fn revoke_naming(&self, service: &str, why: &str) -> anyhow::Result<usize>;
}

/// Signing in visitors who needn't be roll's (rolld: roll-accounts' GitHub and Google, as a
/// visit only; `access.sso`).
pub trait VisitorSignIn: Send + Sync {
    /// Where a visitor's browser goes to sign in with `provider` for apps' signed `request`
    /// (`orgs`: GitHub reads their organisations too). None: that provider isn't set up here.
    fn start_url(&self, provider: &str, request: &str, orgs: bool) -> Option<String>;
    /// Whether the organisation SSO `connection` still answers for `email`'s domain (it's
    /// there, and the domain is still one it verified): read on every session recheck.
    fn vouches(&self, _connection: &str, _email: &str) -> bool {
        false
    }
}

/// Someone a provider vouched for, coming back to [`crate::Apps::admit_visitor`].
#[derive(Clone, Debug)]
pub struct SsoVisitor {
    pub provider: String,
    pub subject: String,
    /// Verified, lower case.
    pub email: String,
    /// GitHub organisations they're a member of (lower case), when the sign-in read them.
    pub orgs: Vec<String>,
    /// Google's `hd`: the Workspace domain the account belongs to (none for a consumer account).
    pub hosted_domain: Option<String>,
    /// The groups an organisation's provider named (provider `sso`), lower case.
    pub groups: Vec<String>,
}

/// A model that reads a failed deployment (rolld: the owner of the service's roll code repo's
/// provider, through roll code, metered on their account). Unset: nothing is explained.
#[async_trait]
pub trait Explainer: Send + Sync {
    /// Ask `repo`'s (`owner/name`) owner's model; the answer follows `schema`. `None`: it gave
    /// none (declined, cut off). The answer and the model's name are untrusted.
    async fn ask(&self, repo: &str, system: &str, user: &str, schema: &serde_json::Value) -> crate::Result<Option<(serde_json::Value, String)>>;
}

/// People's SSH keys, for roll apps' SSH listener (docs/apps/README.md, "Plain SSH, scp and
/// rsync"): rolld fills it with roll accounts' keys and its durable sign-in throttle. Unset: the
/// listener takes nobody.
#[async_trait]
pub trait SshKeys: Send + Sync {
    /// The person (`usr_…`) whose roll account holds the public key with this fingerprint
    /// (OpenSSH's `SHA256:…`), if one does and they can still sign in. Looked up every time, and
    /// marked used when `used`.
    async fn person(&self, fingerprint: &str, used: bool) -> anyhow::Result<Option<String>>;
    /// One failed sign-in from `ip` counted, durably and for every node: whether `ip` is still
    /// within the limit.
    async fn failed(&self, ip: std::net::IpAddr) -> bool;
    /// Whether `ip` is within the limit now (nothing counted).
    async fn allowed(&self, ip: std::net::IpAddr) -> bool;
}

/// roll code's chat ops, for a project's `chat` targets (docs/apps/README.md, "Answering from
/// Slack or Discord"): rolld fills it with roll code's installs. Unset: no chat targets.
#[async_trait]
pub trait ChatOps: Send + Sync {
    /// The install, when `by` administers it (the operator, or a person whose roll code owner
    /// connected it). `None`: there's none, or it isn't theirs (said the same way).
    async fn install(&self, install: &str, by: &ChatBinder) -> anyhow::Result<Option<ChatInstall>>;
    /// Post a card to a channel of the install; the message's id there.
    async fn post(&self, install: &str, channel: &str, card: &ChatCard) -> std::result::Result<String, ChatError>;
    /// Edit a posted card.
    async fn update(&self, install: &str, channel: &str, message: &str, card: &ChatCard) -> std::result::Result<(), ChatError>;
}

/// Who binds a chat install to a project: never a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatBinder {
    /// The operator's token, an admin's session, or an open daemon.
    Operator,
    /// A signed-in person (`usr_…`).
    Person(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatInstall {
    /// `slack` or `discord`.
    pub platform: String,
    /// The workspace's or server's name.
    pub team: String,
}

/// An event as a card in chat: its words, and what a person can do about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatCard {
    pub title: String,
    pub detail: String,
    pub buttons: Vec<ChatButton>,
    /// Decided: who (as the platform names them) and what. No buttons then.
    pub decided: Option<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatButton {
    pub label: String,
    /// `<card>.<action>`: what comes back in a [`ChatPress`].
    pub value: String,
    pub primary: bool,
    pub danger: bool,
}

/// A press on a card's button, from roll code's chat ops: verified, from a member of the install,
/// whose chat identity they linked to `person` themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatPress {
    pub value: String,
    /// The roll account (`usr_…`) of who pressed.
    pub person: String,
    /// The install it was pressed in.
    pub install: String,
    /// `slack` or `discord`.
    pub platform: String,
    /// The chat user who pressed: the platform's id (Slack `U…`, a Discord snowflake), for the
    /// audit trail.
    pub user: String,
    /// Who pressed, as the platform shows them (`<@U…>`).
    pub mention: String,
}

/// Why a card wasn't posted or a press did nothing; `transient`: worth another try.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatError {
    pub transient: bool,
    pub message: String,
}

/// Email to a person through their account (rolld fills it with roll-accounts' mailer). Unset or
/// off: no email targets.
#[async_trait]
pub trait Mailbox: Send + Sync {
    /// Whether mail goes out.
    fn on(&self) -> bool;
    /// Mail `user` (`usr_…`) at their own account's address. `unsubscribe`: the mail's one-click
    /// unsubscribe link (RFC 8058), sent as `List-Unsubscribe` with `List-Unsubscribe-Post`.
    async fn send(&self, user: &str, subject: &str, text: &str, unsubscribe: Option<&str>) -> anyhow::Result<()>;
    /// The account (`usr_…`) that linked GitHub user `github_id` (GitHub's numeric id, which a
    /// rename doesn't change) to sign in, when it can sign in: an `author` email's person.
    async fn github_account(&self, github_id: u64) -> Option<String> {
        let _ = github_id;
        None
    }
}

/// A closed environment's secrets ([`SecretSource::resolve_closed`]), and why some were withheld.
#[derive(Clone, Debug, Default)]
pub struct ClosedSecrets {
    pub vars: Vec<SecretVar>,
    pub notice: Option<String>,
}

/// A closed environment's interception ([`SecretSource::intercept`]): its CA (PEM, for the
/// instances' trust store), when it ends (ms), and the step its egress proxy hands a covered host.
#[derive(Clone)]
pub struct Intercept {
    pub ca_pem: String,
    pub expires_at: i64,
    pub interception: std::sync::Arc<dyn roll_intercept::Interception>,
}

/// One of a project's secrets as a variable. Its `Debug` never shows the value.
#[derive(Clone, PartialEq)]
pub struct SecretVar {
    pub name: String,
    pub value: String,
    /// The resource it's linked to, `(kind, ref)` (`Values.links`: `("postgres", "main")`). Its
    /// value is an address as rolld sees it (`127.0.0.1`, a node's own host name): apps rewrites it
    /// for the container, as its own links, and leaves it out of an environment with data of its
    /// own when it links a resource apps links there itself.
    pub link: Option<(String, String)>,
    /// Only for runtimes (roll secrets' `sensitive` keys, Vercel's sensitive variables): it goes
    /// to builds and instances, and no answer ever holds it, as a sealed variable (shown
    /// `sealed`, left out of `…/variables/values` for everyone, references to it sealed too).
    pub sensitive: bool,
    /// A link field roll secrets says isn't a credential (`Values.plain`: a host, a port, a user,
    /// a database): logs may show it. Every other value from roll secrets is a secret.
    pub plain: bool,
    /// A closed environment's placeholder: the hosts it's bound to (sorted, `,` between). What
    /// decides whether a deployment is stale, never the placeholder's text (a new one each time).
    pub binding: Option<String>,
    /// From the service's own folder (`/services/<id>`, [`crate::model::service_folder`]), not
    /// the environment's root: where the listing says it comes from, and the folder a reveal of it
    /// asks about.
    pub folder: bool,
}

impl std::fmt::Debug for SecretVar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretVar")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("link", &self.link)
            .field("sensitive", &self.sensitive)
            .field("plain", &self.plain)
            .field("binding", &self.binding)
            .field("folder", &self.folder)
            .finish()
    }
}

/// A link's options, as roll secrets' links take them (`roll_secrets::links::Link::options`).
pub type LinkOptions = serde_json::Map<String, serde_json::Value>;

/// Who asks for variables' values: what rolld's gate put on the request.
#[derive(Clone, Copy, Default)]
pub struct Asker<'a> {
    pub operator: bool,
    pub user: Option<&'a roll_auth::SignedIn>,
    pub grant: Option<&'a roll_auth::Grant>,
    /// A tool call through roll's MCP server (`roll_auth::mcp::through_mcp_server`: on the node
    /// that took it, or on the service's owner after a fleet's forward): roll secrets answers it as
    /// its own routes answer one (an approved reveal is a person's to spend, never their agent's).
    pub mcp: bool,
}

/// What a reveal would show of the variables roll secrets gave ([`SecretSource::may_reveal`]).
#[derive(Clone, Copy, Default)]
pub struct Reveal<'a> {
    /// Keys of the environment's secrets at its root, as the service reads them.
    pub keys: &'a [String],
    /// Keys of the service's own folder (`/services/<id>`), as the service reads them.
    pub folder_keys: &'a [String],
    /// `roll://` references the service's own variables hold.
    pub refs: &'a [String],
    /// Sensitive values too: a shell or a job's output shows the container's environment.
    pub sensitive: bool,
}

/// One variable written into a service's own folder ([`SecretSource::write_folder`]). Its `Debug`
/// never shows the value.
#[derive(Clone)]
pub struct FolderVar {
    pub name: String,
    pub value: String,
    /// A sealed variable: roll secrets' `sensitive` (runtimes read it, nothing shows it, for good).
    pub sensitive: bool,
    /// A link's key (docs/apps/links-in-secrets.md): roll secrets' own live link to the resource's
    /// field, read at each resolve, and never inherited by an environment based on this one
    /// (`no-inherit`), so a preview never reads production's. `value` is unused.
    pub link: Option<FolderLink>,
}

impl std::fmt::Debug for FolderVar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FolderVar").field("name", &self.name).field("value", &"<redacted>").field("sensitive", &self.sensitive).field("link", &self.link).finish()
    }
}

/// A key a service reads in roll secrets ([`SecretSource::service_keys`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceKey {
    pub name: String,
    /// In the service's own folder (`/services/<id>`), not the environment's root.
    pub folder: bool,
    /// The environment's own row there, not one inherited from a base or imported: the only kind
    /// a write in this environment can delete.
    pub own: bool,
    /// Tagged `no-inherit`, as every link key roll apps writes is.
    pub no_inherit: bool,
    /// The resource it's linked to, when it's a link to one roll apps links too.
    pub link: Option<(LinkKind, String)>,
    /// A `managed` link: roll secrets issued its credential, and rotating it issues another.
    pub managed: bool,
    /// Its current version.
    pub version: i64,
}

impl ServiceKey {
    /// One of the keys roll apps writes for a link to `kind`/`ref` in the service's folder: the
    /// folder's own, a `no-inherit` link to that resource. Never a root's, inherited or imported
    /// key, and never one linked to another resource; whether roll apps wrote this name is its
    /// record's to say (`link_keys`).
    pub fn link_key_of(&self, kind: LinkKind, r#ref: &str) -> bool {
        self.folder && self.own && self.no_inherit && self.link.as_ref().is_some_and(|(k, r)| *k == kind && r == r#ref)
    }
}

/// Which resource field a link's key in a service's folder reads ([`FolderVar::link`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderLink {
    pub kind: LinkKind,
    pub r#ref: String,
    /// The provider's field (`url`, `rest_url`, `access_key_id`…).
    pub field: String,
    /// roll secrets issues it for this key (`managed`), with `options`; else it's read at each
    /// resolve (`live`).
    pub managed: bool,
    /// The link's options, as roll secrets' links take them (a search key's indices, a managed
    /// key's `grace_minutes`).
    pub options: LinkOptions,
}

/// A managed link key rotated ([`SecretSource::rotate_key`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RotatedKey {
    /// Its version before the rotation: the one whose credential is retired.
    pub version: i64,
    /// Who rotated it, as roll secrets names a maker (a person, `token:<id>`, `operator`).
    pub by: String,
}

/// What a write into a service's folder did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderWrite {
    /// Written, as roll secrets' change `seq`.
    Applied { seq: i64 },
    /// The environment (or a folder policy) asks for approval: a change request (`req_…`) was
    /// opened as the writer, and nothing changes until it's applied.
    Requested { id: String },
}

/// Who deletes a purged service's folders ([`SecretSource::delete_folders`]), or a moved
/// service's link keys.
#[derive(Clone, Copy)]
pub enum Deleter<'a> {
    /// The person or token asking now (Delete now on a deleted service, a move or delete): their
    /// grant.
    Asking(Asker<'a>),
    /// Whoever deleted the service, or offered or made its move (as roll secrets records a maker:
    /// `operator`, `usr_…`, `token:<id>`), at their rights now: the prune sweep's purge, a
    /// transfer's link keys.
    Maker(&'a str),
    /// Nobody known: a service deleted before roll apps kept who did, or one that never stood.
    Nobody,
}

/// One environment's `/services/<id>` folder at its service's purge: deleted, or `kept` and why.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct FolderGone {
    pub environment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// Where a change request a folder write opened stands ([`SecretSource::folder_request`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestState {
    Applied,
    Open,
    /// Closed or declined: nothing of it was written.
    Ended,
}

/// No project secrets (until roll secrets is on this node): services use their own variables.
pub struct NoSecrets;

#[async_trait]
impl SecretSource for NoSecrets {
    fn name(&self) -> &'static str {
        "none"
    }

    async fn resolve(&self, _project: &str, _env: &str, _service: &str) -> anyhow::Result<Vec<SecretVar>> {
        Ok(Vec::new())
    }
}

/// One key of a link's in a service's folder ([`Resources::link_fields`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkField {
    pub name: String,
    pub field: String,
    pub managed: bool,
}

/// The data products' connection details, for links.
#[async_trait]
pub trait Resources: Send + Sync {
    /// The variables a link to this resource injects, under their unprefixed names
    /// (`DATABASE_URL`, `REDIS_URL`, …). An error when the resource doesn't exist.
    async fn link_vars(&self, kind: LinkKind, r#ref: &str) -> anyhow::Result<Vec<(String, String)>>;
    /// Where a linked resource is, when its product says (a Postgres project's `region`): the
    /// environment's `databases_in`. Read from the product's own records, never waking it. By
    /// default none.
    async fn region(&self, _kind: LinkKind, _ref: &str) -> Option<String> {
        None
    }
    /// What a link sets, read with the credentials it made for itself (`minted`'s variables):
    /// what only its own key may read (a tasks tenant's signing keys). By default
    /// [`Resources::link_vars`].
    async fn link_vars_as(&self, kind: LinkKind, r#ref: &str, _minted: &[(String, String)]) -> anyhow::Result<Vec<(String, String)>> {
        self.link_vars(kind, r#ref).await
    }
    /// Before a deploy reads a link's variables (never when they're only listed): what the
    /// resource does so the credentials it hands out are enough for the deploy (a database's
    /// owner role takes the objects made since as its superuser). A failure is a line in the
    /// deploy's log, not the deploy's. By default nothing.
    async fn before_deploy(&self, _kind: LinkKind, _ref: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// A new link's own credentials, made once when the link is made and kept sealed with it
    /// (a search cluster's API key for this service): `None` for a kind whose variables are
    /// read fresh with [`Resources::link_vars`] (a database's own URL).
    ///
    /// `options` narrow what's made, as roll secrets' link options say (a search key's `names`,
    /// its indices, and `permission`, `read` or `append`).
    async fn link(&self, _kind: LinkKind, _ref: &str, _service: &str, _options: &LinkOptions) -> anyhow::Result<Option<Minted>> {
        Ok(None)
    }
    /// The keys a link to this resource puts in a service's roll secrets folder, as roll
    /// secrets' provider for the kind suggests them (docs/apps/links-in-secrets.md): each
    /// variable's unprefixed name, the provider's field, and whether roll secrets issues it per
    /// key (`managed`) or reads it at each resolve (`live`). The same names [`Resources::link`]
    /// and [`Resources::link_vars`] give. Empty: the kind has no provider here.
    async fn link_fields(&self, _kind: LinkKind, _ref: &str) -> anyhow::Result<Vec<LinkField>> {
        Ok(Vec::new())
    }
    /// A search cluster's data stream for a log drain made or kept as asked: roll apps' index
    /// template for `logs-roll.apps-*` (ECS mappings, no ILM policy, compressed), the stream, and
    /// its retention (`retention_days`). Run as the operator; the drain's own key only appends.
    async fn log_stream(&self, _cluster: &str, _stream: &str, _retention_days: u32) -> anyhow::Result<()> {
        anyhow::bail!("roll search isn't on this node")
    }
    /// A search drain's metrics data stream made or kept as asked: roll apps' index template for
    /// `metrics-roll.apps.otel-*` (OpenTelemetry's metrics mappings as a time series stream, no
    /// ILM policy), the stream, and its retention. What the cluster's OTLP intake writes the
    /// drain's points into. Run as the operator; the drain's own key only appends.
    async fn metric_stream(&self, _cluster: &str, _stream: &str, _retention_days: u32) -> anyhow::Result<()> {
        anyhow::bail!("roll search isn't on this node")
    }
    /// Revoke what [`Resources::link`] made (`kept`: what it said to keep, a key's id) when
    /// the link goes; or end what logged in with a credential [`Resources::rotate`] replaced
    /// (its [`Rotated::kept`]).
    async fn unlink(&self, _kind: LinkKind, _ref: &str, _kept: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// A new credential in place of the resource's own one that the link hands out (a Postgres
    /// project's owner role's password, which [`Resources::link_vars`] reads at each deploy): the
    /// old one stops working for new logins at once. `None`: this kind has none.
    async fn rotate(&self, _kind: LinkKind, _ref: &str) -> anyhow::Result<Option<Rotated>> {
        Ok(None)
    }
    /// The credential [`Resources::rotate`] replaced put back (`undo`: its [`Rotated::undo`]), if
    /// the resource still has the one it made: what [`Resources::unlink`] then takes to end the
    /// sessions of that one. `None`: it moved on (rotated again), and nothing changed.
    async fn unrotate(&self, _kind: LinkKind, _ref: &str, _undo: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// A branch of the linked resource for one environment of a service in workspace project
    /// `project` (an environment's own data; Railway's environments' own databases), named
    /// `name` (apps' own, unguessable): its own copy of the resource's data, made as the
    /// project's previews make a preview's (their data mode for the resource, `branch`, `schema`
    /// or `subset`, and their masks), with credentials of its own (never the resource's own
    /// login), its variables as the link's (`DATABASE_URL`…) and `kept` what
    /// [`Resources::unbranch`] deletes. It returns only once the copy is masked (roll previews'
    /// `Engine::masked_branch`): anything that can't be (the project's settings unread, a mask
    /// failing) is an error and leaves no branch. A resource the project's previews leave out
    /// (`skip`, or a data mode its kind hasn't) is [`Branch::LeftOut`], never an error. `kept` is
    /// JSON (`id`, `name`, and as its own `kept` what [`Resources::unbranch`] reads of the branch), and holds `"masked": {"fields": <n>, "rules": "<digest>"}` only when
    /// roll previews said what it masked and under which rules; a branch without it (a node with
    /// no roll previews: a full copy; a kind nothing masks) keeps its environment protected for
    /// members (`Store::env_protected`, which also asks [`Resources::mask_digest`]).
    /// None: this kind has no branches.
    async fn branch(&self, _project: &str, _kind: LinkKind, _ref: &str, _name: &str) -> anyhow::Result<Option<Branch>> {
        Ok(None)
    }
    /// Delete what [`Resources::branch`] made, once no environment uses it. A `kept` with a
    /// `name` and no `id` is a branch a stopped process may have made but never recorded: the one
    /// of that name, if there is one.
    async fn unbranch(&self, _kind: LinkKind, _ref: &str, _kept: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// A branch's `kept` as [`Resources::branch`] makes it now, where a stored one was made in another way. An error doesn't quote it.
    fn branch_record(&self, _kind: LinkKind, _kept: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// The digest of the rules a branch of `kind` resource `ref` in workspace project `project`
    /// would be masked under now (roll previews' `Engine::mask_digest`). A branch counts as masked
    /// only while the digest it was masked under is this one (`Store::env_protected`). Read on
    /// every check, so it's cheap (a settings read and a hash). None (a node without roll
    /// previews, or nothing masks it) means no branch of it counts as masked; `Err`, that it can't
    /// be said now.
    fn mask_digest(&self, _project: &str, _kind: LinkKind, _ref: &str) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// What ends a login of a data copy's own on a linked Postgres database
    /// (`crate::data_copy`), said before the login is made: the copy records it first, so a
    /// process that stops while making the login still leaves what ends it. Nothing is made here.
    /// `app_roles`: who the environment's own variables sign in to this database as, for the
    /// end to let change what the copy made. None: this kind issues no login for a copy, which
    /// then connects as the link does.
    async fn copy_login_reserve(&self, _kind: LinkKind, _ref: &str, _app_roles: &[String]) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// The login [`Resources::copy_login_reserve`] named (`kept`), made: a role for the copy that
    /// may create in the database, good for `ttl_minutes` and ended with
    /// [`Resources::end_copy_login`]. Never the database's own login.
    async fn copy_login(&self, kind: LinkKind, _ref: &str, _kept: &str, _ttl_minutes: u64) -> anyhow::Result<CopyLogin> {
        anyhow::bail!("{} issues no login for a copy", kind.as_str())
    }
    /// The extensions a copy's source uses (each with the schema it's in there), made in the
    /// target before the restore by who may make them, which the copy's own login may not.
    /// `kept`: the copy's login. The names are whatever the source's server said. What couldn't
    /// be made, each with why (none made then). None: this product makes none, and the copy's
    /// own login tries.
    async fn copy_extensions(&self, _kind: LinkKind, _ref: &str, _kept: &str, _extensions: &[(String, String)]) -> anyhow::Result<Option<Vec<(String, String)>>> {
        Ok(None)
    }
    /// End what [`Resources::copy_login`] made (`kept`), whether or not it was ever made or is
    /// still there: what the role made stays, owned by a role of the database's that is no
    /// superuser.
    async fn end_copy_login(&self, _kind: LinkKind, _ref: &str, _kept: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// The roll Postgres database a connection URL reaches, when it's one of roll's own (its
    /// endpoint's address, as a link gives it): its id, as a link's `ref` names it. None: a
    /// database somewhere else.
    async fn roll_database(&self, _url: &url::Url) -> Option<String> {
        None
    }
    /// A logical-replication subscription `name` on the linked database (its main branch) to
    /// `publication` on a copy's `source`, on the source's slot of the same name, copying no rows
    /// (`crate::data_follow`): roll's own, so the app's role can't read its connection (the
    /// source's password) or change it, and applying as each table's owner. The password is in
    /// no log, error or record of roll's. A product that follows no source refuses.
    async fn copy_subscribe(&self, kind: LinkKind, _ref: &str, _name: &str, _publication: &str, _source: &FollowSource) -> anyhow::Result<()> {
        anyhow::bail!("{} follows no source", kind.as_str())
    }
    /// The relay the subscription `name` dials `source` through opened again, and the
    /// subscription pointed at it again if its address moved (a relay made anew): the
    /// minute's pass asks while its worker isn't running. Whether its connection changed.
    async fn copy_redial(&self, _kind: LinkKind, _ref: &str, _name: &str, _source: &FollowSource) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// The subscription [`Resources::copy_subscribe`] made, dropped without the source (its slot
    /// is the copy's to drop there). One that isn't there, or a database that's gone, is done.
    async fn copy_unsubscribe(&self, _kind: LinkKind, _ref: &str, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// How the subscription `name` is doing, as the linked database sees it. None: it isn't
    /// there (or the database is gone).
    async fn copy_subscription(&self, _kind: LinkKind, _ref: &str, _name: &str) -> anyhow::Result<Option<Subscription>> {
        Ok(None)
    }
    /// Each sequence (schema, name, the source's `last_value`) set in the linked database where
    /// it has one of that name that no superuser owns: a cutover's.
    async fn copy_sequences(&self, kind: LinkKind, _ref: &str, _values: &[(String, String, i64)]) -> anyhow::Result<SequencesSet> {
        anyhow::bail!("{} follows no source", kind.as_str())
    }
    /// How far `group` is behind on `stream` (messages, every partition): what a worker with
    /// `run.scale` follows.
    async fn backlog(&self, _stream: &str, _group: &str) -> anyhow::Result<u64> {
        anyhow::bail!("roll streams isn't on this node")
    }
    /// How many messages `queue` in `vhost` holds (ready and unacknowledged, as KEDA's RabbitMQ
    /// scaler counts a queue's length): what a worker with `run.scale`'s queue follows.
    async fn depth(&self, _vhost: &str, _queue: &str) -> anyhow::Result<u64> {
        anyhow::bail!("roll queues isn't on this node")
    }
    /// One count in roll Redis `redis` (a list's length, a sorted set's due members), read on
    /// the database's owner: what a worker with `run.scale`'s `redis` follows. A key of another
    /// type is an error, never 0.
    async fn redis_length(&self, _redis: &str, _what: &crate::model::RedisLength) -> anyhow::Result<u64> {
        anyhow::bail!("roll redis isn't on this node")
    }
    /// The next records of `topic` for `group`'s `consumer` (a server-managed group, offsets
    /// committed by [`Resources::commit`] only), waiting up to `wait_ms` for one: what
    /// `run.push` delivers. Each partition's records in order.
    async fn read_group(&self, _stream: &str, _topic: &str, _group: &str, _consumer: &str, _wait_ms: u64, _limit: usize) -> anyhow::Result<Vec<StreamRecord>> {
        anyhow::bail!("roll streams isn't on this node")
    }
    /// Commit `group`'s offset on a partition: `offset` is the next record to deliver.
    async fn commit(&self, _stream: &str, _topic: &str, _group: &str, _consumer: &str, _partition: i32, _offset: i64) -> anyhow::Result<()> {
        anyhow::bail!("roll streams isn't on this node")
    }
    /// `consumer` leaves `group`: its partitions are free for another at once.
    async fn leave(&self, _stream: &str, _group: &str, _consumer: &str) -> anyhow::Result<()> {
        Ok(())
    }
    /// Append a record to `topic` (a push's dead letters).
    async fn produce(&self, _stream: &str, _topic: &str, _record: &StreamRecord) -> anyhow::Result<()> {
        anyhow::bail!("roll streams isn't on this node")
    }
    /// Where a linked database is now (`branch`: an environment's own branch of it, as
    /// [`Resources::branch`] named it), for [`Resources::rewind`] to put it back there later
    /// (`crate::data_rollback`): read, never copied, in one round trip at most. None: a kind
    /// whose product can't rewind it.
    async fn restore_point(&self, _kind: LinkKind, _ref: &str, _branch: Option<&str>) -> anyhow::Result<Option<crate::model::RestorePoint>> {
        Ok(None)
    }
    /// Why the product can't rewind to `point` any more (it's past its history's window), if so.
    async fn rewindable(&self, _point: &crate::model::RestorePoint) -> anyhow::Result<()> {
        Ok(())
    }
    /// Whether `who` may rewind `point`'s database now: roll-access decides it as it would their
    /// own request to the product's restore route (never roll apps' rights). Asked of every
    /// database before any is rewound.
    async fn may_rewind(&self, who: &Acting, _point: &crate::model::RestorePoint) -> bool {
        *who == Acting::Operator
    }
    /// One read on a linked roll Postgres (`ref`; its branch `branch`, else its main one) as
    /// `who`, through roll Postgres' own query route with `read_only` (a role that can only read:
    /// Postgres refuses a write), its gate deciding it as `who`'s own request: never roll's
    /// superuser, never a second SQL path. At most `rows` rows and `bytes` of their cells kept
    /// (`cut` says some were left out), cancelled past [`crate::template_data::TIMEOUT`]. The last
    /// statement's result that has columns. Its errors are the route's statuses: 400 with
    /// Postgres' words, 403 when `who` may not read it, 409 when it didn't answer.
    async fn pg_read(&self, _who: &Acting, _ref: &str, _branch: Option<&str>, _sql: &str, _rows: usize, _bytes: usize) -> crate::Result<PgRows> {
        Err(crate::Error::Conflict("roll postgres isn't on this node".into()))
    }

    /// Whether `who` may still run [`Resources::pg_read`] there now: a link's maker, asked on every
    /// read of the link (a kept result's too), never cached.
    async fn pg_may_read(&self, _who: &Acting, _ref: &str, _branch: Option<&str>) -> bool {
        false
    }

    /// Rewind `point`'s database through its product's own restore route, called as `who` through
    /// the gate: what keeps the state it had until now (a branch, an archive), named. `backup`
    /// names it; asked again with the same name, the product keeps the first one it made.
    async fn rewind(&self, _who: &Acting, point: &crate::model::RestorePoint, _backup: &str) -> anyhow::Result<String> {
        anyhow::bail!("roll {} isn't on this node", point.kind.as_str())
    }
}

/// Who roll apps acts as on another product, for someone who asked (a rollback with its data):
/// kept with the work, so a resumed one acts as them again, as they are then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Acting {
    /// The operator (its token, an open daemon).
    Operator,
    /// A person (`usr_…`), as their session would be.
    Person(String),
    /// A roll-access grant (`tok_…`), as its rules are.
    Grant(String),
    /// A grant's agent: asked through roll's MCP server (`roll_auth::AgentCall`), so the policy's
    /// agent rules hold what's done for it too, as they held the request.
    Agent(String),
}

impl Acting {
    /// As it's kept: `operator`, `usr_…`, `token:tok_…`, `agent:tok_…`.
    pub fn as_kept(&self) -> String {
        match self {
            Acting::Operator => "operator".into(),
            Acting::Person(u) => u.clone(),
            Acting::Grant(g) => format!("token:{g}"),
            Acting::Agent(g) => format!("agent:{g}"),
        }
    }

    pub fn from_kept(s: &str) -> Option<Acting> {
        match s {
            "operator" => Some(Acting::Operator),
            u if u.starts_with("usr_") => Some(Acting::Person(u.into())),
            a if a.starts_with("agent:") => a.strip_prefix("agent:").map(|g| Acting::Agent(g.into())),
            t => t.strip_prefix("token:").map(|g| Acting::Grant(g.into())),
        }
    }
}

/// One record of a roll stream, as `run.push` delivers it.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct StreamRecord {
    pub partition: i32,
    pub offset: i64,
    /// Unix ms.
    pub timestamp: i64,
    pub key: Option<Vec<u8>>,
    pub value: Option<Vec<u8>>,
    pub headers: Vec<(String, Vec<u8>)>,
}

/// What [`Resources::branch`] did for one environment's link (no `Debug`: a branch's variables
/// are its credentials).
pub enum Branch {
    /// A branch of its own: its variables and what deletes it.
    Made(Minted),
    /// The project's previews leave the resource out (why, for the environment's log): the
    /// environment gets no copy of it, never production's.
    LeftOut(String),
}

/// Credentials a link made for itself: its variables, and what revoking them needs.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Minted {
    pub vars: Vec<(String, String)>,
    pub kept: String,
}

/// A followed copy's source as the linked database's server dials it
/// ([`Resources::copy_subscribe`]): libpq's parts, the password among them. `hostaddr` is the
/// address roll checked (empty for one of roll's own databases, or where the operator allows
/// private ones). Its `Debug` shows none of it.
#[derive(Clone, PartialEq)]
pub struct FollowSource {
    pub host: String,
    pub hostaddr: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub sslmode: String,
    pub channel_binding: String,
    pub options: String,
    /// The operator allows private addresses (`ROLL_APPS_ALLOW_PRIVATE`, local development): the
    /// relay out may forward to one.
    pub allow_private: bool,
}

impl std::fmt::Debug for FollowSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FollowSource(<redacted>)")
    }
}

/// What a cutover's sequences came to ([`Resources::copy_sequences`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SequencesSet {
    pub set: u64,
    /// Those of that name a superuser owns, left as they are.
    pub skipped: u64,
    /// Up to three of them (`schema.name`).
    pub skipped_names: Vec<String>,
}

/// A followed copy's subscription as the linked database reads it ([`Resources::copy_subscription`]).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize)]
pub struct Subscription {
    pub enabled: bool,
    /// Its apply worker runs (it's connected to the source, or trying to).
    pub worker: bool,
    /// The last position it received from the source (keepalives carry the source's position).
    pub received_lsn: Option<String>,
    /// The last position it applied and told the source about.
    pub applied_lsn: Option<String>,
    /// The bytes between the two.
    pub behind_bytes: Option<i64>,
    /// When it last heard from the source (Unix ms).
    pub last_message_at: Option<i64>,
    /// Errors applying a change (a row that broke a constraint, a table it doesn't have).
    pub apply_errors: i64,
}

/// A data copy's own login ([`Resources::copy_login`]). Its `Debug` never shows the URL.
#[derive(Clone)]
pub struct CopyLogin {
    /// The database's URL with the copy's role, as rolld reaches it.
    pub url: String,
    /// What ends it again.
    pub kept: String,
    /// The image whose client tools match the server (the official `postgres` at its major
    /// version), pinned by digest, when the product knows it.
    pub image: Option<String>,
}

impl std::fmt::Debug for CopyLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CopyLogin").field("url", &"<redacted>").field("image", &self.image).finish()
    }
}

/// roll apps' use of a `roll://` reference as a data copy's source (`SecretSource::use_once`): read
/// for that one copy as whoever asked, kept by nothing, and given only to the copy's container.
pub const DATA_COPY_USE: &str = "apps.datacopy";

/// What [`Resources::rotate`] did: `kept` is what [`Resources::unlink`] takes to end what logged
/// in with the old credential, once nothing runs with it; `undo` puts the old one back (it holds
/// it: kept in memory only, never stored or printed).
pub struct Rotated {
    pub kept: String,
    pub undo: String,
}

/// What [`Resources::pg_read`] answered: one statement's columns and rows (a null is `None`), and
/// whether rows past its bounds were left out. No `Debug`: rows are data.
#[derive(Default)]
pub struct PgRows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Option<String>>>,
    pub cut: bool,
}

/// No data products on this node: links can't be made.
pub struct NoResources;

#[async_trait]
impl Resources for NoResources {
    async fn link_vars(&self, kind: LinkKind, _ref: &str) -> anyhow::Result<Vec<(String, String)>> {
        anyhow::bail!("roll {} isn't on this node", kind.as_str())
    }
}

/// Certificates for custom domains (docs/apps/README.md, "Networking"), one of three by
/// configuration: none ([`NoTls`]: `tls` is `none`), the edge's own over ACME HTTP-01 on a node
/// alone ([`EdgeTls`]: the edge reads the active domains and reports back through
/// `Apps::set_domain_tls`), or Cloudflare for SaaS custom hostnames on the fleet (adapted in
/// rolld). Only hostnames roll apps has accepted and stored reach it.
#[async_trait]
pub trait DomainTls: Send + Sync {
    /// Whether custom domains get certificates here at all.
    fn issues(&self) -> bool {
        true
    }
    /// Whether it can issue a wildcard's (DNS-01; HTTP-01 can't). Where it issues and can't, a
    /// wildcard domain is refused rather than left pending.
    fn wildcards(&self) -> bool {
        false
    }
    /// Make sure the provider knows `host` (creating it there if it doesn't), and say where its
    /// certificate is: `None` when the issuer reports that itself.
    async fn ensure(&self, _host: &str) -> anyhow::Result<Option<(TlsStatus, Option<String>)>> {
        Ok(None)
    }
    /// `host` is no longer a domain here.
    async fn remove(&self, _host: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// No certificates for custom domains (a node without the edge, serving plain HTTP).
pub struct NoTls;

#[async_trait]
impl DomainTls for NoTls {
    fn issues(&self) -> bool {
        false
    }
}

/// The edge issues and reports: it follows the active domains on its own.
pub struct EdgeTls;

#[async_trait]
impl DomainTls for EdgeTls {}

/// DNS lookups for verifying custom domains.
#[async_trait]
pub trait Resolver: Send + Sync {
    async fn cname(&self, host: &str) -> Vec<String>;
    async fn txt(&self, host: &str) -> Vec<String>;
    /// Its A and AAAA records: what a name answers with instead of a CNAME (a proxy in front of
    /// it, an apex), to say so. None known: empty.
    async fn addresses(&self, _host: &str) -> Vec<String> {
        Vec::new()
    }
    /// The PTR names a reverse name (`1.2.0.192.in-addr.arpa`) answers with: verifying a
    /// crawler's address ([`crate::bots`]).
    async fn ptr(&self, _name: &str) -> Vec<String> {
        Vec::new()
    }
}

/// DNS over HTTPS (RFC 8484's JSON form, as Cloudflare and Google serve it): no resolver
/// library, and the answer isn't the node's own (possibly stale) cache.
pub struct Doh {
    url: String,
    client: reqwest::Client,
}

impl Doh {
    pub fn new(url: &str) -> Doh {
        let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(5)).redirect(reqwest::redirect::Policy::none()).build().expect("a client");
        Doh { url: url.to_string(), client }
    }

    async fn query(&self, host: &str, kind: &str) -> Vec<String> {
        let url = format!("{}?name={}&type={kind}", self.url, percent_encoding::utf8_percent_encode(host, percent_encoding::NON_ALPHANUMERIC));
        let resp = self.client.get(url).header("accept", "application/dns-json").send().await;
        let Ok(resp) = resp else { return Vec::new() };
        let Ok(v) = resp.json::<serde_json::Value>().await else { return Vec::new() };
        let code = match kind {
            "CNAME" => 5,
            "A" => 1,
            "AAAA" => 28,
            "PTR" => 12,
            _ => 16,
        };
        v["Answer"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|r| r["type"].as_i64() == Some(code))
                    .filter_map(|r| r["data"].as_str())
                    .map(|d| d.trim_matches('"').trim_end_matches('.').to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[async_trait]
impl Resolver for Doh {
    async fn cname(&self, host: &str) -> Vec<String> {
        self.query(host, "CNAME").await
    }

    async fn txt(&self, host: &str) -> Vec<String> {
        self.query(host, "TXT").await
    }

    async fn addresses(&self, host: &str) -> Vec<String> {
        let mut v = self.query(host, "A").await;
        v.extend(self.query(host, "AAAA").await);
        v
    }

    async fn ptr(&self, name: &str) -> Vec<String> {
        self.query(name, "PTR").await
    }
}

/// Answers from a table, for tests.
#[derive(Default)]
pub struct StaticDns(pub parking_lot::Mutex<Vec<(String, &'static str, String)>>);

impl StaticDns {
    pub fn add(&self, host: &str, kind: &'static str, value: &str) {
        self.0.lock().push((host.to_string(), kind, value.to_string()));
    }

    fn find(&self, host: &str, kind: &str) -> Vec<String> {
        self.0.lock().iter().filter(|(h, k, _)| h == host && *k == kind).map(|(_, _, v)| v.clone()).collect()
    }
}

#[async_trait]
impl Resolver for StaticDns {
    async fn cname(&self, host: &str) -> Vec<String> {
        self.find(host, "CNAME")
    }

    async fn txt(&self, host: &str) -> Vec<String> {
        self.find(host, "TXT")
    }

    async fn addresses(&self, host: &str) -> Vec<String> {
        let mut v = self.find(host, "A");
        v.extend(self.find(host, "AAAA"));
        v
    }

    async fn ptr(&self, name: &str) -> Vec<String> {
        self.find(name, "PTR")
    }
}
