//! `roll secrets …` and `roll run` (docs/secrets.md, "Consumption"): a project's secrets and
//! environment variables, and a command run with them in its environment, without files.

mod leases;
mod agent_template;
mod local_agent;
mod mount;
mod vm_login;
mod repo;
pub(crate) mod seen;
#[cfg(windows)]
pub mod service;

use crate::login::RollAuth as _;
use crate::Api;
use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use reqwest::Method;
use serde_json::{Value, json};
use std::io::Read;

/// Which project, environment and folder: flags, then `ROLL_PROJECT`, `ROLL_ENV` and
/// `ROLL_SECRETS_PATH`, then what `roll secrets setup` remembered for this directory or a parent,
/// then the repo's `roll.toml` `[secrets]` once approved (never a protected environment), then
/// `development` and `/`. A scoped token implies its project.
#[derive(Args, Clone, Debug)]
pub struct AtArgs {
    /// The workspace project: a name or a `prj_…` id.
    #[arg(short, long, env = "ROLL_PROJECT", global = true)]
    pub project: Option<String>,
    /// The environment's slug (default: this directory's, else development).
    #[arg(short, long = "env", env = "ROLL_ENV", global = true)]
    pub env: Option<String>,
    /// The folder (default: this directory's, else /).
    #[arg(long, env = "ROLL_SECRETS_PATH", global = true)]
    pub path: Option<String>,
}

/// Where a choice came from, for `doctor` and the refusals.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Flag,
    Var,
    Setup,
    Repo,
    Default,
}

/// [`AtArgs`] with the directory's defaults filled in.
#[derive(Clone, Debug)]
pub struct At {
    pub project: Option<String>,
    pub env: String,
    pub path: String,
    /// Where each came from (a project of `None`: the token's own).
    pub from: (Option<Source>, Source, Source),
    /// The project as the person's setup names it.
    pub label: Option<String>,
    /// The repo's `[secrets]`, if the nearest `roll.toml` has one.
    pub repo: Option<RepoSeen>,
}

/// The repo's table as this command saw it.
#[derive(Clone, Debug)]
pub struct RepoSeen {
    pub found: repo::Found,
    pub approval: Approval,
    /// It would have filled something in that nothing above it did.
    pub wanted: bool,
    /// The branch pattern that chose the environment.
    pub pattern: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    Approved,
    Unapproved,
    /// Approved once; the table has changed since.
    Changed(repo::Table),
}

impl AtArgs {
    pub fn resolve(&self) -> At {
        let cwd = std::env::current_dir().ok();
        let own = cwd.as_deref().and_then(setup::nearest);
        // A flag and its variable fill the same field: the variable's when they agree.
        let given = |v: &Option<String>, var: &str| v.clone().map(|v| {
            let from = if std::env::var(var).ok().as_deref() == Some(v.as_str()) { Source::Var } else { Source::Flag };
            (v, from)
        });
        let or_own = |g: Option<(String, Source)>, o: Option<String>| g.or_else(|| o.map(|v| (v, Source::Setup)));
        let mut project = or_own(given(&self.project, "ROLL_PROJECT"), own.as_ref().map(|o| o.project.clone()));
        let mut env = or_own(given(&self.env, "ROLL_ENV"), own.as_ref().map(|o| o.env.clone()));
        let mut path = or_own(given(&self.path, "ROLL_SECRETS_PATH"), own.as_ref().map(|o| o.path.clone()));
        let label = match &project {
            Some((_, Source::Setup)) => own.as_ref().map(|o| o.name.clone()),
            Some((p, _)) => Some(p.clone()),
            None => None,
        };
        let repo = cwd.as_deref().and_then(repo::nearest).map(|found| {
            let approval = setup::approval(&found);
            let t = &found.table;
            // The table speaks for the project it names: given another one, none of it applies.
            let other = matches!((&project, &t.project), (Some((p, _)), Some(named)) if p != named);
            let wanted = !other && ((project.is_none() && t.project.is_some()) || (env.is_none() && (t.environment.is_some() || !t.branches.is_empty())) || (path.is_none() && t.path.is_some()));
            let mut pattern = None;
            if wanted && approval == Approval::Approved {
                if project.is_none() {
                    project = t.project.clone().map(|p| (p, Source::Repo));
                }
                if env.is_none() {
                    let branch = if t.branches.is_empty() { None } else { repo::branch(&found.dir) };
                    if let Some((e, p)) = t.environment_for(branch.as_deref()) {
                        env = Some((e, Source::Repo));
                        pattern = p;
                    }
                }
                if path.is_none() {
                    path = t.path.clone().map(|p| (p, Source::Repo));
                }
            }
            RepoSeen { found, approval, wanted, pattern }
        });
        let label = label.or_else(|| project.as_ref().map(|p| p.0.clone()));
        let (env, env_from) = env.unwrap_or_else(|| ("development".into(), Source::Default));
        let (path, path_from) = path.unwrap_or_else(|| ("/".into(), Source::Default));
        At { from: (project.as_ref().map(|p| p.1), env_from, path_from), project: project.map(|p| p.0), env, path, label, repo }
    }
}

impl At {
    /// What the repo suggests and why it isn't used, when it would have been: on stderr.
    pub fn hint(&self) {
        let Some(r) = self.repo.as_ref().filter(|r| r.wanted || (!r.found.ignored.is_empty() && r.found.table.is_empty())) else { return };
        let file = r.found.shown();
        for why in &r.found.ignored {
            eprintln!("roll: {file} [secrets]: {why}; ignored");
        }
        if !r.wanted {
            return;
        }
        match &r.approval {
            Approval::Approved => {}
            Approval::Unapproved => eprintln!("roll: {file} suggests {}, but it isn't used until you approve it: roll secrets setup (in a script: roll secrets setup --approve)", r.found.table.describe()),
            Approval::Changed(was) => eprintln!("roll: {file}'s [secrets] changed since you approved it (it was: {}; now: {}), so it isn't used until you approve it again: roll secrets setup (in a script: roll secrets setup --approve)", was.describe(), r.found.table.describe()),
        }
    }

    /// `-e production`, `ROLL_ENV`, `your setup`, `roll.toml (branch release/*)`, `the default`.
    fn said(&self, which: usize) -> String {
        let flags = [("-p", "ROLL_PROJECT"), ("-e", "ROLL_ENV"), ("--path", "ROLL_SECRETS_PATH")];
        let from = match which {
            0 => match self.from.0 {
                Some(s) => s,
                None => return "the token".into(),
            },
            1 => self.from.1,
            _ => self.from.2,
        };
        match from {
            Source::Flag => flags[which].0.into(),
            Source::Var => flags[which].1.into(),
            Source::Setup => "your setup".into(),
            Source::Repo => match (which, self.repo.as_ref().and_then(|r| r.pattern.as_deref())) {
                (1, Some(p)) => format!("roll.toml (branch {p})"),
                _ => "roll.toml".into(),
            },
            Source::Default => "the default".into(),
        }
    }
}

/// The environment's answer says whether it's protected; one the repo chose that is (or that may
/// read a protected base) is refused: `-e`, `ROLL_ENV` or the person's own setup only.
async fn refuse_protected(api: &Api, project: &str, at: &At) -> anyhow::Result<()> {
    if at.from.1 != Source::Repo {
        return Ok(());
    }
    let e = api.get(&format!("/v1/secrets/projects/{}/environments/{}", enc(project), enc(&at.env))).await.with_context(|| format!("checking whether {} (from roll.toml) is protected", at.env))?;
    match repo_refusal(project, at, &e) {
        Some(why) => bail!("{why}"),
        None => Ok(()),
    }
}

/// Why a repo can't choose `at`'s environment, as `e` (its record) is now: it's protected.
fn repo_refusal(project: &str, at: &At, e: &Value) -> Option<String> {
    if at.from.1 != Source::Repo || !(e["protected"] == true || e["trusted"] == true) {
        return None;
    }
    let by = at.repo.as_ref().and_then(|r| r.pattern.as_deref()).map(|p| format!(" for branch {p}")).unwrap_or_default();
    Some(format!(
        "roll.toml's [secrets] chooses {env}{by}, which is protected: a repo never chooses a protected environment, even approved. Choose it yourself: -e {env}, ROLL_ENV={env}, or roll secrets setup -p {} -e {env}",
        at.label.as_deref().unwrap_or(project),
        env = at.env
    ))
}

/// Resolve, say what the repo suggests when it isn't used, find the project, and refuse a
/// protected environment the repo chose.
async fn locate(api: &Api, args: &AtArgs) -> anyhow::Result<(At, String)> {
    let at = args.resolve();
    at.hint();
    let id = project(api, at.project.as_deref()).await?;
    refuse_protected(api, &id, &at).await?;
    Ok((at, id))
}

/// What `roll secrets setup` remembers per directory, in `~/.config/roll/secrets.json` (the
/// user's own config, never the repo: like `doppler setup`). Each key is a directory, except
/// `approved`: the repo tables the person approved, by the directory of their `roll.toml`.
mod setup {
    use super::{Approval, repo};
    use serde::{Deserialize, Serialize};
    use serde_json::Value;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    const APPROVED: &str = "approved";

    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct Dir {
        pub project: String,
        pub name: String,
        pub env: String,
        pub path: String,
        /// `roll run`'s `--fallback` file here (`setup --fallback`), when its project, environment
        /// and folder are all this setup's.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub fallback: Option<PathBuf>,
    }

    /// An approved table: its hash, when, and the table itself (to say what changed).
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct Approved {
        pub sha256: String,
        pub at: String,
        pub table: repo::Table,
    }

    #[derive(Default)]
    pub struct File {
        pub dirs: BTreeMap<String, Dir>,
        pub approved: BTreeMap<String, Approved>,
        /// Entries this version doesn't know, kept as they are.
        other: serde_json::Map<String, Value>,
    }

    fn file() -> Option<PathBuf> {
        Some(crate::sys::config_base().ok()?.join("roll").join("secrets.json"))
    }

    pub fn load() -> File {
        let all: serde_json::Map<String, Value> = file().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut out = File::default();
        for (k, v) in all {
            if k == APPROVED {
                out.approved = v.as_object().into_iter().flatten().filter_map(|(d, a)| Some((d.clone(), serde_json::from_value(a.clone()).ok()?))).collect();
            } else if let Ok(d) = serde_json::from_value::<Dir>(v.clone()) {
                out.dirs.insert(k, d);
            } else {
                out.other.insert(k, v);
            }
        }
        out
    }

    pub fn save(all: &File) -> anyhow::Result<PathBuf> {
        let f = file().ok_or_else(|| anyhow::anyhow!("no HOME to keep the setup in"))?;
        std::fs::create_dir_all(f.parent().expect("a parent"))?;
        let mut out = all.other.clone();
        for (k, d) in &all.dirs {
            out.insert(k.clone(), serde_json::to_value(d)?);
        }
        if !all.approved.is_empty() {
            out.insert(APPROVED.into(), serde_json::to_value(&all.approved)?);
        }
        std::fs::write(&f, serde_json::to_string_pretty(&out)? + "\n")?;
        Ok(f)
    }

    /// Where `setup --fallback` with no file keeps `dir`'s: in the user's config, one file per
    /// directory (never the repo).
    pub fn fallback_file(dir: &Path) -> Option<PathBuf> {
        use roll_crypto::sha2::Digest as _;
        let id: String = roll_crypto::sha2::Sha256::digest(dir.to_string_lossy().as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
        Some(file()?.with_file_name("fallback").join(format!("{id}.fallback")))
    }

    /// The setup of `dir` or its nearest parent that has one, and the directory it's for.
    pub fn nearest(dir: &Path) -> Option<Dir> {
        let all = load();
        dir.ancestors().find_map(|d| all.dirs.get(&d.to_string_lossy().to_string()).cloned())
    }

    /// Whether the person approved exactly this table for its directory.
    pub fn approval(found: &repo::Found) -> Approval {
        match load().approved.get(&found.dir.to_string_lossy().to_string()) {
            None => Approval::Unapproved,
            Some(a) if a.sha256 == found.table.digest() => Approval::Approved,
            Some(a) => Approval::Changed(a.table.clone()),
        }
    }
}

#[derive(Subcommand)]
pub enum Secrets {
    /// Remember the project, environment and folder for this directory (and the ones under it),
    /// so `roll run -- <cmd>` needs no flags here. With no flags in a terminal: approve what the
    /// repo's roll.toml `[secrets]` suggests, or pick from the projects and environments you can see.
    Setup {
        /// Show what applies here.
        #[arg(long)]
        show: bool,
        /// Forget this directory's setup (and its approval of the repo's table).
        #[arg(long, conflicts_with = "show")]
        clear: bool,
        /// Approve the nearest roll.toml's `[secrets]` for its directory, as it is now (a changed
        /// table asks again).
        #[arg(long, conflicts_with_all = ["show", "clear"])]
        approve: bool,
        /// Create the project `-p` names when there's none (a terminal asks instead).
        #[arg(long, conflicts_with_all = ["show", "clear", "approve"])]
        create: bool,
        /// `roll run` here keeps a fallback for outages without being asked (as `--fallback FILE`
        /// does; `roll run --no-fallback` skips it once): in FILE, else a file of this directory's
        /// in your config. Alone, it's added to this directory's setup.
        #[arg(long, num_args = 0..=1, value_name = "FILE", conflicts_with_all = ["show", "clear", "approve"])]
        fallback: Option<Option<std::path::PathBuf>>,
    },
    /// List a folder's secrets (values masked; `--reveal` to show them).
    #[command(alias = "list")]
    Ls {
        #[arg(long)]
        reveal: bool,
    },
    /// Print a secret's value (references resolved; `--raw` for the stored text).
    Get {
        key: String,
        #[arg(long)]
        raw: bool,
    },
    /// Print a TOTP key's current one-time code and the seconds it has left; `totp verify KEY`
    /// checks a code from stdin against it instead.
    #[command(args_conflicts_with_subcommands = true)]
    Totp {
        #[command(subcommand)]
        cmd: Option<TotpCmd>,
        key: Option<String>,
        /// When fewer than 5 seconds are left, wait for the next code.
        #[arg(long)]
        wait: bool,
    },
    /// Set secrets: `KEY=VALUE…`, or one `KEY` with the value on stdin.
    Set {
        #[arg(required = true)]
        pairs: Vec<String>,
        #[arg(long)]
        comment: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// A value of your own that replaces the shared one for you only, wherever you read as
        /// yourself: here after `roll login`, and in the dashboard. A token in `ROLL_TOKEN`
        /// (`rlt_…`) isn't a person and can't set one.
        #[arg(long)]
        personal: bool,
        /// Make each KEY a fresh random value, made here: what the key's password policy asks if
        /// it has one (`roll secrets required`), else LENGTH (default 48) letters and digits:
        /// `roll secrets set SESSION_SECRET --generate`.
        #[arg(long, value_name = "LENGTH", num_args = 0..=1)]
        generate: Option<Option<usize>>,
        /// Open a change request instead of writing (protected environments).
        #[arg(long)]
        request: bool,
        #[arg(short, long)]
        message: Option<String>,
        /// When the value stops working outside roll: a date (2027-03-31), RFC 3339, how long from
        /// now (90d), or `never`. Insights flag it and reminders announce it two weeks ahead.
        #[arg(long, value_name = "WHEN")]
        expires: Option<String>,
    },
    /// Date when keys' values stop working outside roll (a vendor's key, a certificate), keeping
    /// the values: `roll secrets expire STRIPE_KEY --on 2027-03-31` (or `90d`, or `never`).
    Expire {
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(long, value_name = "WHEN")]
        on: String,
        #[arg(long)]
        request: bool,
    },
    /// Let one of roll's own uses read keys once, sensitive ones too, for its fixed host:
    /// `roll secrets allow-use apps.dns CF_TOKEN` (roll apps writing a domain's records at
    /// Cloudflare; `apps.dnsdigitalocean` for a DigitalOcean token: a use is one host). Adds the
    /// tag `use-apps-dns` (`use-apps-dnsdigitalocean`); only an admin of the folder may. `--off`
    /// takes it away.
    AllowUse {
        /// The use: `apps.dns` (Cloudflare) or `apps.dnsdigitalocean`.
        #[arg(value_name = "USE")]
        use_id: String,
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(long)]
        off: bool,
        #[arg(long)]
        request: bool,
    },
    /// Delete secrets.
    #[command(alias = "delete")]
    Rm {
        #[arg(required = true)]
        keys: Vec<String>,
        #[arg(long)]
        request: bool,
    },
    /// Edit the folder as a `.env` file in `$EDITOR`; saving applies what changed as one change
    /// (removed keys are deleted). Linked keys aren't in the file.
    Edit {
        #[arg(long)]
        request: bool,
    },
    /// Import a `.env` or JSON file (`-` for stdin) as one change. JSON is an object of
    /// `KEY: value` or an array of `{key, value}` (Infisical's and Doppler's exports).
    Import {
        /// A .env or JSON file (`-`: stdin); or `--from` another manager.
        #[arg(required_unless_present = "from")]
        file: Option<String>,
        /// Read it from another manager, signed in as you are there. From its API with your token
        /// in its usual variable: doppler (`DOPPLER_TOKEN`), vault (`VAULT_ADDR`, `VAULT_TOKEN`),
        /// infisical (`INFISICAL_TOKEN`). Through its own CLI: aws (Secrets Manager),
        /// aws-parameter-store, 1password (`op`), bitwarden (`bws`), gcp (`gcloud`), azure (`az`),
        /// akeyless.
        #[arg(long, conflicts_with = "file", requires = "source")]
        from: Option<String>,
        /// What to read there: doppler `project/config`, vault `mount/path` (KV v2), infisical
        /// `workspace-id/environment[/path]`, aws a name prefix (`prod/app/`),
        /// aws-parameter-store and akeyless a path (`/prod/app`), 1password `VAULT` or
        /// `VAULT/ITEM`, bitwarden a project id, gcp `PROJECT[/PREFIX]`, azure a vault's name.
        /// With `--map`, the part before the mapped name; with `--all-environments`, the project.
        #[arg(long)]
        source: Option<String>,
        /// Several environments at once: `dev=development,prd=production` reads `<source>/dev`
        /// into development, and so on (one change each). With `--all-environments`, where the
        /// ones named go instead of the roll environment of their own name.
        #[arg(long, value_delimiter = ',', requires = "from")]
        map: Vec<String>,
        /// Doppler and Infisical: every environment (Doppler config) the project lists, each into
        /// its `--map` entry or the roll environment of its own name (`dev_api` → `dev-api`).
        #[arg(long, requires = "from")]
        all_environments: bool,
        /// Create the roll environments a Doppler or Infisical import goes into that don't exist
        /// (without it, a missing one stops the import before anything is written).
        #[arg(long, requires = "from")]
        create_environments: bool,
        /// Vault and Infisical: every folder under the path, each into its own folder (`app/db`
        /// → `/db`), one change per folder.
        #[arg(long, requires = "from")]
        recursive: bool,
        /// Replace keys that exist (default: only add new ones).
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        request: bool,
        /// Print the folders and keys it would import (never a value), and import nothing.
        #[arg(long, requires = "from")]
        dry_run: bool,
        /// Check the copy after an import: read the source as an import would and compare it
        /// with the environment by fingerprint, writing nothing. Prints, by name only, the keys
        /// missing here, the ones whose value differs, and the ones only here; fails when a key
        /// is missing or differs.
        #[arg(long, requires = "from", conflicts_with_all = ["dry_run", "overwrite", "request", "sensitive", "create_environments"])]
        check: bool,
        /// Tag what the source keeps secret `sensitive` (for good: no person or token reads it
        /// back): Parameter Store's SecureStrings, 1Password's concealed fields, every value of
        /// the other managers.
        #[arg(long, requires = "from")]
        sensitive: bool,
    },
    /// Fill `${KEY}` in a config file (`-`: stdin) from the environment; a key that isn't set fails.
    /// `\${KEY}` stays as written. Prints it, or writes `--out` (0600).
    Render {
        file: String,
        #[arg(long)]
        out: Option<String>,
        /// Keep running: write `--out` again when the environment changes (checked every
        /// `--interval` seconds), renewing dynamic credentials' leases meanwhile.
        #[arg(long, requires = "out")]
        watch: bool,
        #[arg(long, default_value_t = 5, requires = "watch")]
        interval: u64,
        /// With --watch: a command run (through `sh -c`) after each new file, such as a reload.
        #[arg(long, requires = "watch", value_name = "COMMAND")]
        exec: Option<String>,
    },
    /// Every finding in every environment, worst first: leaked, expired, missing, exposed, weak,
    /// expiring, stale, unread. Fails on an open one at `--fail-on`'s level or worse (serious:
    /// leaked, decoy used, expired, missing, exposed, in the browser); dismissed ones never fail.
    Health {
        /// Every project you can read, not only this one.
        #[arg(long, conflicts_with = "code")]
        all: bool,
        /// Also the keys no repository on the project's canvas mentions (roll code's search).
        #[arg(long)]
        code: bool,
        /// Fail on an open finding at this level or worse: critical (leaked, decoy used), serious
        /// (the default; also expired, missing, exposed, in the browser), warning (any), or never.
        /// With --json it fails only when this is given.
        #[arg(long, value_name = "LEVEL", value_parser = ["critical", "serious", "warning", "never"])]
        fail_on: Option<String>,
    },
    /// Say a finding on Health isn't to fix, with a reason (audited): it stays listed, marked
    /// dismissed, and stops counting. A leak's holds for the value that leaked. `--reopen` takes it
    /// back. `--env` and `--path` name the finding's environment and folder (no `--env`: one of
    /// the project's own, such as a public repository's).
    Dismiss {
        /// The finding's issue, as `roll secrets health` lists it (leaked, exposed, stale…).
        issue: String,
        /// Its key (what health lists in the key column).
        key: String,
        /// revoked (revoked where it was issued), false_positive, used_in_tests or wont_fix.
        #[arg(long, value_parser = ["revoked", "false_positive", "used_in_tests", "wont_fix"], required_unless_present = "reopen")]
        reason: Option<String>,
        /// Why, in a line, for the audit log.
        #[arg(long, default_value = "")]
        comment: String,
        /// Take a dismissal back: the finding counts again.
        #[arg(long, conflicts_with_all = ["reason", "comment"])]
        reopen: bool,
    },
    /// Every managed credential roll issues and rotates: its environment, keys, resource,
    /// schedule, next due date, and why its last scheduled rotation failed. Fails when one is
    /// failing.
    Rotations {
        /// Rotate, in this run, every one due within this many days or failing (an operator's
        /// maintenance window); reports each, and fails if one does.
        #[arg(long, value_name = "DAYS")]
        rotate_due: Option<u64>,
    },
    /// Check this machine's setup: the token and who it is, this directory's project and
    /// environment, the folder's keys against `.env.example`, staged files for values. Fails if a
    /// check does.
    Doctor,
    /// The keys a template (`.env.example`) names that the environment doesn't have, without
    /// reading a value; fails when one is missing (`--strict`: also when it has keys the template
    /// doesn't name).
    Check {
        #[arg(default_value = ".env.example")]
        template: String,
        #[arg(long)]
        strict: bool,
    },
    /// Look for this project's values in files (a directory is walked; `--staged`: what `git
    /// commit` would record, for a pre-commit hook). Says where, never the value; fails if found.
    /// Also lists credentials roll secrets doesn't hold yet (AWS, GitHub, Stripe… keys; not
    /// placeholders, not what `.roll/secrets-allow` allows); `--staged` refuses on one.
    Scan {
        paths: Vec<String>,
        #[arg(long, conflicts_with = "paths")]
        staged: bool,
        /// With `--staged`: commit credentials roll secrets doesn't hold anyway.
        #[arg(long)]
        allow_unstored: bool,
        /// Move one credential roll secrets doesn't hold into the environment as a new key
        /// (default: a name from its variable or kind) and print what to replace it with.
        #[arg(long, value_name = "[KEY=]FILE:LINE", conflicts_with_all = ["paths", "staged"])]
        store: Option<String>,
        /// A git server's pre-receive hook: read `old new ref` lines on stdin and refuse a push
        /// whose new commits add a value of the project. A scan-only token (`tokens create
        /// --scan-only`) is enough. `git push -o breakglass` lets one through, audited with the
        /// pusher, when the project's `roll secrets breakglass` list allows it; a value it lets
        /// through is a leak (reported, and rotated where `leaks.rotate` is managed).
        #[arg(long, conflicts_with_all = ["paths", "staged", "store", "allow_unstored"])]
        pre_receive: bool,
        /// With --pre-receive: how long it may take (`4s`, `1500ms`; default 4s, inside GitHub
        /// Enterprise Server's 5 s).
        #[arg(long, value_name = "DURATION", requires = "pre_receive")]
        budget: Option<String>,
        /// With --pre-receive: let a push through when the scan can't finish (the budget ran out,
        /// the push is too big, roll didn't answer). Default: refuse it. A value found is always
        /// refused.
        #[arg(long, requires = "pre_receive")]
        fail_open: bool,
        /// With --pre-receive: let a breakglass push through when roll can't be reached to record
        /// it (it then goes through unrecorded). Default: refuse it.
        #[arg(long, requires = "pre_receive")]
        breakglass_unrecorded: bool,
    },
    /// Pull the environment's folder into Kubernetes with External Secrets Operator: makes a token
    /// for it and prints the token's Secret, a SecretStore and an ExternalSecret (`| kubectl apply -f -`).
    Kubernetes {
        /// The Secret ESO writes, and the prefix of the others (default: the environment's).
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        namespace: Option<String>,
        /// How often ESO reads again (each read is audited).
        #[arg(long, default_value = "1h")]
        refresh: String,
        /// roll's URL as the cluster reaches it (default: this CLI's).
        #[arg(long)]
        url: Option<String>,
        /// Days until the token expires.
        #[arg(long)]
        ttl_days: Option<i64>,
    },
    /// Who and what can read this folder's values (or one key's): tokens and identities that reach
    /// it, untrusted code, syncs, shares and imports, and who read it in 30 days. A project admin's.
    /// `--cut-off` cuts all of it at once (an incident): tokens and identities' logins revoked,
    /// identities disabled, leases ended, shares expired, syncs paused.
    Reach {
        key: Option<String>,
        /// Cut off everything listed (asks first unless --yes).
        #[arg(long, requires = "why")]
        cut_off: bool,
        /// Why (the incident): on every revoked token and in the audit log.
        #[arg(long)]
        why: Option<String>,
        /// With --cut-off: also freeze the folder (reads answer 423 to all but its admins).
        #[arg(long, requires = "cut_off")]
        freeze: bool,
        /// Don't ask before cutting off.
        #[arg(long)]
        yes: bool,
        /// Lift the folder's freeze.
        #[arg(long, conflicts_with = "cut_off")]
        unfreeze: bool,
    },
    /// Print the resolved values: dotenv, json, shell, yaml, docker (`--env-file`) or kubernetes (a Secret manifest).
    /// shell and dotenv leave out a name that steers this machine's programs, as `roll run` does.
    Export {
        #[arg(long, default_value = "dotenv")]
        format: String,
        /// kubernetes: the Secret's name (default: the environment's).
        #[arg(long)]
        name: Option<String>,
        /// kubernetes: its namespace.
        #[arg(long)]
        namespace: Option<String>,
        /// The folder's own values as they were after this change (as written then).
        #[arg(long, value_name = "SEQ", conflicts_with = "at")]
        change: Option<i64>,
        /// ...or at this time (RFC 3339, unix seconds, or how long ago: 2h).
        #[arg(long, value_name = "TIME")]
        at: Option<String>,
        /// shell and dotenv: print this value although its name steers this machine's programs
        /// (`PATH`, `NODE_OPTIONS`…, as `roll run --allow`); repeat it.
        #[arg(long = "allow", value_name = "NAME", num_args = 1)]
        allow: Vec<String>,
    },
    /// Environments: list, add, rename, delete, order, protect.
    #[command(subcommand, alias = "env")]
    Envs(Envs),
    /// The environment's changes, or one key's versions.
    History { key: Option<String> },
    /// Bring the environment back to a change (`--to 12`) or a time (`--at 2h`, RFC 3339).
    Rollback {
        #[arg(long)]
        to: Option<i64>,
        #[arg(long, conflicts_with = "to")]
        at: Option<String>,
    },
    /// Compare two environments' folder (values never shown).
    Diff {
        /// The environment to compare from (`--from staging --to production`).
        #[arg(long, requires = "to", conflicts_with = "file")]
        from: Option<String>,
        /// The environment to compare with.
        #[arg(long, requires = "from")]
        to: Option<String>,
        /// Also list the keys that match.
        #[arg(long, requires = "from")]
        all: bool,
        /// A local copy (`.env` or JSON) against this environment: the keys it adds, changes and
        /// lacks, by name (values compared on the server by fingerprint, never printed).
        #[arg(long, required_unless_present = "from")]
        file: Option<String>,
    },
    /// Copy keys from one environment to another (default: every key that differs, except those
    /// that differ by design: the target's own linked credentials, links, and names that say
    /// credential or address). Lists what it adds and overwrites, then asks.
    Promote {
        #[arg(long)]
        from: String,
        #[arg(long)]
        to: String,
        keys: Vec<String>,
        /// With no keys: every key that differs, those that differ by design too.
        #[arg(long, conflicts_with = "keys")]
        all: bool,
        /// Only list what it would add and overwrite (fingerprints, never values).
        #[arg(long)]
        dry_run: bool,
        /// Promote without asking (needed where there's no terminal to ask on).
        #[arg(long, conflicts_with = "dry_run")]
        yes: bool,
    },
    /// Rotate a linked secret's credential.
    Rotate { key: String },
    /// Bind a key to hosts, for placeholders (docs/secrets.md, "Using a key without seeing it"): a
    /// sandbox or a preview that asks for them gets a placeholder, and roll's proxy swaps the value
    /// in only on the way to these hosts, only in `--header` or `--query`. An admin's.
    Bind {
        key: String,
        /// A hostname (api.stripe.com) or a one-label wildcard (*.stripe.com); repeatable.
        #[arg(long = "host", required = true, value_name = "HOST")]
        hosts: Vec<String>,
        /// The header that carries the key, `{}` where it goes.
        #[arg(long, default_value = "Authorization: Bearer {}", value_name = "TEMPLATE")]
        header: String,
        /// The query parameter that carries the key instead, as its whole value.
        #[arg(long, value_name = "NAME")]
        query: Option<String>,
        /// Untrusted code too (a fork's preview, an agent's sandbox): a sensitive key's placeholder
        /// reaches it only with this.
        #[arg(long)]
        untrusted: bool,
    },
    /// Take a key's host binding off: every placeholder of it stops working.
    Unbind { key: String },
    /// Change requests: list (the default), approve, reject, apply, close.
    Requests {
        #[command(subcommand)]
        cmd: Option<Requests>,
    },
    /// Reveal requests, where an environment makes people's reveals wait on another person's
    /// approval: list (the default), open, approve, deny.
    RevealRequests {
        #[command(subcommand)]
        cmd: Option<RevealRequests>,
    },
    /// Tokens for CI and services on this project (roll-access's `rlt_…`): list (the default),
    /// create, revoke.
    Tokens {
        #[command(subcommand)]
        cmd: Option<Tokens>,
    },
    /// Where a key is set, in every project you can read (`STRIPE_*` for a prefix). Never values.
    Find { key: String },
    /// Deleted projects whose secrets are still recoverable, or bring one back with its
    /// workspace project (its name or `prj_…` id).
    Recover { project: Option<String> },
    /// Encryption keys (encryption as a service): encrypt stdin, decrypt stdin, rotate, list.
    #[command(subcommand)]
    Transit(TransitCmd),
    /// The project's certificate authorities: list, add, print one's certificate, sign, revoke,
    /// ACME, remove.
    #[command(subcommand, alias = "ca")]
    Cas(CasCmd),
    /// The project's SSH CAs: list, add, print one's public key (for TrustedUserCAKeys), remove.
    #[command(subcommand, name = "ssh-cas")]
    SshCas(SshCasCmd),
    /// Publicly trusted certificates from Let's Encrypt, ZeroSSL or Google (ACME, dns-01 through
    /// Cloudflare, Route 53 or RFC 2136): list, add (the DNS credential on stdin), show, change, renew,
    /// revoke, remove.
    #[command(subcommand, name = "public-certs", alias = "public-cert")]
    PublicCerts(PublicCertsCmd),
    /// GCP and Azure accounts that trust roll's token for this project: list (with the issuer and
    /// subject to trust), add, remove.
    #[command(subcommand)]
    Clouds(CloudsCmd),
    /// Postgres, MySQL, Redis and MongoDB servers outside roll whose logins roll rotates or issues per lease:
    /// list, add, remove.
    #[command(subcommand)]
    Databases(DatabasesCmd),
    /// LDAP and Active Directory servers whose accounts roll rotates or makes per lease: list,
    /// add (the bind password on stdin), replace the bind password, remove.
    #[command(subcommand)]
    Directories(DirectoriesCmd),
    /// Snowflake accounts whose service user's key roll rotates, or that make a user per lease:
    /// list, add (the admin user's private key from a file), replace that key, remove.
    #[command(subcommand)]
    Snowflake(SnowflakeCmd),
    /// MongoDB Atlas projects whose two database users roll rotates in turn, or that make a user
    /// per lease, through Atlas's Admin API: list, add (the service account's secret on stdin),
    /// replace that secret, remove.
    #[command(subcommand)]
    Atlas(AtlasCmd),
    /// Gateways into private networks (docs/secrets.md, "Gateways"): list with their status, add
    /// (its token printed once), remove, and `up`: run one inside the network.
    #[command(subcommand)]
    Gateways(GatewaysCmd),
    /// Vendor credentials roll issues and revokes keys with (SendGrid, Twilio, Okta, Entra,
    /// Auth0, GitLab, OpenAI, Datadog, Cloudflare, Databricks, Confluent, SonarQube, Jenkins,
    /// Salesforce): list, add (the credential on stdin), remove.
    #[command(subcommand)]
    Saas(Box<SaasCmd>),
    /// Kubernetes clusters that issue short-lived service account tokens per lease (link kind
    /// `kubernetes`): list, add (the admin token on stdin), set where links may reach, replace the
    /// admin token, remove. Not
    /// `kubernetes`, which pulls
    /// an environment into a cluster.
    #[command(subcommand, name = "kubernetes-clusters")]
    KubernetesClusters(KubernetesClustersCmd),
    /// The project's GitHub Apps, for an installation token per lease (narrowed by the link's
    /// options.repositories and options.permissions): list, add, replace its private key, remove.
    #[command(subcommand, name = "github-apps")]
    GithubApps(GithubAppsCmd),
    /// Rotators: endpoints of your own that mint and revoke a value roll can't make itself
    /// (docs/secrets.md, "Rotators"): list, add (the URL on stdin; its signing secret printed
    /// once), update, rotate its signing secret, remove.
    #[command(subcommand)]
    Rotators(RotatorsCmd),
    /// Placeholders roll's proxy swaps for values (docs/secrets.md, "Using a key without seeing
    /// it"): list them (never a placeholder itself), revoke one, or end every one of a consumer.
    #[command(subcommand)]
    Placeholders(PlaceholdersCmd),
    /// AWS roles for dynamic AWS credentials: list, add (roll assumes it to check), remove.
    #[command(subcommand, name = "aws-roles")]
    AwsRoles(AwsRolesCmd),
    /// IAM users whose access keys roll rotates as an AWS role: list, add (roll lists its keys as
    /// the role to check), remove.
    #[command(subcommand, name = "aws-users")]
    AwsUsers(AwsUsersCmd),
    /// The project's data key: the customer-managed key wrapping it (show it, `set` a KMS key's
    /// ARN, or `rm` it: roll's deployment key alone again), and `rotate-data-key` for a new one.
    Kms {
        #[command(subcommand)]
        cmd: Option<KmsCmd>,
    },
    /// A key pair for backups: the secret key written to a file only you can read, the public key
    /// printed (give it to `backup --to`).
    Keygen {
        /// Where the secret key goes (created 0600; never overwritten).
        #[arg(long, default_value = "roll-secrets-backup.key")]
        out: std::path::PathBuf,
        /// A P-256 key (`roll-seal-v2-p256`), which a FIPS build of rolld needs; X25519 otherwise.
        /// A FIPS build of roll always makes one.
        #[arg(long)]
        p256: bool,
    },
    /// Back the project up, sealed to a public key (`keygen`): every environment, folder, value,
    /// link, import, policy and required key, the registrations links name (CAs' keys among
    /// them), identities, syncs and settings. Written to stdout or --out. `backup verify` opens one
    /// with its secret key and compares it with the project, writing nothing.
    #[command(args_conflicts_with_subcommands = true)]
    Backup {
        #[command(subcommand)]
        cmd: Option<BackupCmd>,
        /// The recipient's public key (base64url: X25519, or P-256 from `keygen --p256`). It may start with `-`.
        #[arg(long, allow_hyphen_values = true)]
        to: Option<String>,
        /// The file to write (only you can open it). An existing one is replaced only with
        /// `--force`, or when you say so at a terminal: it may be the last good backup.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        #[arg(long, requires = "out")]
        force: bool,
    },
    /// Back the project up on a schedule into one of its roll buckets, sealed to `--to`: shows the
    /// schedule with no flags, sets it with `--bucket` and `--to`, stops it with `--off`.
    #[command(name = "backup-schedule")]
    BackupSchedule {
        #[arg(long, requires = "to", conflicts_with = "off")]
        bucket: Option<String>,
        /// The recipient's public key (base64url: X25519, or P-256 from `keygen --p256`).
        #[arg(long, requires = "bucket")]
        to: Option<String>,
        /// Hours between backups (default 24).
        #[arg(long, requires = "bucket")]
        every: Option<u32>,
        /// How many to keep (default 30).
        #[arg(long, requires = "bucket")]
        keep: Option<u32>,
        #[arg(long)]
        off: bool,
    },
    /// Load a backup into this project (which has no secrets yet), opened with the secret key.
    Restore {
        file: std::path::PathBuf,
        /// The secret key file (`keygen`).
        #[arg(long)]
        key: std::path::PathBuf,
        /// Say what the restore would bring back and what stops it, writing nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Split the deployment key (`ROLL_SECRET_KEY`) or a backup's secret key into shares, any
    /// threshold of which give it back, and combine them again; or wrap the deployment key with a
    /// cloud KMS key. On this machine only: nothing goes to roll.
    #[command(subcommand)]
    Key(KeyCmd),
    /// Give a sealed node (`ROLL_SECRET_KEY_SEALED`) your share of the deployment key: read
    /// without echo (or a line on stdin), sent to the node, or to each `--node` of a fleet (every
    /// node unseals on its own). `--status` only shows how many shares each has.
    Unseal {
        #[arg(long)]
        status: bool,
        /// A node's API; repeat it for every node of a fleet (default: this CLI's API).
        #[arg(long = "node", value_name = "URL")]
        nodes: Vec<String>,
    },
    /// The folders this folder imports (its own project's, or a folder another project shares
    /// with it): list, add, rm.
    #[command(subcommand)]
    Imports(ImportsCmd),
    /// The projects this folder is shared with (they can then import it): list, add, rm.
    #[command(subcommand)]
    Exports(ExportsCmd),
    /// Keys every standard environment must set, and what their values must be: list, add, rm.
    #[command(subcommand)]
    Required(RequiredCmd),
    /// Workload identities: CI jobs and clusters log in with their own OIDC token
    /// (`ROLL_IDENTITY`), no stored token: list, add, rm.
    #[command(subcommand)]
    Identities(Identities),
    /// Decoy keys: a credential planted to be found, whose use raises `decoy_used` (admins, with
    /// the operator token: a roll token can't plant one).
    #[command(subcommand)]
    Decoy(DecoyCmd),
    /// Hand a value to someone outside roll: a link that opens once (or `--views`) and expires.
    /// The value is encrypted here; the key is only in the link.
    Share {
        /// A secret of the environment (default: the value on stdin).
        key: Option<String>,
        #[arg(long, default_value_t = 1)]
        views: i64,
        /// How long the link lives: 30m, 12h, 7d.
        #[arg(long, default_value = "24h")]
        ttl: String,
        /// What it is, for whoever opens it (never the value).
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Open a share's link (or `<id>#<key>`) and print its value; it counts as one of its opens.
    Open { link: String },
    /// Ask someone outside roll to send values in: prints a link where they paste them, sealed in
    /// their browser; they land in this folder as a change (a change request where it needs
    /// approval). No keys: list the project's requests. `roll secrets requests` is change requests.
    Request {
        /// The keys to ask for.
        keys: Vec<String>,
        /// What to send and why, shown on the page (never a value).
        #[arg(long, default_value = "")]
        note: String,
        /// How long the link lives: 30m, 12h, 7d (at most 30d).
        #[arg(long, default_value = "7d")]
        expires: String,
        /// How many times it may be answered (each answer is a change).
        #[arg(long, default_value_t = 1)]
        answers: i64,
        /// Cancel a request instead (its link stops working).
        #[arg(long, conflicts_with_all = ["keys", "note"])]
        cancel: Option<String>,
    },
    /// Pushes of an environment to outside platforms (GitHub Actions, Vercel, Cloudflare, Supabase,
    /// AWS Parameter Store, Azure App Configuration, HashiCorp Vault, webhooks): list, add, run now,
    /// remove.
    #[command(subcommand)]
    Syncs(Syncs),
    /// Streams of the audit log to a SIEM: list, add, remove.
    #[command(subcommand)]
    Sinks(Sinks),
    /// Destroy the older values of a key for good (after a leak and a rotation). Says how many
    /// and asks for the environment's name first, unless --yes.
    Purge {
        key: String,
        /// Only versions before this one (default: every version but the current one).
        #[arg(long)]
        before: Option<i64>,
        /// Don't ask (needed where there's no terminal to ask on).
        #[arg(long)]
        yes: bool,
    },
    /// How long old values are kept: a number of days, or `forever`. Shortening it asks for the
    /// project's name first, unless --yes: the next sweep destroys everything older.
    Retention {
        days: String,
        /// Don't ask (needed where there's no terminal to ask on).
        #[arg(long)]
        yes: bool,
    },
    /// Whether credentials found in code (`roll secrets scan`, roll code's notices) are checked
    /// with their providers (GitHub, Stripe, Slack, OpenAI, Anthropic; roll's own tokens looked
    /// up; an AWS key's account read from its id): `on` or `off`. An admin's; it contacts each
    /// credential's provider.
    ValidityChecks {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// What a leaked managed key does ("When a value leaks"): `managed` rotates it at once, with
    /// no grace; `off` reports it, with a Rotate button. With no argument, the current setting.
    /// Setting it is an admin's.
    Leaks {
        #[arg(value_parser = ["managed", "off"])]
        rotate: Option<String>,
    },
    /// Who may push past the project's pre-receive hooks (`git push -o breakglass`): a pusher's
    /// login through one hook's token (`alice@token:<id>`; `alice` binds to each token whose hook
    /// has named alice), `token:<id>` for every push through one hook's token, `*` for anyone;
    /// `off` for no one (the default). Without any: who may now. Setting a list again binds the
    /// bare logins it kept from before logins were bound.
    Breakglass { who: Vec<String> },
    /// When each key was last read and changed, and which are stale or unused.
    Insights {
        /// Only keys not read in the last 90 days.
        #[arg(long)]
        unused: bool,
    },
    /// The project's one-time shares (`--revoke ID` to revoke one).
    Shares {
        #[arg(long)]
        revoke: Option<String>,
    },
    /// The leases of dynamic credentials (`--renew ID`, `--revoke ID`).
    Leases {
        #[arg(long, conflicts_with = "revoke")]
        renew: Option<String>,
        #[arg(long)]
        revoke: Option<String>,
    },
    /// What happened that someone acts on, in order (never values): a leaked value, a failing
    /// rotation or sync, a request waiting. `--follow` keeps reading as more happen.
    Events {
        /// Only these kinds, comma-separated (`secret.leaked,request.*`).
        #[arg(long)]
        kinds: Option<String>,
        /// Only this environment's.
        #[arg(long)]
        env: Option<String>,
        /// After this cursor (an earlier line's seq); from the start without it, from now with `--follow`.
        #[arg(long)]
        after: Option<i64>,
        #[arg(long)]
        follow: bool,
    },
    /// Who read and changed what (never values). `audit verify` checks it wasn't tampered with.
    #[command(args_conflicts_with_subcommands = true)]
    Audit {
        #[command(subcommand)]
        cmd: Option<AuditCmd>,
        #[arg(long)]
        key: Option<String>,
        #[arg(long)]
        actor: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: i64,
        /// Export instead: `csv` or `jsonl` (up to 10,000 rows).
        #[arg(long)]
        format: Option<String>,
    },
    /// roll's OIDC issuer key (the operator's): it signs clouds' and apps' tokens (the audit log's
    /// digests have a key of their own: `audit key`).
    Issuer {
        #[command(subcommand)]
        cmd: IssuerCmd,
    },
    /// roll secrets' policy (the operator's, or an admin account's): floors every project may only
    /// tighten (docs/secrets.md, "Guardrails").
    Policy {
        #[command(subcommand)]
        cmd: PolicyCmd,
    },
    /// Serve the environment's values to apps on this machine from 127.0.0.1, cached and kept
    /// current, as the Lambda extension does (a sidecar or a unit; docs/secrets.md, "A local agent").
    Agent(local_agent::LocalAgent),
    /// Serve the environment's values as a named pipe at a path (`.env`) for tools that only read a
    /// file: each read gets the current values, and nothing is on disk (docs/secrets.md, "A local
    /// `.env`").
    ///
    /// The pipe is 0600 and served from this process until Ctrl-C, SIGTERM or roll refusing the
    /// login, which remove it. In a git work tree, a path git doesn't ignore is added to
    /// `.gitignore`.
    ///
    /// A dev server that watches `.env` (Vite) can loop on a pipe: run it with `roll run -- <command>`
    /// instead, or keep the pipe out of the directory it watches (Vite's `envDir`). Not on Windows:
    /// use `roll run` there.
    Mount(mount::Mount),
}

/// `roll secrets --help`'s headings, each subcommand under one, the most used first. clap lists a
/// command's subcommands under one heading only, so [`grouped_help`] writes these into the
/// template; a test fails on a subcommand with no heading.
pub(crate) const HELP_GROUPS: &[(&str, &[&str])] = &[
    ("Everyday", &["setup", "ls", "get", "set", "rm", "edit", "import", "export", "render", "check", "scan", "doctor", "find", "totp", "mount", "agent"]),
    ("Environments and changes", &["envs", "history", "diff", "promote", "rollback", "requests", "reveal-requests", "expire", "required"]),
    ("Access", &["tokens", "identities", "reach", "share", "shares", "open", "request", "imports", "exports", "bind", "unbind", "allow-use", "placeholders"]),
    (
        "Resources and rotation",
        &[
            "rotate", "rotations", "rotators", "leases", "databases", "aws-roles", "aws-users", "clouds", "saas", "cas", "ssh-cas", "public-certs", "transit", "github-apps", "kubernetes-clusters", "directories", "snowflake", "atlas",
            "gateways",
        ],
    ),
    ("Syncs", &["syncs", "kubernetes"]),
    (
        "Operations",
        &[
            "health", "dismiss", "insights", "events", "audit", "sinks", "backup", "backup-schedule", "restore", "keygen", "recover", "purge", "retention", "leaks", "breakglass", "validity-checks", "decoy", "kms", "key", "unseal",
            "issuer", "policy",
        ],
    ),
];

/// `roll secrets`' help with its subcommands under [`HELP_GROUPS`]' headings, written from the
/// subcommands themselves (their names and first lines), laid out as clap lays out its own list.
/// One without a heading still shows, under "Other".
pub fn grouped_help(cmd: clap::Command) -> clap::Command {
    use std::fmt::Write as _;
    let styles = cmd.get_styles();
    let (header, literal) = (styles.get_header(), styles.get_literal());
    let subs: Vec<&clap::Command> = cmd.get_subcommands().filter(|s| !s.is_hide_set()).collect();
    let width = subs.iter().map(|s| s.get_name().len()).max().unwrap_or(0);
    let mut groups: Vec<(&str, Vec<&clap::Command>)> = HELP_GROUPS
        .iter()
        .map(|(heading, names)| (*heading, names.iter().filter_map(|n| subs.iter().find(|s| s.get_name() == *n).copied()).collect()))
        .collect();
    let other: Vec<&clap::Command> = subs.iter().filter(|s| !HELP_GROUPS.iter().any(|(_, names)| names.contains(&s.get_name()))).copied().collect();
    groups.push(("Other", other));
    let mut t = String::from("{before-help}{about-with-newline}\n{usage-heading} {usage}\n");
    for (heading, list) in groups.iter().filter(|(_, l)| !l.is_empty()) {
        let _ = write!(t, "\n{header}{heading}:{header:#}\n");
        for s in list {
            let about = s.get_about().map(|a| a.to_string()).unwrap_or_default();
            let _ = writeln!(t, "  {literal}{:width$}{literal:#}  {about}", s.get_name());
        }
    }
    let _ = write!(t, "\n{header}Options:{header:#}\n{{options}}{{after-help}}");
    cmd.help_template(t)
}

#[derive(Subcommand)]
pub enum PolicyCmd {
    /// The floors, who set them when, and every exception: each project below them, and grants
    /// with a secrets rule that outlive `max_token_days`.
    Get,
    /// Replace the policy: a floor left out has none. Nothing existing is rewritten; Health lists
    /// each project's distance (`off_policy`).
    Set {
        /// Every project's production stays protected with at least this many approvals (0–10).
        #[arg(long)]
        production_approvals: Option<i64>,
        /// Every project's leaks.rotate stays managed.
        #[arg(long)]
        leaks_managed: bool,
        /// The only sync kinds a project may make, comma-separated (`""` for none).
        #[arg(long, value_delimiter = ',')]
        sync_kinds: Option<Vec<String>>,
        /// No sync stores a cloud key for AWS, Google or Azure where it could sign in without one.
        #[arg(long)]
        no_stored_cloud_keys: bool,
        /// The longest a token with a secrets rule may live, in days.
        #[arg(long)]
        max_token_days: Option<u32>,
        /// No project lets a push past its pre-receive hooks (`git push -o breakglass`).
        #[arg(long)]
        no_breakglass: bool,
    },
}

#[derive(Subcommand)]
pub enum IssuerCmd {
    /// Start a rotation: the next key is published now and signs two days later. With `--now
    /// --retire KID` (a key that may have leaked): a new key signs at once and KID leaves the JWKS
    /// now, so tokens it signed stop verifying.
    Rotate {
        #[arg(long, requires = "retire")]
        now: bool,
        /// The kid to pull from the JWKS at once.
        #[arg(long, requires = "now", value_name = "KID")]
        retire: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum AuditCmd {
    /// Walk the audit log's hash chain and check roll's signed digests: where it breaks, if it
    /// does (an edited row, a gap, rows cut from either end).
    Verify {
        /// Only from the last digest before this time (RFC 3339 or a date).
        #[arg(long)]
        since: Option<String>,
        /// Check an export (`audit --format jsonl`) of the project (`-p`) on this machine instead,
        /// with nothing but roll's public keys.
        #[arg(long, requires = "jwks")]
        file: Option<std::path::PathBuf>,
        /// roll's digest keys, as saved earlier from `/v1/secrets/audit/jwks` and kept apart from
        /// roll: keys fetched from the server being checked would vouch for themselves. Give it
        /// again for an issuer JWKS (`/v1/secrets/oidc/jwks`) saved before the digest key, for the
        /// digests it signed.
        #[arg(long, requires = "file")]
        jwks: Vec<std::path::PathBuf>,
        /// With `--file`: exit 0 even when the last rows aren't signed by a digest yet. They're
        /// still reported as unsigned: the file alone can't vouch for them (compare a sink's copy).
        #[arg(long, requires = "file")]
        allow_unsigned_tail: bool,
    },
    /// The key that signs the digests (the operator's).
    Key {
        #[command(subcommand)]
        cmd: AuditKeyCmd,
    },
}

#[derive(Subcommand)]
pub enum AuditKeyCmd {
    /// A new digest key signs now. With `--now --retire KID` (a key that may have leaked): KID is
    /// pulled too, its digests vouch for nothing again, and every project's log is signed under the
    /// new key at once.
    Rotate {
        #[arg(long, requires = "retire")]
        now: bool,
        /// The kid to pull.
        #[arg(long, requires = "now", value_name = "KID")]
        retire: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum Syncs {
    #[command(alias = "list")]
    Ls,
    /// Add a sync of this environment and folder: `add github --target repo=acme/web`.
    Add {
        /// The kind: github, gitlab, azure-devops, vercel, aws-secrets-manager, … (`syncs ls` lists them).
        kind: String,
        /// The target's fields as `name=value` (repeat), as `syncs ls` describes them.
        #[arg(long = "target", value_name = "NAME=VALUE")]
        target: Vec<String>,
        /// Only these keys (default: all of the folder's).
        #[arg(long, value_delimiter = ',')]
        keys: Vec<String>,
        /// Prepend this to every name at the target.
        #[arg(long)]
        prefix: Option<String>,
        /// Name keys at the target by this template instead: `{{key}}` once, with `{{prefix}}`,
        /// `{{environment}}` or `{{ENVIRONMENT}}` (`--template '{{ENVIRONMENT}}__{{key}}'`).
        #[arg(long)]
        template: Option<String>,
        /// Keep a key removed here at the target instead of deleting it there.
        #[arg(long)]
        keep_removed: bool,
        /// Only say what it would push (names), without adding it.
        #[arg(long)]
        preview: bool,
    },
    /// Edit a sync's target and options, keeping its id (and so its subject a cloud's trust names):
    /// the whole definition, as `add` takes it. A URL shown by host only keeps the sync's own.
    Edit {
        id: String,
        /// The target's fields as `name=value` (repeat): every one, as `add` takes them.
        #[arg(long = "target", value_name = "NAME=VALUE")]
        target: Vec<String>,
        #[arg(long, value_delimiter = ',')]
        keys: Vec<String>,
        #[arg(long)]
        prefix: Option<String>,
        #[arg(long)]
        template: Option<String>,
        #[arg(long)]
        keep_removed: bool,
    },
    /// Queue a push of every key now (the next pass, in seconds; `syncs ls` shows how it went).
    Run { id: String },
    /// Delete a sync. What it pushed stays at the target, unless --remove (certificate syncs:
    /// deletes the certificate and private key there first, and keeps the sync if that fails).
    #[command(alias = "remove")]
    Rm {
        id: String,
        #[arg(long)]
        remove: bool,
    },
}

#[derive(Subcommand)]
pub enum Sinks {
    #[command(alias = "list")]
    Ls,
    /// Stream the audit log to an HTTPS URL (its signing secret is printed once). `--format splunk`,
    /// `datadog` or `bearer` sends the SIEM's own format with its token, read from stdin.
    Add {
        url: String,
        /// Send the rows the project already has first.
        #[arg(long)]
        from_start: bool,
        /// roll (signed JSON, the default), splunk (HTTP Event Collector), datadog (Logs intake)
        /// or bearer (roll's JSON with Authorization: Bearer).
        #[arg(long, default_value = "roll")]
        format: String,
    },
    /// Stop a stream: it first takes the rows up to its own `sink.delete`, then goes.
    #[command(alias = "remove")]
    Rm { id: String },
    /// Send one test event, and say whether the endpoint took it.
    Test { id: String },
    /// Hold a stream (after its own `sink.pause` row); `resume` sends what it held.
    Pause { id: String },
    Resume { id: String },
}

#[derive(Subcommand)]
pub enum Envs {
    #[command(alias = "list")]
    Ls,
    /// Add an environment; with `--base`, an ephemeral one that inherits it.
    Add {
        slug: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        base: Option<String>,
        /// How long an ephemeral environment lives: 30m, 12h, 7d.
        #[arg(long)]
        ttl: Option<String>,
        /// `key=value` labels (ephemeral environments; delete by label with `rm --label`).
        #[arg(long = "label")]
        labels: Vec<String>,
    },
    /// Rename an environment; references to it are rewritten.
    Rename {
        from: String,
        to: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Delete an environment (`--label k=v`: every ephemeral one with that label). A standard one
    /// is kept for the recovery window (`envs recover`); first it says what it would break.
    Rm {
        slug: Option<String>,
        #[arg(long)]
        label: Option<String>,
        /// Confirm deleting an environment that's protected or that something reads.
        #[arg(long)]
        yes: bool,
    },
    /// Bring back a deleted environment within its recovery window.
    Recover { slug: String },
    /// Put the standard environments in this order.
    Order { slugs: Vec<String> },
    /// Writes need a change request with this many approvals: to the whole environment, or with
    /// --folder to that folder and the ones under it.
    Protect {
        slug: String,
        #[arg(long, default_value_t = 1)]
        approvals: i64,
        /// Only this folder (a change policy of its own; the rest of the environment as before).
        #[arg(long)]
        folder: Option<String>,
        /// Who may approve (repeatable; default anyone who may, other than the author). `role:admin`
        /// is admins and owners: a role or higher.
        #[arg(long = "approver")]
        approvers: Vec<String>,
        /// How long an approval counts, in days (1–30; 7 by default): an older one doesn't when the
        /// request is applied. Kept as it is when not given.
        #[arg(long = "approval-ttl-days")]
        approval_ttl_days: Option<i64>,
        /// Who alone may apply without approval (repeatable: usr_…, group:<id>, role:owner; the
        /// whole environment only). Not given: kept as it is (by default, its admins).
        #[arg(long = "bypasser", conflicts_with = "folder")]
        bypassers: Vec<String>,
        /// A signed-in session needs a recent sign-in to reveal here, back it up, bypass, purge or
        /// delete (step-up; the whole environment only). Not given: kept as it is.
        #[arg(long = "step-up", conflicts_with_all = ["folder", "no_step_up"])]
        step_up: bool,
        /// Stop asking for a recent sign-in here.
        #[arg(long = "no-step-up", conflicts_with = "folder")]
        no_step_up: bool,
        /// Each reveal a person makes here waits on another person's approval (`roll secrets
        /// reveal-requests`; the whole environment only). Not given: kept as it is.
        #[arg(long = "reveal-approval", conflicts_with_all = ["folder", "no_reveal_approval"])]
        reveal_approval: bool,
        /// Stop asking for approved reveals here.
        #[arg(long = "no-reveal-approval", conflicts_with = "folder")]
        no_reveal_approval: bool,
        /// Where reveals wait on approval: each lasting approval lasts this many days (1–365), then
        /// its maker renews it (`envs renew-lasting`). Not given: kept as it is.
        #[arg(long = "lasting-days", conflicts_with_all = ["folder", "no_lasting_days"])]
        lasting_days: Option<i64>,
        /// Lasting approvals last until what they were for is removed.
        #[arg(long = "no-lasting-days", conflicts_with = "folder")]
        no_lasting_days: bool,
        /// Flag lasting access with no use for this many days (1–365; 30 by default). Not given:
        /// kept as it is.
        #[arg(long = "unused-after-days", conflicts_with = "folder")]
        unused_after_days: Option<i64>,
    },
    Unprotect {
        slug: String,
        /// Only this folder's change policy.
        #[arg(long)]
        folder: Option<String>,
    },
    /// What reads an environment as people (syncs, identities, hosts, shares, gateways), with the
    /// lasting approval each was made under, or none: made before approved reveals were turned on,
    /// its last use and when its approval ends (its standing admins'; anyone else who reads the
    /// environment sees what reads as them).
    LastingAccess {
        slug: String,
        /// Only what reads as you: what you renew before it ends.
        #[arg(long)]
        mine: bool,
    },
    /// Renew one row of `lasting-access` where its lasting approvals end (`--lasting-days`): ask
    /// for a new lasting approval for it first (`reveal-requests open --lasting` with the row's
    /// `lasting`), which this spends.
    RenewLasting {
        slug: String,
        /// The row's `lasting.registration` (sync, identity, hosts, export, gateway, backup,
        /// preview, value-reference, import, base).
        registration: String,
        /// The row's `id`.
        id: String,
    },
}

#[derive(Subcommand)]
pub enum Requests {
    #[command(alias = "list")]
    Ls {
        #[arg(long)]
        state: Option<String>,
    },
    Approve {
        id: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    Reject {
        id: String,
        #[arg(long, default_value = "")]
        comment: String,
    },
    /// Apply an approved request (`--bypass --reason …`: without approvals, as an admin; the
    /// reason is audited).
    Apply {
        id: String,
        #[arg(long, requires = "reason")]
        bypass: bool,
        /// Why it can't wait for an approval (with --bypass): goes in the audit log.
        #[arg(long, requires = "bypass")]
        reason: Option<String>,
    },
    Close { id: String },
    /// Ask the reviewers again after a reject (its author; someone else's, a standing admin signed in):
    /// every review is dropped, approvals too, so each approver decides again.
    Reopen { id: String },
}

#[derive(Subcommand)]
pub enum RevealRequests {
    #[command(alias = "list")]
    Ls {
        /// open, approved, denied, used or expired.
        #[arg(long)]
        state: Option<String>,
    },
    /// Ask to reveal these keys of the folder (`--path`), or with none every key in it and under it
    /// (what `roll run` reads). Good for one reveal, within an hour of its approval. With
    /// `--lasting`: lasting access for one registration (a sync, a bound reference, an identity's
    /// rule…), good for making exactly that one, once.
    Open {
        #[arg(conflicts_with = "lasting")]
        keys: Vec<String>,
        /// The `lasting` of a `lasting_approval_required` answer, as JSON, as it was given.
        #[arg(long, value_name = "JSON")]
        lasting: Option<String>,
        /// Why, for whoever approves it.
        #[arg(long)]
        reason: String,
    },
    Approve {
        id: String,
        #[arg(long)]
        note: Option<String>,
    },
    Deny {
        id: String,
        #[arg(long)]
        note: Option<String>,
    },
    /// Take an approval back before it's used (whoever may approve it, signed in).
    Withdraw {
        id: String,
        #[arg(long)]
        note: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum BackupCmd {
    /// Open a backup with its secret key, here, and compare it with the project: counts, key
    /// names, values and certificates by fingerprint, registrations it doesn't hold. Writes
    /// nothing (the restore drill).
    Verify {
        /// A backup file (`backup --out`, or one from the schedule's bucket).
        #[arg(required_unless_present = "latest_from_bucket")]
        file: Option<std::path::PathBuf>,
        /// The newest scheduled backup, read from the project's bucket.
        #[arg(long, conflicts_with = "file")]
        latest_from_bucket: bool,
        /// The secret key file (`keygen`).
        #[arg(long)]
        key: std::path::PathBuf,
    },
}

#[derive(Subcommand)]
pub enum KmsCmd {
    /// Wrap the project's data key with this KMS key (roll checks it can use it first).
    Set { key: String },
    /// Back to roll's deployment key alone (the KMS key must still answer).
    Rm,
    /// A new data key for the project: it seals from now on, roll re-encrypts everything the older
    /// one sealed in the background, then destroys it (`roll secrets kms` shows how much is left).
    #[command(name = "rotate-data-key")]
    RotateDataKey,
}

#[derive(Subcommand)]
pub enum TotpCmd {
    /// Check a one-time code (read from stdin, never an argument) against a TOTP key's seed,
    /// without seeing the seed: exits 1 unless it's valid. Needs write on the key; a code is
    /// accepted once, and wrong ones lock the key for 15 minutes after five.
    Verify { key: String },
}

#[derive(Subcommand)]
pub enum RotatorsCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a rotator. Its URL is read from stdin, never an argument (it may carry a token).
    /// Prints its signing secret (`whsec_…`) once: put it in the endpoint.
    Add {
        name: String,
        /// Ask it to test each value it issues before roll serves it (`{"action": "test"}`); a
        /// refusal revokes the value and keeps the old one.
        #[arg(long)]
        test: bool,
    },
    /// Rename a rotator (its id or name), point it at a new URL (`--url`: read from stdin,
    /// checked as adding one is; you become its maker), or turn its test step on or off.
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        /// Read a new URL from stdin.
        #[arg(long)]
        url: bool,
        /// `--test true` or `--test false`: whether each value it issues is tested first.
        #[arg(long)]
        test: Option<bool>,
    },
    /// A new signing secret, printed once: it signs every call from now on.
    Rotate { id: String },
    #[command(alias = "remove")]
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum PlaceholdersCmd {
    /// The project's placeholders, newest first: the key each stands for, its consumer, and
    /// until when it swaps (never the placeholder itself).
    #[command(alias = "list")]
    Ls,
    /// End one placeholder (`phd_…`): the proxy stops swapping it at once.
    Revoke { id: String },
    /// End every live placeholder of a consumer (a sandbox or preview that stopped).
    End {
        #[arg(long)]
        consumer: String,
    },
}

#[derive(Subcommand)]
pub enum AwsUsersCmd {
    #[command(alias = "list")]
    Ls,
    /// Register an IAM user: roll manages its keys as `--role` (an AWS role's id or name), whose
    /// policy allows iam:ListAccessKeys, CreateAccessKey and DeleteAccessKey on it.
    Add {
        name: String,
        user: String,
        #[arg(long)]
        role: String,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum AwsRolesCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a role: its trust policy lets roll's role assume it with
    /// `sts:ExternalId = roll-secrets:<project>`, or (`--oidc`) trusts roll's issuer with
    /// `aud = sts.amazonaws.com` and `sub = roll-secrets:<project>` (no AWS credential of roll's).
    Add {
        name: String,
        role_arn: String,
        #[arg(long)]
        oidc: bool,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum DatabasesCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a database: its admin URL (postgres://admin:…@host:5432/db, mysql://…, sqlserver://…, clickhouse://…, rabbitmq://…, rediss://…, mongodb+srv://…, elasticsearch://…, opensearch://… or cassandra://…) on stdin; two login
    /// roles that take turns (managed links), a group dynamic logins join, or both.
    Add {
        name: String,
        #[arg(long = "role", num_args = 1)]
        roles: Vec<String>,
        /// The role each dynamic lease's login joins (its grants).
        #[arg(long)]
        group: Option<String>,
        /// The server's CA certificates (PEM file), when the system's don't cover it (Amazon RDS).
        #[arg(long)]
        ca: Option<std::path::PathBuf>,
        /// Reach it through one of the project's gateways (gw_…): it may have a private address.
        #[arg(long)]
        gateway: Option<String>,
    },
    /// Change a registration in place: its name, its CA, or (--url) its admin URL from stdin,
    /// checked before it's kept.
    Set {
        id: String,
        #[arg(long)]
        name: Option<String>,
        /// The server's CA certificates (PEM file); --no-ca clears them.
        #[arg(long, conflicts_with = "no_ca")]
        ca: Option<std::path::PathBuf>,
        #[arg(long)]
        no_ca: bool,
        /// Read a new admin URL from stdin (after its password changed elsewhere).
        #[arg(long)]
        url: bool,
    },
    /// Rotate the admin URL's own password to one only roll knows, as Vault's rotate-root.
    RotateAdmin { id: String },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum GithubAppsCmd {
    #[command(alias = "list")]
    Ls,
    /// Register an App's installation: the App's private key (the PEM GitHub gave) on stdin.
    /// roll gets a token once (and revokes it) to check.
    Add {
        name: String,
        #[arg(long)]
        app_id: u64,
        #[arg(long)]
        installation: u64,
        /// GitHub Enterprise Server's API (https://github.example.com/api/v3).
        #[arg(long)]
        api_base: Option<String>,
        /// A repository tokens may reach at most (repeat it).
        #[arg(long = "repo", required = true)]
        repositories: Vec<String>,
        /// A permission tokens may have at most, `name:level` (`contents:read`; repeat it).
        #[arg(long = "permission", required = true)]
        permissions: Vec<String>,
    },
    /// Replace the App's private key, read from stdin (never an argument): roll gets a token with
    /// it first, and the App is yours from then on. Tokens already out keep working until they end.
    Replace { id: String },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum KubernetesClustersCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a cluster: its API server's https:// URL, and on stdin a service account token
    /// that may create tokens (`create` on `serviceaccounts/token`).
    Add {
        name: String,
        api_url: String,
        /// The cluster's CA certificates (PEM file), when its API server's certificate isn't
        /// publicly trusted: then only it is trusted, for this cluster's calls.
        #[arg(long)]
        ca: Option<std::path::PathBuf>,
        /// A namespace links may name: a name, a prefix and * (`team-*`), or * for any. Repeat it.
        #[arg(long = "namespace", required = true)]
        namespaces: Vec<String>,
        /// Let links' role_rules make cluster-wide roles (a ClusterRole and its binding).
        #[arg(long)]
        cluster_wide: bool,
    },
    /// Change where a cluster's links may reach: its namespaces (all of them, repeated), whether
    /// roles may be cluster-wide, or both. Links already set outside are refused at their next issue.
    Set {
        id: String,
        #[arg(long = "namespace")]
        namespaces: Vec<String>,
        #[arg(long)]
        cluster_wide: Option<bool>,
    },
    /// Replace the admin token, read from stdin (never an argument): the API server takes it
    /// first, and the cluster is yours from then on.
    Replace { id: String },
    Rm { id: String },
}

#[derive(Subcommand)]
#[allow(clippy::large_enum_variant)]
pub enum SaasCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a vendor credential, read from stdin (never an argument). Each vendor takes its
    /// own flags: sendgrid `--scope`…; twilio `--account-sid`; okta `--domain --app-id`; entra
    /// `--tenant --client-id --object-id`; auth0 `--domain --client-id --app-client-id`; gitlab
    /// `[--host] --gitlab-project|--gitlab-group --scope… [--access-level] [--expires-days]`; openai
    /// `--openai-project`; datadog `[--site] --key api|application [--scope…]`; cloudflare
    /// `[--account-id] --template`; databricks `--host [--lifetime-days]`; confluent `--owner
    /// [--resource [--confluent-environment]]`; sonarqube `[--host] [--sonar-kind] [--sonar-project]
    /// [--expires-days]`; jenkins `--host --jenkins-user`; salesforce `--domain --app-id
    /// --consumer-id`; prismacloud `--prisma-api --service-account [--prisma-id] [--expires-days]`;
    /// paddle `--api-key-id [--expires-days]`; cognito `--region --user-pool-id --client-id
    /// --aws-role [--retire-original]` (no credential: roll acts as the project's AWS role). Datadog's credential is `<API key>:<application
    /// key>`, Confluent's `KEY:SECRET`, Jenkins' an API token of the user, Salesforce's another
    /// external client app's `KEY:SECRET`, Prisma Cloud's a System Admin's access key as
    /// `ACCESS_KEY_ID:SECRET`. Paddle's is the rotatable API key itself: Paddle can only rotate a
    /// key with itself, so the registration holds the key, every rotation replaces it there, and
    /// Paddle ends the old secret after the link's grace (a day at most; roll can't end it sooner).
    /// `--credential-expires` is when the credential itself ends at the vendor: health warns two
    /// weeks before.
    Add {
        name: String,
        /// sendgrid, twilio, okta, entra, auth0, gitlab, openai, datadog, cloudflare, databricks,
        /// confluent, sonarqube, jenkins, salesforce, prismacloud, paddle or cognito.
        #[arg(long)]
        vendor: String,
        /// A scope each key gets: SendGrid's (none: full access), GitLab's (one at least) or a
        /// Datadog application key's (none: its user's permissions).
        #[arg(long = "scope", num_args = 1)]
        scopes: Vec<String>,
        #[arg(long)]
        account_sid: Option<String>,
        /// Okta's org host (acme.okta.com), Auth0's tenant domain (acme.us.auth0.com) or a
        /// Salesforce org's My Domain host (acme.my.salesforce.com).
        #[arg(long)]
        domain: Option<String>,
        /// The Okta app, or the Salesforce external client app (0xI…), whose secret rotates.
        #[arg(long)]
        app_id: Option<String>,
        #[arg(long)]
        tenant: Option<String>,
        /// The app roll signs in as (Entra, Auth0), or the Cognito app client whose secrets rotate.
        #[arg(long)]
        client_id: Option<String>,
        /// The Entra application whose secret rotates (its object id).
        #[arg(long)]
        object_id: Option<String>,
        /// The Auth0 app whose secret rotates.
        #[arg(long)]
        app_client_id: Option<String>,
        /// A self-managed GitLab's host (default gitlab.com), a Databricks workspace's, a SonarQube
        /// Server's (default sonarcloud.io) or a Jenkins controller's.
        #[arg(long)]
        host: Option<String>,
        /// The GitLab project whose access tokens rotate: its id or group/project.
        #[arg(long = "gitlab-project")]
        gitlab_project: Option<String>,
        /// The GitLab group whose access tokens rotate: its id or path.
        #[arg(long = "gitlab-group")]
        gitlab_group: Option<String>,
        /// Each GitLab token's role: 10 guest, 20 reporter, 30 developer, 40 maintainer (the
        /// default), 50 owner (groups).
        #[arg(long)]
        access_level: Option<u8>,
        /// Each GitLab token's lifetime in days (default 365), or a SonarQube token's, a Prisma Cloud
        /// access key's or a Paddle secret's (none: no end, or the Paddle key's own).
        #[arg(long)]
        expires_days: Option<u16>,
        /// The OpenAI project (proj_…) whose service account keys rotate.
        #[arg(long = "openai-project")]
        openai_project: Option<String>,
        /// Datadog's site (default datadoghq.com; datadoghq.eu, us3.datadoghq.com…).
        #[arg(long)]
        site: Option<String>,
        /// Which Datadog keys rotate: api or application.
        #[arg(long)]
        key: Option<String>,
        /// The Cloudflare account whose tokens rotate (none: your user's).
        #[arg(long)]
        account_id: Option<String>,
        /// The Cloudflare token whose policies each new token copies.
        #[arg(long)]
        template: Option<String>,
        /// Each Databricks token's lifetime in days (default 90).
        #[arg(long)]
        lifetime_days: Option<u16>,
        /// The Confluent service account or user (sa-…, u-…) whose keys rotate.
        #[arg(long)]
        owner: Option<String>,
        /// The Confluent resource the keys are for (lkc-…; none: Cloud API keys).
        #[arg(long)]
        resource: Option<String>,
        /// The Confluent environment of --resource (env-…).
        #[arg(long = "confluent-environment")]
        confluent_environment: Option<String>,
        /// Which SonarQube tokens rotate: user (the default), global_analysis or project_analysis
        /// (analysis tokens on a SonarQube Server only).
        #[arg(long = "sonar-kind")]
        sonar_kind: Option<String>,
        /// The SonarQube project a project_analysis token analyses (its key).
        #[arg(long = "sonar-project")]
        sonar_project: Option<String>,
        /// The Jenkins user whose API tokens rotate.
        #[arg(long = "jenkins-user")]
        jenkins_user: Option<String>,
        /// The Salesforce app's OAuth consumer whose key and secret rotate.
        #[arg(long = "consumer-id")]
        consumer_id: Option<String>,
        /// Prisma Cloud's API host for the tenant (api.prismacloud.io, api2.eu.prismacloud.io…).
        #[arg(long = "prisma-api")]
        prisma_api: Option<String>,
        /// The Prisma Cloud service account whose access keys rotate.
        #[arg(long = "service-account")]
        service_account: Option<String>,
        /// The Prisma Cloud tenant's Prisma id (for an access key that reaches several tenants).
        #[arg(long = "prisma-id")]
        prisma_id: Option<String>,
        /// The Paddle API key (apikey_…) that rotates itself.
        #[arg(long = "api-key-id")]
        api_key_id: Option<String>,
        /// The Cognito user pool's AWS region (eu-west-1).
        #[arg(long)]
        region: Option<String>,
        /// The Cognito user pool (eu-west-1_…).
        #[arg(long = "user-pool-id")]
        user_pool_id: Option<String>,
        /// The project's AWS role (awr_…) roll acts as for Cognito.
        #[arg(long = "aws-role")]
        aws_role: Option<String>,
        /// Cognito: a rotation that finds the app client's two slots full deletes the secret that
        /// isn't roll's current one (the client's original), once roll's has been in use for its
        /// grace period. Without it roll never deletes a secret it didn't make.
        #[arg(long = "retire-original")]
        retire_original: bool,
        /// When the registered credential ends at the vendor: a date (2027-03-31), RFC 3339 or how
        /// long from now (90d).
        #[arg(long = "credential-expires")]
        credential_expires: Option<String>,
    },
    /// Change a registration in place: its name, when its credential ends, or the credential
    /// itself (`--credential-stdin`: read from stdin, never an argument), checked with the vendor
    /// before it replaces the old one. Linked keys keep working; their next rotation uses it.
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        /// Read a new credential from stdin.
        #[arg(long = "credential-stdin")]
        credential_stdin: bool,
        /// When the credential ends at the vendor: a date (2027-03-31), RFC 3339, how long from
        /// now (90d), or never. A new credential without it has no end date.
        #[arg(long = "credential-expires")]
        credential_expires: Option<String>,
        /// Cognito: turn on deleting the client's original secret when both slots are full (as
        /// `add --retire-original`; only the registration's maker can).
        #[arg(long = "retire-original", conflicts_with = "no_retire_original")]
        retire_original: bool,
        /// Cognito: turn it off again.
        #[arg(long = "no-retire-original")]
        no_retire_original: bool,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum SnowflakeCmd {
    #[command(alias = "list")]
    Ls,
    /// Register an account: roll signs in as `--admin-user` with its key pair; a managed user
    /// (`--user`), the roles dynamic users get (`--role`, the first their default), or both.
    Add {
        name: String,
        /// The account identifier (myorg-myaccount, or a locator such as xy12345.us-east-2.aws).
        #[arg(long)]
        account: String,
        /// Reach it at <account>.privatelink.snowflakecomputing.com.
        #[arg(long)]
        privatelink: bool,
        /// The user roll signs in as (its RSA_PUBLIC_KEY is the key's public half).
        #[arg(long)]
        admin_user: String,
        /// The role roll's statements run as (default: the admin user's default role).
        #[arg(long)]
        admin_role: Option<String>,
        /// The admin user's private key: a PEM file (PKCS#8 unencrypted, or PKCS#1), or - for stdin.
        #[arg(long)]
        key: String,
        /// key_pair (default) or password: how the users roll hands out sign in.
        #[arg(long, default_value = "key_pair")]
        auth: String,
        /// The service user managed links rotate.
        #[arg(long = "user")]
        managed_user: Option<String>,
        /// A role dynamic users are granted.
        #[arg(long = "role", num_args = 1)]
        roles: Vec<String>,
    },
    /// Replace the admin user's private key: roll signs in with it first, and the account is
    /// yours from then on. Set its public key as the admin user's RSA_PUBLIC_KEY_2 before, and
    /// unset the old one after.
    Replace {
        id: String,
        /// The new private key: a PEM file (PKCS#8 unencrypted, or PKCS#1), or - for stdin.
        #[arg(long)]
        key: String,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum AtlasCmd {
    #[command(alias = "list")]
    Ls,
    /// Register an Atlas project: roll takes a token as the organization service account
    /// `--client-id` (its secret on stdin); two users managed links rotate in turn (`--user`
    /// twice), the roles dynamic users get (`--role role@db[.collection]`), or both.
    Add {
        name: String,
        /// The Atlas project's id (24 hex digits; the Admin API's groupId).
        #[arg(long)]
        group_id: String,
        /// The service account's client id (mdb_sa_id_…).
        #[arg(long)]
        client_id: String,
        /// A database user managed links rotate (give two: they take turns).
        #[arg(long = "user", num_args = 1)]
        managed_users: Vec<String>,
        /// A role dynamic users get, as role@db or role@db.collection.
        #[arg(long = "role", num_args = 1)]
        roles: Vec<String>,
    },
    /// Replace the service account's secret with a new one of the same account, read from stdin
    /// (never an argument): roll takes a token with it first, and the registration is yours from
    /// then on. Revoke the old secret at Atlas after.
    Replace { id: String },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum GatewaysCmd {
    #[command(alias = "list")]
    Ls,
    /// Make a gateway; its roll token is printed once (give it to `up` as ROLL_GATEWAY_TOKEN).
    Add {
        name: String,
        /// No token: the gateway logs in through a workload identity made for it instead.
        #[arg(long)]
        no_token: bool,
    },
    Rm { id: String },
    /// Run a gateway inside the private network: one WebSocket out to roll, and streams only to
    /// what --allow lists (the token from ROLL_GATEWAY_TOKEN or --token-file, or --identity with
    /// --oidc-token-file).
    Up {
        /// The gateway's id (gw_…).
        #[arg(long)]
        gateway: String,
        /// HOST:PORT, *.SUFFIX:PORT or CIDR:PORT (IPv6 in brackets), where PORT may also be a range
        /// LOW-HIGH (both included, 1-65535) or *; repeat it.
        #[arg(long = "allow", num_args = 1)]
        allow: Vec<String>,
        /// A file of allow-list entries, one a line (# comments).
        #[arg(long)]
        allow_file: Option<std::path::PathBuf>,
        /// A file holding the gateway's roll token (else ROLL_GATEWAY_TOKEN).
        #[arg(long)]
        token_file: Option<std::path::PathBuf>,
        /// Log in through this workload identity (idn_…) instead of a token.
        #[arg(long, requires = "oidc_token_file")]
        identity: Option<String>,
        /// The OIDC token file the identity logs in with, read again at each login (Kubernetes'
        /// projected token).
        #[arg(long)]
        oidc_token_file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum DirectoriesCmd {
    #[command(alias = "list")]
    Ls,
    /// Register a directory: the bind account's password on stdin; one or two managed accounts
    /// (two take turns), a base for dynamic users (and the groups they join), or both.
    Add {
        name: String,
        /// ldaps://host[:636], or ldap://host[:389] (StartTLS, always).
        #[arg(long)]
        url: String,
        /// The account roll binds as (it may reset the managed accounts' passwords and make users).
        #[arg(long)]
        bind_dn: String,
        /// openldap or active_directory.
        #[arg(long, default_value = "openldap")]
        flavor: String,
        #[arg(long = "account", num_args = 1)]
        accounts: Vec<String>,
        /// Where each dynamic lease's user is made (cn=roll-<lease>,<it>).
        #[arg(long)]
        user_base_dn: Option<String>,
        /// A group each dynamic user joins.
        #[arg(long = "group", num_args = 1)]
        groups: Vec<String>,
        /// Reach it through one of the project's gateways (gw_…): it may have a private address.
        #[arg(long)]
        gateway: Option<String>,
        /// The server's CA certificates (PEM file), when the system's don't cover it.
        #[arg(long)]
        ca: Option<std::path::PathBuf>,
    },
    /// Replace the bind account's password, read from stdin (never an argument): roll binds with
    /// it first, and the directory is yours from then on. Change it in the directory before.
    Replace { id: String },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum CloudsCmd {
    #[command(alias = "list")]
    Ls,
    /// A GCP service account behind a workload identity pool provider for roll's issuer.
    AddGcp {
        name: String,
        /// The provider: //iam.googleapis.com/projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>
        #[arg(long)]
        audience: String,
        #[arg(long)]
        service_account: String,
    },
    /// An Entra app with a federated credential for roll's issuer.
    AddAzure {
        name: String,
        #[arg(long)]
        tenant: String,
        #[arg(long)]
        client_id: String,
        /// What its tokens are for (https://management.azure.com/.default by default).
        #[arg(long)]
        scope: Option<String>,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum SshCasCmd {
    #[command(alias = "list")]
    Ls,
    /// Make an SSH CA that signs for these logins (user certificates) and/or the hosts under
    /// these domains (host certificates).
    Add {
        name: String,
        #[arg(long = "principal", required_unless_present = "host_domains")]
        principals: Vec<String>,
        /// The longest a certificate lives (hours, 168 at most; 24 by default).
        #[arg(long)]
        max_hours: Option<u32>,
        /// A DNS domain whose hosts it signs host keys for (repeatable).
        #[arg(long = "host-domain")]
        host_domains: Vec<String>,
        /// The longest a host certificate lives (days, 397 at most; 90 by default).
        #[arg(long)]
        max_host_days: Option<u32>,
        /// An environment it links in, linked by whoever may reveal and write there (repeatable).
        /// None: any, linked by whoever may reveal and write the whole project.
        #[arg(long = "environment")]
        environments: Vec<String>,
        /// An address every user certificate it signs logs in from (a CIDR; repeatable): links and
        /// sign-user get these, or narrow them.
        #[arg(long = "source-address")]
        source_address: Vec<String>,
        /// The one command every user certificate it signs runs.
        #[arg(long)]
        force_command: Option<String>,
    },
    /// Print an SSH CA's public key, for servers' TrustedUserCAKeys.
    Key { id: String },
    /// Sign a server's host key (its .pub file, or stdin) for its names; prints the certificate
    /// for sshd's HostCertificate.
    SignHost {
        id: String,
        #[arg(default_value = "-")]
        public_key: String,
        #[arg(long = "host", required = true)]
        hosts: Vec<String>,
        #[arg(long)]
        days: Option<u32>,
    },
    /// Print the known_hosts line that trusts the hosts an SSH CA signs.
    KnownHosts { id: String },
    /// Certify your own key (its .pub file) for logins; prints the certificate (save it as
    /// <key>-cert.pub next to the key, and ssh uses it). `roll ssh --key` does this per session.
    SignUser {
        id: String,
        public_key: String,
        #[arg(long = "principal", required = true)]
        principals: Vec<String>,
        #[arg(long)]
        ttl_minutes: Option<u64>,
        /// Only from these addresses (CIDRs; repeat it): the certificate's source-address option.
        #[arg(long = "source-address")]
        source_address: Vec<String>,
        /// The one command it runs: the certificate's force-command option.
        #[arg(long)]
        force_command: Option<String>,
    },
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum CasCmd {
    #[command(alias = "list")]
    Ls,
    /// Make a CA that signs for these domains (and every name under them).
    Add {
        name: String,
        #[arg(long = "domain", required = true)]
        domains: Vec<String>,
        /// IP addresses too.
        #[arg(long)]
        allow_ip: bool,
        /// The longest a certificate lives (days, 397 at most; 90 by default).
        #[arg(long)]
        max_days: Option<u32>,
        /// An environment it links in, linked by whoever may write there, who may also have it
        /// sign a CSR (repeatable). None: any, linked (and signing) by whoever may write the whole
        /// project.
        #[arg(long = "environment")]
        environments: Vec<String>,
        /// An intermediate under your own root: prints its CSR (or writes it to --csr) for the root
        /// to sign; it signs nothing until `roll secrets cas chain` installs the certificate.
        #[arg(long)]
        intermediate: bool,
        /// Where an intermediate's CSR goes (stdout by default).
        #[arg(long, requires = "intermediate")]
        csr: Option<std::path::PathBuf>,
    },
    /// Install an intermediate's certificate signed by your root (PEM file), with the certificates
    /// above it up to the root: the CA becomes active.
    Chain {
        id: String,
        certificate: std::path::PathBuf,
        /// The certificates above it, up to and including the root (PEM file).
        #[arg(long)]
        chain: Option<std::path::PathBuf>,
        /// Take a certificate without name constraints within the CA's domains: only for a root
        /// that constrains this CA elsewhere (shown on the CA, audited, asked at every renewal).
        #[arg(long)]
        unconstrained: bool,
    },
    /// Renew a root CA: a new certificate with the same subject (ten years, or --days), on the
    /// same key, or with --rekey a new one, cross-signed with the old both ways. Prints the new
    /// certificate for clients to trust; certificates the old root signed keep verifying.
    Renew {
        id: String,
        /// A new key (its certificate cross-signed by the old one while that lasts).
        #[arg(long)]
        rekey: bool,
        #[arg(long)]
        days: Option<u32>,
    },
    /// Print a CA's certificate (PEM), for clients to trust.
    Cert { id: String },
    /// Sign a CSR (PEM, from a file or stdin) for names the CA allows; prints the certificate. The
    /// private key never leaves where the CSR was made.
    Sign {
        id: String,
        #[arg(default_value = "-")]
        csr: String,
        #[arg(long, conflicts_with = "ttl_minutes")]
        days: Option<u32>,
        #[arg(long)]
        ttl_minutes: Option<u64>,
        /// Also print the CA's certificate after it (a chain file).
        #[arg(long)]
        chain: bool,
        /// Sign as a writer of this environment, one the CA lists (`cas add --environment`),
        /// rather than of the whole project.
        #[arg(long = "environment")]
        environment: Option<String>,
    },
    /// The certificates a CA signed that haven't expired.
    Certs { id: String },
    /// Revoke a certificate (on the CA's CRL until it expires), with RFC 5280's reason if given:
    /// the CRL and OCSP answers carry it.
    Revoke {
        id: String,
        serial: String,
        #[arg(long, value_parser = ["keyCompromise", "caCompromise", "affiliationChanged", "superseded", "cessationOfOperation"])]
        reason: Option<String>,
    },
    /// ACME on the CA (cert-manager, certbot, lego, Caddy): its directory URL and External Account
    /// Bindings.
    #[command(subcommand)]
    Acme(AcmeCmd),
    /// The CA's device inventory: the serial numbers, UDIDs and IMEIs an ACME account without a
    /// binding (Apple's MDM payload) may get a certificate for, with a hardware attestation.
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// EST (RFC 7030) on the CA, for routers, Wi-Fi clients, IoT devices and printers: its base
    /// URL and enrolment bindings (HTTP Basic credentials).
    #[command(subcommand)]
    Est(EstCmd),
    /// SCEP (RFC 8894) on the CA, for MDMs (Intune, Jamf, Apple's SCEP payload): its URL and
    /// bindings (challenge passwords, or a webhook that decides each challenge).
    #[command(subcommand)]
    Scep(ScepCmd),
    Rm { id: String },
}

/// RFC 2136's server, zone and TSIG key (`--dns rfc2136`).
#[derive(clap::Args, Default)]
pub struct Rfc2136Args {
    /// RFC 2136: the DNS server that takes the updates (the zone's primary), HOST[:PORT].
    #[arg(long, value_name = "HOST:PORT")]
    server: Option<String>,
    /// RFC 2136: the zone every name is in.
    #[arg(long)]
    zone: Option<String>,
    /// RFC 2136: the TSIG key's name, as the server has it.
    #[arg(long, value_name = "NAME")]
    tsig_key: Option<String>,
    /// RFC 2136: hmac-sha256 (the default) or hmac-sha512.
    #[arg(long, value_name = "ALGORITHM", value_parser = ["hmac-sha256", "hmac-sha512"])]
    tsig_algorithm: Option<String>,
}

impl Rfc2136Args {
    fn given(&self) -> bool {
        self.server.is_some() || self.zone.is_some() || self.tsig_key.is_some() || self.tsig_algorithm.is_some()
    }

    /// The target these flags make over `current` (a registration's, or none for a new one).
    fn over(self, current: &Value) -> anyhow::Result<Value> {
        let pick = |flag: Option<String>, field: &str, what: &str| match flag.or_else(|| current[field].as_str().map(String::from)) {
            Some(v) => Ok(v),
            None => bail!("RFC 2136 needs {what}"),
        };
        let mut t = json!({ "server": pick(self.server, "server", "--server")?, "zone": pick(self.zone, "zone", "--zone")?, "key_name": pick(self.tsig_key, "key_name", "--tsig-key")? });
        if let Some(a) = self.tsig_algorithm.or_else(|| current["algorithm"].as_str().map(String::from)) {
            t["algorithm"] = json!(a);
        }
        Ok(t)
    }
}

#[derive(Subcommand)]
pub enum PublicCertsCmd {
    /// Each one's names, status, end, next renewal and the renewal caps.
    #[command(alias = "list")]
    Ls,
    /// Register a certificate for these names; roll orders it in the background (minutes) and
    /// renews it. The DNS provider's credential comes on stdin (asked for without echo on a
    /// terminal): Cloudflare's API token, Route 53's ACCESS_KEY_ID:SECRET_ACCESS_KEY unless
    /// --aws-role names one of the project's AWS roles (no key kept), or RFC 2136's TSIG secret
    /// (base64, as tsig-keygen prints it). With --eab-kid, the EAB HMAC key comes next (another
    /// line).
    Add {
        name: String,
        /// A DNS name or a wildcard (*.example.com); repeatable.
        #[arg(long = "domain", required = true, value_name = "NAME")]
        domains: Vec<String>,
        #[arg(long, value_parser = ["cloudflare", "route53", "rfc2136"])]
        dns: String,
        /// Route 53 as this project AWS role (`roll secrets aws-roles`) instead of an access key.
        #[arg(long, value_name = "ROLE")]
        aws_role: Option<String>,
        #[command(flatten)]
        rfc2136: Rfc2136Args,
        /// letsencrypt (the default), letsencrypt-staging, zerossl, google, google-test, or a
        /// directory URL the operator allows.
        #[arg(long, default_value = "letsencrypt")]
        ca: String,
        /// External Account Binding's key id (ZeroSSL and Google ask for one).
        #[arg(long)]
        eab_kid: Option<String>,
        /// Days from issue to renewal (two thirds of the certificate's lifetime by default).
        #[arg(long)]
        rotate_days: Option<u64>,
    },
    /// One certificate in full: CA, names, DNS provider, serials, dates, revocations, last error.
    Show { id: String },
    /// Change its name, names or renewal days, or replace its DNS credential (--credential, on
    /// stdin) or Route 53 role (--aws-role). New names or a new credential order at once.
    Set {
        id: String,
        #[arg(long)]
        name: Option<String>,
        /// Every name it should have (replaces them); repeatable.
        #[arg(long = "domain", value_name = "NAME")]
        domains: Vec<String>,
        /// Days from issue to renewal, or `default`.
        #[arg(long)]
        rotate_days: Option<String>,
        /// Read a new DNS credential from stdin.
        #[arg(long, conflicts_with = "aws_role")]
        credential: bool,
        #[arg(long, value_name = "ROLE")]
        aws_role: Option<String>,
        /// RFC 2136: another server, zone or key (the rest stay; the secret too, unless
        /// --credential).
        #[command(flatten)]
        rfc2136: Rfc2136Args,
    },
    /// Order a new certificate now (one an hour, three a week: each spends the CA's limit for the
    /// names); every linked key rotates once it's issued.
    Renew { id: String },
    /// Revoke the current certificate at the CA (a new one is ordered at once), or --previous, the
    /// one the last renewal replaced.
    Revoke {
        id: String,
        #[arg(long)]
        previous: bool,
        #[arg(long, value_parser = ["unspecified", "keyCompromise", "affiliationChanged", "superseded", "cessationOfOperation"])]
        reason: Option<String>,
    },
    /// Remove a registration no key links to (its certificates stay valid until they end).
    #[command(alias = "remove")]
    Rm { id: String },
}

#[derive(Subcommand)]
pub enum AcmeCmd {
    /// External Account Bindings: the key id and HMAC key an ACME client makes its account with.
    #[command(subcommand)]
    Eab(EabCmd),
    /// Make a binding's names valid without a challenge (on|off): its key is then the whole proof.
    PreAuthorize {
        ca: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
}

#[derive(Subcommand)]
pub enum DevicesCmd {
    /// Add devices from a file (or - for stdin): one identifier a line, or CSV
    /// `identifier,label,end` (the end YYYY-MM-DD, optional). One already on it gets the new
    /// label and end.
    Add {
        ca: String,
        file: std::path::PathBuf,
        /// A label for every device the file doesn't label.
        #[arg(long)]
        label: Option<String>,
        /// Days until every device the file gives no end leaves the inventory by itself.
        #[arg(long)]
        days: Option<u32>,
    },
    /// The inventory, in identifier order.
    #[command(alias = "list")]
    Ls {
        ca: String,
        /// Only identifiers that start with this.
        #[arg(long)]
        prefix: Option<String>,
    },
    /// Take devices off: their orders stop at once, and the certificates they got through the
    /// inventory are revoked.
    Rm {
        ca: String,
        identifiers: Vec<String>,
        /// A file of identifiers (one a line or CSV, as add takes), or - for stdin.
        #[arg(long)]
        file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum EabCmd {
    /// A new binding: prints its key id and HMAC key (shown once), the directory URL and a
    /// cert-manager ClusterIssuer.
    Add {
        ca: String,
        /// Names its accounts may order (each takes every name under it); the CA's whole policy
        /// by default.
        #[arg(long = "name")]
        names: Vec<String>,
        /// Days until it stops working (until revoked by default).
        #[arg(long)]
        days: Option<u32>,
        #[arg(long)]
        label: Option<String>,
    },
    /// The CA's directory URL and bindings.
    #[command(alias = "list")]
    Ls { ca: String },
    /// Revoke a binding: every account made with it stops at once.
    Rm { ca: String, id: String },
}

#[derive(Subcommand)]
pub enum EstCmd {
    /// A new enrolment binding, a one-time code by default: its username and password (shown
    /// once) and the CA's EST base URL. `--count N` makes N one-time codes for a fleet. Codes are
    /// printed only to a terminal; otherwise `--out FILE` writes them to a new 0600 CSV.
    Add {
        ca: String,
        /// Names it may enrol (each takes every name under it); the CA's whole policy by default.
        #[arg(long = "name")]
        names: Vec<String>,
        /// Days until it stops working (until revoked by default).
        #[arg(long)]
        days: Option<u32>,
        /// Enrolments it makes (simpleenroll; reenrolls take none); one by default.
        #[arg(long = "uses", alias = "max-uses", conflicts_with_all = ["reusable", "count"])]
        max_uses: Option<u32>,
        /// No cap on its enrolments: its password enrols until it's revoked or ends.
        #[arg(long, conflicts_with = "count")]
        reusable: bool,
        /// Make this many one-time codes at once (1–1000), the same names and end.
        #[arg(long)]
        count: Option<u32>,
        /// Write the codes to this new file (CSV: username,password,base), readable only by you.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        #[arg(long)]
        label: Option<String>,
        /// Let a reenroll move a device onto a new key, with the binding's password as the only
        /// proof. By default a reenroll keeps the certificate's key, which its CSR proves.
        #[arg(long)]
        allow_new_key: bool,
        /// Take enrolments and reenrolls only through a TLS proxy the CA trusts (a binding turns
        /// this on by itself at its first request through one).
        #[arg(long)]
        proxy_only: bool,
        /// Enrolling needs (`required`) or checks when presented (`optional`) a device certificate
        /// from --client-issuer, passed on by a TLS proxy the CA trusts.
        #[arg(long, value_parser = ["required", "optional"], requires = "client_issuer")]
        client_cert: Option<String>,
        /// A PEM file of the CA certificates that device certificate is from (an IDevID CA).
        #[arg(long, requires = "client_cert")]
        client_issuer: Option<std::path::PathBuf>,
    },
    /// The TLS proxies the CA trusts to pass on a device's certificate.
    #[command(subcommand)]
    Proxy(EstProxyCmd),
    /// The CA's EST base URLs, bindings and TLS proxies.
    #[command(alias = "list")]
    Ls { ca: String },
    /// Change a binding: whether a reenroll may move a device onto a new key, and whether it takes
    /// requests only through a TLS proxy the CA trusts.
    Set {
        ca: String,
        id: String,
        /// A reenroll keeps the certificate's key (its CSR's signature proves the device holds it).
        #[arg(long, conflicts_with = "allow_new_key", required_unless_present_any = ["allow_new_key", "proxy_only", "allow_direct"])]
        same_key: bool,
        /// A reenroll may move onto a new key, with the binding's password as the only proof
        /// where it isn't proxy-only.
        #[arg(long)]
        allow_new_key: bool,
        /// Take enrolments and reenrolls only through a TLS proxy the CA trusts.
        #[arg(long, conflicts_with = "allow_direct")]
        proxy_only: bool,
        /// No longer proxy-only: a request straight to roll, with the binding's password, works again.
        #[arg(long)]
        allow_direct: bool,
    },
    /// Revoke a binding: its next request is refused.
    Rm { ca: String, id: String },
}

#[derive(Subcommand)]
pub enum ScepCmd {
    /// A new binding, a one-time challenge by default: the challenge (shown once) and the CA's SCEP
    /// URL. `--count N` makes N one-time challenges for a fleet; `--webhook URL` makes a binding
    /// whose challenges a webhook of yours decides (Intune's). Challenges and a webhook's secret
    /// are printed only to a terminal; otherwise `--out FILE` writes them to a new 0600 CSV.
    Add {
        ca: String,
        /// Names it may enrol (each takes every name under it); the CA's whole policy by default.
        #[arg(long = "name")]
        names: Vec<String>,
        /// Days until it stops working (until revoked by default).
        #[arg(long)]
        days: Option<u32>,
        /// Enrolments it makes (renewals take none); one by default.
        #[arg(long = "uses", alias = "max-uses", conflicts_with_all = ["reusable", "count"])]
        max_uses: Option<u32>,
        /// No cap on its enrolments.
        #[arg(long, conflicts_with = "count")]
        reusable: bool,
        /// Make this many one-time challenges at once (1–1000), the same names and end.
        #[arg(long, conflicts_with = "webhook")]
        count: Option<u32>,
        /// An HTTPS URL that decides each challenge: each request's challenge and CSR are posted to
        /// it, signed with a secret shown once (give --uses or --reusable with it).
        #[arg(long)]
        webhook: Option<String>,
        /// Write the challenges (or the webhook's secret) to this new file, readable only by you.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
        #[arg(long)]
        label: Option<String>,
        /// A renewal keeps the certificate's key. By default it may move onto a new key: a
        /// RenewalReq is signed with the old one.
        #[arg(long)]
        same_key: bool,
    },
    /// The CA's SCEP URL, RA certificate and bindings.
    #[command(alias = "list")]
    Ls { ca: String },
    /// Revoke a binding: its next request (a renewal too) is refused.
    Rm { ca: String, id: String },
}

#[derive(Subcommand)]
pub enum EstProxyCmd {
    /// Trust a TLS proxy of yours that ends devices' mutual TLS: by default it signs each request
    /// with a secret, shown once; `--from` trusts its address instead (only with nothing in front of
    /// rolld).
    Add {
        ca: String,
        #[arg(long)]
        label: Option<String>,
        /// How it passes the certificate: `pem` (Roll-EST-Client-Cert, nginx) or `xfcc` (Envoy).
        #[arg(long, value_parser = ["pem", "xfcc"], default_value = "pem")]
        header: String,
        /// Its address, one host each (no ranges): recognised by where it connects from, not a
        /// secret. Nothing else may connect to rolld from it.
        #[arg(long = "from")]
        addresses: Vec<String>,
    },
    /// Stop trusting a proxy: its next request is refused.
    Rm { ca: String, id: String },
}

#[derive(Subcommand)]
pub enum TransitCmd {
    #[command(alias = "list")]
    Ls,
    Add {
        name: String,
        /// aes256-gcm96 (the default: encrypts, signs Ed25519, HMACs), rsa-2048, rsa-3072,
        /// rsa-4096 (sign RS256/PS256, encrypt with OAEP) or ecdsa-p256 (signs ES256).
        #[arg(long = "type")]
        key_type: Option<String>,
        /// Rotate it on a schedule: 24h, 30d… (an hour at least).
        #[arg(long)]
        auto_rotate: Option<String>,
    },
    /// A new version that encryptions use from now on.
    Rotate { name: String },
    /// Rotate a key on a schedule (24h, 30d…; an hour at least), or `off`.
    AutoRotate { name: String, period: String },
    /// Encrypt stdin (any bytes); prints the ciphertext.
    Encrypt {
        name: String,
        #[arg(long)]
        context: Option<String>,
    },
    /// Decrypt the ciphertext on stdin; writes the plaintext's bytes to stdout.
    Decrypt {
        name: String,
        #[arg(long)]
        context: Option<String>,
    },
    /// Bring a key from outside: 32 bytes, base64, on stdin (from Vault: `vault read
    /// transit/export/encryption-key/NAME/<n>`, with --vault-version <n>, so Vault's own
    /// ciphertexts decrypt and rewrap). Makes the key, or adds it as its newest version (only to a
    /// key every version of which was brought).
    Import {
        name: String,
        #[arg(long)]
        vault_version: Option<u32>,
    },
    /// Sign stdin (any bytes) with the key's newest version (Ed25519, RSA or ECDSA, by its type);
    /// prints the signature.
    Sign {
        name: String,
        #[command(flatten)]
        how: SignHow,
    },
    /// Check a signature of stdin; fails when it doesn't match.
    Verify {
        name: String,
        signature: String,
        #[command(flatten)]
        how: SignHow,
    },
    /// HMAC-SHA256 of stdin; the same input always gives the same HMAC (a blind index).
    Hmac { name: String },
    /// Check an HMAC of stdin; fails when it doesn't match.
    HmacVerify { name: String, hmac: String },
    /// Re-encrypt ciphertexts (one per line on stdin: `roll:v…`, or Vault's `vault:v…` under a key
    /// brought from Vault) under the key's newest version; prints one per line, in order. The
    /// plaintext never leaves roll. A line that doesn't open prints empty, says why on stderr, and
    /// the command fails at the end.
    Rewrap {
        name: String,
        #[arg(long)]
        context: Option<String>,
    },
    /// A fresh 256-bit data key, for encrypting large data locally: its ciphertext on stdout (keep
    /// it beside the data; `decrypt` gives the key back), the key itself (base64) in --key-file,
    /// made readable only by you and never overwritten. --json prints both instead.
    Datakey {
        name: String,
        #[arg(long)]
        key_file: Option<std::path::PathBuf>,
        #[arg(long)]
        context: Option<String>,
    },
    /// Stop versions before --min-version decrypting and checking signatures (rewrap what you keep
    /// first); a lower one brings them back.
    Retire {
        name: String,
        #[arg(long)]
        min_version: u32,
    },
    /// The key's public signing keys, one per version (PEM; --json: raw, PEM and JWK).
    Public { name: String },
    /// Delete a key for good (what it encrypted can't be decrypted again).
    Rm {
        name: String,
        #[arg(long)]
        confirm: String,
    },
}

/// How an RSA or ECDSA key signs (Vault's names; each left out takes Vault's default).
#[derive(clap::Args)]
pub struct SignHow {
    /// sha2-256 (default), sha2-384 or sha2-512 (RSA).
    #[arg(long = "hash")]
    hash_algorithm: Option<String>,
    /// pss (default) or pkcs1v15 (RSA).
    #[arg(long = "signature-algorithm")]
    signature_algorithm: Option<String>,
    /// asn1 (default) or jws: r ‖ s, as a JWS carries it (ECDSA).
    #[arg(long = "marshaling")]
    marshaling_algorithm: Option<String>,
}

impl SignHow {
    fn into_body(self, mut body: Value) -> Value {
        for (k, v) in [("hash_algorithm", self.hash_algorithm), ("signature_algorithm", self.signature_algorithm), ("marshaling_algorithm", self.marshaling_algorithm)] {
            if let Some(v) = v {
                body[k] = json!(v);
            }
        }
        body
    }
}

#[derive(Subcommand)]
pub enum Tokens {
    #[command(alias = "list")]
    Ls,
    /// Create a token; it's printed once. It reaches the environments named with `--for-env`, else
    /// this command's own (`-e`, `ROLL_ENV` or the directory's setup) unless that one is protected,
    /// and expires in 90 days.
    Create {
        name: String,
        /// Environments it reaches (repeatable). A protected one is reached only when named here.
        #[arg(long = "for-env")]
        envs: Vec<String>,
        /// Every environment, protected ones and ones made later included.
        #[arg(long, conflicts_with = "envs")]
        all_environments: bool,
        /// Folders it reaches (default: all).
        #[arg(long = "for-path")]
        paths: Vec<String>,
        /// Only this key of those folders (repeatable; default: every key): it reads, lists and
        /// writes these alone.
        #[arg(long = "key")]
        keys: Vec<String>,
        /// read, reveal, write, delete, admin, scan (default: read and reveal).
        #[arg(long = "action")]
        actions: Vec<String>,
        /// A scanner's token (a pre-receive hook's): only `scan`, which asks whether text holds a
        /// value and never sees one, in every environment unless `--for-env` names some.
        #[arg(long, conflicts_with_all = ["actions", "all_environments"])]
        scan_only: bool,
        /// A certificate signer's token (`agent --cert`): it signs CSRs under this CA (its name or
        /// id; repeatable) in the environments it reaches, and reads or writes no value.
        #[arg(long = "sign-ca", value_name = "CA", conflicts_with_all = ["actions", "scan_only", "keys", "paths"])]
        sign_cas: Vec<String>,
        /// Days until it expires (default: 90).
        #[arg(long)]
        ttl_days: Option<i64>,
        /// It never expires (a warning says so).
        #[arg(long, conflicts_with = "ttl_days")]
        no_expiry: bool,
        /// Only from this address or CIDR (repeatable).
        #[arg(long = "allow-ip")]
        allow_ips: Vec<String>,
    },
    Revoke { id: String },
}

#[derive(Subcommand)]
pub enum KeyCmd {
    /// Split a key into `--shares` shares (`rlks_…`), any `--threshold` of which recover it. The
    /// key is read from `--file`, else stdin (asked for without echo on a terminal).
    Split {
        #[arg(long)]
        shares: usize,
        #[arg(long)]
        threshold: usize,
        /// A file holding the key (`<home>/secrets.key`, a backup's secret key).
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// Write each share to its own file here (0600, never overwritten) instead of stdout.
        #[arg(long)]
        out_dir: Option<std::path::PathBuf>,
    },
    /// Combine shares into the key: one share per line on stdin, or asked for one at a time
    /// without echo on a terminal. A damaged share, one of another split, or one given twice is
    /// refused; the key is never guessed.
    Combine {
        /// Write the key here (0600, never overwritten) instead of stdout.
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Wrap the deployment key with a Google Cloud KMS key (`--gcp`), an Azure Key Vault or
    /// Managed HSM key (`--azure`), a Vault or OpenBao Transit key (`--vault`) or a PKCS#11 HSM's
    /// key (`--pkcs11`), bound to `roll=secrets`, and print the value of `ROLL_SECRET_KEY_GCP_KMS`,
    /// `ROLL_SECRET_KEY_AZURE_KV`, `ROLL_SECRET_KEY_VAULT_TRANSIT` or `ROLL_SECRET_KEY_PKCS11` (no
    /// gcloud, az or vault CLI needed). Credentials as rolld takes them:
    /// `GOOGLE_APPLICATION_CREDENTIALS` or the metadata server; `AZURE_TENANT_ID`,
    /// `AZURE_CLIENT_ID` and `AZURE_CLIENT_SECRET` (or `AZURE_CLIENT_CERTIFICATE_PATH`), or the
    /// managed identity; `VAULT_TOKEN`, AppRole or Kubernetes auth; `ROLL_PKCS11_MODULE` and
    /// `ROLL_PKCS11_PIN`. The key is read from `--file`, else stdin (asked for without echo on a
    /// terminal).
    #[command(group(clap::ArgGroup::new("kms").required(true).args(["gcp", "azure", "vault", "pkcs11"])))]
    Wrap {
        /// The key: projects/<project>/locations/<location>/keyRings/<ring>/cryptoKeys/<key>.
        #[arg(long, value_name = "KEY_NAME")]
        gcp: Option<String>,
        /// The key: https://<vault>.vault.azure.net/keys/<name>, or a Managed HSM's
        /// https://<hsm>.managedhsm.azure.net/keys/<name>.
        #[arg(long, value_name = "KEY_ID")]
        azure: Option<String>,
        /// The key's URL: <address>/v1/<mount>/keys/<name>, such as
        /// https://vault.internal:8200/v1/transit/keys/roll-deployment.
        #[arg(long, value_name = "KEY_URL")]
        vault: Option<String>,
        /// The key's RFC 7512 URI: pkcs11:token=<token label>;object=<key label> (an AES key, or
        /// an RSA key pair).
        #[arg(long, value_name = "URI")]
        pkcs11: Option<String>,
        /// A file holding the deployment key (`<home>/secrets.key`).
        #[arg(long)]
        file: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
pub enum ImportsCmd {
    #[command(alias = "list")]
    Ls,
    /// Import `ENV` or `ENV:/folder` (after this folder's own keys, before its base).
    Add {
        from: String,
        /// A folder another project shares with this one (`roll secrets exports add` there).
        #[arg(long)]
        from_project: Option<String>,
    },
    Rm {
        from: String,
        #[arg(long)]
        from_project: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ExportsCmd {
    #[command(alias = "list")]
    Ls,
    /// Share this folder with a project (an id); its admin then imports it.
    Add {
        #[arg(value_name = "PROJECT")]
        to: String,
    },
    Rm {
        #[arg(value_name = "PROJECT")]
        to: String,
    },
}

#[derive(Subcommand)]
pub enum RequiredCmd {
    #[command(alias = "list")]
    Ls,
    /// Require a key (in a folder), optionally typed: `add PORT --type port`.
    Add {
        key: String,
        #[arg(long, default_value = "/")]
        path: String,
        /// url, int, port, bool, json, email or totp (a TOTP seed: `roll secrets totp KEY`).
        #[arg(long = "type")]
        kind: Option<String>,
        /// A regular expression the whole value must match.
        #[arg(long)]
        pattern: Option<String>,
        #[arg(long, default_value = "")]
        comment: String,
        /// Who supplies it (a person or team): health and the daily notice name them.
        #[arg(long)]
        owner: Option<String>,
        /// A password policy's length (8–256): values must be at least this long, and
        /// `set KEY --generate` makes this many characters.
        #[arg(long, value_name = "N")]
        password_length: Option<u16>,
        /// The policy's character classes, one of each required and nothing else: lower, upper,
        /// digit, symbol (default lower,upper,digit).
        #[arg(long, value_delimiter = ',', requires = "password_length")]
        classes: Vec<String>,
        /// Which characters `symbol` means (default !#%&*+-=?^_~).
        #[arg(long, requires = "password_length")]
        symbols: Option<String>,
    },
    Rm {
        key: String,
        #[arg(long, default_value = "/")]
        path: String,
    },
}

#[derive(Subcommand)]
pub enum DecoyCmd {
    /// Plant a decoy key in the environment's folder (`--path`): a new key whose value is a decoy
    /// credential. It reads like any other key; any use of it raises `decoy_used`.
    Add {
        key: String,
        /// What the value is: `rlt`, a roll token that allows nothing; `postgres`, a connection
        /// string for a role of `--resource` that can't log in.
        #[arg(long, default_value = "rlt")]
        kind: String,
        /// The roll Postgres database a `postgres` decoy's role is made in.
        #[arg(long)]
        resource: Option<String>,
    },
}

// Parsed once per run.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand)]
pub enum Identities {
    #[command(alias = "list")]
    Ls,
    /// Let workloads whose OIDC tokens match log in. For GitHub Actions:
    /// `add deploy --github acme/web --claim ref=refs/heads/main --for-env production`. For
    /// machines on AWS: `add web --aws arn:aws:iam::123456789012:role/web --for-env production`.
    /// For machines with no platform identity: `add racks --machine --for-env production`, then a
    /// bootstrap token per machine (`identities bootstrap`).
    Add {
        name: String,
        /// Machines with no platform identity (bare metal, on premises): each logs in with a
        /// bootstrap token made for it once, then a machine credential that replaces itself.
        #[arg(long, conflicts_with_all = ["github", "aws", "issuer", "subject", "audience", "claims", "jwks"])]
        machine: bool,
        /// A GitHub repo (`owner/name`): GitHub Actions' issuer, and every workflow of the repo
        /// (narrow with `--claim`).
        #[arg(long, conflicts_with_all = ["issuer", "subject", "aws"])]
        github: Option<String>,
        /// An AWS role or user (`arn:aws:iam::<account>:role/<name>`, any of its sessions; or
        /// `arn:aws:sts::<account>:assumed-role/<role>/<session prefix>*`): machines log in with
        /// a signed GetCallerIdentity, checked by STS.
        #[arg(long, value_name = "ARN", conflicts_with_all = ["issuer", "subject", "audience", "claims", "jwks"])]
        aws: Option<String>,
        /// The token's issuer (`iss`), for any other OIDC provider.
        #[arg(long, requires = "subject")]
        issuer: Option<String>,
        /// The token's `sub`, or a pattern of it with `*`.
        #[arg(long)]
        subject: Option<String>,
        /// The token's audience (`aud`; default: this server's URL, which the CLI also asks GitHub
        /// Actions for).
        #[arg(long)]
        audience: Option<String>,
        /// Another claim that must match, `name=value` (`*` for any run of characters).
        #[arg(long = "claim")]
        claims: Vec<String>,
        #[arg(long = "for-env")]
        envs: Vec<String>,
        #[arg(long = "for-path")]
        paths: Vec<String>,
        /// read, reveal, write, delete, admin (default: read and reveal).
        #[arg(long = "action")]
        actions: Vec<String>,
        /// How long a login's token lasts, 5–60 minutes (default 15).
        #[arg(long)]
        ttl_minutes: Option<i64>,
        /// Only log in (and use the token) from this address or CIDR (repeatable).
        #[arg(long = "allow-ip")]
        allow_ips: Vec<String>,
        /// The issuer's keys (a JWKS file, `-` for stdin), for an issuer roll can't reach: a
        /// cluster's own (`kubectl get --raw /openid/v1/jwks`). Then the issuer is never fetched.
        #[arg(long, value_name = "FILE")]
        jwks: Option<String>,
        /// Log a gateway in (gw_…) instead of reading secrets: its tokens open that gateway's link
        /// only (no --for-env, --for-path or --action).
        #[arg(long, conflicts_with_all = ["envs", "paths", "actions"])]
        gateway: Option<String>,
        /// A login kept for certificates (`agent --cert`, the injector's `cert.NAME`): it signs
        /// CSRs under this CA (its name or id; repeatable) and reads or writes no value. `--for-env`
        /// narrows where it signs; no --for-path or --action.
        #[arg(long = "sign-ca", value_name = "CA", conflicts_with_all = ["paths", "actions", "gateway"])]
        sign_cas: Vec<String>,
    },
    /// Replace an identity's pinned keys (the cluster rotated its signing key); its id stays.
    Keys {
        id: String,
        /// The JWKS file (`-` for stdin): `kubectl get --raw /openid/v1/jwks`.
        #[arg(long, value_name = "FILE")]
        jwks: String,
    },
    /// A bootstrap token for one machine of a machine identity (printed once): single-use, it lives
    /// minutes. On the machine, `ROLL_IDENTITY=ID ROLL_BOOTSTRAP_TOKEN=…` and `roll secrets agent`
    /// or `roll run` exchange it for a machine credential they keep and replace.
    Bootstrap {
        id: String,
        /// How long it may wait to be exchanged, 1–60 minutes (default 10).
        #[arg(long)]
        minutes: Option<u32>,
        /// Only from this address or CIDR (repeatable): it and the machine's credentials.
        #[arg(long = "allow-ip")]
        allow_ips: Vec<String>,
        /// How long each machine credential lives, 1–720 hours (default 24); the machine replaces it
        /// at half that.
        #[arg(long)]
        credential_hours: Option<u32>,
    },
    /// Delete an identity; the tokens it gave out stop working.
    Rm { id: String },
}

/// `roll run`: a command with an environment's secrets in its environment.
#[derive(Args)]
pub struct Run {
    #[command(flatten)]
    pub at: AtArgs,
    /// Run even if a reference doesn't resolve (it keeps its `${…}` text).
    #[arg(long)]
    pub allow_unresolved: bool,
    /// Replace variables already set in this shell (default: the shell's value wins).
    #[arg(long = "override")]
    pub override_env: bool,
    /// Add `<KEY>_CODE` beside each TOTP key: its one-time code when the values were read. It
    /// expires with its step (30 s by default), so it suits a command that logs in right away.
    #[arg(long)]
    pub totp_codes: bool,
    /// Restart the command when the environment changes (checked every `--interval` seconds).
    #[arg(long)]
    pub watch: bool,
    #[arg(long, default_value_t = 5, requires = "watch")]
    pub interval: u64,
    /// With --watch: leave dynamic credentials' leases to end with their TTL. By default a restart
    /// revokes the ones it replaced, and the end of the command revokes the last ones.
    #[arg(long, requires = "watch")]
    pub keep_leases: bool,
    /// Mask values in both of the command's streams, wherever they go (also `ROLL_MASK=1`, for a
    /// pod, a unit or Jenkins, whose step log is a file). By default: stderr when it isn't a
    /// terminal, and stdout only in CI and never into a file, since stdout is often data
    /// (`pg_dump > dump.sql`).
    #[arg(long, conflicts_with = "no_mask")]
    pub mask: bool,
    /// Never mask values in what the command prints.
    #[arg(long)]
    pub no_mask: bool,
    /// Pass roll's own credentials (ROLL_ADMIN_TOKEN, ROLL_TOKEN and the like) on to the command.
    /// By default it gets none of them unless the project sets that name itself: an app and its
    /// dependencies never act as roll's operator or with the token that read its values.
    #[arg(long)]
    pub keep_roll_credentials: bool,
    /// Set this variable even though its name steers this machine's programs (`PATH`,
    /// `NODE_OPTIONS`, `LD_PRELOAD`, `GIT_*`, `*_OPTS`, …; repeatable, any case): you trust
    /// whoever may write the environment's values with it. Without it, roll leaves such a value
    /// out and names it.
    #[arg(long = "allow", value_name = "NAME")]
    pub allow: Vec<String>,
    /// A dotenv file whose entries join the environment's (and win over them): plain values as
    /// written, `roll://ENV/KEY` references resolved (repeatable; docs/secrets.md, "References
    /// in files").
    #[arg(long = "env-file", value_name = "FILE")]
    pub env_files: Vec<String>,
    /// Keep the values in this file too, encrypted (with the token or login, or ROLL_FALLBACK_KEY),
    /// and start from it when rolld can't be reached (never when it refuses). `roll secrets setup
    /// --fallback` remembers one for a directory.
    #[arg(long, env = "ROLL_FALLBACK")]
    pub fallback: Option<std::path::PathBuf>,
    /// No fallback this run, whatever --fallback, ROLL_FALLBACK or the directory's setup say.
    #[arg(long)]
    pub no_fallback: bool,
    /// How old a fallback may be and still be used: 72h, 30m, 7d.
    #[arg(long, default_value = "7d")]
    pub fallback_max_age: String,
    /// The command and its arguments.
    #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

impl Run {
    /// The fallback file this run uses: `--fallback` (or `ROLL_FALLBACK`), else the directory's
    /// setup's when the project, environment and folder are all the setup's (a file is for one
    /// folder), and none at all with `--no-fallback`.
    pub fn settle_fallback(&mut self) {
        if self.no_fallback {
            self.fallback = None;
            return;
        }
        if self.fallback.is_some() {
            return;
        }
        let at = self.at.resolve();
        if at.from == (Some(Source::Setup), Source::Setup, Source::Setup) {
            self.fallback = std::env::current_dir().ok().as_deref().and_then(setup::nearest).and_then(|d| d.fallback);
        }
    }
}

/// `roll ssh`: `ssh` with the environment's certificate and key.
#[derive(Args)]
pub struct Ssh {
    #[command(flatten)]
    pub at: AtArgs,
    /// The key holding the certificate.
    #[arg(long, default_value = "SSH_CERT")]
    pub cert: String,
    /// The key holding the private key.
    #[arg(long = "identity", default_value = "SSH_KEY")]
    pub identity: String,
    /// Your own key instead (its .pub file; the private half stays in your agent or on disk):
    /// an SSH CA certifies it for this session, for --principal.
    #[arg(long, requires_all = ["ca", "principals"])]
    pub key: Option<String>,
    /// With --key: the SSH CA that certifies it.
    #[arg(long, requires = "key")]
    pub ca: Option<String>,
    /// With --key: the logins to certify it for.
    #[arg(long = "principal", requires = "key")]
    pub principals: Vec<String>,
    /// ssh's own arguments: the destination, a command, options.
    #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

/// A client for one project's secrets.
struct Client<'a> {
    api: &'a Api,
    project: String,
    at: At,
}

impl Client<'_> {
    fn base(&self) -> String {
        format!("/v1/secrets/projects/{}", enc(&self.project))
    }

    fn env(&self, env: &str) -> String {
        format!("{}/environments/{}", self.base(), enc(env))
    }

    fn q(&self) -> String {
        format!("path={}", enc(&self.at.path))
    }

    async fn call(&self, m: Method, p: &str, b: Option<Value>) -> anyhow::Result<Value> {
        self.api.call(m, p, b).await
    }
}

/// The project's id: `prj_…` as given, a name looked up, or the token's own project.
async fn project(api: &Api, given: Option<&str>) -> anyhow::Result<String> {
    match given {
        Some(p) if p.starts_with("prj_") => Ok(p.to_string()),
        Some(name) => {
            let list = api.get("/v1/workspace/projects").await.context("finding the project by name (pass its prj_… id with a scoped token)")?;
            // Names are unique per owner, not across them: one that could be two is refused.
            let found: Vec<String> = list.as_array().into_iter().flatten().filter(|p| p["name"] == name).filter_map(|p| p["id"].as_str().map(String::from)).collect();
            match found.as_slice() {
                [one] => Ok(one.clone()),
                [] => {
                    let mut seen: Vec<&str> = list.as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()).collect();
                    seen.sort_unstable();
                    seen.dedup();
                    match seen.as_slice() {
                        [] => bail!("no project named {name}, and this token sees no projects"),
                        _ => bail!("no project named {name}; the ones you can see: {}", seen.join(", ")),
                    }
                }
                _ => bail!("{} projects are named {name}: give its prj_… id", found.len()),
            }
        }
        None => {
            let who = api.get("/v1/secrets/whoami").await?;
            who["project"].as_str().map(String::from).context("which project? pass -p <name>, set ROLL_PROJECT, or choose one for this folder: `roll secrets setup` (`-p <name>` names it)")
        }
    }
}

fn masked(v: &str) -> String {
    match v.chars().count() {
        0 => "(empty)".into(),
        _ => "••••••••".into(),
    }
}

/// An event's data as one line (`actor=usr_… reason=…`): its scalar fields, without the
/// environment and key, which have their own columns. `--json` prints it whole.
fn event_detail(data: &Value) -> String {
    let Some(o) = data.as_object() else { return String::new() };
    o.iter()
        .filter(|(k, _)| !["environment", "key"].contains(&k.as_str()))
        .filter_map(|(k, v)| match v {
            Value::String(t) => Some(format!("{k}={t}")),
            Value::Number(_) | Value::Bool(_) => Some(format!("{k}={v}")),
            Value::Array(a) if a.iter().all(Value::is_string) && !a.is_empty() => Some(format!("{k}={}", a.iter().map(s).collect::<Vec<_>>().join(","))),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// How `roll secrets diff` marks a compare row's status, and says it.
fn diff_mark(status: &str, from: &str, to: &str) -> (&'static str, String) {
    match status {
        "same" => ("=", "same".into()),
        "different" => ("~", "differs".into()),
        "only_from" => ("+", format!("only in {from}")),
        "only_to" => ("-", format!("only in {to}")),
        // Sensitive in either: fingerprints aren't compared, so nobody can test a guess.
        "hidden" => ("?", "(sensitive) in both, not compared".into()),
        other => ("?", other.into()),
    }
}

fn split_pair(p: &str) -> anyhow::Result<(String, Option<String>)> {
    match p.split_once('=') {
        Some((k, v)) => Ok((k.to_string(), Some(v.to_string()))),
        None => Ok((p.to_string(), None)),
    }
}

/// `30m`, `12h`, `7d` in minutes.
fn minutes(s: &str) -> anyhow::Result<i64> {
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().with_context(|| format!("{s}: a duration like 30m, 12h or 7d"))?;
    Ok(match unit {
        "m" | "" => n,
        "h" => n * 60,
        "d" => n * 1440,
        _ => bail!("{s}: a duration like 30m, 12h or 7d"),
    })
}

/// A time: RFC 3339, unix seconds, or how long ago (`2h`).
fn when(s: &str) -> anyhow::Result<i64> {
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(t.timestamp_millis());
    }
    if let Ok(secs) = s.parse::<i64>() {
        return Ok(secs * 1000);
    }
    Ok(chrono::Utc::now().timestamp_millis() - minutes(s)? * 60_000)
}

/// An expiry: a date (its start, UTC), RFC 3339, how long from now (`90d`), or `never` (None).
fn expiry(s: &str) -> anyhow::Result<Option<i64>> {
    if s == "never" || s == "none" {
        return Ok(None);
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(Some(d.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp_millis()));
    }
    if let Ok(t) = chrono::DateTime::parse_from_rfc3339(s) {
        return Ok(Some(t.timestamp_millis()));
    }
    let m = minutes(s).map_err(|_| anyhow::anyhow!("{s}: a date (2027-03-31), RFC 3339, how long from now (90d), or never"))?;
    Ok(Some(chrono::Utc::now().timestamp_millis() + m * 60_000))
}

/// 2027-03-31
fn day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn approval_hint(e: anyhow::Error) -> anyhow::Error {
    if e.to_string().contains("is protected") {
        return e.context("the environment is protected: add --request to open a change request");
    }
    e
}

pub async fn run(api: &Api, json_out: bool, args: AtArgs, cmd: Secrets) -> anyhow::Result<()> {
    if let Secrets::Setup { show, clear, approve, create, fallback } = cmd {
        return setup_dir(api, &args, show, clear, approve, create, fallback).await;
    }
    // Opening a link needs no project: the link names its share.
    if let Secrets::Open { link } = &cmd {
        return open_share(api, link).await;
    }
    // Health across projects spans them too.
    if let Secrets::Doctor = &cmd {
        return doctor(api, &args).await;
    }
    // The issuer's key is the server's, not a project's.
    if let Secrets::Issuer { cmd: IssuerCmd::Rotate { now, retire } } = &cmd {
        let body = if *now { json!({ "now": true, "retire": retire }) } else { json!({}) };
        let v = api.call(Method::POST, "/v1/secrets/issuer/rotate", Some(body)).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else if let Some(pulled) = v["pulled"].as_str()
            && v["kid"].is_null()
        {
            println!("{pulled} was retired already and is pulled now: the audit log's legacy digests it signed vouch for nothing again.");
        } else if let Some(pulled) = v["pulled"].as_str() {
            println!("{} signs now; {pulled} left the JWKS. Update any cloud trust or verifier that pinned {pulled}.", s(&v["kid"]));
        } else {
            println!("{} is published and signs from {}", s(&v["kid"]), chrono::DateTime::from_timestamp_millis(v["signs_from"].as_i64().unwrap_or(0)).map(|t| t.to_rfc3339()).unwrap_or_default());
        }
        return Ok(());
    }
    // roll secrets' policy binds every project.
    if let Secrets::Policy { cmd } = &cmd {
        // Get: the floors and every exception to them (the report).
        let (v, report) = match cmd {
            PolicyCmd::Get => {
                let r = api.get("/v1/secrets/policy/report").await?;
                (r["policy"].clone(), Some(r))
            }
            PolicyCmd::Set { production_approvals, leaks_managed, sync_kinds, no_stored_cloud_keys, max_token_days, no_breakglass } => {
                let kinds = sync_kinds.as_ref().map(|ks| ks.iter().map(|k| k.trim()).filter(|k| !k.is_empty()).collect::<Vec<_>>());
                let body = json!({
                    "production_approvals": production_approvals,
                    "leaks_rotate": leaks_managed.then_some("managed"),
                    "sync_kinds": kinds,
                    "no_stored_cloud_keys": no_stored_cloud_keys,
                    "max_token_days": max_token_days,
                    "no_breakglass": no_breakglass,
                });
                (api.call(Method::PUT, "/v1/secrets/policy", Some(body)).await?, None)
            }
        };
        if json_out {
            println!("{}", serde_json::to_string_pretty(report.as_ref().unwrap_or(&v))?);
            return Ok(());
        }
        let mut floors = vec![];
        if let Some(n) = v["production_approvals"].as_i64() {
            floors.push(format!("production protected with at least {n} approval{}", if n == 1 { "" } else { "s" }));
        }
        if v["leaks_rotate"] == "managed" {
            floors.push("leaks.rotate managed".into());
        }
        if let Some(ks) = v["sync_kinds"].as_array() {
            let ks: Vec<&str> = ks.iter().filter_map(Value::as_str).collect();
            floors.push(format!("sync kinds: {}", if ks.is_empty() { "none".to_string() } else { ks.join(", ") }));
        }
        if v["no_stored_cloud_keys"] == true {
            floors.push("no stored cloud keys for AWS, Google or Azure".into());
        }
        if let Some(d) = v["max_token_days"].as_i64() {
            floors.push(format!("tokens with a secrets rule live at most {d} days"));
        }
        if v["no_breakglass"] == true {
            floors.push("no break glass: no push goes past a pre-receive hook".into());
        }
        if floors.is_empty() {
            println!("No floors: each project sets its own");
        } else {
            for f in floors {
                println!("{f}");
            }
        }
        if let (Some(by), Some(at)) = (v["updated_by"].as_str(), v["updated_at"].as_i64()) {
            println!("Set by {by} on {}", day(at));
        }
        if let Some(r) = report {
            let none = vec![];
            for p in r["projects"].as_array().unwrap_or(&none) {
                println!("\n{} ({}) is below the policy:", s(&p["project_name"]), s(&p["project"]));
                for f in p["findings"].as_array().unwrap_or(&none) {
                    println!("  {}", s(&f["detail"]));
                }
            }
            let grants = r["grants"].as_array().unwrap_or(&none);
            if !grants.is_empty() {
                println!("\n{} grant{} with a secrets rule outlive{} max_token_days (made before it):", grants.len(), if grants.len() == 1 { "" } else { "s" }, if grants.len() == 1 { "s" } else { "" });
                for g in grants {
                    let ends = g["expires_at"].as_i64().map_or("never expires".to_string(), |e| format!("expires {}", day(e)));
                    println!("  {} {} ({}, {}), {ends}", s(&g["kind"]), s(&g["name"]), s(&g["id"]), g["user"].as_str().unwrap_or("operator"));
                }
            }
        }
        return Ok(());
    }
    // So is the audit log's digest key.
    if let Secrets::Audit { cmd: Some(AuditCmd::Key { cmd: AuditKeyCmd::Rotate { now, retire } }), .. } = &cmd {
        let body = if *now { json!({ "now": true, "retire": retire }) } else { json!({}) };
        let v = api.call(Method::POST, "/v1/secrets/audit/key/rotate", Some(body)).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else if let Some(pulled) = v["pulled"].as_str() {
            println!("{} signs digests now; {pulled} is pulled, and {} logs were signed under the new key. Save /v1/secrets/audit/jwks again for offline checks.", s(&v["kid"]), v["signed"]);
        } else {
            println!("{} signs digests now. Save /v1/secrets/audit/jwks again for offline checks.", s(&v["kid"]));
        }
        return Ok(());
    }
    if let Secrets::Health { all: true, fail_on, .. } = &cmd {
        let v = api.get("/v1/secrets/findings").await?;
        let all: Vec<Value> = v.as_array().into_iter().flatten().flat_map(|p| p["findings"].as_array().cloned().unwrap_or_default().into_iter().map(move |mut f| {
            f["project_name"] = p["project_name"].clone();
            f
        })).collect();
        if json_out {
            println!("{}", serde_json::to_string_pretty(&v)?);
            return fail_health(&all, fail_on.as_deref());
        }
        return report_health(&all, true, fail_on.as_deref());
    }
    // Finding a key spans projects.
    if let Secrets::Find { key } = &cmd {
        let v = api.get(&format!("/v1/secrets/search?key={}", enc(key))).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        // `{places, truncated}`; a server before it answered the places alone.
        let rows = v["places"].as_array().or(v.as_array()).cloned().unwrap_or_default();
        if rows.is_empty() {
            println!("{key} isn't set anywhere you can read");
        }
        for p in rows {
            println!("{:<20} {:<14} {:<16} {:<28} v{:<4} {}{}", s(&p["project_name"]), s(&p["environment"]), s(&p["path"]), s(&p["key"]), p["version"], ago(p["updated_at"].as_i64().unwrap_or(0)), if p["linked"] == true { "  linked" } else { "" });
        }
        if v["truncated"] == true {
            eprintln!("there are more: narrow the key (a longer prefix, or the exact key) to see the rest");
        }
        return Ok(());
    }
    // A deleted project isn't in the workspace: it's found among the recoverable ones.
    if let Secrets::Recover { project } = &cmd {
        let deleted = api.get("/v1/secrets/deleted").await?;
        // Deleted environments of live projects are in the same list, with `environment`: they're
        // listed apart and recovered with `envs recover`.
        let (envs, rows): (Vec<Value>, Vec<Value>) = deleted.as_array().cloned().unwrap_or_default().into_iter().partition(|p| p["environment"].is_string());
        let Some(given) = project else {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&deleted)?);
                return Ok(());
            }
            if rows.is_empty() {
                println!("no deleted project you can recover");
            }
            for p in &rows {
                println!("{:<20} {:<18} recoverable until {}", s(&p["name"]), s(&p["project"]), utc_ms(p["purge_at"].as_i64().unwrap_or(0)));
            }
            if !envs.is_empty() {
                println!("\nDeleted environments (`roll secrets -p <project> envs recover <env>`):");
            }
            for e in &envs {
                println!("{:<20} {:<18} recoverable until {}", format!("{}/{}", s(&e["name"]), s(&e["environment"])), s(&e["project"]), utc_ms(e["purge_at"].as_i64().unwrap_or(0)));
            }
            return Ok(());
        };
        let found: Vec<&Value> = rows.iter().filter(|p| p["project"] == given.as_str() || p["name"] == given.as_str()).collect();
        let id = match found.as_slice() {
            [one] => s(&one["project"]),
            [] if envs.iter().any(|e| e["project"] == given.as_str() || e["name"] == given.as_str()) => {
                bail!("{given} isn't deleted, but some of its environments are: `roll secrets -p {given} envs recover <env>` (`roll secrets recover` lists them)")
            }
            [] => bail!("no deleted project {given} you can recover (`roll secrets recover` lists them)"),
            _ => bail!("{} deleted projects are named {given}: give its prj_… id", found.len()),
        };
        let back = api.post(&format!("/v1/secrets/projects/{}/recover", enc(&id)), json!({})).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&back)?);
            return Ok(());
        }
        eprintln!("Recovered {} ({id}) with its secrets.", s(&back["name"]));
        if let Some(failed) = back["rotation_failed"].as_array().filter(|f| !f.is_empty()) {
            eprintln!("warning: these managed links didn't get a new credential; rotate them: {}", failed.iter().map(s).collect::<Vec<_>>().join(", "));
        }
        return Ok(());
    }
    // A gateway runs with its own credential, in no project's name.
    if let Secrets::Gateways(GatewaysCmd::Up { gateway, allow, allow_file, token_file, identity, oidc_token_file }) = &cmd {
        return gateway_up(api, gateway.clone(), allow.clone(), allow_file.clone(), token_file.clone(), identity.clone(), oidc_token_file.clone()).await;
    }
    // The agent finds its project itself and serves until stopped.
    if let Secrets::Agent(a) = cmd {
        return local_agent::run(api, &args, a).await;
    }
    // So does a mount.
    if let Secrets::Mount(m) = cmd {
        return mount::run(api, &args, m).await;
    }
    // An export is checked on this machine, against keys saved earlier. A `prj_…` id needs no
    // server; a name is looked up.
    if let Secrets::Audit { cmd: Some(AuditCmd::Verify { file: Some(file), jwks, allow_unsigned_tail, .. }), .. } = &cmd {
        let given = args.resolve().project.context("which project's log is it? pass -p (a prj_… id needs no server)")?;
        return verify_audit_file(&project(api, Some(&given)).await?, file, jwks, *allow_unsigned_tail, json_out);
    }
    // A key pair is this machine's, not a project's.
    if let Secrets::Keygen { out, p256 } = &cmd {
        let (secret, public) = crate::seal::keypair(*p256)?;
        write_private(out, &secret)?;
        println!("{public}");
        eprintln!("The secret key is in {} (0600): keep it apart from the backups. The public key above goes to backup --to.", out.display());
        return Ok(());
    }
    // So is a key's split.
    if let Secrets::Key(cmd) = cmd {
        return key_shares(cmd).await;
    }
    // A sealed node has no projects yet.
    if let Secrets::Unseal { status, nodes } = cmd {
        return unseal(api, status, nodes).await;
    }
    // A pre-receive hook runs on the git server, with a scan-only token: the project is all it needs.
    if let Secrets::Scan { pre_receive: true, budget, fail_open, breakglass_unrecorded, .. } = &cmd {
        let project = project(api, args.project.as_deref()).await?;
        let budget = match budget {
            Some(b) => duration_ms(b)?,
            None => std::time::Duration::from_secs(4),
        };
        return pre_receive(api, &project, budget, *fail_open, *breakglass_unrecorded).await;
    }
    let (at, project) = locate(api, &args).await?;
    let c = Client { project, api, at };
    let env = c.env(&c.at.env);
    let print = |v: &Value| -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    match cmd {
        Secrets::Setup { .. } => unreachable!("handled above"),
        Secrets::Ls { reveal } => {
            let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
            let values = if reveal { c.call(Method::GET, &format!("{env}/values?{}", c.q()), None).await?["values"].take() } else { Value::Null };
            if json_out {
                return print(&json!({ "secrets": list, "values": values }));
            }
            let rows = list.as_array().cloned().unwrap_or_default();
            // Subfolders first, as `ls` lists directories (`api/  4`).
            let folders = c.call(Method::GET, &format!("{env}/folders?{}", c.q()), None).await.map(|mut v| v["folders"].take()).unwrap_or_default();
            let folders = folders.as_array().cloned().unwrap_or_default();
            if rows.is_empty() && folders.is_empty() {
                println!("No secrets in {}:{} yet. Add one: roll secrets set KEY=value -e {}", c.at.env, c.at.path, c.at.env);
                return Ok(());
            }
            let name = |f: &Value| format!("{}/", s(&f["path"]).rsplit('/').next().unwrap_or_default());
            let width = rows.iter().map(|r| s(&r["key"]).len()).chain(folders.iter().map(|f| name(f).len())).max().unwrap_or(0);
            for f in &folders {
                println!("{:width$}  {} secrets, {} folders", name(f), f["secrets"], f["folders"]);
            }
            for r in rows {
                let key = r["key"].as_str().unwrap_or_default();
                // The shared row an override replaces: its value isn't what this caller reads.
                let value = match values.get(key).and_then(Value::as_str).filter(|_| r["overridden"] != true) {
                    Some(v) => v.replace('\n', "⏎"),
                    None if r["link"].is_object() => format!("→ {} {} {} ({})", r["link"]["kind"].as_str().unwrap_or(""), r["link"]["ref"].as_str().unwrap_or(""), r["link"]["field"].as_str().unwrap_or(""), r["link"]["mode"].as_str().unwrap_or("")),
                    None => masked("x"),
                };
                let mut notes = vec![];
                match r["source"]["kind"].as_str() {
                    Some("import") => notes.push(format!("from {}:{}", s(&r["source"]["environment"]), s(&r["source"]["path"]))),
                    Some("base") => notes.push(format!("from {}", s(&r["source"]["environment"]))),
                    _ => {}
                }
                if r["type"] == "personal" {
                    notes.push("your override".into());
                } else if r["overridden"] == true {
                    notes.push("shared; your override replaces it for you".into());
                }
                if let Some(tags) = r["tags"].as_array().filter(|a| !a.is_empty()) {
                    notes.push(tags.iter().map(|t| format!("#{}", s(t))).collect::<Vec<_>>().join(" "));
                }
                if !s(&r["comment"]).is_empty() {
                    notes.push(s(&r["comment"]));
                }
                if let Some(refs) = r["references"].as_array().filter(|a| !a.is_empty()) {
                    notes.push(format!("refs {}", refs.iter().map(s).collect::<Vec<_>>().join(", ")));
                }
                let notes = if notes.is_empty() { String::new() } else { format!("  ({})", notes.join("; ")) };
                println!("{key:width$}  {value}  v{} {}{notes}", r["version"], ago(r["updated_at"].as_i64().unwrap_or(0)));
            }
        }
        Secrets::Get { key, raw } => {
            let v = c.call(Method::GET, &format!("{env}/secrets/{}/value?{}&resolve={}", enc(&key), c.q(), !raw), None).await?;
            if json_out {
                return print(&v);
            }
            for p in v["problems"].as_array().into_iter().flatten() {
                eprintln!("warning: {}", s(&p["problem"]));
            }
            println!("{}", s(&v["value"]));
        }
        Secrets::Totp { cmd: Some(TotpCmd::Verify { key }), .. } => {
            if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                eprint!("The one-time code, then Enter: ");
            }
            let mut code = String::new();
            std::io::stdin().read_line(&mut code).context("reading the code from stdin")?;
            let v = c.call(Method::POST, &format!("{env}/secrets/{}/totp/verify?{}", enc(&key), c.q()), Some(json!({ "code": code.trim() }))).await?;
            if json_out {
                print(&v)?;
            }
            if v["valid"] != true {
                bail!("the code isn't valid (wrong, or already used)");
            }
            eprintln!("the code is valid");
        }
        Secrets::Totp { key, wait, .. } => {
            let key = key.context("a TOTP key's name")?;
            let url = format!("{env}/secrets/{}/totp?{}", enc(&key), c.q());
            let mut v = c.call(Method::GET, &url, None).await?;
            let left = |v: &Value| (v["expires_at"].as_i64().unwrap_or(0) - now_ms()).max(0);
            if wait && left(&v) < 5_000 {
                eprintln!("waiting {} s for the next code…", (left(&v) + 999) / 1000);
                tokio::time::sleep(std::time::Duration::from_millis(left(&v) as u64 + 250)).await;
                v = c.call(Method::GET, &url, None).await?;
            }
            if json_out {
                return print(&v);
            }
            println!("{}", s(&v["code"]));
            eprintln!("{} s left", left(&v) / 1000);
        }
        Secrets::Set { pairs, comment, tags, personal, generate, request, message, expires } => {
            let expires = expires.as_deref().map(expiry).transpose()?;
            // Password policies, for --generate (a caller who can't read them gets plain values).
            let policies = if generate.is_some() { c.call(Method::GET, &format!("{}/required", c.base()), None).await.unwrap_or_default() } else { Value::Null };
            let mut ops = vec![];
            for p in &pairs {
                let (key, value) = split_pair(p)?;
                let policy = policies.as_array().into_iter().flatten().find(|r| r["key"] == key && r["path"] == c.at.path.as_str()).map(|r| &r["password"]).filter(|p| p.is_object());
                let value = match (value, generate) {
                    (Some(_), Some(_)) => bail!("{key}: --generate makes the value; give only the key"),
                    (None, Some(n)) => match policy {
                        Some(p) => policy_value(p, n)?,
                        None => random_value(n.unwrap_or(48))?,
                    },
                    (Some(v), None) => v,
                    (None, None) if pairs.len() == 1 => {
                        let v = read_secret(&format!("{key}'s value (one line; `roll secrets set {key} < FILE` for more)"), false)?;
                        v.strip_suffix('\n').unwrap_or(&v).to_string()
                    }
                    (None, None) => bail!("{key}: KEY=VALUE (or one KEY with its value on stdin)"),
                };
                let mut op = json!({ "op": "set", "key": key, "value": value });
                if let Some(c) = &comment {
                    op["comment"] = json!(c);
                }
                if !tags.is_empty() {
                    op["tags"] = json!(tags);
                }
                if personal {
                    op["type"] = json!("personal");
                }
                if let Some(e) = expires {
                    op["expires_at"] = json!(e);
                }
                ops.push(op);
            }
            write(&c, &env, ops, message, request, json_out).await?;
            if personal && !json_out {
                let keys: Vec<&str> = pairs.iter().map(|p| p.split_once('=').map_or(p.as_str(), |(k, _)| k)).collect();
                println!("Your override of {}: you read it instead of the shared value; everyone else still reads theirs.", keys.join(", "));
            }
        }
        Secrets::Expire { keys, on, request } => {
            let at = expiry(&on)?;
            // A set without a value would make a missing key, empty: only keys already here.
            let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
            let here: Vec<&str> = list.as_array().into_iter().flatten().filter(|x| x["source"]["kind"] == "own").filter_map(|x| x["key"].as_str()).collect();
            if let Some(k) = keys.iter().find(|k| !here.contains(&k.as_str())) {
                bail!("{k} isn't set in {}:{} (an imported or inherited key is dated where it's set)", c.at.env, c.at.path);
            }
            let ops = keys.iter().map(|k| json!({ "op": "set", "key": k, "expires_at": at })).collect();
            write(&c, &env, ops, None, request, json_out).await?;
        }
        Secrets::AllowUse { use_id, keys, off, request } => {
            // roll secrets' `names::use_tag`: `<product>.<use>`, each a-z and 0-9.
            let tag = match use_id.split_once('.') {
                Some((p, u)) if [p, u].iter().all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())) => format!("use-{p}-{u}"),
                _ => bail!("{use_id} isn't a use (they are apps.dns and apps.dnsdigitalocean)"),
            };
            let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
            let mut ops = vec![];
            for k in &keys {
                let Some(row) = list.as_array().into_iter().flatten().find(|x| x["key"] == k.as_str() && x["source"]["kind"] == "own" && x["type"] != "personal") else {
                    bail!("{k} isn't set in {}:{} (an imported or inherited key is opted in where it's set)", c.at.env, c.at.path);
                };
                let mut tags: Vec<String> = row["tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str()).filter(|t| *t != tag).map(String::from).collect();
                if !off {
                    tags.push(tag.clone());
                }
                ops.push(json!({ "op": "set", "key": k, "tags": tags }));
            }
            write(&c, &env, ops, None, request, json_out).await?;
        }
        Secrets::Rm { keys, request } => {
            let ops = keys.iter().map(|k| json!({ "op": "delete", "key": k })).collect();
            write(&c, &env, ops, None, request, json_out).await?;
        }
        Secrets::Edit { request } => edit(&c, &env, request, json_out).await?,
        Secrets::Import { file, from, source, map, all_environments, create_environments, recursive, overwrite, request, dry_run, check, sensitive } => {
            if let Some(from) = from {
                let source = source.unwrap_or_default();
                let o = ImportOpts { overwrite, request, sensitive, dry_run, message: format!("imported from {from} {}", source.chars().take(200).collect::<String>()) };
                let mut copy = CopyCheck::default();
                if let Some(vendor) = crate::import_tree::Vendor::parse(&from) {
                    anyhow::ensure!(!recursive || vendor == crate::import_tree::Vendor::Infisical, "--recursive reads Vault's and Infisical's folders");
                    let pairs = map.iter().map(|p| p.split_once('=').map(|(a, b)| (a.to_string(), b.to_string())).with_context(|| format!("{p}: --map is source=environment"))).collect::<anyhow::Result<Vec<_>>>()?;
                    let which = match (all_environments, pairs.is_empty()) {
                        (true, _) => crate::import_tree::Which::All(pairs),
                        (false, true) => crate::import_tree::Which::One { into: c.at.env.clone() },
                        (false, false) => crate::import_tree::Which::Map(pairs),
                    };
                    let one = matches!(which, crate::import_tree::Which::One { .. });
                    let plan = crate::import_tree::read(&crate::import_tree::Request { vendor, source, which, recursive, into_path: c.at.path.clone() }).await?;
                    if check {
                        return check_plan(&c, &plan, one, &mut copy).await;
                    }
                    return import_plan(&c, &plan, &o, create_environments, one, json_out).await;
                }
                anyhow::ensure!(!all_environments && !create_environments, "--all-environments and --create-environments read Doppler and Infisical projects");
                anyhow::ensure!(!recursive || (from == "vault" && map.is_empty()), "--recursive reads a Vault KV v2 tree (--from vault --source mount/path) or Infisical's folders");
                if map.is_empty() {
                    let folders = read_source(&from, &source, recursive).await?;
                    if check {
                        check_folders(&c, &env, &c.at.env, &folders, &mut copy).await?;
                        return copy.done();
                    }
                    return import_folders(&c, &env, &folders, &o, None, json_out).await;
                }
                let base = source.trim_end_matches('/');
                for pair in &map {
                    let (src, dst) = pair.split_once('=').with_context(|| format!("{pair}: --map is source=environment"))?;
                    let folders = read_source(&from, &format!("{base}/{src}"), false).await.with_context(|| format!("reading {base}/{src}"))?;
                    if check {
                        check_folders(&c, &c.env(dst), dst, &folders, &mut copy).await?;
                    } else {
                        import_folders(&c, &c.env(dst), &folders, &o, Some(&format!("{src} → {dst}")), json_out).await?;
                    }
                }
                return if check { copy.done() } else { Ok(()) };
            }
            let text = match file.as_deref() {
                Some("-") => {
                    let mut t = String::new();
                    std::io::stdin().read_to_string(&mut t)?;
                    t
                }
                Some(f) => std::fs::read_to_string(f).with_context(|| format!("reading {f}"))?,
                None => bail!("a file, or --from another manager"),
            };
            let v = c
                .call(Method::POST, &format!("{env}/import"), Some(import_body(&text, &c.at.path, overwrite, request)?))
                .await
                .map_err(approval_hint)?;
            if json_out {
                return print(&v);
            }
            if let Some(r) = v.get("request").filter(|r| r.is_object()) {
                println!("Opened change request {} on {}", s(&r["id"]), c.at.env);
            } else {
                summary(&v);
            }
            if let Some(sk) = v["skipped"].as_array().filter(|a| !a.is_empty()) {
                println!("Skipped {} existing (use --overwrite): {}", sk.len(), sk.iter().map(s).collect::<Vec<_>>().join(", "));
            }
        }
        Secrets::Render { file, out, watch, interval, exec } => {
            let tpl = if file == "-" {
                let mut t = String::new();
                std::io::stdin().read_to_string(&mut t)?;
                t
            } else {
                std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?
            };
            let (text, leases, follow) = render_env(&c, &env, &file, &tpl, watch && out.is_some()).await?;
            let Some(out) = out else {
                print!("{text}");
                return Ok(());
            };
            replace_private(&out, &text)?;
            if watch {
                render_watch(&c, &env, &file, &tpl, &out, text, leases, follow, interval, exec.as_deref()).await?;
            }
        }
        Secrets::Health { all: false, code, fail_on } => {
            let v = c.call(Method::GET, &format!("{}/health{}", c.base(), if code { "?code=1" } else { "" }), None).await?;
            let found = v.as_array().cloned().unwrap_or_default();
            if json_out {
                print(&v)?;
                return fail_health(&found, fail_on.as_deref());
            }
            report_health(&found, false, fail_on.as_deref())?;
        }
        Secrets::Dismiss { issue, key, reason, comment, reopen } => {
            // The finding as health lists it: one with no environment is the project's.
            let finding = json!({ "issue": issue, "environment": args.env.clone().unwrap_or_default(), "path": c.at.path, "key": key });
            if reopen {
                c.call(Method::POST, &format!("{}/health/reopen", c.base()), Some(finding)).await?;
                eprintln!("{issue} on {key} counts again");
            } else {
                let mut body = finding;
                body["reason"] = json!(reason);
                body["comment"] = json!(comment);
                let v = c.call(Method::POST, &format!("{}/health/dismiss", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                eprintln!("{issue} on {key} dismissed ({}): it stays on Health, and doesn't count", s(&v["reason"]));
            }
        }
        Secrets::Rotations { rotate_due } => {
            let v = c.call(Method::GET, &format!("{}/rotations", c.base()), None).await?;
            if json_out && rotate_due.is_none() {
                return print(&v);
            }
            let list = v.as_array().cloned().unwrap_or_default();
            if list.is_empty() && !json_out {
                eprintln!("no managed credentials in this project");
            }
            let mut failing = 0;
            for r in list.iter().filter(|_| !json_out) {
                let keys: Vec<&str> = r["keys"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
                let path = r["path"].as_str().unwrap_or("/");
                let at = if path == "/" { String::new() } else { format!(" {path}") };
                let when = match (r["rotate_days"].as_u64(), r["next_due"].as_i64()) {
                    (Some(d), Some(n)) => match r["rotate_window"].as_str() {
                        Some(w) => format!("every {d} days in {w} UTC, next {}", day(n)),
                        None => format!("every {d} days, next {}", day(n)),
                    },
                    _ => "by hand".into(),
                };
                println!("{:<12} {}{at}  {} ({})  {when}", r["environment"].as_str().unwrap_or(""), keys.join(","), r["name"].as_str().unwrap_or(""), r["kind"].as_str().unwrap_or(""));
                if let Some(e) = r["last_error"].as_str() {
                    failing += 1;
                    println!("             failing since {}: {e}", r["failed_at"].as_i64().map(day).unwrap_or_default());
                }
            }
            if let Some(days) = rotate_due {
                let horizon = chrono::Utc::now().timestamp_millis() + days as i64 * 86_400_000;
                let (mut done, mut failed) = (0, 0);
                let mut results = vec![];
                for r in &list {
                    let due = r["next_due"].as_i64().is_some_and(|n| n <= horizon) || r["last_error"].is_string();
                    let Some(key) = r["keys"].get(0).and_then(Value::as_str) else { continue };
                    if !due {
                        continue;
                    }
                    let (env, path) = (s(&r["environment"]).to_string(), r["path"].as_str().unwrap_or("/").to_string());
                    // One key rotates its credential: every key it fills changes in one change.
                    match c.call(Method::POST, &format!("{}/secrets/{}/rotate?path={}", c.env(&env), enc(key), enc(&path)), None).await {
                        Ok(_) => {
                            done += 1;
                            results.push(json!({ "environment": env, "path": path, "key": key, "rotated": true }));
                            if !json_out {
                                eprintln!("rotated  {env} {key}");
                            }
                        }
                        Err(e) => {
                            failed += 1;
                            results.push(json!({ "environment": env, "path": path, "key": key, "rotated": false, "error": e.to_string() }));
                            if !json_out {
                                eprintln!("failed   {env} {key}: {e}");
                            }
                        }
                    }
                }
                if json_out {
                    print(&json!(results))?;
                } else {
                    eprintln!("{done} rotated, {failed} failed (due within {days} days, or failing)");
                }
                if failed > 0 {
                    bail!("{failed} rotations failed");
                }
                return Ok(());
            }
            if failing > 0 {
                bail!("{failing} scheduled {} failing", if failing == 1 { "rotation is" } else { "rotations are" });
            }
        }
        Secrets::Check { template, strict } => {
            let text = std::fs::read_to_string(&template).with_context(|| format!("reading {template}"))?;
            let wanted: std::collections::BTreeSet<String> = template_keys(&text);
            let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
            let have: std::collections::BTreeSet<String> = list.as_array().into_iter().flatten().filter_map(|x| x["key"].as_str().map(String::from)).collect();
            let missing: Vec<&String> = wanted.difference(&have).collect();
            let extra: Vec<&String> = have.difference(&wanted).collect();
            if json_out {
                print(&json!({ "missing": missing, "extra": extra }))?;
            } else {
                let at = format!("{}:{}", c.at.env, c.at.path);
                for k in &missing {
                    println!("missing  {k}  ({template} names it; {at} doesn't set it)");
                }
                for k in &extra {
                    println!("extra    {k}  ({at} sets it; {template} doesn't name it)");
                }
                if missing.is_empty() && (extra.is_empty() || !strict) {
                    eprintln!("{at} has every key {template} names ({})", wanted.len());
                }
            }
            if !missing.is_empty() || (strict && !extra.is_empty()) {
                bail!("{} doesn't match {template}", c.at.env);
            }
        }
        Secrets::Scan { paths, staged, allow_unstored, store, .. } => {
            if let Some(spec) = store {
                return store_credential(&c, &env, &spec, json_out).await;
            }
            let files = if staged { staged_files()? } else { walk(if paths.is_empty() { vec![".".into()] } else { paths })? };
            let (root, allow) = allow_list();
            let mut by: std::collections::BTreeMap<String, Vec<(String, usize)>> = Default::default();
            let mut creds: Vec<(String, Credential)> = vec![];
            for (name, text) in &files {
                for (n, line) in text.lines().enumerate() {
                    let mut found = std::collections::HashSet::new();
                    line_candidates(line, &mut found);
                    for c in found {
                        by.entry(c).or_default().push((name.clone(), n + 1));
                    }
                }
                // Staged names are the repo's already; a walked file's is made relative to its top.
                let rel = if staged { name.clone() } else { std::fs::canonicalize(name).ok().and_then(|p| p.strip_prefix(&root).ok().map(|p| p.to_string_lossy().into_owned())).unwrap_or_else(|| name.clone()) };
                // The allow-list's globs are `/`-separated (Windows' paths aren't).
                #[cfg(windows)]
                let rel = rel.replace('\\', "/");
                if code_review::glob::any(&allow.paths, &rel) {
                    continue;
                }
                for cred in credentials_in(text) {
                    if !allow.fingerprints.contains(&cred.fingerprint) {
                        // Asked about with the candidates: one this project holds is a value, not a credential to store.
                        by.entry(cred.value.clone()).or_default();
                        creds.push((name.clone(), cred));
                    }
                }
            }
            let all: Vec<String> = by.keys().cloned().collect();
            let mut hits: Vec<(String, usize, String, String, String)> = vec![];
            let mut stored = std::collections::HashSet::new();
            for chunk in all.chunks(20_000) {
                let v = c.call(Method::POST, &format!("{}/leaks", c.base()), Some(json!({ "candidates": chunk }))).await?;
                for f in v.as_array().into_iter().flatten() {
                    let Some(cand) = f["index"].as_u64().and_then(|i| chunk.get(i as usize)) else { continue };
                    stored.insert(cand.clone());
                    for (file, line) in &by[cand] {
                        hits.push((file.clone(), *line, s(&f["key"]), s(&f["environment"]), s(&f["path"])));
                    }
                }
            }
            hits.sort();
            hits.dedup();
            creds.retain(|(_, cred)| !stored.contains(&cred.value));
            // Whether each works, when the project checks them with their providers: a live one first.
            let validity = credential_validity(&c, &creds).await?;
            let live = |cred: &Credential| validity.get(&cred.fingerprint).is_some_and(|v| v["result"] == "live");
            creds.sort_by_key(|(_, cred)| !live(cred));
            if json_out {
                let mut out: Vec<Value> = hits.iter().map(|h| json!({ "file": h.0, "line": h.1, "key": h.2, "environment": h.3, "path": h.4 })).collect();
                out.extend(creds.iter().map(|(file, cred)| {
                    let mut o = json!({ "file": file, "line": cred.line, "unstored": true, "kind": cred.kind, "fingerprint": cred.fingerprint, "suggested_key": cred.key });
                    if let Some(v) = validity.get(&cred.fingerprint) {
                        o["validity"] = v.clone();
                    }
                    o
                }));
                print(&json!(out))?;
            } else {
                for (file, line, key, env, path) in &hits {
                    println!("{file}:{line}  {key} ({env}{})", if path == "/" { String::new() } else { format!(" {path}") });
                }
                for (file, cred) in &creds {
                    let said = match validity.get(&cred.fingerprint) {
                        Some(v) if v["result"] == "live" => {
                            let account = v["account"].as_str().map(|a| format!(", account {a}")).unwrap_or_default();
                            let rotate = match v["rotator"].as_str() {
                                Some("aws-iam") => "; rotate it (roll can: roll secrets aws-users add)",
                                Some("github-app") => "; rotate it (or use a GitHub App's short-lived tokens: roll secrets github-apps add)",
                                _ => "; rotate it",
                            };
                            format!(" LIVE{account}{rotate}")
                        }
                        Some(v) if v["result"] == "invalid" => " (revoked or invalid)".to_string(),
                        // An AWS key's account, read from the key id: it isn't tried.
                        Some(v) if v["account"].is_string() => format!(" (account {}, not tried)", v["account"].as_str().unwrap_or_default()),
                        _ => String::new(),
                    };
                    println!("{file}:{}  {}{said}, not in roll secrets: roll secrets scan --store {}={file}:{}  [{}]", cred.line, cred.kind, cred.key, cred.line, cred.fingerprint);
                }
            }
            if !hits.is_empty() {
                let files = hits.iter().map(|h| &h.0).collect::<std::collections::BTreeSet<_>>().len();
                let (what, it) = if hits.len() == 1 { ("a value of this project".to_string(), "it") } else { (format!("{} values of this project", hits.len()), "them") };
                bail!("{what} in {files} {}: move {it} out of the code (roll run puts values in the environment)", if files == 1 { "file" } else { "files" });
            }
            if staged && !allow_unstored && !creds.is_empty() {
                let what = if creds.len() == 1 { "a credential".to_string() } else { format!("{} credentials", creds.len()) };
                bail!("{what} roll secrets doesn't hold in the staged files: store it in roll (--store), allow it in {}, or commit with --allow-unstored", roll_auth::credentials::ALLOW_FILE);
            }
            if json_out {
                return Ok(());
            }
            if !creds.is_empty() {
                eprintln!("{} credential(s) roll secrets doesn't hold; no values of this project in {} {}", creds.len(), files.len(), if files.len() == 1 { "file" } else { "files" });
            } else {
                eprintln!("No values of this project in {} {}", files.len(), if files.len() == 1 { "file" } else { "files" });
            }
        }
        Secrets::Kubernetes { name, namespace, refresh, url, ttl_days } => {
            let name = name.unwrap_or_else(|| c.at.env.to_ascii_lowercase().replace('_', "-"));
            let dns = |v: &str, max: usize| v.len() <= max && !v.is_empty() && v.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') && !v.starts_with('-') && !v.ends_with('-');
            if !dns(&name, 63 - "-roll-token".len()) || namespace.as_deref().is_some_and(|n| !dns(n, 63)) {
                bail!("--name and --namespace are lowercase letters, digits and '-' (pass --name when the environment's slug isn't one)");
            }
            if !refresh.chars().last().is_some_and(|u| "smh".contains(u)) || refresh[..refresh.len() - 1].parse::<u32>().is_err() {
                bail!("--refresh is a number of s, m or h (1h)");
            }
            let server = url.unwrap_or_else(|| c.api.base.clone());
            let server = server.trim_end_matches('/');
            if let Ok(u) = reqwest::Url::parse(server)
                && u.host_str().is_some_and(|h| h == "localhost" || h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
            {
                eprintln!("note: {server} is this machine's own address; pass --url with one the cluster reaches");
            }
            // A roll-access token with one rule: read and reveal this environment (and folder).
            let mut rule = json!({ "product": "secrets", "resources": [{ "project": c.project }], "environments": [c.at.env], "actions": { "read": "allow", "reveal": "allow" } });
            if c.at.path != "/" {
                rule["paths"] = json!([c.at.path]);
            }
            let mut body = json!({ "name": format!("k8s-{name}"), "rules": [rule] });
            if let Some(d) = ttl_days {
                anyhow::ensure!(d > 0, "--ttl-days is positive");
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
                body["expires_at"] = json!(now + d * 86_400_000);
            }
            let token = c.call(Method::POST, "/v1/access/tokens", Some(body)).await?;
            let mut query = "dynamic=false&strict=1".to_string();
            if c.at.path != "/" {
                query.push_str(&format!("&path={}", enc(&c.at.path)));
            }
            let q = |v: &str| serde_json::to_string(v).expect("a string");
            let ns = namespace.map(|n| format!("\n  namespace: {n}")).unwrap_or_default();
            // `urlquery`: a key can't add its own query (`staging/values?dynamic=true&x=`).
            let store = format!("{server}{}/environments/{{{{ .remoteRef.key | urlquery }}}}/values?{query}", c.base());
            println!(
                "# roll secrets {}:{} ({}), pulled by External Secrets Operator (docs/secrets.md).\n\
                 apiVersion: v1\nkind: Secret\nmetadata:\n  name: {name}-roll-token{ns}\n  labels:\n    external-secrets.io/type: webhook\n\
                 stringData:\n  token: {}\n---\n\
                 apiVersion: external-secrets.io/v1\nkind: SecretStore\nmetadata:\n  name: {name}-roll{ns}\nspec:\n  provider:\n    webhook:\n\
                 \x20     url: {}\n      headers:\n        Authorization: \"Bearer {{{{ .auth.token }}}}\"\n\
                 \x20     result:\n        jsonPath: \"$.values{{{{ with .remoteRef.property }}}}.{{{{ . }}}}{{{{ end }}}}\"\n\
                 \x20     secrets:\n        - name: auth\n          secretRef:\n            name: {name}-roll-token\n---\n\
                 apiVersion: external-secrets.io/v1\nkind: ExternalSecret\nmetadata:\n  name: {name}{ns}\nspec:\n  refreshInterval: {refresh}\n\
                 \x20 secretStoreRef:\n    name: {name}-roll\n    kind: SecretStore\n  target:\n    name: {name}\n  dataFrom:\n    - extract:\n        key: {}",
                c.at.env,
                c.at.path,
                c.project,
                q(&s(&token["token"])),
                q(&store),
                q(&c.at.env),
            );
            eprintln!("Made token {} for {}:{}; it's only in the output above. Apply it with: | kubectl apply -f -", s(&token["grant"]["id"]), c.at.env, c.at.path);
        }
        Secrets::Reach { key, cut_off, why, freeze, yes, unfreeze } => {
            if unfreeze {
                c.call(Method::DELETE, &format!("{}/reach/cut-off?{}", c.env(&c.at.env), c.q()), None).await?;
                println!("Unfroze {}:{}", c.at.env, c.at.path);
                return Ok(());
            }
            let key_q = key.as_deref().map(|k| format!("&key={}", enc(k))).unwrap_or_default();
            let url = format!("{}/reach?{}{key_q}", c.env(&c.at.env), c.q());
            let v = c.call(Method::GET, &url, None).await?;
            if cut_off {
                let what = format!("{}{}:{}", key.as_deref().map(|k| format!("{k} in ")).unwrap_or_default(), c.at.env, c.at.path);
                let lines = cut_off_plan(&v, freeze);
                if !yes {
                    use std::io::{BufRead, IsTerminal, Write};
                    if !std::io::stdin().is_terminal() {
                        bail!("this cuts off everything that can read {what}: pass --yes to go ahead");
                    }
                    eprintln!("This cuts off everything that can read {what}:");
                    for l in &lines {
                        eprintln!("  {l}");
                    }
                    eprint!("Type cut off to go ahead: ");
                    std::io::stderr().flush()?;
                    let mut typed = String::new();
                    std::io::stdin().lock().read_line(&mut typed)?;
                    if typed.trim() != "cut off" {
                        bail!("nothing was cut");
                    }
                }
                let body = json!({ "why": why.unwrap_or_default(), "freeze": freeze });
                let r = c.call(Method::POST, &format!("{}/reach/cut-off?{}{key_q}", c.env(&c.at.env), c.q()), Some(body)).await?;
                if json_out {
                    return print(&r);
                }
                let names = |k: &str| r[k].as_array().map(|a| a.iter().map(|x| s(&x["name"])).collect::<Vec<_>>()).unwrap_or_default();
                for (title, k) in [("revoked token", "tokens"), ("disabled identity", "identities"), ("ended lease", "leases"), ("expired share", "shares"), ("paused sync", "syncs"), ("paused backups", "backups")] {
                    for n in names(k) {
                        println!("{title:<18} {n}");
                    }
                }
                for x in r["skipped"].as_array().into_iter().flatten() {
                    println!("{:<18} {} ({})", "left", s(&x["name"]), s(&x["why"]));
                }
                if r["logins"].as_u64().unwrap_or(0) > 0 {
                    println!("{:<18} {}", "revoked logins", r["logins"]);
                }
                for p in r["projects"].as_array().into_iter().flatten() {
                    println!("{:<18} {}", "unshared from", s(p));
                }
                if r["frozen"] == true {
                    println!("{:<18} {}:{}", "frozen", c.at.env, c.at.path);
                }
                for x in r["rotate"].as_array().into_iter().flatten() {
                    println!("{:<18} {}", "left in a backup", s(x));
                }
                if r["batches"].as_u64().unwrap_or(0) > 1 {
                    eprintln!("Tokens were revoked in {} calls of at most 500.", r["batches"]);
                }
                let failed = r["failed"].as_array().cloned().unwrap_or_default();
                for f in &failed {
                    eprintln!("failed: {} {}: {}", s(&f["what"]), f["ids"].as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default(), s(&f["why"]));
                }
                if !failed.is_empty() {
                    bail!("{} part(s) of the cut-off failed: run it again to cut what's left", failed.len());
                }
                eprintln!("Now rotate what it held (roll secrets rotate KEY, or set a new value).");
                return Ok(());
            }
            if json_out {
                return print(&v);
            }
            let what = key.as_deref().map(|k| format!("{k} in ")).unwrap_or_default();
            println!("{what}{}:{}", c.at.env, c.at.path);
            println!("  {}", if v["untrusted"] == true { "untrusted code (checks, sandboxes, previews) can read it: the environment isn't protected" } else { "protected: untrusted code never reads it" });
            for p in v["people"].as_array().into_iter().flatten() {
                let actions = p["actions"].as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default();
                let admin = if p["admin"] == true { " (admin account)" } else { "" };
                println!("  {:<10} {:<32} {actions:<22} {}{admin}", "person", s(&p["handle"]), s(&p["role"]));
            }
            if let Some(n) = v["admins"].as_u64().filter(|n| *n > 0) {
                println!("  {:<10} {n} admin account{} (they reveal everything)", "admins", if n == 1 { "" } else { "s" });
            }
            for (title, list) in [("tokens", &v["tokens"]), ("clients", &v["clients"]), ("identities", &v["identities"])] {
                for h in list.as_array().into_iter().flatten() {
                    let actions = h["actions"].as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default();
                    let used = h["last_used_at"].as_i64().map(|t| format!("used {}", ago(t))).unwrap_or_else(|| "never used".into());
                    let skipped = h["skipped"].as_str().map(|w| format!(" ({w})")).unwrap_or_default();
                    let name = if title == "clients" { format!("{} ({})", s(&h["name"]), s(&h["created_by"])) } else { s(&h["name"]) };
                    println!("  {:<10} {name:<32} {actions:<22} {used}{skipped}", &title[..title.len() - 1]);
                }
            }
            for sy in v["syncs"].as_array().into_iter().flatten() {
                println!("  sync       {} {}", s(&sy["kind"]), sy["target"]);
            }
            for p in v["projects"].as_array().into_iter().flatten() {
                println!("  shared     with project {}", s(p));
            }
            for f in v["imported_by"].as_array().into_iter().flatten() {
                println!("  imported   by {}", s(f));
            }
            for sv in v["services"].as_array().into_iter().flatten() {
                let deployed = sv["last_deployed_at"].as_i64().map(|t| format!("deployed {}", ago(t))).unwrap_or_else(|| "not running".into());
                println!("  service    {:<32} through {:<22} {deployed}", format!("{} ({})", s(&sv["name"]), s(&sv["environment"])), s(&sv["through"]));
            }
            for sb in v["sandboxes"].as_array().into_iter().flatten() {
                println!("  sandbox    {:<32} copied by {} from {}", format!("{} ({})", s(&sb["name"]), s(&sb["owner"])), s(&sb["by"]), s(&sb["from"]));
            }
            for r in v["readers"].as_array().into_iter().flatten() {
                println!("  read       by {:<32} {} reads, last {}", s(&r["actor"]), r["reads"], ago(r["last_at"].as_i64().unwrap_or_default()));
            }
            for k in v["knew"].as_array().into_iter().flatten() {
                let via = if k["via"] == "backup" { " (took a backup: it holds every folder)" } else { "" };
                println!("  knew       {:<32} {} reads, last {} (may no longer reveal it: {}){via}", s(&k["user"]), k["reads"], ago(k["last_at"].as_i64().unwrap_or_default()), s(&k["why"]));
                for r in k["registrations"].as_array().into_iter().flatten() {
                    println!("             {}", s(r));
                }
            }
            for b in v["backups"].as_array().into_iter().flatten() {
                let state = if !b["paused_at"].is_null() { " (paused)" } else if b["stopped"] == true { " (stopped: its maker may no longer back the project up)" } else { "" };
                println!("  backups    to bucket {:<22} sealed to {} (only its secret key's holder opens them), set up by {}{state}", s(&b["bucket"]), s(&b["recipient"]), s(&b["created_by"]));
            }
            eprintln!("Not counted: {}.", s(&v["uncounted"]));
        }
        Secrets::Export { format, name, namespace, change, at, allow } => {
            let at = at.as_deref().map(when).transpose()?;
            // shell and dotenv are loaded as this machine's environment (`eval` in a direnv
            // `.envrc`, direnv's `dotenv`, `set -a; .`, Node's `--env-file`), so they leave out
            // what steers its programs, as `roll run` does: rendered here from the JSON. docker is
            // a container's environment, and json, yaml and kubernetes start nothing.
            let sourced = match format.as_str() {
                "shell" | "sh" => Some(true),
                "dotenv" | "env" => Some(false),
                _ => None,
            };
            let asked = if sourced.is_some() { "json" } else { format.as_str() };
            let mut url = format!("{}{env}/values?{}&format={}", c.api.base, c.q(), enc(asked));
            for (k, v) in [("name", name), ("namespace", namespace), ("seq", change.map(|c| c.to_string())), ("at", at.map(|t| t.to_string()))] {
                if let Some(v) = v {
                    url.push_str(&format!("&{k}={}", enc(&v)));
                }
            }
            let path = url[c.api.base.len()..].to_string();
            let mut req = c.api.seq(&path, c.api.http.get(url));
            if let Some(k) = &c.api.bearer().await? {
                req = req.roll_auth(k);
            }
            let res = req.send().await?;
            crate::refuse_redirect(&c.api.base, &res)?;
            seen::saw(&c.api.base, &path, res.headers());
            let status = res.status();
            let text = zeroize::Zeroizing::new(res.text().await?);
            if !status.is_success() {
                let e: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                bail!("{}", e["error"].as_str().unwrap_or(status.as_str()));
            }
            let Some(shell) = sourced else {
                print!("{}", text.as_str());
                return Ok(());
            };
            let values: std::collections::BTreeMap<String, String> = serde_json::from_str(&text).map_err(|_| anyhow::anyhow!("rolld's values aren't a JSON object of strings"))?;
            let mut vars: Vec<_> = values.into_iter().map(|(k, v)| (k, zeroize::Zeroizing::new(v))).collect();
            crate::sys::without_steering(&mut vars, |(k, _)| Some(k.as_str()), &allow);
            let mut out = zeroize::Zeroizing::new(String::with_capacity(text.len() * 2));
            for (k, v) in &vars {
                // As rolld writes them (roll-secrets' dotenv.rs, docs/secrets.md "Quoting").
                let quoted = zeroize::Zeroizing::new(if shell { roll_secrets_ref::shell_value(v) } else { roll_secrets_ref::dotenv_value(v) });
                out.push_str(if shell { "export " } else { "" });
                out.push_str(k);
                out.push('=');
                out.push_str(&quoted);
                out.push('\n');
            }
            print!("{}", out.as_str());
        }
        Secrets::Envs(e) => envs(&c, e, json_out).await?,
        Secrets::History { key } => {
            let v = match &key {
                Some(k) => c.call(Method::GET, &format!("{env}/secrets/{}/versions?{}", enc(k), c.q()), None).await?,
                None => c.call(Method::GET, &format!("{env}/changes"), None).await?,
            };
            if json_out {
                return print(&v);
            }
            for r in v.as_array().into_iter().flatten() {
                match &key {
                    Some(_) => println!("v{:<4} #{:<5} {:<8} {:<20} {} {}", r["version"], r["seq"], s(&r["op"]), r["what"].as_array().map(|w| w.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default(), s(&r["by"]), ago(r["at"].as_i64().unwrap_or(0))),
                    None => println!("#{:<5} {:<9} {:>3} keys  {:<12} {}  {}", r["seq"], s(&r["kind"]), r["keys"], s(&r["by"]), ago(r["at"].as_i64().unwrap_or(0)), s(&r["message"])),
                }
            }
        }
        Secrets::Rollback { to, at } => {
            let body = match (to, at) {
                (Some(t), _) => json!({ "to": t }),
                (None, Some(a)) => json!({ "at": when(&a)? }),
                _ => bail!("rollback --to <change> or --at <time>"),
            };
            let v = c.call(Method::POST, &format!("{env}/rollback"), Some(body)).await.map_err(approval_hint)?;
            if json_out {
                return print(&v);
            }
            summary(&v);
        }
        Secrets::Diff { file: Some(file), .. } => {
            let text = std::fs::read_to_string(&file).with_context(|| format!("reading {file}"))?;
            let v = c.call(Method::POST, &format!("{env}/diff"), Some(import_body(&text, &c.at.path, false, false)?)).await?;
            if json_out {
                return print(&v);
            }
            let list = |k: &str| v[k].as_array().into_iter().flatten().map(s).collect::<Vec<_>>();
            for (k, mark, what) in [("added", "+", "only in the file"), ("changed", "~", "different here"), ("missing", "-", "not in the file"), ("references", "?", "has references: not compared"), ("linked", "?", "linked: not compared")] {
                for name in list(k) {
                    println!("{mark} {name:<32} {what}");
                }
            }
            let differs = list("added").len() + list("changed").len() + list("missing").len();
            if differs == 0 {
                eprintln!("{file} matches {}:{} ({} same)", c.at.env, c.at.path, list("same").len());
            } else {
                bail!("{file} differs from {}:{} in {differs} key(s)", c.at.env, c.at.path);
            }
        }
        Secrets::Diff { from, to, all, .. } => {
            let (from, to) = (from.unwrap_or_default(), to.unwrap_or_default());
            let v = c.call(Method::GET, &format!("{}/compare?from={}&to={}&{}", c.base(), enc(&from), enc(&to), c.q()), None).await?;
            if json_out {
                return print(&v);
            }
            let rows: Vec<&Value> = v["rows"].as_array().into_iter().flatten().filter(|r| all || r["status"] != "same").collect();
            let width = rows.iter().map(|r| s(&r["key"]).len()).max().unwrap_or(0);
            for r in &rows {
                let (mark, what) = diff_mark(r["status"].as_str().unwrap_or_default(), &from, &to);
                println!("{mark} {:width$}  {what}", s(&r["key"]));
            }
            let same = v["rows"].as_array().into_iter().flatten().filter(|r| r["status"] == "same").count();
            if rows.is_empty() {
                eprintln!("{from} and {to} match in {} ({same} keys)", c.at.path);
            } else if !all && same > 0 {
                eprintln!("{same} matching keys not shown (--all shows them)");
            }
        }
        Secrets::Promote { from, to, keys, all, dry_run, yes } => {
            let url = format!("{}/promote?from={}", c.env(&to), enc(&from));
            let mut ask_for = json!({ "path": c.at.path, "dry_run": true });
            if !keys.is_empty() {
                ask_for["keys"] = json!(keys);
            }
            let plan = c.call(Method::POST, &url, Some(ask_for)).await?;
            let rows = plan["rows"].as_array().cloned().unwrap_or_default();
            // Named keys are taken as named; otherwise those that differ by design stay unless --all.
            let (take, leave): (Vec<&Value>, Vec<&Value>) = rows.iter().partition(|r| !keys.is_empty() || all || r["per_environment"].is_null());
            if dry_run && json_out {
                return print(&plan);
            }
            // With --json, stdout is the answer alone: the list goes to stderr.
            for line in promotion_lines(&from, &to, &take, &leave) {
                if json_out { eprintln!("{line}") } else { println!("{line}") }
            }
            if dry_run {
                return Ok(());
            }
            if take.is_empty() {
                println!("Nothing to promote");
                return Ok(());
            }
            let n = format!("{} key{}", take.len(), if take.len() == 1 { "" } else { "s" });
            if !yes {
                let question = match plan["request"] == true {
                    true => format!("{to} takes changes through approvals: open a change request for {n}?"),
                    false => format!("Promote {n} into {to}?"),
                };
                if !(std::io::IsTerminal::is_terminal(&std::io::stdin()) && ask(&question)?) {
                    bail!("not promoted: pass --yes to promote these {n} without asking (--dry-run only lists them)");
                }
            }
            let picked: Vec<&str> = take.iter().filter_map(|r| r["key"].as_str()).collect();
            // What was listed, as it was: a source key that moved since is a 409 to look again.
            let expect: serde_json::Map<String, Value> = take.iter().filter_map(|r| Some((r["key"].as_str()?.to_string(), r["source_stamp"].clone()))).collect();
            let v = c.call(Method::POST, &url, Some(json!({ "path": c.at.path, "keys": picked, "expect": expect }))).await.map_err(approval_hint)?;
            if json_out {
                return print(&v);
            }
            match v["request"].as_object() {
                Some(r) => println!("Opened change request {} on {to}: it needs {} approval(s)", s(&r["id"]), r["approvals_needed"]),
                None => summary(&v),
            }
        }
        Secrets::Rotate { key } => {
            let v = c.call(Method::POST, &format!("{env}/secrets/{}/rotate?{}", enc(&key), c.q()), None).await?;
            if json_out {
                return print(&v);
            }
            // A rotation still going (roll apps redeploying what runs with a Postgres link's
            // credential) answers as pending; asking again meanwhile starts no second one.
            match v["pending"].is_object() {
                true => println!("{key}'s rotation of {} {} is still going", s(&v["pending"]["kind"]), s(&v["pending"]["ref"])),
                false => println!("Rotated {key}"),
            }
            // What the rotation reached (a Postgres link: the services roll apps redeployed, and
            // who else holds the old URL), or what's still to come (a certificate's order).
            for note in v["warnings"].as_array().into_iter().flatten() {
                println!("  {}", s(note));
            }
        }
        Secrets::Bind { key, hosts, header, query, untrusted } => {
            let (place, at) = match query {
                Some(q) => (json!({ "query": q }), format!("query parameter {q}")),
                None => (json!({ "header": header }), header),
            };
            let mut body = json!({ "hosts": hosts, "untrusted": untrusted });
            body.as_object_mut().expect("an object").extend(place.as_object().expect("an object").clone());
            let v = c.call(Method::PUT, &format!("{env}/secrets/{}/hosts?{}", enc(&key), c.q()), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("Bound {key} to {}, in {at}{}", hosts.join(", "), if untrusted { ", untrusted code too" } else { "" });
        }
        Secrets::Unbind { key } => {
            c.call(Method::DELETE, &format!("{env}/secrets/{}/hosts?{}", enc(&key), c.q()), None).await?;
            println!("Unbound {key}: its placeholders stop working");
        }
        Secrets::Requests { cmd } => {
            let r = cmd.unwrap_or(Requests::Ls { state: None });
            let (path, body) = match &r {
                Requests::Ls { state } => {
                    let v = c.call(Method::GET, &format!("{env}/requests{}", state.as_ref().map(|s| format!("?state={}", enc(s))).unwrap_or_default()), None).await?;
                    if json_out {
                        return print(&v);
                    }
                    for r in v.as_array().into_iter().flatten() {
                        println!("{}  {:<9} {}/{} approvals  {:<12} {}  {}", s(&r["id"]), s(&r["state"]), r["approvals"], r["approvals_needed"], s(&r["by"]), ago(r["at"].as_i64().unwrap_or(0)), s(&r["message"]));
                    }
                    return Ok(());
                }
                Requests::Approve { id, comment } => (format!("{id}/review"), json!({ "verdict": "approve", "comment": comment })),
                Requests::Reject { id, comment } => (format!("{id}/review"), json!({ "verdict": "reject", "comment": comment })),
                Requests::Apply { id, bypass, reason } => (format!("{id}/apply"), json!({ "bypass": bypass, "reason": reason })),
                Requests::Close { id } => (format!("{id}/close"), json!({})),
                Requests::Reopen { id } => (format!("{id}/reopen"), json!({})),
            };
            let v = c.call(Method::POST, &format!("{env}/requests/{}", path.split('/').map(enc).collect::<Vec<_>>().join("/")), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("{} is {}", s(&v["id"]), s(&v["state"]));
        }
        Secrets::RevealRequests { cmd } => {
            let (method, path, body) = match cmd.unwrap_or(RevealRequests::Ls { state: None }) {
                RevealRequests::Ls { state } => {
                    let v = c.call(Method::GET, &format!("{env}/reveal-requests{}", state.as_ref().map(|s| format!("?state={}", enc(s))).unwrap_or_default()), None).await?;
                    if json_out {
                        return print(&v);
                    }
                    for r in v.as_array().into_iter().flatten() {
                        let mark = if r["may_decide"] == true { "  waiting on you" } else { "" };
                        println!("{}  {:<8} {:<14} {}  {}  {}{mark}", s(&r["id"]), s(&r["state"]), s(&r["by"]), ago(r["created_at"].as_i64().unwrap_or(0)), s(&r["what"]), s(&r["reason"]));
                    }
                    return Ok(());
                }
                RevealRequests::Open { lasting: Some(l), reason, .. } => {
                    let l: Value = serde_json::from_str(&l).context("--lasting is the JSON a lasting_approval_required answer gave (its `lasting`)")?;
                    (Method::POST, format!("{env}/reveal-requests"), json!({ "kind": "lasting", "lasting": l, "reason": reason }))
                }
                RevealRequests::Open { keys, reason, lasting: None } => {
                    let keys = (!keys.is_empty()).then_some(keys);
                    (Method::POST, format!("{env}/reveal-requests"), json!({ "path": c.at.path, "keys": keys, "reason": reason }))
                }
                RevealRequests::Approve { id, note } => (Method::POST, format!("{env}/reveal-requests/{}/approve", enc(&id)), json!({ "note": note })),
                RevealRequests::Deny { id, note } => (Method::POST, format!("{env}/reveal-requests/{}/deny", enc(&id)), json!({ "note": note })),
                RevealRequests::Withdraw { id, note } => (Method::POST, format!("{env}/reveal-requests/{}/withdraw", enc(&id)), json!({ "note": note })),
            };
            let v = c.call(method, &path, Some(body)).await?;
            if json_out {
                return print(&v);
            }
            match s(&v["state"]).as_str() {
                "open" => println!("{} is waiting on another person's approval (a day at most); reveal once it's approved", s(&v["id"])),
                "approved" if v["kind"] == "lasting" => println!("{} is approved: {} may make it once, within an hour ({})", s(&v["id"]), s(&v["by"]), s(&v["what"])),
                "approved" => println!("{} is approved: {} may reveal it once, within an hour", s(&v["id"]), s(&v["by"])),
                state => println!("{} is {state}", s(&v["id"])),
            }
        }
        Secrets::Databases(d) => match d {
            DatabasesCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/outside-databases", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for d in v.as_array().into_iter().flatten() {
                    let roles: Vec<&str> = d["roles"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let group = d["group"].as_str().map(|g| format!("  dynamic in {g}")).unwrap_or_default();
                    println!("{}  {:<16} {:<32} {}{group}", s(&d["id"]), s(&d["name"]), s(&d["host"]), roles.join(" "));
                }
            }
            DatabasesCmd::Add { name, roles, group, ca, gateway } => {
                // The admin URL holds a password: never an argument.
                let url = read_secret("Admin URL (postgres://admin:…@host:5432/db, mysql://…, sqlserver://…, clickhouse://…, rabbitmq://…, rediss://…, mongodb+srv://…, elasticsearch://…, opensearch://… or cassandra://…)", false)?;
                let ca = ca.map(|p| std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))).transpose()?;
                let v = c.call(Method::POST, &format!("{}/outside-databases", c.base()), Some(json!({ "name": name, "url": url.trim(), "roles": roles, "group": group, "ca": ca, "gateway": gateway }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link DB_USER and DB_PASSWORD to it, managed (the roles take turns) or dynamic (a login per lease).", s(&v["name"]), s(&v["id"]));
            }
            DatabasesCmd::Set { id, name, ca, no_ca, url } => {
                let mut body = json!({});
                if let Some(n) = name {
                    body["name"] = json!(n);
                }
                if let Some(p) = ca {
                    body["ca"] = json!(std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?);
                } else if no_ca {
                    body["ca"] = json!("");
                }
                if url {
                    // The admin URL holds a password: never an argument.
                    let u = read_secret("New admin URL", false)?;
                    body["url"] = json!(u.trim());
                }
                let v = c.call(Method::PATCH, &format!("{}/outside-databases/{}", c.base(), enc(&id)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Changed {} ({})", s(&v["name"]), s(&v["host"]));
            }
            DatabasesCmd::RotateAdmin { id } => {
                let v = c.call(Method::POST, &format!("{}/outside-databases/{}/rotate-admin", c.base(), enc(&id)), None).await?;
                if json_out {
                    return print(&v);
                }
                println!("Rotated {}'s admin password: only roll knows it now.", s(&v["name"]));
            }
            DatabasesCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/outside-databases/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Gateways(g) => match g {
            GatewaysCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/gateways", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for g in v.as_array().into_iter().flatten() {
                    let st = &g["status"];
                    let state = match (st["online"].as_bool(), st["node"].as_str()) {
                        (Some(true), Some(node)) => format!("online on {node}, roll {}", s(&st["version"])),
                        _ => st["last_seen_at"].as_i64().map(|t| format!("offline, last seen {}", ago(t))).unwrap_or_else(|| "never connected".into()),
                    };
                    let allow: Vec<&str> = st["allow"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    println!("{}  {:<16} {state}{}", s(&g["id"]), s(&g["name"]), if allow.is_empty() { String::new() } else { format!("  allows {}", allow.join(" ")) });
                }
            }
            GatewaysCmd::Add { name, no_token } => {
                let v = c.call(Method::POST, &format!("{}/gateways", c.base()), Some(json!({ "name": name, "token": !no_token }))).await?;
                if json_out {
                    return print(&v);
                }
                let id = s(&v["gateway"]["id"]);
                match v["token"].as_str() {
                    Some(t) => {
                        println!("{t}");
                        eprintln!("Added gateway {name} ({id}). Its token is above, shown once. Inside the network:\n  ROLL_GATEWAY_TOKEN=… roll secrets gateways up --gateway {id} --allow HOST:PORT");
                    }
                    None => eprintln!("Added gateway {name} ({id}), without a token: make a workload identity with \"gateway\": \"{id}\" for it to log in."),
                }
            }
            GatewaysCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/gateways/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id} (its token is revoked)");
            }
            GatewaysCmd::Up { .. } => unreachable!("handled above"),
        },
        Secrets::Directories(d) => match d {
            DirectoriesCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/directories", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for d in v.as_array().into_iter().flatten() {
                    let accounts: Vec<&str> = d["managed_accounts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let users = d["user_base_dn"].as_str().map(|b| format!("  dynamic in {b}")).unwrap_or_default();
                    println!("{}  {:<16} {:<32} {:<16} {}{users}", s(&d["id"]), s(&d["name"]), s(&d["url"]), s(&d["flavor"]), accounts.join(" "));
                }
            }
            DirectoriesCmd::Add { name, url, bind_dn, flavor, accounts, user_base_dn, groups, ca, gateway } => {
                // The bind password: never an argument.
                let password = read_secret(&format!("Bind password for {bind_dn}"), false)?;
                let password = password.trim_end_matches(['\r', '\n']);
                let ca = ca.map(|p| std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))).transpose()?;
                let body = json!({ "name": name, "url": url, "bind_dn": bind_dn, "bind_password": password, "flavor": flavor, "managed_accounts": accounts, "user_base_dn": user_base_dn, "groups": groups, "ca": ca, "gateway": gateway });
                let v = c.call(Method::POST, &format!("{}/directories", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link LDAP_BIND_DN and LDAP_PASSWORD to it, managed (its accounts) or dynamic (a user per lease).", s(&v["name"]), s(&v["id"]));
            }
            DirectoriesCmd::Replace { id } => {
                let password = read_secret("The bind account's new password", false)?;
                let v = c.call(Method::PATCH, &format!("{}/directories/{}", c.base(), enc(&id)), Some(json!({ "bind_password": password.trim_end_matches(['\r', '\n']) }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Replaced {}'s bind password ({})", s(&v["name"]), s(&v["id"]));
            }
            DirectoriesCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/directories/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Atlas(d) => match d {
            AtlasCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/atlas-projects", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for a in v.as_array().into_iter().flatten() {
                    let list = |k: &str| a[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
                    let (users, roles) = (list("managed_users"), list("roles"));
                    let roles = if roles.is_empty() { String::new() } else { format!("  dynamic as {roles}") };
                    println!("{}  {:<16} {}  {:<24} {}{roles}", s(&a["id"]), s(&a["name"]), s(&a["group_id"]), s(&a["client_id"]), if users.is_empty() { "-" } else { &users });
                }
            }
            AtlasCmd::Add { name, group_id, client_id, managed_users, roles } => {
                // The service account's secret: never an argument.
                let secret = read_secret(&format!("Client secret for {client_id}"), false)?;
                let body = json!({ "name": name, "group_id": group_id, "client_id": client_id, "client_secret": secret.trim(), "managed_users": managed_users, "roles": roles });
                let v = c.call(Method::POST, &format!("{}/atlas-projects", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link MONGODB_USERNAME and MONGODB_PASSWORD to it (and MONGODB_CONNECTION_STRING with a cluster), managed (its two users) or dynamic (a user per lease).", s(&v["name"]), s(&v["id"]));
            }
            AtlasCmd::Replace { id } => {
                let secret = read_secret("The service account's new client secret", false)?;
                let v = c.call(Method::PATCH, &format!("{}/atlas-projects/{}", c.base(), enc(&id)), Some(json!({ "client_secret": secret.trim() }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Replaced {}'s client secret ({}): revoke the old one at Atlas now", s(&v["name"]), s(&v["id"]));
            }
            AtlasCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/atlas-projects/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Snowflake(d) => match d {
            SnowflakeCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/snowflake-accounts", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for a in v.as_array().into_iter().flatten() {
                    let roles: Vec<&str> = a["roles"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let managed = a["managed_user"].as_str().unwrap_or("-");
                    let roles = if roles.is_empty() { String::new() } else { format!("  dynamic as {}", roles.join(" ")) };
                    println!("{}  {:<16} {:<40} {:<8} {managed}{roles}", s(&a["id"]), s(&a["name"]), s(&a["host"]), s(&a["auth"]));
                }
            }
            SnowflakeCmd::Add { name, account, privatelink, admin_user, admin_role, key, auth, managed_user, roles } => {
                // The private key: a file or stdin, never an argument.
                let pem = match key.as_str() {
                    "-" => read_secret("The admin user's private key (PEM)", true)?,
                    _ => zeroize::Zeroizing::new(std::fs::read_to_string(&key).with_context(|| format!("reading {key}"))?),
                };
                let body = json!({ "name": name, "account": account, "privatelink": privatelink, "admin_user": admin_user, "admin_role": admin_role, "admin_private_key": pem.as_str(), "auth": auth, "managed_user": managed_user, "roles": roles });
                let v = c.call(Method::POST, &format!("{}/snowflake-accounts", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                let secret = if v["auth"] == "password" { "SNOWFLAKE_PASSWORD" } else { "SNOWFLAKE_PRIVATE_KEY" };
                println!("Added {} ({}): link SNOWFLAKE_USER, SNOWFLAKE_ACCOUNT and {secret} to it, managed (its user) or dynamic (a user per lease).", s(&v["name"]), s(&v["id"]));
            }
            SnowflakeCmd::Replace { id, key } => {
                // The private key: a file or stdin, never an argument.
                let pem = match key.as_str() {
                    "-" => read_secret("The admin user's new private key (PEM)", true)?,
                    _ => zeroize::Zeroizing::new(std::fs::read_to_string(&key).with_context(|| format!("reading {key}"))?),
                };
                let v = c.call(Method::PATCH, &format!("{}/snowflake-accounts/{}", c.base(), enc(&id)), Some(json!({ "admin_private_key": pem.as_str() }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Replaced {}'s admin key ({}, {}): unset the old public key on {} now", s(&v["name"]), s(&v["id"]), s(&v["admin_key_fp"]), s(&v["admin_user"]));
            }
            SnowflakeCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/snowflake-accounts/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::GithubApps(g) => match g {
            GithubAppsCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/github-apps", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for a in v.as_array().into_iter().flatten() {
                    println!("{}  {:<16} app {}  installation {}  {}", s(&a["id"]), s(&a["name"]), a["app_id"], a["installation_id"], s(&a["api_base"]));
                }
            }
            GithubAppsCmd::Add { name, app_id, installation, api_base, repositories, permissions } => {
                let permissions: serde_json::Map<String, Value> = permissions
                    .iter()
                    .map(|p| p.split_once(':').map(|(k, v)| (k.trim().to_string(), json!(v.trim()))).ok_or_else(|| anyhow::anyhow!("--permission is name:level (contents:read)")))
                    .collect::<anyhow::Result<_>>()?;
                // The private key: never an argument.
                let key = read_secret("The App's private key (PEM)", true)?;
                let v = c.call(Method::POST, &format!("{}/github-apps", c.base()), Some(json!({ "name": name, "app_id": app_id, "installation_id": installation, "private_key": key.trim(), "api_base": api_base, "repositories": repositories, "permissions": permissions }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link GITHUB_TOKEN to it, dynamic, for a token per lease.", s(&v["name"]), s(&v["id"]));
            }
            GithubAppsCmd::Replace { id } => {
                let key = read_secret("The App's new private key (PEM)", true)?;
                let v = c.call(Method::PATCH, &format!("{}/github-apps/{}", c.base(), enc(&id)), Some(json!({ "private_key": key.trim() }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Replaced {}'s private key ({}): delete the old one in the App's settings now", s(&v["name"]), s(&v["id"]));
            }
            GithubAppsCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/github-apps/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::KubernetesClusters(k) => match k {
            KubernetesClustersCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/kubernetes", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for k in v.as_array().into_iter().flatten() {
                    println!("{}  {:<16} {}  {}", s(&k["id"]), s(&k["name"]), s(&k["api_url"]), kube_reach(k));
                }
            }
            KubernetesClustersCmd::Add { name, api_url, ca, namespaces, cluster_wide } => {
                // The admin token is a credential: never an argument.
                let token = read_secret("Service account token roll manages the cluster with", false)?;
                let ca = ca.map(|p| std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))).transpose()?;
                let v = c.call(Method::POST, &format!("{}/kubernetes", c.base()), Some(json!({ "name": name, "api_url": api_url, "ca_pem": ca, "token": token.trim(), "namespaces": namespaces, "cluster_wide": cluster_wide }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link KUBE_TOKEN to it, dynamic, with options namespace and service_account, or role_rules for an account made per lease (KUBE_API_URL and KUBE_CA for a kubeconfig).", s(&v["name"]), s(&v["id"]));
            }
            KubernetesClustersCmd::Set { id, namespaces, cluster_wide } => {
                let mut body = json!({});
                if !namespaces.is_empty() {
                    body["namespaces"] = json!(namespaces);
                }
                if let Some(w) = cluster_wide {
                    body["cluster_wide"] = json!(w);
                }
                let v = c.call(Method::PATCH, &format!("{}/kubernetes/{}", c.base(), enc(&id)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("{}: {}", s(&v["name"]), kube_reach(&v));
            }
            KubernetesClustersCmd::Replace { id } => {
                let token = read_secret("The new service account token roll manages the cluster with", false)?;
                let v = c.call(Method::PATCH, &format!("{}/kubernetes/{}", c.base(), enc(&id)), Some(json!({ "token": token.trim() }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Replaced {}'s admin token ({})", s(&v["name"]), s(&v["id"]));
            }
            KubernetesClustersCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/kubernetes/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Saas(a) => match *a {
            SaasCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/saas", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for r in v.as_array().into_iter().flatten() {
                    let target: Vec<String> = r["target"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect();
                    let mut ends = r["credential_expires_at"].as_i64().map(|t| format!("  credential expires {}", day(t))).unwrap_or_default();
                    if r["retire_original"] == json!(true) {
                        ends.push_str("  retires the original secret");
                    }
                    println!("{}  {:<16} {:<9} {}{ends}", s(&r["id"]), s(&r["name"]), s(&r["vendor"]), target.join(" "));
                }
            }
            SaasCmd::Add { name, vendor, scopes, account_sid, domain, app_id, tenant, client_id, object_id, app_client_id, host, gitlab_project, gitlab_group, access_level, expires_days, openai_project, site, key, account_id, template, lifetime_days, owner, resource, confluent_environment, sonar_kind, sonar_project, jenkins_user, consumer_id, prisma_api, service_account, prisma_id, api_key_id, region, user_pool_id, aws_role, retire_original, credential_expires } => {
                let credential_expires_at = match credential_expires.as_deref().map(expiry).transpose()? {
                    Some(None) => anyhow::bail!("--credential-expires is when the credential ends: a date, RFC 3339 or how long from now"),
                    Some(Some(t)) => Some(t),
                    None => None,
                };
                let mut target = serde_json::Map::new();
                if !scopes.is_empty() {
                    target.insert("scopes".into(), json!(scopes));
                }
                for (k, v) in [("account_sid", account_sid), ("domain", domain), ("app_id", app_id), ("tenant", tenant), ("client_id", client_id), ("object_id", object_id), ("app_client_id", app_client_id), ("host", host), ("project", gitlab_project), ("group", gitlab_group), ("project_id", openai_project), ("site", site), ("key", key), ("account_id", account_id), ("template", template), ("owner", owner), ("resource", resource), ("environment", confluent_environment), ("kind", sonar_kind), ("project", sonar_project), ("user", jenkins_user), ("consumer_id", consumer_id), ("api", prisma_api), ("service_account", service_account), ("prisma_id", prisma_id), ("api_key_id", api_key_id), ("region", region), ("user_pool_id", user_pool_id), ("aws_role", aws_role)] {
                    if let Some(v) = v {
                        target.insert(k.into(), json!(v));
                    }
                }
                if let Some(n) = access_level {
                    target.insert("access_level".into(), json!(n));
                }
                if let Some(n) = expires_days {
                    target.insert("expires_days".into(), json!(n));
                }
                if let Some(n) = lifetime_days {
                    target.insert("lifetime_days".into(), json!(n));
                }
                let mut body = json!({ "name": name, "vendor": vendor, "target": target });
                // Cognito acts as the project's AWS role: nothing to read.
                if vendor != "cognito" {
                    // The vendor credential mints keys: never an argument.
                    let credential = read_secret(&format!("The {vendor} credential roll issues keys with"), false)?;
                    body["credential"] = json!(credential.trim());
                }
                if let Some(t) = credential_expires_at {
                    body["credential_expires_at"] = json!(t);
                }
                if retire_original {
                    body["retire_original"] = json!(true);
                }
                let v = c.call(Method::POST, &format!("{}/saas", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link a key to its secret (and id), managed, to have roll issue and rotate it.", s(&v["name"]), s(&v["id"]));
            }
            SaasCmd::Update { id, name, credential_stdin, credential_expires, retire_original, no_retire_original } => {
                let mut body = json!({});
                if retire_original || no_retire_original {
                    body["retire_original"] = json!(retire_original);
                }
                if let Some(n) = name {
                    body["name"] = json!(n);
                }
                if let Some(e) = credential_expires.as_deref() {
                    body["credential_expires_at"] = json!(expiry(e)?);
                }
                // The vendor credential mints keys: never an argument.
                if credential_stdin {
                    let credential = read_secret("The new credential roll issues keys with", false)?;
                    body["credential"] = json!(credential.trim());
                }
                if body.as_object().is_some_and(|o| o.is_empty()) {
                    anyhow::bail!("nothing to change: --name, --credential-stdin, --credential-expires or --[no-]retire-original");
                }
                let v = c.call(Method::PATCH, &format!("{}/saas/{}", c.base(), enc(&id)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                let ends = v["credential_expires_at"].as_i64().map(|t| format!("; the credential expires {}", day(t))).unwrap_or_default();
                println!("Updated {} ({}){ends}", s(&v["name"]), s(&v["id"]));
            }
            SaasCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/saas/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Kms { cmd } => {
            let v = match cmd {
                None => c.call(Method::GET, &format!("{}/kms", c.base()), None).await?,
                Some(KmsCmd::Set { key }) => c.call(Method::PUT, &format!("{}/kms", c.base()), Some(json!({ "key": key }))).await?,
                Some(KmsCmd::Rm) => c.call(Method::DELETE, &format!("{}/kms", c.base()), None).await?,
                Some(KmsCmd::RotateDataKey) => {
                    let v = c.call(Method::POST, &format!("{}/kms/rotate-data-key", c.base()), None).await?;
                    if json_out {
                        return print(&v);
                    }
                    let d = &v["data_key"];
                    println!("data key {} seals from now on; roll re-encrypts the {} sealed thing(s) the older key holds and then destroys it", d["current"], d["left"]);
                    return Ok(());
                }
            };
            if json_out {
                return print(&v);
            }
            match v["key"].as_str() {
                Some(k) => println!("the data key is wrapped by {k}: revoking roll's use of it locks roll out of this project"),
                None => println!("no customer-managed key: roll's deployment key seals the data key"),
            }
            let d = &v["data_key"];
            if let Some(current) = d["current"].as_u64() {
                let older: Vec<String> = d["older"].as_array().into_iter().flatten().map(|i| i.to_string()).collect();
                match (older.is_empty(), d["unreadable"].as_u64().unwrap_or(0)) {
                    (true, _) => println!("data key {current} seals everything"),
                    (false, 0) => println!("data key {current} seals; {} sealed thing(s) still under data key {}, which is destroyed once none is", d["left"], older.join(", ")),
                    (false, n) => println!("data key {current} seals; {} sealed thing(s) still under data key {}, {n} of which open with no key held: the older key is kept for them", d["left"], older.join(", ")),
                }
            }
        }
        Secrets::AwsRoles(a) => match a {
            AwsRolesCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/aws-roles", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for r in v.as_array().into_iter().flatten() {
                    println!("{}  {:<16} {:<11} {}", s(&r["id"]), s(&r["name"]), s(&r["trust"]), s(&r["role_arn"]));
                }
                eprintln!("Trust policies pin roll-secrets:{} (sts:ExternalId, or sub for roll's issuer)", c.project);
            }
            AwsRolesCmd::Add { name, role_arn, oidc } => {
                let trust = if oidc { "oidc" } else { "external_id" };
                let v = c.call(Method::POST, &format!("{}/aws-roles", c.base()), Some(json!({ "name": name, "role_arn": role_arn, "trust": trust }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and AWS_SESSION_TOKEN to it, dynamic.", s(&v["name"]), s(&v["id"]));
            }
            AwsRolesCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/aws-roles/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::AwsUsers(a) => match a {
            AwsUsersCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/aws-users", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for u in v.as_array().into_iter().flatten() {
                    println!("{}  {:<16} {:<24} as {}", s(&u["id"]), s(&u["name"]), s(&u["user"]), s(&u["role"]));
                }
            }
            AwsUsersCmd::Add { name, user, role } => {
                // A role by name too: the API takes its id.
                let roles = c.call(Method::GET, &format!("{}/aws-roles", c.base()), None).await?;
                let role = roles.as_array().into_iter().flatten().find(|r| r["name"] == role.as_str()).and_then(|r| r["id"].as_str()).map_or(role.clone(), str::to_string);
                let v = c.call(Method::POST, &format!("{}/aws-users", c.base()), Some(json!({ "name": name, "role": role, "user": user }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY to it, managed.", s(&v["name"]), s(&v["id"]));
            }
            AwsUsersCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/aws-users/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Clouds(cmd) => {
            let cr = &c;
            let add = |body: Value| async move {
                let v = cr.call(Method::POST, &format!("{}/cloud-accounts", cr.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Added {} ({}): link a key to it (access_token, dynamic) and each resolve gets a token of its own.", s(&v["name"]), s(&v["id"]));
                Ok(())
            };
            match cmd {
                CloudsCmd::Ls => {
                    let v = c.call(Method::GET, &format!("{}/cloud-accounts", c.base()), None).await?;
                    if json_out {
                        return print(&v);
                    }
                    for a in v.as_array().into_iter().flatten() {
                        let what = if a["cloud"] == "gcp" { s(&a["service_account"]).to_string() } else { format!("{} in {}", s(&a["client_id"]), s(&a["tenant"])) };
                        println!("{}  {:<6} {:<16} {what}", s(&a["id"]), s(&a["cloud"]), s(&a["name"]));
                    }
                    let issuer = c.call(Method::GET, "/v1/secrets/oidc/.well-known/openid-configuration", None).await.ok();
                    if let Some(i) = issuer {
                        eprintln!("Trust issuer {} with subject roll-secrets:{} (Azure's audience: api://AzureADTokenExchange)", s(&i["issuer"]), c.project);
                    }
                }
                CloudsCmd::AddGcp { name, audience, service_account } => add(json!({ "name": name, "cloud": "gcp", "audience": audience, "service_account": service_account })).await?,
                CloudsCmd::AddAzure { name, tenant, client_id, scope } => {
                    let mut body = json!({ "name": name, "cloud": "azure", "tenant": tenant, "client_id": client_id });
                    if let Some(scope) = scope {
                        body["scope"] = json!(scope);
                    }
                    add(body).await?
                }
                CloudsCmd::Rm { id } => {
                    c.call(Method::DELETE, &format!("{}/cloud-accounts/{}", c.base(), enc(&id)), None).await?;
                    println!("Removed {id}");
                }
            }
        }
        Secrets::SshCas(cmd) => match cmd {
            SshCasCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/ssh-cas", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for a in v.as_array().into_iter().flatten() {
                    let p: Vec<&str> = a["principals"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    println!("{}  {:<16} {}  up to {} h", s(&a["id"]), s(&a["name"]), p.join(","), a["max_hours"]);
                }
            }
            SshCasCmd::Add { name, principals, max_hours, host_domains, max_host_days, environments, source_address, force_command } => {
                let mut body = json!({ "name": name, "principals": principals, "host_domains": host_domains, "environments": environments, "source_address": source_address });
                if let Some(c) = force_command {
                    body["force_command"] = json!(c);
                }
                if let Some(h) = max_hours {
                    body["max_hours"] = json!(h);
                }
                if let Some(d) = max_host_days {
                    body["max_host_days"] = json!(d);
                }
                let v = c.call(Method::POST, &format!("{}/ssh-cas", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("Made {} ({}): servers trust `roll secrets ssh-cas key {}`; link SSH_CERT and SSH_KEY to it with options.principals.", s(&v["name"]), s(&v["id"]), s(&v["name"]));
            }
            SshCasCmd::Key { id } => {
                let v = c.call(Method::GET, &format!("{}/ssh-cas", c.base()), None).await?;
                let ca = v.as_array().into_iter().flatten().find(|a| a["id"] == id.as_str() || a["name"] == id.as_str()).ok_or_else(|| anyhow::anyhow!("no SSH CA {id}"))?;
                println!("{}", s(&ca["public_key"]));
            }
            SshCasCmd::SignHost { id, public_key, hosts, days } => {
                let line = if public_key == "-" {
                    let mut t = String::new();
                    std::io::stdin().read_to_string(&mut t).context("reading the host key from stdin")?;
                    public_line(&t, "stdin")?
                } else {
                    read_public_key(&public_key)?.0
                };
                let list = c.call(Method::GET, &format!("{}/ssh-cas", c.base()), None).await?;
                let ca = list.as_array().into_iter().flatten().find(|a| a["id"] == id.as_str() || a["name"] == id.as_str()).ok_or_else(|| anyhow::anyhow!("no SSH CA {id}"))?;
                let v = c.call(Method::POST, &format!("{}/ssh-cas/{}/sign-host", c.base(), enc(&s(&ca["id"]).to_string())), Some(json!({ "public_key": line.trim(), "hosts": hosts, "days": days }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("{}", s(&v["certificate"]));
                eprintln!("sshd: HostCertificate <this file>; clients: {}", s(&v["known_hosts"]));
            }
            SshCasCmd::SignUser { id, public_key, principals, ttl_minutes, source_address, force_command } => {
                let line = read_public_key(&public_key)?.0;
                let ca = ca_named(&c, &id, "ssh-cas").await?;
                let body = json!({ "public_key": line.trim(), "principals": principals, "ttl_minutes": ttl_minutes, "source_address": source_address, "force_command": force_command });
                let v = c.call(Method::POST, &format!("{}/ssh-cas/{}/sign-user", c.base(), enc(&ca)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("{}", s(&v["certificate"]));
                eprintln!("for {} until {} (serial {})", principals.join(", "), day(v["valid_before"].as_i64().unwrap_or_default()), s(&v["serial"]));
            }
            SshCasCmd::KnownHosts { id } => {
                let v = c.call(Method::GET, &format!("{}/ssh-cas", c.base()), None).await?;
                let ca = v.as_array().into_iter().flatten().find(|a| a["id"] == id.as_str() || a["name"] == id.as_str()).ok_or_else(|| anyhow::anyhow!("no SSH CA {id}"))?;
                println!("{}", ca["known_hosts"].as_str().ok_or_else(|| anyhow::anyhow!("{id} signs no hosts: make one with --host-domain"))?);
            }
            SshCasCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/ssh-cas/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
        },
        Secrets::Cas(cmd) => match cmd {
            CasCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/cas", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for a in v.as_array().into_iter().flatten() {
                    let domains: Vec<&str> = a["domains"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    println!("{}  {:<16} {}{}  up to {} days", s(&a["id"]), s(&a["name"]), domains.join(","), if a["allow_ip"] == true { " +IPs" } else { "" }, a["max_days"]);
                }
            }
            CasCmd::Add { name, domains, allow_ip, max_days, environments, intermediate, csr } => {
                let mut body = json!({ "name": name, "domains": domains, "allow_ip": allow_ip, "environments": environments, "intermediate": intermediate });
                if let Some(d) = max_days {
                    body["max_days"] = json!(d);
                }
                let v = c.call(Method::POST, &format!("{}/cas", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                if intermediate {
                    match csr {
                        Some(path) => std::fs::write(&path, s(&v["csr"])).with_context(|| format!("writing {}", path.display()))?,
                        None => print!("{}", s(&v["csr"])),
                    }
                    eprintln!("Made {} ({}), pending: have your root sign its CSR, then `roll secrets cas chain {} cert.pem --chain root.pem`.", s(&v["name"]), s(&v["id"]), s(&v["name"]));
                    return Ok(());
                }
                println!("Made {} ({}): link TLS_CERT, TLS_KEY and TLS_CA to it with options.names; `roll secrets cas cert {}` prints what clients trust.", s(&v["name"]), s(&v["id"]), s(&v["id"]));
            }
            CasCmd::Chain { id, certificate, chain, unconstrained } => {
                let read = |p: &std::path::Path| std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()));
                let mut body = json!({ "certificate": read(&certificate)? });
                if unconstrained {
                    body["unconstrained"] = json!(true);
                }
                if let Some(p) = chain {
                    body["chain"] = json!(read(&p)?);
                }
                let v = c.call(Method::PUT, &format!("{}/cas/{}/chain", c.base(), enc(&ca_id(&c, &id).await?)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                let domains: Vec<&str> = v["domains"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                println!("{} is active: it signs for {}; its certificates come with the chain up to your root (ca_chain, TLS_CA_CHAIN).", s(&v["name"]), domains.join(", "));
            }
            CasCmd::Renew { id, rekey, days } => {
                let v = c.call(Method::POST, &format!("{}/cas/{}/renew", c.base(), enc(&ca_id(&c, &id).await?)), Some(json!({ "rekey": rekey, "days": days }))).await?;
                if json_out {
                    return print(&v);
                }
                print!("{}", s(&v["certificate"]));
                if rekey {
                    eprintln!(
                        "{} has a new key (its key {}): trust the certificate above beside the old root until that ends; servers present ca_chain (TLS_CA_CHAIN), cross-signed by the old root, meanwhile. `roll secrets cas ls --json` has both cross-signed certificates.",
                        s(&v["name"]),
                        v["generation"]
                    );
                } else {
                    eprintln!("{} renewed on the same key: what it signed verifies against the old certificate and this one.", s(&v["name"]));
                }
            }
            CasCmd::Cert { id } => {
                let v = c.call(Method::GET, &format!("{}/cas", c.base()), None).await?;
                let ca = v.as_array().into_iter().flatten().find(|a| a["id"] == id.as_str() || a["name"] == id.as_str()).ok_or_else(|| anyhow::anyhow!("no CA {id}"))?;
                print!("{}", s(&ca["certificate"]));
            }
            CasCmd::Sign { id, csr, days, ttl_minutes, chain, environment } => {
                let pem = if csr == "-" {
                    let mut t = String::new();
                    std::io::stdin().read_to_string(&mut t).context("reading the CSR from stdin")?;
                    t
                } else {
                    std::fs::read_to_string(&csr).with_context(|| format!("reading {csr}"))?
                };
                let v = c.call(Method::POST, &format!("{}/cas/{}/sign", c.base(), enc(&ca_id(&c, &id).await?)), Some(json!({ "csr": pem, "days": days, "ttl_minutes": ttl_minutes, "environment": environment }))).await?;
                if json_out {
                    return print(&v);
                }
                print!("{}", s(&v["certificate"]));
                if chain {
                    print!("{}", s(&v["ca"]));
                }
                eprintln!("signed for {} until {} (serial {})", v["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", "), day(v["not_after"].as_i64().unwrap_or_default()), s(&v["serial"]));
            }
            CasCmd::Certs { id } => {
                let v = c.call(Method::GET, &format!("{}/cas/{}/certificates", c.base(), enc(&ca_id(&c, &id).await?)), None).await?;
                if json_out {
                    return print(&v);
                }
                for x in v.as_array().into_iter().flatten() {
                    let names: Vec<&str> = x["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                    let state = x["revoked_at"].as_i64().map_or_else(|| format!("until {}", day(x["not_after"].as_i64().unwrap_or_default())), |t| format!("revoked {}{}", day(t), x["reason"].as_str().map(|r| format!(" ({r})")).unwrap_or_default()));
                    println!("{}  {:<4} {}  {}", s(&x["serial"]), s(&x["source"]), names.join(","), state);
                }
            }
            CasCmd::Revoke { id, serial, reason } => {
                let mut body = json!({ "serial": serial });
                if let Some(r) = &reason {
                    body["reason"] = json!(r);
                }
                c.call(Method::POST, &format!("{}/cas/{}/revoke", c.base(), enc(&ca_id(&c, &id).await?)), Some(body)).await?;
                println!("Revoked {serial}{}: on the CA's CRL until it expires", reason.map(|r| format!(" ({r})")).unwrap_or_default());
            }
            CasCmd::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/cas/{}", c.base(), enc(&id)), None).await?;
                println!("Removed {id}");
            }
            CasCmd::Acme(cmd) => acme(&c, cmd, json_out).await?,
            CasCmd::Devices(cmd) => devices(&c, cmd, json_out).await?,
            CasCmd::Est(cmd) => est(&c, cmd, json_out).await?,
            CasCmd::Scep(cmd) => scep(&c, cmd, json_out).await?,
        },
        Secrets::PublicCerts(cmd) => public_certs(&c, cmd, json_out).await?,
        Secrets::Transit(t) => match t {
            TransitCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/transit", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for k in v.as_array().into_iter().flatten() {
                    let every = k["auto_rotate_period"].as_u64().filter(|p| *p > 0).map(|p| format!("  rotates every {}", period(p))).unwrap_or_default();
                    println!("{:<20} {:<13} v{}  decrypts from v{}{every}", s(&k["name"]), s(&k["type"]), k["latest_version"], k["min_decrypt_version"]);
                }
            }
            TransitCmd::Add { name, key_type, auto_rotate } => {
                let mut body = json!({ "name": name });
                if let Some(t) = key_type {
                    body["type"] = json!(t);
                }
                if let Some(p) = auto_rotate {
                    body["auto_rotate_period"] = json!(p);
                }
                let v = c.call(Method::POST, &format!("{}/transit", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                if s(&v["type"]) == "aes256-gcm96" {
                    println!("Made encryption key {}: `roll secrets transit encrypt {}` encrypts stdin.", s(&v["name"]), s(&v["name"]));
                } else {
                    println!("Made {} key {}: `roll secrets transit sign {}` signs stdin; `roll secrets transit public {}` prints its public key.", s(&v["type"]), s(&v["name"]), s(&v["name"]), s(&v["name"]));
                }
            }
            TransitCmd::AutoRotate { name, period: p } => {
                let p = if p == "off" { "0".to_string() } else { p };
                let v = c.call(Method::PATCH, &format!("{}/transit/{}", c.base(), enc(&name)), Some(json!({ "auto_rotate_period": p }))).await?;
                if json_out {
                    return print(&v);
                }
                match v["auto_rotate_period"].as_u64().filter(|p| *p > 0) {
                    Some(p) => println!("{} rotates every {}, next on {}", s(&v["name"]), period(p), day(v["next_rotation"].as_i64().unwrap_or_default())),
                    None => println!("{} rotates only by hand", s(&v["name"])),
                }
            }
            TransitCmd::Rotate { name } => {
                let v = c.call(Method::POST, &format!("{}/transit/{}/rotate", c.base(), enc(&name)), None).await?;
                println!("{} is at version {}", s(&v["name"]), v["latest_version"]);
            }
            TransitCmd::Encrypt { name, context } => {
                use base64::Engine;
                let mut plain = Vec::new();
                std::io::stdin().read_to_end(&mut plain).context("reading stdin")?;
                let v = c.call(Method::POST, &format!("{}/transit/{}/encrypt", c.base(), enc(&name)), Some(json!({ "plaintext": base64::engine::general_purpose::STANDARD.encode(&plain), "context": context }))).await?;
                println!("{}", s(&v["ciphertext"]));
            }
            TransitCmd::Decrypt { name, context } => {
                use base64::Engine;
                use std::io::Write;
                let mut ct = String::new();
                std::io::stdin().read_to_string(&mut ct).context("reading stdin")?;
                let v = c.call(Method::POST, &format!("{}/transit/{}/decrypt", c.base(), enc(&name)), Some(json!({ "ciphertext": ct.trim(), "context": context }))).await?;
                let plain = base64::engine::general_purpose::STANDARD.decode(s(&v["plaintext"])).context("the plaintext isn't base64")?;
                std::io::stdout().write_all(&plain)?;
            }
            TransitCmd::Import { name, vault_version } => {
                let key = read_secret("The key (32 bytes, base64)", false)?;
                let body = json!({ "key": key.trim(), "vault_version": vault_version });
                let list = c.call(Method::GET, &format!("{}/transit", c.base()), None).await?;
                let v = if list.as_array().into_iter().flatten().any(|k| k["name"] == name.as_str()) {
                    c.call(Method::POST, &format!("{}/transit/{}/rotate", c.base(), enc(&name)), Some(body)).await?
                } else {
                    let mut body = body;
                    body["name"] = json!(name);
                    c.call(Method::POST, &format!("{}/transit", c.base()), Some(body)).await?
                };
                println!("{} is at version {} (brought{})", s(&v["name"]), v["latest_version"], vault_version.map(|n| format!(", Vault's version {n}")).unwrap_or_default());
            }
            TransitCmd::Sign { name, how } => {
                use base64::Engine;
                let mut input = Vec::new();
                std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
                let body = how.into_body(json!({ "input": base64::engine::general_purpose::STANDARD.encode(&input) }));
                let v = c.call(Method::POST, &format!("{}/transit/{}/sign", c.base(), enc(&name)), Some(body)).await?;
                println!("{}", s(&v["signature"]));
            }
            TransitCmd::Hmac { name } => println!("{}", transit_stdin(&c, &name, "hmac", "hmac").await?),
            TransitCmd::Verify { name, signature, how } => {
                use base64::Engine;
                let mut input = Vec::new();
                std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
                let body = how.into_body(json!({ "input": base64::engine::general_purpose::STANDARD.encode(&input), "signature": signature }));
                let v = c.call(Method::POST, &format!("{}/transit/{}/verify", c.base(), enc(&name)), Some(body)).await?;
                if v["valid"] != true {
                    bail!("the signature doesn't match");
                }
                eprintln!("the signature matches");
            }
            TransitCmd::Public { name } => {
                let v = c.call(Method::GET, &format!("{}/transit/{}/public", c.base(), enc(&name)), None).await?;
                if json_out {
                    return print(&v);
                }
                for k in v.as_array().into_iter().flatten() {
                    println!("# {name} v{}\n{}", k["version"], s(&k["pem"]).trim_end());
                }
            }
            TransitCmd::Rm { name, confirm } => {
                c.call(Method::DELETE, &format!("{}/transit/{}?confirm={}", c.base(), enc(&name), enc(&confirm)), None).await?;
                println!("Deleted {name}");
            }
            TransitCmd::HmacVerify { name, hmac } => {
                use base64::Engine;
                let mut input = Vec::new();
                std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
                let v = c.call(Method::POST, &format!("{}/transit/{}/hmac/verify", c.base(), enc(&name)), Some(json!({ "input": base64::engine::general_purpose::STANDARD.encode(&input), "hmac": hmac }))).await?;
                if v["valid"] != true {
                    bail!("the HMAC doesn't match");
                }
                eprintln!("the HMAC matches");
            }
            TransitCmd::Rewrap { name, context } => transit_rewrap(&c, &name, context, json_out).await?,
            TransitCmd::Datakey { name, key_file, context } => {
                if key_file.is_none() && !json_out {
                    bail!("the data key goes to --key-file (or --json prints it with its ciphertext)");
                }
                let v = c.call(Method::POST, &format!("{}/transit/{}/datakey", c.base(), enc(&name)), Some(json!({ "context": context }))).await?;
                if json_out {
                    return print(&v);
                }
                if let Some(path) = key_file {
                    write_private(&path, &s(&v["plaintext"])).with_context(|| format!("writing the data key to {}", path.display()))?;
                    println!("{}", s(&v["ciphertext"]));
                    eprintln!("The data key is in {} (base64); keep its ciphertext beside the data.", path.display());
                }
            }
            TransitCmd::Retire { name, min_version } => {
                let v = c.call(Method::PATCH, &format!("{}/transit/{}", c.base(), enc(&name)), Some(json!({ "min_decrypt_version": min_version }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("{} decrypts from version {} (newest {})", s(&v["name"]), v["min_decrypt_version"], v["latest_version"]);
            }
        },
        Secrets::Rotators(cmd) => rotators(&c, cmd, json_out).await?,
        Secrets::Placeholders(cmd) => match cmd {
            PlaceholdersCmd::Ls => {
                let v = c.call(Method::GET, &format!("{}/placeholders", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
                for p in v.as_array().into_iter().flatten() {
                    let state = match (p["revoked_at"].as_i64(), p["expires_at"].as_i64().unwrap_or_default()) {
                        (Some(at), _) => format!("ended {}", ago(at)),
                        (None, at) if at <= now => "expired".to_string(),
                        (None, at) => format!("until {}", day(at)),
                    };
                    println!("{}  {}:{}{}  {}  {state}", s(&p["id"]), s(&p["environment"]), s(&p["path"]), s(&p["key"]), s(&p["consumer"]));
                }
            }
            PlaceholdersCmd::Revoke { id } => {
                c.call(Method::DELETE, &format!("{}/placeholders/{}", c.base(), enc(&id)), None).await?;
                println!("Revoked {id}: the proxy no longer swaps it");
            }
            PlaceholdersCmd::End { consumer } => {
                let v = c.call(Method::DELETE, &format!("{}/placeholders?consumer={}", c.base(), enc(&consumer)), None).await?;
                if json_out {
                    return print(&v);
                }
                let n = v["ended"].as_u64().unwrap_or_default();
                println!("Ended {n} placeholder{} of {consumer}", if n == 1 { "" } else { "s" });
            }
        },
        // A project's tokens are roll-access's (docs/permissions.md): one rule on this project's
        // secrets, listed by what they're for, revoked one at a time.
        Secrets::Tokens { cmd } => match cmd.unwrap_or(Tokens::Ls) {
            Tokens::Ls => {
                // Every page: a project's tokens are a few, and each line here is one of them.
                let mut all: Vec<Value> = Vec::new();
                let mut after = String::new();
                loop {
                    let v = c.call(Method::GET, &format!("/v1/access/tokens?product=secrets&resource={}{after}", enc(&c.project)), None).await?;
                    all.extend(v["tokens"].as_array().cloned().unwrap_or_default());
                    match v["next"].as_str() {
                        Some(n) => after = format!("&after={}", enc(n)),
                        None => break,
                    }
                }
                let v = Value::Array(all);
                if json_out {
                    return print(&v);
                }
                for t in v.as_array().into_iter().flatten() {
                    let list = |x: &Value| x.as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_else(|| "all".into());
                    let rule = t["rules"].as_array().and_then(|r| r.iter().find(|r| r["product"] == "secrets")).cloned().unwrap_or_default();
                    let actions = rule["actions"].as_object().map(|a| a.iter().map(|(k, v)| if v == "ask" { format!("{k}?") } else { k.clone() }).collect::<Vec<_>>().join(",")).unwrap_or_default();
                    let state = if t["revoked_at"].is_null() { t["last_used_at"].as_i64().map(|at| format!("used {}", ago(at))).unwrap_or_else(|| "never used".into()) } else { "revoked".into() };
                    // A signer's rule names its CAs (`ca:<id>`) where others name the project.
                    let signs = rule["resources"][0]["index"].as_str().filter(|ix| ix.starts_with("ca:")).map(|ix| format!("  signs {}", ix.split(',').map(|p| p.trim_start_matches("ca:")).collect::<Vec<_>>().join(","))).unwrap_or_default();
                    println!("{}  {:<20} envs {}  paths {}  keys {}  {}{signs}  {}", s(&t["id"]), s(&t["name"]), list(&rule["environments"]), list(&rule["paths"]), list(&rule["keys"]), actions, state);
                }
            }
            Tokens::Create { name, envs, all_environments, paths, keys, actions, scan_only, sign_cas, ttl_days, no_expiry, allow_ips } => {
                let actions = if scan_only {
                    vec!["scan".to_string()]
                } else if !sign_cas.is_empty() {
                    vec!["write".to_string()]
                } else if actions.is_empty() {
                    vec!["read".to_string(), "reveal".to_string()]
                } else {
                    actions
                };
                // A scanner checks pushes against every environment's values (production's
                // first) and can read none of them.
                let all_environments = all_environments || (scan_only && envs.is_empty());
                let mut rule = json!({ "product": "secrets", "resources": [{ "project": c.project }], "actions": actions.iter().map(|a| (a.clone(), json!("allow"))).collect::<serde_json::Map<_, _>>() });
                // `write` on those CAs alone (`{id, index: "ca:<id>,…"}`): signing, and nothing else.
                if !sign_cas.is_empty() {
                    let parts: Vec<String> = ca_ids(&c, &sign_cas).await?.iter().map(|id| format!("ca:{id}")).collect();
                    rule["resources"] = json!([{ "id": c.project, "index": parts.join(",") }]);
                }
                // Least privilege: the API reads a rule without environments as all of them, so
                // the CLI always says which, and all only when asked.
                let reach = if all_environments {
                    "every environment".to_string()
                } else {
                    let envs = if envs.is_empty() { vec![token_env(&c, &args).await?] } else { envs };
                    let named = envs.join(", ");
                    rule["environments"] = json!(envs);
                    named
                };
                if !paths.is_empty() {
                    rule["paths"] = json!(paths);
                }
                let reach = if !sign_cas.is_empty() {
                    format!("signs under {} in {reach}", sign_cas.join(", "))
                } else if keys.is_empty() {
                    reach
                } else {
                    let named = format!("{reach}, keys {}", keys.join(", "));
                    rule["keys"] = json!(keys);
                    named
                };
                let mut body = json!({ "name": name, "rules": [rule] });
                // The API keeps a token without `expires_at` for good: the CLI sends one unless
                // told not to.
                let days = if no_expiry { None } else { Some(ttl_days.unwrap_or(90)) };
                if let Some(d) = days {
                    anyhow::ensure!(d > 0, "--ttl-days is positive");
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
                    body["expires_at"] = json!(now + d * 86_400_000);
                }
                if !allow_ips.is_empty() {
                    body["ip_allow"] = json!(allow_ips);
                }
                let v = c.call(Method::POST, "/v1/access/tokens", Some(body)).await?;
                // On stderr, so a script that reads the token or the JSON still sees them.
                if all_environments && !scan_only {
                    eprintln!("warning: it reaches every environment, protected ones and ones made later included");
                }
                if no_expiry {
                    eprintln!("warning: it never expires; revoke it when nothing uses it: roll secrets tokens revoke {}", s(&v["grant"]["id"]));
                }
                if json_out {
                    return print(&v);
                }
                println!("{}", s(&v["token"]));
                let life = days.map_or_else(|| "never expires".to_string(), |d| format!("expires in {d} days"));
                let what = if sign_cas.is_empty() { format!(", {}", actions.join("+")) } else { String::new() };
                eprintln!("Created {} ({}): {reach}{what}, {life}. This is the only time it's shown: use it as ROLL_TOKEN.", s(&v["grant"]["name"]), s(&v["grant"]["id"]));
            }
            Tokens::Revoke { id } => {
                c.call(Method::DELETE, &format!("/v1/access/tokens/{}", enc(&id)), None).await?;
                println!("Revoked {id}");
            }
        },
        Secrets::Keygen { .. } | Secrets::Key(_) | Secrets::Unseal { .. } | Secrets::Find { .. } | Secrets::Recover { .. } | Secrets::Doctor | Secrets::Health { all: true, .. } | Secrets::Issuer { .. } | Secrets::Policy { .. } | Secrets::Agent(_) | Secrets::Mount(_) => unreachable!("handled before a project is picked"),
        Secrets::Backup { cmd: Some(BackupCmd::Verify { file, latest_from_bucket, key }), .. } => {
            let sealed = match (file, latest_from_bucket) {
                (Some(file), _) => serde_json::from_str(&std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?)?,
                (None, _) => c.call(Method::GET, &format!("{}/backup/latest", c.base()), None).await?,
            };
            let archive = open_backup(&key, &sealed)?;
            let r = c.call(Method::POST, &format!("{}/backup/verify", c.base()), Some(archive)).await?;
            if json_out {
                return print(&r);
            }
            if let Some(k) = sealed["key"].as_str() {
                println!("{k}: opened with the key.");
            }
            print_verified(&r, &c.project);
        }
        Secrets::Backup { to, out, force, .. } => {
            let to = to.ok_or_else(|| anyhow::anyhow!("backup --to <public key> (`roll secrets keygen` makes one), or `backup verify`"))?;
            // Asked before the backup is made: nothing is read for a file that won't be written.
            if let Some(path) = out.as_deref().filter(|p| !force && std::fs::symlink_metadata(p).is_ok()) {
                confirm_replace(path)?;
            }
            let v = c.call(Method::POST, &format!("{}/backup", c.base()), Some(json!({ "recipient": to }))).await?;
            for w in v["warnings"].as_array().into_iter().flatten() {
                eprintln!("warning: {}", s(w));
            }
            let text = serde_json::to_string_pretty(&v)?;
            match out {
                Some(path) => {
                    replace_private(&path.to_string_lossy(), &text)?;
                    eprintln!("Backed up {} to {}: sealed, only the secret key opens it.", c.project, path.display());
                }
                None => println!("{text}"),
            }
        }
        Secrets::BackupSchedule { bucket, to, every, keep, off } => {
            let path = format!("{}/backup/schedule", c.base());
            if off {
                c.call(Method::DELETE, &path, None).await?;
                println!("Stopped scheduled backups of {} (the ones made stay in the bucket).", c.project);
                return Ok(());
            }
            let v = match (bucket, to) {
                (Some(bucket), Some(to)) => c.call(Method::PUT, &path, Some(json!({ "bucket": bucket, "recipient": to, "every_hours": every, "keep": keep }))).await?,
                _ => c.call(Method::GET, &path, None).await?,
            };
            if json_out {
                return print(&v);
            }
            if v.is_null() {
                println!("{} isn't backed up on a schedule.", c.project);
                return Ok(());
            }
            println!("{} backs up to bucket {} every {} h, keeping {}.", c.project, s(&v["bucket"]), v["every_hours"], v["keep"]);
            match (v["last_key"].as_str(), v["last_error"].as_str()) {
                (_, Some(e)) => println!("The last attempt failed: {e}"),
                (Some(k), None) => println!("The last one: {k}"),
                _ => println!("The first one is due now."),
            }
        }
        Secrets::Restore { file, key, dry_run } => {
            let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?)?;
            let archive = open_backup(&key, &v)?;
            if dry_run {
                let r = c.call(Method::POST, &format!("{}/backup/verify", c.base()), Some(archive)).await?;
                if json_out {
                    return print(&r);
                }
                let n = |part: &str| r[part]["archive"].as_u64().unwrap_or(0);
                println!(
                    "A restore into {} would bring back {} environments, {} keys, {} registrations, {} identities (disabled) and {} syncs (paused). Nothing was written.",
                    c.project,
                    n("environments"),
                    n("keys"),
                    n("registrations"),
                    n("identities"),
                    n("syncs")
                );
                if r["registrations"]["live"].as_u64().unwrap_or(0) > 0 {
                    println!("{} has {} registrations already: one of the same name is kept as it is, not restored.", c.project, r["registrations"]["live"]);
                }
                let left_out: Vec<String> = r["left_out"].as_array().into_iter().flatten().map(s).collect();
                if !left_out.is_empty() {
                    println!("Not in the backup, registered again by hand: {}", left_out.join(", "));
                }
                if r["live_keys"].as_u64().unwrap_or(0) > 0 {
                    bail!("{} has {} keys: a restore goes only into a project with none", c.project, r["live_keys"]);
                }
                return Ok(());
            }
            let r = c.call(Method::POST, &format!("{}/restore", c.base()), Some(archive)).await?;
            if json_out {
                return print(&r);
            }
            if r["resumed"] == true {
                println!("Resumed a restore of this backup that had stopped part-way: what it wrote is kept.");
            }
            println!(
                "Restored {} environments, {} keys and {} registrations into {}",
                r["environments"], r["secrets"], r["registrations"], c.project
            );
            let waiting = r["identities"].as_u64().unwrap_or(0) + r["syncs"].as_u64().unwrap_or(0);
            if waiting > 0 {
                println!("{} identities and {} syncs wait, disabled and paused: an admin resumes each, and acts as its maker from then on.", r["identities"], r["syncs"]);
            }
            for w in r["warnings"].as_array().into_iter().flatten() {
                eprintln!("warning: {}", s(w));
            }
        }
        Secrets::Imports(cmd) => {
            let url = format!("{env}/imports?{}", c.q());
            let list = c.call(Method::GET, &url, None).await?;
            let mut rows: Vec<Value> = list.as_array().cloned().unwrap_or_default();
            let parse = |from: &str, project: &Option<String>| {
                let (e, p) = from.split_once(':').unwrap_or((from, "/"));
                let mut v = json!({ "environment": e, "path": p });
                if let Some(pr) = project {
                    v["project"] = json!(pr);
                }
                v
            };
            let same = |a: &Value, b: &Value| a["environment"] == b["environment"] && a["path"] == b["path"] && a.get("project") == b.get("project");
            match cmd {
                ImportsCmd::Ls => {
                    if json_out {
                        return print(&list);
                    }
                    for i in &rows {
                        let from = i["project"].as_str().map(|p| format!("{p}/")).unwrap_or_default();
                        println!("{from}{}:{}", s(&i["environment"]), s(&i["path"]));
                    }
                }
                ImportsCmd::Add { from, from_project } => {
                    let new = parse(&from, &from_project);
                    rows.retain(|x| !same(x, &new));
                    rows.push(new);
                    c.call(Method::PUT, &url, Some(Value::Array(rows))).await?;
                    println!("{}:{} imports {from}", c.at.env, c.at.path);
                }
                ImportsCmd::Rm { from, from_project } => {
                    let gone = parse(&from, &from_project);
                    let before = rows.len();
                    rows.retain(|x| !same(x, &gone));
                    anyhow::ensure!(rows.len() < before, "{}:{} doesn't import {from}", c.at.env, c.at.path);
                    c.call(Method::PUT, &url, Some(Value::Array(rows))).await?;
                    println!("{}:{} doesn't import {from} any more", c.at.env, c.at.path);
                }
            }
        }
        Secrets::Exports(cmd) => {
            let url = format!("{env}/exports?{}", c.q());
            let list = c.call(Method::GET, &url, None).await?;
            let mut to: Vec<String> = list.as_array().into_iter().flatten().filter_map(|e| e["project"].as_str().map(String::from)).collect();
            let body = |to: &[String]| Value::Array(to.iter().map(|p| json!({ "project": p })).collect());
            match cmd {
                ExportsCmd::Ls => {
                    if json_out {
                        return print(&list);
                    }
                    for e in list.as_array().into_iter().flatten() {
                        println!("{}  shared {} by {}", s(&e["project"]), ago(e["created_at"].as_i64().unwrap_or(0)), s(&e["created_by"]));
                    }
                }
                ExportsCmd::Add { to: project } => {
                    if !to.contains(&project) {
                        to.push(project.clone());
                    }
                    c.call(Method::PUT, &url, Some(body(&to))).await?;
                    println!("{}:{} is shared with {project}: import it there with --from-project {}", c.at.env, c.at.path, c.project);
                }
                ExportsCmd::Rm { to: project } => {
                    let before = to.len();
                    to.retain(|p| p != &project);
                    anyhow::ensure!(to.len() < before, "{}:{} isn't shared with {project}", c.at.env, c.at.path);
                    c.call(Method::PUT, &url, Some(body(&to))).await?;
                    println!("{}:{} isn't shared with {project} any more (its imports stop now)", c.at.env, c.at.path);
                }
            }
        }
        Secrets::Required(r) => {
            let url = format!("{}/required", c.base());
            let list = c.call(Method::GET, &url, None).await?;
            let mut rows: Vec<Value> = list.as_array().cloned().unwrap_or_default();
            let same = |x: &Value, key: &str, path: &str| x["key"] == key && x["path"] == path;
            let put = |rows: Vec<Value>| async move { c.call(Method::PUT, &format!("{}/required", c.base()), Some(Value::Array(rows))).await };
            match r {
                RequiredCmd::Ls => {
                    if json_out {
                        return print(&list);
                    }
                    for x in &rows {
                        let password = x["password"]["length"].as_u64().map(|n| {
                            let classes = x["password"]["classes"].as_array().map(|c| c.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")).unwrap_or_else(|| "lower,upper,digit".into());
                            format!("password {n}+ {classes}")
                        });
                        let rule = [x["type"].as_str().map(|t| format!("type {t}")), x["pattern"].as_str().map(|p| format!("/{p}/")), password].into_iter().flatten().collect::<Vec<_>>().join(" ");
                        println!("{:<28} {:<12} {:<28} {}{}", s(&x["key"]), s(&x["path"]), rule, x["comment"].as_str().unwrap_or_default(), x["owner"].as_str().map(|o| format!("  (owner {o})")).unwrap_or_default());
                    }
                }
                RequiredCmd::Add { key, path, kind, pattern, comment, owner, password_length, classes, symbols } => {
                    rows.retain(|x| !same(x, &key, &path));
                    let mut row = json!({ "key": key, "path": path, "comment": comment });
                    if let Some(k) = kind {
                        row["type"] = json!(k);
                    }
                    if let Some(p) = pattern {
                        row["pattern"] = json!(p);
                    }
                    if let Some(o) = owner {
                        row["owner"] = json!(o);
                    }
                    if let Some(length) = password_length {
                        let mut p = json!({ "length": length });
                        if !classes.is_empty() {
                            p["classes"] = json!(classes);
                        }
                        if let Some(s) = symbols {
                            p["symbols"] = json!(s);
                        }
                        row["password"] = p;
                    }
                    rows.push(row);
                    put(rows).await?;
                    println!("Required {key}");
                }
                RequiredCmd::Rm { key, path } => {
                    let before = rows.len();
                    rows.retain(|x| !same(x, &key, &path));
                    anyhow::ensure!(rows.len() < before, "{key} isn't required in {path}");
                    put(rows).await?;
                    println!("{key} isn't required any more");
                }
            }
        }
        Secrets::Identities(i) => match i {
            Identities::Ls => {
                let v = c.call(Method::GET, &format!("{}/identities", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for i in v.as_array().into_iter().flatten() {
                    let list = |x: &Value| x.as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_else(|| "all".into());
                    let used = i["last_used_at"].as_i64().map(|at| format!("{} by {}", ago(at), s(&i["last_subject"]))).unwrap_or_else(|| "never".into());
                    let keys = i["pinned_keys"].as_u64().map(|n| format!(" ({n} pinned key{})", if n == 1 { "" } else { "s" })).unwrap_or_default();
                    println!("{}  {:<16} {}{keys}  {}  envs {}  {}  {} min  used {used}", s(&i["id"]), s(&i["name"]), s(&i["issuer"]), s(&i["subject"]), list(&i["environments"]), list(&i["actions"]), i["ttl_minutes"]);
                }
            }
            Identities::Add { name, machine, github, aws, issuer, subject, audience, claims, envs, paths, actions, ttl_minutes, allow_ips, jwks, gateway, sign_cas } => {
                let actions = if gateway.is_some() || !sign_cas.is_empty() { vec![] } else if actions.is_empty() { vec!["read".to_string(), "reveal".to_string()] } else { actions };
                let mut body = if machine {
                    json!({ "name": name, "kind": "machine", "actions": actions })
                } else if let Some(arn) = &aws {
                    json!({ "name": name, "kind": "aws", "arn": arn, "actions": actions })
                } else {
                    let (issuer, subject) = match (github, issuer, subject) {
                        (Some(repo), _, _) => ("https://token.actions.githubusercontent.com".to_string(), format!("repo:{repo}:*")),
                        (None, Some(i), Some(s)) => (i, s),
                        _ => bail!("give --github owner/repo, --aws ARN, or --issuer and --subject"),
                    };
                    let claims: serde_json::Map<String, Value> = claims
                        .iter()
                        .map(|c| c.split_once('=').map(|(k, v)| (k.trim().to_string(), json!(v.trim()))).with_context(|| format!("--claim {c}: name=value")))
                        .collect::<anyhow::Result<_>>()?;
                    let audience = audience.unwrap_or_else(|| c.api.base.clone());
                    json!({ "name": name, "issuer": issuer, "audience": audience, "subject": subject, "claims": claims, "actions": actions })
                };
                if !envs.is_empty() {
                    body["environments"] = json!(envs);
                }
                if !paths.is_empty() {
                    body["paths"] = json!(paths);
                }
                if let Some(m) = ttl_minutes {
                    body["ttl_minutes"] = json!(m);
                }
                if let Some(g) = &gateway {
                    body["gateway"] = json!(g);
                }
                if !sign_cas.is_empty() {
                    body["sign_cas"] = json!(ca_ids(&c, &sign_cas).await?);
                }
                if !allow_ips.is_empty() {
                    body["allowed_ips"] = json!(allow_ips);
                }
                if let Some(f) = jwks {
                    let doc = if f == "-" { std::io::read_to_string(std::io::stdin().take(1 << 20))? } else { std::fs::read_to_string(&f).with_context(|| format!("reading {f}"))? };
                    body["jwks"] = json!(doc);
                }
                let v = c.call(Method::POST, &format!("{}/identities", c.base()), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("{}", s(&v["id"]));
                if machine {
                    eprintln!("Created {}. For each machine: roll secrets identities bootstrap {} (a single-use token), then on the machine ROLL_IDENTITY={} ROLL_BOOTSTRAP_TOKEN=… (and ROLL_API_URL).", s(&v["name"]), s(&v["id"]), s(&v["id"]));
                    return Ok(());
                }
                eprintln!("Created {}. In the workload: ROLL_IDENTITY={} (and ROLL_API_URL), then `roll run …` logs in by itself.", s(&v["name"]), s(&v["id"]));
                // Signed requests name the server: only worth saying when it isn't the API's URL.
                if let Some(id) = v["server_id"].as_str().filter(|id| *id != c.api.base.trim_end_matches('/')) {
                    eprintln!("Its AWS logins name this server as {id}: set ROLL_AWS_SERVER_ID={id} too if the workload reaches roll at another URL.");
                }
            }
            Identities::Keys { id, jwks } => {
                let doc = if jwks == "-" { std::io::read_to_string(std::io::stdin().take(1 << 20))? } else { std::fs::read_to_string(&jwks).with_context(|| format!("reading {jwks}"))? };
                let v = c.call(Method::PUT, &format!("{}/identities/{}/jwks", c.base(), enc(&id)), Some(json!({ "jwks": doc }))).await?;
                if json_out {
                    return print(&v);
                }
                println!("{} now pins {} key(s)", s(&v["name"]), v["pinned_keys"]);
            }
            Identities::Bootstrap { id, minutes, allow_ips, credential_hours } => {
                let mut body = json!({});
                if let Some(m) = minutes {
                    body["minutes"] = json!(m);
                }
                if !allow_ips.is_empty() {
                    body["allowed_ips"] = json!(allow_ips);
                }
                if let Some(h) = credential_hours {
                    body["credential_hours"] = json!(h);
                }
                let v = c.call(Method::POST, &format!("{}/identities/{}/bootstrap", c.base(), enc(&id)), Some(body)).await?;
                if json_out {
                    return print(&v);
                }
                println!("{}", s(&v["secret"]));
                let left = (v["expires_at"].as_i64().unwrap_or_default() - now_ms()).max(0) / 60_000;
                eprintln!("Single-use, within {left} min: on the machine, ROLL_IDENTITY={id} and ROLL_BOOTSTRAP_TOKEN (or ROLL_BOOTSTRAP_TOKEN_FILE) set to it. Used a second time, it revokes the machine's credentials.");
            }
            Identities::Rm { id } => {
                c.call(Method::DELETE, &format!("{}/identities/{}", c.base(), enc(&id)), None).await?;
                println!("Deleted {id}");
            }
        },
        Secrets::Decoy(DecoyCmd::Add { key, kind, resource }) => {
            let mut body = json!({ "key": key, "kind": kind, "path": c.at.path });
            if let Some(r) = resource {
                body["resource"] = json!(r);
            }
            let v = c.call(Method::POST, &format!("{env}/decoys"), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("Planted decoy {key} in {}:{}", c.at.env, c.at.path);
            eprintln!("It reads like any other key: sync it or export it where an intruder would look. Its use shows in `roll secrets health` and the activity, and goes to the environment's notify URL.");
        }
        Secrets::Share { key, views, ttl, note } => {
            let value = match &key {
                Some(k) => {
                    let v = c.call(Method::GET, &format!("{env}/secrets/{}/value?{}", enc(k), c.q()), None).await?;
                    s(&v["value"])
                }
                None => {
                    let v = read_secret("The value to share (one line; pipe it in for more)", false)?;
                    v.strip_suffix('\n').unwrap_or(&v).to_string()
                }
            };
            let (ciphertext, secret) = share_seal(&value);
            let note = if note.is_empty() { key.clone().unwrap_or_default() } else { note };
            let mut body = json!({ "ciphertext": ciphertext, "note": note, "views": views, "ttl_minutes": minutes(&ttl)? });
            // A stored key's share says where it came from: a cut-off of the key expires it.
            if let Some(k) = &key {
                body["from"] = json!({ "environment": c.at.env, "path": c.at.path, "key": k });
            }
            let v = c.call(Method::POST, &format!("{}/shares", c.base()), Some(body)).await?;
            let id = s(&v["id"]);
            // The server's link (it knows the dashboard), else ROLL_WEB_URL here, else `<id>#<key>`
            // for `roll secrets open`.
            match v["link"].as_str().map(String::from).or_else(|| std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.is_empty()).map(|w| format!("{}/share/{id}", w.trim_end_matches('/')))) {
                Some(link) => println!("{link}#{secret}"),
                None => println!("{id}#{secret}"),
            }
            eprintln!("Opens {views} time{}, until {}. The key is only in this link: send it, don't store it.", if views == 1 { "" } else { "s" }, chrono::DateTime::from_timestamp_millis(v["expires_at"].as_i64().unwrap_or(0)).map(|t| t.to_rfc3339()).unwrap_or_default());
        }
        Secrets::Open { .. } => unreachable!("handled above"),
        Secrets::Request { keys, note, expires, answers, cancel } => {
            if let Some(id) = cancel {
                c.call(Method::DELETE, &format!("{}/value-requests/{}", c.base(), enc(&id)), None).await?;
                println!("Cancelled {id}");
                return Ok(());
            }
            if keys.is_empty() {
                let v = c.call(Method::GET, &format!("{}/value-requests", c.base()), None).await?;
                if json_out {
                    return print(&v);
                }
                for r in v.as_array().into_iter().flatten() {
                    let state = match (r["open"] == true, &r["outcome"]) {
                        (true, _) => format!("open, {} answer{} left", r["answers_left"], if r["answers_left"] == 1 { "" } else { "s" }),
                        (false, o) if o["change"].is_number() => format!("answered (change #{})", o["change"]),
                        (false, o) if o["request"].is_string() => format!("answered (change request {})", s(&o["request"])),
                        _ if r["cancelled_at"].is_number() => "cancelled".into(),
                        _ => "expired".into(),
                    };
                    let keys: Vec<String> = r["keys"].as_array().into_iter().flatten().map(s).collect();
                    println!("{}  {:<32} {}{}  {state}  by {}  {}", s(&r["id"]), keys.join(","), s(&r["environment"]), if r["path"] == "/" { String::new() } else { s(&r["path"]) }, s(&r["created_by"]), ago(r["created_at"].as_i64().unwrap_or(0)));
                }
                return Ok(());
            }
            let body = json!({ "keys": keys, "note": note, "ttl_minutes": minutes(&expires)?, "answers": answers });
            let v = c.call(Method::POST, &format!("{env}/value-requests?{}", c.q()), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            // The link's token is shown only now; the id (in the list) is for cancelling.
            let (id, token) = (s(&v["id"]), s(&v["token"]));
            let link = v["link"].as_str().map(String::from).or_else(|| std::env::var("ROLL_WEB_URL").ok().filter(|u| !u.is_empty()).map(|w| format!("{}/request/{token}", w.trim_end_matches('/'))));
            println!("{}", link.as_deref().unwrap_or(&format!("/request/{token}")));
            eprintln!(
                "Send the link to whoever has the value{}; it's shown only now. It takes {} answer{} until {}; each lands in {}{} as a change (a change request where the folder needs approval). Cancel it with `roll secrets request --cancel {id}`.",
                if link.is_some() { "" } else { " (the dashboard's address is unknown here: open that path on your dashboard, or set ROLL_WEB_URL to print the whole link)" },
                answers,
                if answers == 1 { "" } else { "s" },
                chrono::DateTime::from_timestamp_millis(v["expires_at"].as_i64().unwrap_or(0)).map(|t| t.to_rfc3339()).unwrap_or_default(),
                c.at.env,
                if c.at.path == "/" { String::new() } else { c.at.path.clone() },
            );
        }
        Secrets::Syncs(cmd) => syncs(&c, cmd, json_out).await?,
        Secrets::Sinks(cmd) => sinks(&c, cmd, json_out).await?,
        Secrets::Purge { key, before, yes } => {
            if !yes {
                // What it would destroy, as the server picks it: every stored value before `before`,
                // never the current one.
                let v = c.call(Method::GET, &format!("{env}/secrets/{}/versions?{}", enc(&key), c.q()), None).await?;
                let rows = v.as_array().cloned().unwrap_or_default();
                let latest = rows.iter().filter_map(|r| r["version"].as_i64()).max().unwrap_or(0);
                let current = rows.iter().max_by_key(|r| r["version"].as_i64()).filter(|r| r["op"] == "set").and_then(|r| r["version"].as_i64());
                let below = before.unwrap_or(latest + 1).min(current.unwrap_or(latest + 1));
                let doomed: Vec<i64> = rows.iter().filter(|r| r["purged"] != true && r["op"] == "set").filter_map(|r| r["version"].as_i64()).filter(|&n| n < below).collect();
                if let (Some(lo), Some(hi)) = (doomed.iter().min(), doomed.iter().max()) {
                    let n = doomed.len();
                    let which = if lo == hi { format!("version {lo}") } else { format!("versions {lo}–{hi}") };
                    let what = format!("This destroys {n} older value{} of {key} in {}:{} for good ({which})", if n == 1 { "" } else { "s" }, c.at.env, c.at.path);
                    confirm_typed(false, &what, &c.at.env)?;
                }
            }
            let body = before.map(|b| json!({ "before_version": b })).unwrap_or_else(|| json!({}));
            let v = c.call(Method::POST, &format!("{env}/secrets/{}/purge?{}", enc(&key), c.q()), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("Destroyed {} older value{} of {key}", v["purged"], if v["purged"] == 1 { "" } else { "s" });
        }
        Secrets::Retention { days, yes } => {
            let d = match days.as_str() {
                "forever" | "off" | "none" => Value::Null,
                n => json!(n.trim_end_matches('d').parse::<i64>().with_context(|| format!("{n}: a number of days, or forever"))?),
            };
            // Shortening it destroys history at the next sweep: lengthening it, or keeping old
            // values for good, doesn't.
            if let Some(n) = d.as_i64()
                && !yes
            {
                let now = c.call(Method::GET, &c.base(), None).await?;
                if now["history_days"].as_i64().is_none_or(|h| n < h) {
                    let project = c.at.project.clone().or_else(|| c.at.label.clone()).unwrap_or_else(|| c.project.clone());
                    let what = format!("This destroys every older value past {n} days in every environment of {project}, for good, at the next sweep");
                    confirm_typed(false, &what, &project)?;
                }
            }
            let v = c.call(Method::PATCH, &c.base(), Some(json!({ "history_days": d }))).await?;
            match v["history_days"].as_i64() {
                Some(n) => println!("Old values are destroyed after {n} days"),
                None => println!("Old values are kept"),
            }
        }
        Secrets::ValidityChecks { state } => {
            let v = c.call(Method::PATCH, &c.base(), Some(json!({ "validity_checks": state }))).await?;
            if json_out {
                return print(&v);
            }
            match v["validity_checks"].as_str() {
                Some("on") => println!("Credentials found in code are checked with their providers"),
                _ => println!("Credentials found in code aren't checked"),
            }
        }
        Secrets::Breakglass { who } => {
            let v = match who.as_slice() {
                [] => c.call(Method::GET, &c.base(), None).await?,
                [off] if off == "off" => c.call(Method::PATCH, &c.base(), Some(json!({ "breakglass": [] }))).await?,
                _ => c.call(Method::PATCH, &c.base(), Some(json!({ "breakglass": who }))).await?,
            };
            if json_out {
                return print(&json!({ "breakglass": v["breakglass"] }));
            }
            match v["breakglass"].as_array().filter(|a| !a.is_empty()) {
                None => println!("No one may push past a pre-receive hook: `git push -o breakglass` is refused"),
                Some(a) => {
                    let who: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                    // Each binding with its hook token's name (a set's answer has them), so a token
                    // that isn't the hook stands out.
                    let named: Vec<String> = who
                        .iter()
                        .map(|w| {
                            let token = w.find("@token:").map_or(*w, |i| &w[i + 1..]);
                            match v["breakglass_hooks"][token].as_str() {
                                Some(name) => format!("{w} ({name})"),
                                None => w.to_string(),
                            }
                        })
                        .collect();
                    println!("May push past a pre-receive hook (audited): {}", named.join(", "));
                    // A list from before logins were bound: each bare login counts only through a
                    // token whose hook named it, until the list is set again.
                    if who.iter().any(|w| *w != "*" && !w.starts_with("token:") && !w.contains("@token:")) {
                        println!("Bare logins aren't bound to a hook's token yet: `roll secrets breakglass {}` binds them", who.join(" "));
                    }
                }
            }
        }
        Secrets::Leaks { rotate } => {
            let v = match rotate {
                Some(rotate) => c.call(Method::PATCH, &c.base(), Some(json!({ "leaks": { "rotate": rotate } }))).await?,
                None => c.call(Method::GET, &c.base(), None).await?,
            };
            if json_out {
                return print(&json!({ "leaks": v["leaks"] }));
            }
            match v["leaks"]["rotate"].as_str() {
                Some("managed") => println!("A leaked managed key rotates at once, with no grace (leaks.rotate = managed)"),
                _ => println!("A leaked key is reported with a Rotate button; nothing rotates on its own (leaks.rotate = off)"),
            }
        }
        Secrets::Insights { unused } => {
            let v = c.call(Method::GET, &format!("{env}/insights?{}", c.q()), None).await?;
            if json_out {
                return print(&v);
            }
            for k in v["keys"].as_array().into_iter().flatten() {
                if unused && k["last_read_at"].is_number() {
                    continue;
                }
                let read = k["last_read_at"].as_i64().map(|at| format!("read {} by {}", ago(at), s(&k["last_read_by"]))).unwrap_or_else(|| "not read in 90 days".into());
                let stale = if k["stale"] == true { "  STALE" } else { "" };
                let expiry = match k["expires_at"].as_i64() {
                    Some(t) if t <= chrono::Utc::now().timestamp_millis() => format!("  EXPIRED {}", day(t)),
                    Some(t) if k["expiring"] == true => format!("  EXPIRES {}", day(t)),
                    Some(t) => format!("  expires {}", day(t)),
                    None => String::new(),
                };
                let exposed: Vec<String> = k["exposed_in"].as_array().into_iter().flatten().map(s).collect();
                let exposed = if exposed.is_empty() { String::new() } else { format!("  ALSO IN {}", exposed.join(", ")) };
                let exposed = match k["weak"].as_str() {
                    Some(w) => format!("{exposed}  WEAK ({w})"),
                    None => exposed,
                };
                println!("{:<32} changed {:<8} {read} ({}x in 30d){stale}{expiry}{exposed}", s(&k["key"]), ago(k["updated_at"].as_i64().unwrap_or(0)), k["reads_30d"]);
            }
        }
        Secrets::Shares { revoke } => {
            if let Some(id) = revoke {
                c.call(Method::DELETE, &format!("{}/shares/{}", c.base(), enc(&id)), None).await?;
                println!("Revoked {id}");
                return Ok(());
            }
            let v = c.call(Method::GET, &format!("{}/shares", c.base()), None).await?;
            if json_out {
                return print(&v);
            }
            for sh in v.as_array().into_iter().flatten() {
                let state = if sh["open"] == true { format!("{} open{} left", sh["views_left"], if sh["views_left"] == 1 { "" } else { "s" }) } else { "closed".into() };
                println!("{}  {:<16} {:<22} by {}  {}", s(&sh["id"]), state, s(&sh["note"]), s(&sh["created_by"]), ago(sh["created_at"].as_i64().unwrap_or(0)));
            }
        }
        Secrets::Leases { renew, revoke } => {
            if let Some(id) = renew {
                let v = c.call(Method::POST, &format!("{}/leases/{}/renew", c.base(), enc(&id)), None).await?;
                println!("{id} now ends {}", chrono::DateTime::from_timestamp_millis(v["expires_at"].as_i64().unwrap_or(0)).map(|t| t.to_rfc3339()).unwrap_or_default());
                return Ok(());
            }
            if let Some(id) = revoke {
                c.call(Method::DELETE, &format!("{}/leases/{}", c.base(), enc(&id)), None).await?;
                println!("Revoked {id}");
                return Ok(());
            }
            let v = c.call(Method::GET, &format!("{}/leases", c.base()), None).await?;
            if json_out {
                return print(&v);
            }
            for l in v.as_array().into_iter().flatten() {
                let state = if l["revoked_at"].is_number() { "revoked".to_string() } else { format!("ends {}", chrono::DateTime::from_timestamp_millis(l["expires_at"].as_i64().unwrap_or(0)).map(|t| t.to_rfc3339()).unwrap_or_default()) };
                println!("{}  {:<8} {:<12} {:<24} {}  {state}", s(&l["id"]), s(&l["kind"]), s(&l["environment"]), s(&l["key"]), s(&l["consumer"]));
            }
        }
        Secrets::Events { kinds, env, after, follow } => {
            let mut filter = String::new();
            if let Some(k) = &kinds {
                filter.push_str(&format!("&kinds={}", enc(k)));
            }
            if let Some(e) = &env {
                filter.push_str(&format!("&environment={}", enc(e)));
            }
            let mut after = match after {
                Some(a) => a,
                None if follow => c.call(Method::GET, &format!("{}/events?latest=1", c.base()), None).await?["next"].as_i64().unwrap_or(0),
                None => 0,
            };
            loop {
                let v = c.call(Method::GET, &format!("{}/events?after={after}&limit=500{filter}", c.base()), None).await?;
                let events = v["events"].as_array().cloned().unwrap_or_default();
                for e in &events {
                    if json_out {
                        println!("{e}");
                    } else {
                        let at = [&e["environment"], &e["key"]].iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" ");
                        println!("{:<8} {:<8} {:<28} {:<24} {}", e["seq"], ago(e["at"].as_i64().unwrap_or(0)), s(&e["kind"]), at, event_detail(&e["data"]));
                    }
                }
                after = v["next"].as_i64().unwrap_or(after);
                if events.is_empty() {
                    if !follow {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
            }
        }
        Secrets::Audit { cmd: Some(AuditCmd::Key { .. }), .. } => unreachable!("handled above"),
        Secrets::Audit { cmd: Some(AuditCmd::Verify { since, .. }), .. } => {
            let q = since.as_deref().map(parse_time).transpose()?.map(|t| format!("?since={t}")).unwrap_or_default();
            let v = c.call(Method::GET, &format!("{}/audit/verify{q}", c.base()), None).await?;
            if json_out {
                print(&v)?;
            }
            report_verification(&v, json_out)?;
        }
        Secrets::Audit { cmd: None, key, actor, limit, format: Some(f) } => {
            let mut q = format!("limit={limit}&format={}", enc(&f));
            if let Some(k) = &key {
                q.push_str(&format!("&key={}", enc(k)));
            }
            if let Some(a) = &actor {
                q.push_str(&format!("&actor={}", enc(a)));
            }
            print!("{}", text_of(c.api, &format!("{}/audit?{q}", c.base())).await?);
        }
        Secrets::Audit { cmd: None, key, actor, limit, format: None } => {
            let mut q = format!("limit={limit}");
            if let Some(k) = &key {
                q.push_str(&format!("&key={}", enc(k)));
            }
            if let Some(a) = &actor {
                q.push_str(&format!("&actor={}", enc(a)));
            }
            let v = c.call(Method::GET, &format!("{}/audit?{q}", c.base()), None).await?;
            if json_out {
                return print(&v);
            }
            for a in v.as_array().into_iter().flatten() {
                // An admin account's session: its person, with the operator's rights.
                let actor = if a["as_operator"] == true { format!("{} (as operator)", s(&a["actor"])) } else { s(&a["actor"]) };
                println!("{:<8} {:<16} {:<20} {:<12} {}", ago(a["at"].as_i64().unwrap_or(0)), actor, s(&a["action"]), a["environment"].as_str().unwrap_or("-"), s(&a["summary"]));
            }
        }
    }
    Ok(())
}

/// What a cut-off would cut, from reach's answer: one line per kind, with counts and names.
fn cut_off_plan(v: &Value, freeze: bool) -> Vec<String> {
    let list = |k: &str, name: &dyn Fn(&Value) -> String| v[k].as_array().map(|a| a.iter().map(name).collect::<Vec<_>>()).unwrap_or_default();
    let mut out = vec![];
    let mut line = |title: &str, names: Vec<String>| {
        if !names.is_empty() {
            out.push(format!("{} {title}: {}", names.len(), names.join(", ")));
        }
    };
    let tokens = |skipped: bool| v["tokens"].as_array().map(|a| a.iter().filter(|h| h["skipped"].is_string() == skipped).map(|h| s(&h["name"])).collect()).unwrap_or_default();
    line("token(s) revoked", tokens(false));
    line("token(s) left, reaching beyond this project: the operator revokes them", tokens(true));
    line("identity(ies) disabled, their logins revoked", list("identities", &|h| s(&h["name"])));
    line("lease(s) ended", list("leases", &|l| format!("{} for {}", s(&l["key"]), s(&l["consumer"]))));
    line("share(s) expired", list("shares", &|x| s(&x["id"])));
    line("project(s) no longer sharing it", list("projects", &s));
    line("sync(s) paused", v["syncs"].as_array().map(|a| a.iter().filter(|x| x["paused_at"].is_null()).map(|x| s(&x["kind"])).collect()).unwrap_or_default());
    line("backup schedule(s) paused", v["backups"].as_array().map(|a| a.iter().filter(|x| x["paused_at"].is_null()).map(|x| format!("to bucket {}", s(&x["bucket"]))).collect()).unwrap_or_default());
    if freeze {
        out.push("the folder frozen: reads answer 423 to all but its admins".into());
    }
    if out.is_empty() {
        out.push("nothing reaches it now".into());
    }
    out
}

fn s(v: &Value) -> String {
    crate::s(v)
}

/// Where a Kubernetes cluster's links may reach, and whether calls trust its own CA.
fn kube_reach(k: &Value) -> String {
    let namespaces = match k["namespaces"].as_array() {
        Some(n) => format!("namespaces {}", n.iter().map(s).collect::<Vec<_>>().join(", ")),
        None => "any namespace (registered before allowlists: set its namespaces)".into(),
    };
    let wide = if k["cluster_wide"].as_bool() == Some(true) { ", cluster-wide roles" } else { "" };
    let ca = if k["has_ca"].as_bool() == Some(true) { ", its own CA" } else { "" };
    format!("{namespaces}{wide}{ca}")
}

/// Unix ms of a time given as RFC 3339 or a date (UTC midnight).
pub(crate) fn parse_time(t: &str) -> anyhow::Result<i64> {
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(t) {
        return Ok(at.timestamp_millis());
    }
    let day = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d").with_context(|| format!("{t} isn't a time (2026-11-01 or 2026-11-01T09:00:00Z)"))?;
    Ok(day.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp_millis())
}

/// `audit verify --file`: an export of `project`'s log, its chain and digests checked here against
/// roll's public keys as saved in `jwks` (the digest JWKS, and an issuer JWKS for legacy digests).
/// Rows after the last signed digest are chained but unsigned: whoever holds the file could rewrite
/// them and their hashes. They're named, and fail it unless `allow_unsigned_tail`.
fn verify_audit_file(project: &str, file: &std::path::Path, jwks: &[std::path::PathBuf], allow_unsigned_tail: bool, json_out: bool) -> anyhow::Result<()> {
    use roll_secrets_chain::{Keys, Signed, Walk};
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?;
    let mut rows = vec![];
    for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        match roll_secrets_chain::AuditEntry::from_export(line) {
            Ok(r) => rows.push(r),
            // A newer roll's row: hashing it without the field it doesn't know would call it edited.
            Err(e @ roll_secrets_chain::ExportError::Newer(_)) => bail!("line {} of {}: {e}", n + 1, file.display()),
            Err(e) => return Err(anyhow::Error::new(e).context("that isn't a JSONL export of the audit log (audit --format jsonl)")),
        }
    }
    rows.sort_by_key(|r| r.seq);
    let docs = jwks
        .iter()
        .map(|f| serde_json::from_str::<Value>(&std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?).with_context(|| format!("{} isn't a JWKS", f.display())))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let keys = Keys::from_jwks(&docs);
    let opened = |jws: &str| match keys.check(jws) {
        Signed::Digest(d) | Signed::Legacy(d) | Signed::Pulled { digest: d, .. } => Some(d),
        Signed::Bad => None,
    };
    // The digests name their project: it must be the one asked about, and only it.
    let mut named: Vec<String> = rows.iter().filter_map(|r| r.digest.as_deref()).filter_map(opened).map(|d| d.project).collect();
    named.sort();
    named.dedup();
    match named.as_slice() {
        [] => bail!("no digest in the file is signed by roll's keys: there's nothing to start from"),
        [one] if one == project => {}
        [one] => bail!("the file is {one}'s audit log, not {project}'s"),
        many => bail!("the file mixes the audit logs of {} projects ({}): export one project's", many.len(), many.join(", ")),
    }
    let mut walk = Walk::new(project, false);
    for r in &rows {
        if !walk.push(r, &keys) {
            break;
        }
    }
    // Rows from before the chain began have no seq; one after the first chained row was added.
    if let Some(first) = rows.iter().filter(|r| r.seq.is_some()).map(|r| r.id).min() {
        let late = rows.iter().filter(|r| r.seq.is_none() && r.id > first).count();
        if late > 0 {
            walk.broken(None, "unchained", format!("{late} row(s) without a place in the chain were added after it began"));
        }
    }
    let skipped = walk.skipped;
    let v = walk.finish();
    let unsigned = match (v.through, v.head) {
        (Some(through), Some(head)) if head > through => Some((through + 1, head)),
        (None, Some(head)) => Some((v.from.unwrap_or(1), head)),
        _ => None,
    };
    let mut out = serde_json::to_value(&v)?;
    if let Some((first, last)) = unsigned {
        out["unsigned"] = json!({ "from": first, "to": last });
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if skipped > 0 {
        println!("{skipped} rows before the first digest in the file weren't checked");
    }
    report_verification(&out, json_out)?;
    if let Some((first, last)) = unsigned {
        let what = format!("rows #{first}–#{last} aren't signed by a digest yet: the file alone can't vouch for them, so compare them with a sink's copy of the log");
        if !allow_unsigned_tail {
            bail!("{what} (--allow-unsigned-tail accepts them unchecked)");
        }
        if !json_out {
            println!("{what}");
        }
    }
    Ok(())
}

/// A verification's answer, as a line; an error (a failed exit) when the log is broken.
pub(crate) fn report_verification(v: &Value, json_out: bool) -> anyhow::Result<()> {
    if !json_out {
        let (from, head) = (v["from"].as_i64(), v["head"].as_i64());
        match (from, head) {
            (Some(from), Some(head)) => println!("#{from}–#{head}: {} rows, {} signed digests", v["rows"], v["digests"]),
            _ => println!("nothing chained yet"),
        }
        if let Some(through) = v["through"].as_i64() {
            println!("signed through #{through} ({})", ago(v["signed_at"].as_i64().unwrap_or(0)));
        }
        if v["unchained"].as_i64().unwrap_or(0) > 0 {
            println!("{} rows from before the chain began have no hash (unchained before #{})", v["unchained"], from.unwrap_or(1));
        }
        if let Some(l) = v["legacy"].as_object() {
            println!("legacy: {}: {} digests through #{} (signed before the digest key)", l["signer"].as_str().unwrap_or("issuer key"), l["digests"], l["through"]);
        }
        for p in v["pulled"].as_array().into_iter().flatten() {
            match p["countersigned"].as_i64() {
                Some(by) => println!("pulled key {}: {} digests (#{}–#{}), covered by the good digest #{by}", s(&p["kid"]), p["digests"], p["first"], p["last"]),
                None => println!("pulled key {}: {} digests (#{}–#{}), no later good digest covers them", s(&p["kid"]), p["digests"], p["first"], p["last"]),
            }
        }
    }
    if v["ok"] != true {
        let b = &v["broken"];
        bail!("the audit log is broken ({}): {}", s(&b["reason"]), s(&b["detail"]));
    }
    Ok(())
}

/// How long ago a time in unix milliseconds was.
fn ago(ms: i64) -> String {
    crate::ago(ms / 1000)
}

/// What a promote adds and overwrites (`+`, `~`, with fingerprints where the caller may reveal
/// them), and the keys it leaves out because they differ by design.
fn promotion_lines(from: &str, to: &str, take: &[&Value], leave: &[&Value]) -> Vec<String> {
    let fp = |v: &Value| v.as_str().map(|f| f.chars().take(6).collect::<String>()).unwrap_or_else(|| "—".into());
    if take.is_empty() && leave.is_empty() {
        return vec![format!("{to} already has what {from} has here")];
    }
    let mut out = vec![];
    for r in take {
        let added = r["what"].as_array().is_some_and(|w| w.iter().any(|x| x == "added"));
        let what: Vec<&str> = r["what"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        out.push(format!("{} {:<32} {:<22} {} → {}", if added { "+" } else { "~" }, s(&r["key"]), what.join(", "), fp(&r["from_fp"]), fp(&r["to_fp"])));
        if let Some(why) = r["per_environment"].as_str() {
            out.push(format!("    probably meant to differ: {why}"));
        }
    }
    if !leave.is_empty() {
        out.push("Left out (they differ by design; name them, or pass --all, to promote them):".into());
        out.extend(leave.iter().map(|r| format!("  {:<32} {}", s(&r["key"]), s(&r["per_environment"]))));
    }
    out
}

fn summary(v: &Value) {
    match v["change"].as_object() {
        Some(ch) => {
            let items = v["items"].as_array().cloned().unwrap_or_default();
            println!("#{} {} ({})", ch["seq"], ch["environment"].as_str().unwrap_or(""), items.iter().map(|i| format!("{} {}", s(&i["what"][0]), s(&i["key"]))).collect::<Vec<_>>().join(", "));
        }
        None => println!("No changes"),
    }
    for w in v["warnings"].as_array().into_iter().flatten() {
        eprintln!("warning: {}", s(w));
    }
}

async fn write(c: &Client<'_>, env: &str, ops: Vec<Value>, message: Option<String>, request: bool, json_out: bool) -> anyhow::Result<()> {
    let body = json!({ "path": c.at.path, "message": message, "ops": ops });
    if request {
        let v = c.call(Method::POST, &format!("{env}/requests"), Some(body)).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&v)?);
        } else {
            println!("Opened change request {} on {}: it needs {} approval(s)", s(&v["id"]), c.at.env, v["approvals_needed"]);
        }
        return Ok(());
    }
    let v = c.call(Method::POST, &format!("{env}/changes"), Some(body)).await.map_err(approval_hint)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        summary(&v);
    }
    Ok(())
}

async fn envs(c: &Client<'_>, e: Envs, json_out: bool) -> anyhow::Result<()> {
    let base = c.base();
    let v = match e {
        Envs::Ls => {
            let v = c.call(Method::GET, &format!("{base}/environments"), None).await?;
            if !json_out {
                for e in v.as_array().into_iter().flatten() {
                    let mut notes = vec![];
                    if e["protected"] == true {
                        notes.push(format!("protected, {} approval(s)", e["approvals"]));
                    }
                    if e["kind"] == "ephemeral" {
                        notes.push(format!("ephemeral from {}", s(&e["base"])));
                        if let Some(at) = e["expires_at"].as_i64() {
                            notes.push(format!("expires {}", chrono::DateTime::from_timestamp_millis(at).map(|t| t.to_rfc3339()).unwrap_or_default()));
                        }
                    }
                    println!("{:<20} {:<24} {:>4} secrets  {}", s(&e["slug"]), s(&e["name"]), e["secrets"], notes.join(", "));
                }
                return Ok(());
            }
            v
        }
        Envs::Add { slug, name, base: from, ttl, labels } => {
            let mut body = json!({ "slug": slug });
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            if let Some(b) = from {
                body["base"] = json!(b);
            }
            if let Some(t) = ttl {
                body["ttl_minutes"] = json!(minutes(&t)?);
            }
            if !labels.is_empty() {
                let mut l = serde_json::Map::new();
                for kv in labels {
                    let (k, v) = kv.split_once('=').with_context(|| format!("{kv}: a label is key=value"))?;
                    l.insert(k.into(), json!(v));
                }
                body["labels"] = Value::Object(l);
            }
            c.call(Method::POST, &format!("{base}/environments"), Some(body)).await?
        }
        Envs::Rename { from, to, name } => {
            let mut body = json!({ "slug": to });
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            c.call(Method::PATCH, &c.env(&from), Some(body)).await?
        }
        Envs::Rm { slug, label, yes } => match (slug, label) {
            (_, Some(l)) => c.call(Method::DELETE, &format!("{base}/environments?label={}", enc(&l)), None).await?,
            (Some(sl), None) => {
                // What it would do first: what breaks, and whether it needs a confirm.
                let preview = c.call(Method::GET, &format!("{}/deletion", c.env(&sl)), None).await?;
                let mut confirm = yes;
                if preview["confirm"] == true && !yes {
                    print_deletion(&preview);
                    if !(std::io::IsTerminal::is_terminal(&std::io::stdin()) && ask(&format!("Delete {sl}?"))?) {
                        bail!("not deleted: run `roll secrets envs rm {sl} --yes` to delete it");
                    }
                    confirm = true;
                }
                let q = if confirm { format!("?confirm={}", enc(&sl)) } else { String::new() };
                let v = c.call(Method::DELETE, &format!("{}{q}", c.env(&sl)), None).await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                    return Ok(());
                }
                if let Some(r) = v.get("request").filter(|r| r.is_object()) {
                    println!("Opened change request {} to delete {sl}: it's deleted once it has {} approval{} and is applied (`roll secrets requests apply {} -e {sl}`)", s(&r["id"]), preview["approvals"], if preview["approvals"] == 1 { "" } else { "s" }, s(&r["id"]));
                } else if let Some(at) = v["purge_at"].as_i64() {
                    println!("Deleted {sl}: kept until {}; `roll secrets envs recover {sl}` brings it back", utc_ms(at));
                } else {
                    println!("Deleted {sl}");
                }
                return Ok(());
            }
            (None, None) => bail!("envs rm <slug> or --label key=value"),
        },
        Envs::Recover { slug } => {
            let v = c.call(Method::POST, &format!("{}/recover", c.env(&slug)), Some(json!({}))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                    return Ok(());
            }
            println!("Recovered {slug} with its secrets");
            if let Some(failed) = v["rotation_failed"].as_array().filter(|f| !f.is_empty()) {
                eprintln!("warning: these managed links didn't get a new credential; rotate them: {}", failed.iter().map(s).collect::<Vec<_>>().join(", "));
            }
            return Ok(());
        }
        Envs::Order { slugs } => c.call(Method::PUT, &format!("{base}/environments/order"), Some(json!({ "order": slugs }))).await?,
        Envs::Protect { slug, approvals, folder: Some(folder), approvers, approval_ttl_days, .. } => {
            let p = c.call(Method::PUT, &format!("{}/folder-policies?path={}", c.env(&slug), enc(&folder)), Some(json!({ "approvals": approvals, "approvers": approvers, "approval_ttl_days": approval_ttl_days }))).await?;
            if !json_out {
                println!("Changes to {} in {slug} need {} approval{}", s(&p["path"]), p["approvals"], if p["approvals"] == 1 { "" } else { "s" });
                return Ok(());
            }
            p
        }
        Envs::Protect { slug, approvals, folder: None, approvers, approval_ttl_days, bypassers, step_up, no_step_up, reveal_approval, no_reveal_approval, lasting_days, no_lasting_days, unused_after_days } => {
            let mut body = json!({ "protected": true, "approvals": approvals, "approvers": approvers });
            if let Some(d) = approval_ttl_days {
                body["approval_ttl_days"] = json!(d);
            }
            if !bypassers.is_empty() {
                body["bypass"] = json!(bypassers);
            }
            if step_up || no_step_up {
                body["step_up"] = json!(step_up);
            }
            if reveal_approval || no_reveal_approval {
                body["reveal_approval"] = json!(reveal_approval);
            }
            if lasting_days.is_some() || no_lasting_days {
                body["lasting_days"] = json!(lasting_days);
            }
            if let Some(d) = unused_after_days {
                body["unused_after_days"] = json!(d);
            }
            c.call(Method::PUT, &format!("{}/policy", c.env(&slug)), Some(body)).await?
        }
        Envs::Unprotect { slug, folder: Some(folder) } => {
            c.call(Method::DELETE, &format!("{}/folder-policies?path={}", c.env(&slug), enc(&folder)), None).await?;
            if !json_out {
                println!("Changes to {folder} in {slug} no longer need approval");
                return Ok(());
            }
            json!({ "deleted": [folder] })
        }
        Envs::Unprotect { slug, folder: None } => c.call(Method::PUT, &format!("{}/policy", c.env(&slug)), Some(json!({ "protected": false }))).await?,
        Envs::LastingAccess { slug, mine } => {
            let v = c.call(Method::GET, &format!("{}/lasting-access{}", c.env(&slug), if mine { "?mine=true" } else { "" }), None).await?;
            if !json_out {
                let rows = v.as_array().map(Vec::as_slice).unwrap_or_default();
                if rows.is_empty() {
                    println!("Nothing reads {slug} as a person");
                }
                for r in rows {
                    let approval = r["approval"].as_str().map_or_else(|| "no approval (made before)".to_string(), |a| format!("approved {a}"));
                    let stopped = if r["active"] == false { "  (stopped)" } else { "" };
                    let used = r["last_used_at"].as_i64().map_or_else(|| "never used".to_string(), |t| format!("used {}", ago(t)));
                    let unused = if r["unused"] == true { "  (unused)" } else { "" };
                    let ends = match r["expires_at"].as_i64() {
                        Some(_) if r["expired"] == true => "  (expired: renew it)".to_string(),
                        Some(t) => format!("  (ends {})", utc_ms(t)),
                        None => String::new(),
                    };
                    println!("{:<9} {:<22} {:<20} {:>8}  {:<28} {:<16} {}{stopped}{unused}{ends}", s(&r["lasting"]["registration"]), s(&r["id"]), s(&r["maker"]), ago(r["made_at"].as_i64().unwrap_or(0)), approval, used, s(&r["what"]));
                }
                return Ok(());
            }
            v
        }
        Envs::RenewLasting { slug, registration, id } => {
            let v = c.call(Method::POST, &format!("{}/lasting-access/{}/{}/renew", c.env(&slug), enc(&registration), enc(&id)), None).await?;
            if !json_out {
                println!("Renewed {registration} {id} in {slug} until {}", utc_ms(v["expires_at"].as_i64().unwrap_or(0)));
                return Ok(());
            }
            v
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if let Some(d) = v["deleted"].as_array() {
        println!("Deleted {}", d.iter().map(s).collect::<Vec<_>>().join(", "));
    } else if let Some(list) = v.as_array() {
        println!("{}", list.iter().map(|e| s(&e["slug"])).collect::<Vec<_>>().join(" → "));
    } else {
        println!("{} ({})", s(&v["slug"]), s(&v["name"]));
    }
    Ok(())
}

/// How `import --from` writes what it read.
struct ImportOpts {
    overwrite: bool,
    request: bool,
    sensitive: bool,
    dry_run: bool,
    message: String,
}

/// What another manager gives, by folder under the import's path: read here, signed in as the
/// user is there, and never through roll's server.
async fn read_source(from: &str, source: &str, recursive: bool) -> anyhow::Result<crate::managers::Folders> {
    let entries = |m: serde_json::Map<String, Value>| m.into_iter().map(|(key, v)| crate::managers::Entry { key, value: s(&v).to_string(), secret: true, comment: String::new() }).collect::<Vec<_>>();
    if recursive {
        return Ok(vault_tree(source).await?.into_iter().map(|(folder, m)| (folder, entries(m))).collect());
    }
    if let Some(folders) = crate::managers::read(from, source).await? {
        return Ok(folders);
    }
    Ok(vec![(String::new(), entries(import_from(from, source).await?))])
}

/// `folder` under the import's path `at`.
fn under(at: &str, folder: &str) -> String {
    let path = format!("{}/{}", at.trim_end_matches('/'), folder).replace("//", "/");
    if path.len() > 1 { path.trim_end_matches('/').to_string() } else { path }
}

/// What another manager gave, imported into `env` (its API base): one change (or change request)
/// per folder, or with `dry_run` its folders and keys printed, never a value. `label` names a
/// `--map` pair.
async fn import_folders(c: &Client<'_>, env: &str, folders: &crate::managers::Folders, o: &ImportOpts, label: Option<&str>, json_out: bool) -> anyhow::Result<()> {
    anyhow::ensure!(!folders.is_empty(), "nothing to import");
    let single = folders.len() == 1 && folders[0].0.is_empty();
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    for (folder, entries) in folders {
        let path = under(&c.at.path, folder);
        let at = match (label, single) {
            (Some(l), true) => l.to_string(),
            (Some(l), false) => format!("{l} {path}"),
            (None, _) => path.clone(),
        };
        if o.dry_run {
            println!("{at}: {} key{}", entries.len(), plural(entries.len()));
            for e in entries {
                println!("  {}{}", e.key, if o.sensitive && e.secret { "  (sensitive)" } else { "" });
            }
            continue;
        }
        let items: Vec<Value> = entries.iter().map(|e| json!({ "key": e.key, "value": e.value, "sensitive": o.sensitive && e.secret, "comment": e.comment })).collect();
        let body = json!({ "json": items, "path": path, "overwrite": o.overwrite, "request": o.request, "message": o.message });
        let v = c.call(Method::POST, &format!("{env}/import"), Some(body)).await.map_err(approval_hint).with_context(|| format!("importing into {path}"))?;
        if single && label.is_none() {
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            if let Some(r) = v.get("request").filter(|r| r.is_object()) {
                println!("Opened change request {} on {}", s(&r["id"]), c.at.env);
            } else {
                summary(&v);
            }
            if let Some(sk) = v["skipped"].as_array().filter(|a| !a.is_empty()) {
                println!("Skipped {} existing (use --overwrite): {}", sk.len(), sk.iter().map(s).collect::<Vec<_>>().join(", "));
            }
            continue;
        }
        let skipped = v["skipped"].as_array().map_or(0, Vec::len);
        match v.get("request").filter(|r| r.is_object()) {
            Some(r) => println!("{at}: change request {} ({} values)", s(&r["id"]), entries.len()),
            None => println!("{at}: {} value{}{}", entries.len(), plural(entries.len()), if skipped > 0 { format!(", {skipped} existing skipped (use --overwrite)") } else { String::new() }),
        }
    }
    if o.dry_run {
        let keys: usize = folders.iter().map(|f| f.1.len()).sum();
        println!("Dry run: nothing imported ({keys} key{} in {} change{}).", plural(keys), folders.len(), plural(folders.len()));
    }
    Ok(())
}

/// What `import --check` found so far: keys the source has that are missing here or differ, and
/// keys it couldn't compare (sensitive, linked or with references here).
#[derive(Default)]
struct CopyCheck {
    missing: usize,
    changed: usize,
    unchecked: usize,
    folders: usize,
}

impl CopyCheck {
    fn done(&self) -> anyhow::Result<()> {
        let plural = |n: usize| if n == 1 { "" } else { "s" };
        match self.missing + self.changed {
            0 if self.unchecked > 0 => {
                // Not a mismatch (1), not complete (0): a script can tell these apart.
                let n = self.unchecked;
                eprintln!("Every key roll could compare is here with the same value, but {n} key{} {} compared (sensitive, linked or with references here): check {} by hand.", plural(n), if n == 1 { "wasn't" } else { "weren't" }, if n == 1 { "it" } else { "them" });
                std::process::exit(2);
            }
            0 => {
                eprintln!("The copy is complete: every key of the source is here with the same value ({} folder{}).", self.folders, plural(self.folders));
                Ok(())
            }
            _ => bail!("the copy isn't complete: {} key{} missing and {} different here; import again (--overwrite replaces the different ones)", self.missing, plural(self.missing), self.changed),
        }
    }
}

/// `import --check`: what another manager gave, compared with `env` (its API base; `name` its
/// slug) folder by folder through the same comparison as `diff --file` (by fingerprint, on the
/// server). Names only, never a value, and nothing written.
async fn check_folders(c: &Client<'_>, env: &str, name: &str, folders: &crate::managers::Folders, copy: &mut CopyCheck) -> anyhow::Result<()> {
    for (folder, entries) in folders {
        let path = under(&c.at.path, folder);
        let items: Vec<Value> = entries.iter().map(|e| json!({ "key": e.key, "value": e.value })).collect();
        let v = c.call(Method::POST, &format!("{env}/diff"), Some(json!({ "json": items, "path": path }))).await.map_err(approval_hint).with_context(|| format!("comparing {name}:{path}"))?;
        let list = |k: &str| v[k].as_array().into_iter().flatten().map(|x| s(x).to_string()).collect::<Vec<_>>();
        // A sensitive key the caller can't see is never compared (that would test a guess).
        let seen: std::collections::HashSet<String> = ["added", "changed", "same", "references", "linked"].into_iter().flat_map(list).collect();
        let unseen: Vec<String> = entries.iter().map(|e| e.key.clone()).filter(|k| !seen.contains(k)).collect();
        println!("{name}:{path}");
        for (names, mark, what) in [(list("added"), "-", "missing here"), (list("changed"), "~", "different here"), (list("missing"), "+", "only here"), (list("references"), "?", "has references here: not compared"), (list("linked"), "?", "linked here: not compared"), (unseen, "?", "sensitive: not compared")] {
            for k in names {
                println!("  {mark} {k:<32} {what}");
            }
        }
        let same = list("same").len();
        println!("  {same} the same");
        copy.missing += list("added").len();
        copy.changed += list("changed").len();
        copy.unchecked += list("references").len() + list("linked").len() + entries.iter().filter(|e| !seen.contains(&e.key)).count();
        copy.folders += 1;
    }
    Ok(())
}

/// `import --check` for a Doppler or Infisical project read with its structure: each environment
/// it maps to compared folder by folder (a missing environment counts all its keys as missing).
async fn check_plan(c: &Client<'_>, plan: &crate::import_tree::Plan, one: bool, copy: &mut CopyCheck) -> anyhow::Result<()> {
    let listed = c.call(Method::GET, &format!("{}/environments", c.base()), None).await?;
    let have: Vec<&str> = listed.as_array().into_iter().flatten().filter_map(|e| e["slug"].as_str()).collect();
    for e in &plan.environments {
        if !one {
            println!("{} → {}", e.source, e.target);
        }
        let folders: crate::managers::Folders = e
            .folders
            .iter()
            .filter(|f| !f.keys.is_empty())
            .map(|f| (f.folder.clone(), f.keys.iter().map(|k| crate::managers::Entry { key: k.key.clone(), value: k.value.clone(), secret: true, comment: String::new() }).collect()))
            .collect();
        if !have.contains(&e.target.as_str()) {
            let keys: usize = folders.iter().map(|f| f.1.len()).sum();
            println!("{}: not in this project ({keys} keys missing)", e.target);
            copy.missing += keys;
            continue;
        }
        check_folders(c, &c.env(&e.target), &e.target, &folders, copy).await?;
    }
    copy.done()
}

/// A Doppler or Infisical import read with its structure (import_tree.rs), written: missing roll
/// environments created only with `create` (else it stops before writing anything), then each
/// folder as one change (or change request), then its imports. With `dry_run` the tree is printed
/// instead: environments, folders, key names, which keys become references and which can't, and
/// what's left out. Never a value.
async fn import_plan(c: &Client<'_>, plan: &crate::import_tree::Plan, o: &ImportOpts, create: bool, one: bool, json_out: bool) -> anyhow::Result<()> {
    anyhow::ensure!(plan.keys() > 0 || plan.environments.iter().flat_map(|e| &e.folders).any(|f| !f.imports.is_empty()), "nothing to import");
    let listed = c.call(Method::GET, &format!("{}/environments", c.base()), None).await?;
    let have: Vec<&str> = listed.as_array().into_iter().flatten().filter_map(|e| e["slug"].as_str()).collect();
    let missing: Vec<&str> = plan.environments.iter().map(|e| e.target.as_str()).filter(|t| !have.contains(t)).collect();
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    if o.dry_run {
        for e in &plan.environments {
            let state = match (missing.contains(&e.target.as_str()), create) {
                (false, _) => "",
                (true, true) => " (new)",
                (true, false) => " (missing: --create-environments makes it)",
            };
            println!("{} → {}{state}", e.source, e.target);
            for f in &e.folders {
                println!("  {}: {} key{}", under(&c.at.path, &f.folder), f.keys.len(), plural(f.keys.len()));
                for k in &f.keys {
                    let mut notes = vec![];
                    if !k.refs.is_empty() {
                        notes.push(format!("references {}", k.refs.join(", ")));
                    }
                    if !k.flattened.is_empty() {
                        notes.push(format!("its current value, not a reference: {}", k.flattened.join("; ")));
                    }
                    if !k.comment.is_empty() {
                        notes.push("with its comment".into());
                    }
                    println!("    {}{}", k.key, if notes.is_empty() { String::new() } else { format!("  ({})", notes.join("; ")) });
                }
                for i in &f.imports {
                    println!("    imports {}:{}", i.environment, i.path);
                }
                for l in &f.left_out {
                    println!("    left out: {l}");
                }
            }
        }
        let folders: usize = plan.environments.iter().map(|e| e.folders.len()).sum();
        let keys = plan.keys();
        println!("Dry run: nothing imported ({keys} key{} in {folders} folder{} of {} environment{}).", plural(keys), plural(folders), plan.environments.len(), plural(plan.environments.len()));
        return Ok(());
    }
    anyhow::ensure!(missing.is_empty() || create, "{} not in this project: --create-environments makes {}, or --map them to ones that are", missing.join(", "), if missing.len() == 1 { "it" } else { "them" });
    for slug in &missing {
        c.call(Method::POST, &format!("{}/environments", c.base()), Some(json!({ "slug": slug }))).await.with_context(|| format!("creating {slug}"))?;
        println!("Created {slug}");
    }
    for e in &plan.environments {
        let env = c.env(&e.target);
        let label = format!("{} → {}", e.source, e.target);
        let folders: crate::managers::Folders = e
            .folders
            .iter()
            .filter(|f| !f.keys.is_empty())
            .map(|f| (f.folder.clone(), f.keys.iter().map(|k| crate::managers::Entry { key: k.key.clone(), value: k.value.clone(), secret: true, comment: k.comment.clone() }).collect()))
            .collect();
        if !folders.is_empty() {
            import_folders(c, &env, &folders, o, (!one).then_some(label.as_str()), json_out).await?;
        }
        for f in &e.folders {
            let path = under(&c.at.path, &f.folder);
            for k in f.keys.iter().filter(|k| !k.flattened.is_empty()) {
                eprintln!("{label} {path} {}: came in as its current value, which won't follow its source: {}", k.key, k.flattened.join("; "));
            }
            for l in &f.left_out {
                eprintln!("{label} {path}: left out {l}");
            }
            if f.imports.is_empty() {
                continue;
            }
            // Added after the folder's own imports, never replacing them.
            let at = format!("{env}/imports?path={}", enc(&path));
            let mut list: Vec<Value> = c.call(Method::GET, &at, None).await?.as_array().cloned().unwrap_or_default();
            let mut added = vec![];
            for i in &f.imports {
                let item = json!({ "environment": i.environment, "path": i.path });
                if !list.iter().any(|x| x["environment"] == item["environment"] && x["path"] == item["path"] && x.get("project").is_none_or(Value::is_null)) {
                    list.push(item);
                    added.push(format!("{}:{}", i.environment, i.path));
                }
            }
            if !added.is_empty() {
                c.call(Method::PUT, &at, Some(Value::Array(list))).await.with_context(|| format!("setting {path}'s imports in {}", e.target))?;
                println!("{label} {path}: imports {}", added.join(", "));
            }
        }
    }
    Ok(())
}

/// An environment's values from another manager's API (or Secrets Manager through the `aws`
/// CLI), as `{KEY: value}`.
async fn import_from(from: &str, source: &str) -> anyhow::Result<serde_json::Map<String, Value>> {
    let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let need = |k: &str| env(k).with_context(|| format!("set {k}"));
    // No redirects: a token never follows one to another host.
    let http = crate::http().timeout(std::time::Duration::from_secs(30)).build()?;
    let get = |req: reqwest::RequestBuilder, what: String| async move {
        let res = req.send().await.with_context(|| what.clone())?;
        let status = res.status();
        // Never the answer in an error: it holds values.
        anyhow::ensure!(status.is_success(), "{what}: {status}");
        res.json::<Value>().await.with_context(|| format!("{what}: not JSON"))
    };
    let mut out = serde_json::Map::new();
    let mut put = |k: &str, v: &Value| {
        let text = match v {
            Value::String(s) => s.clone(),
            Value::Null => return,
            other => other.to_string(),
        };
        out.insert(k.to_string(), Value::String(text));
    };
    match from {
        "vault" => {
            let (mount, path) = source.split_once('/').context("--source is mount/path (KV v2)")?;
            let addr = need("VAULT_ADDR")?;
            let url = format!("{}/v1/{mount}/data/{path}", addr.trim_end_matches('/'));
            let v = get(http.get(url).header("x-vault-token", need("VAULT_TOKEN")?), format!("vault {source}")).await?;
            for (k, val) in v["data"]["data"].as_object().into_iter().flatten() {
                put(k, val);
            }
        }
        "aws" => {
            // The user's own `aws` CLI (profiles, SSO, roles); values come back on its stdout,
            // never on a command line.
            let list = aws(&["secretsmanager", "list-secrets", "--filters", &format!("Key=name,Values={source}"), "--output", "json"]).await?;
            let names: Vec<String> = list["SecretList"].as_array().into_iter().flatten().filter_map(|x| x["Name"].as_str().map(String::from)).filter(|n| n.starts_with(source)).collect();
            anyhow::ensure!(names.len() <= 500, "{} secrets start with {source}: 500 at most at once; import a narrower prefix", names.len());
            // Where each key came from: two secrets that give one key stop it, naming both.
            let mut from: std::collections::BTreeMap<String, String> = Default::default();
            for name in names {
                let v = aws(&["secretsmanager", "get-secret-value", &format!("--secret-id={name}"), "--output", "json"]).await?;
                let Some(text) = v["SecretString"].as_str() else {
                    eprintln!("{name}: binary, left out");
                    continue;
                };
                for (k, val) in aws_entries(&name, source, text) {
                    if let Some(other) = from.insert(k.clone(), name.clone()) {
                        bail!("{other} and {name} both give {k}: import them into different folders (a narrower --source each)");
                    }
                    put(&k, &Value::String(val));
                }
            }
        }
        other => bail!("{other}: --from is doppler, vault, infisical, aws, {}", crate::managers::SOURCES.join(", ")),
    }
    anyhow::ensure!(!out.is_empty(), "{from} {source} has no values to import");
    Ok(out)
}

/// An import's body: a JSON file (an object of `KEY: value` or an array of `{key, value}`, as
/// other managers export) when it parses as one, else a `.env` file.
fn import_body(text: &str, path: &str, overwrite: bool, request: bool) -> anyhow::Result<Value> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        let j: Value = serde_json::from_str(text).context("the file looks like JSON but doesn't parse")?;
        return Ok(json!({ "json": j, "path": path, "overwrite": overwrite, "request": request }));
    }
    Ok(json!({ "dotenv": text, "path": path, "overwrite": overwrite, "request": request }))
}

/// A route's answer as text (exports), with the API's error on failure.
async fn text_of(api: &Api, path: &str) -> anyhow::Result<String> {
    let mut req = api.http.get(format!("{}{path}", api.base));
    if let Some(k) = &api.bearer().await? {
        req = req.roll_auth(k);
    }
    let res = req.send().await?;
    crate::refuse_redirect(&api.base, &res)?;
    let status = res.status();
    let text = res.text().await?;
    if !status.is_success() {
        let e: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        bail!("{}", e["error"].as_str().unwrap_or(status.as_str()));
    }
    Ok(text)
}

async fn syncs(c: &Client<'_>, cmd: Syncs, json_out: bool) -> anyhow::Result<()> {
    let base = format!("{}/syncs", c.base());
    match cmd {
        Syncs::Ls => {
            let v = c.call(Method::GET, &base, None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            for x in v["syncs"].as_array().into_iter().flatten() {
                let when = x["last_synced_at"].as_i64().map(ago).unwrap_or_else(|| "never".into());
                let err = x["error"].as_str().map(|e| format!("  ({e})")).unwrap_or_default();
                // A certificate kind's: what the target calls the certificate.
                let remote = x["remote_id"].as_str().map(|r| format!("  -> {r}")).unwrap_or_default();
                println!("{}  {:<10} {}:{:<10} {:<8} {} keys, {when}{remote}{err}", s(&x["id"]), s(&x["kind"]), s(&x["environment"]), s(&x["path"]), s(&x["status"]), x["synced"]);
            }
            let kinds: Vec<String> = v["kinds"].as_array().into_iter().flatten().map(|k| s(&k["kind"])).collect();
            eprintln!("Kinds: {}", kinds.join(", "));
        }
        Syncs::Add { kind, target, keys, prefix, template, keep_removed, preview } => {
            let mut body = sync_definition(target, keys, prefix, template, keep_removed)?;
            body["environment"] = json!(c.at.env);
            body["path"] = json!(c.at.path);
            body["kind"] = json!(kind);
            if preview {
                let v = c.call(Method::POST, &format!("{base}/preview"), Some(body)).await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&v)?);
                    return Ok(());
                }
                let list = |k: &str| v[k].as_array().into_iter().flatten().map(s).collect::<Vec<_>>();
                let names = list("names");
                println!("It would push {} name(s): {}", names.len(), if names.is_empty() { "nothing".into() } else { names.join(", ") });
                if !list("credentials").is_empty() {
                    println!("Never its credential: {}", list("credentials").join(", "));
                }
                for (k, why) in [("missing_credentials", "isn't set here: the first push would fail"), ("unknown_keys", "isn't a key here")] {
                    for n in list(k) {
                        println!("{n} {why}");
                    }
                }
                return Ok(());
            }
            let v = c.call(Method::POST, &base, Some(body)).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("Added {} ({} of {}:{}); it pushes at the next sweep", s(&v["id"]), s(&v["kind"]), c.at.env, c.at.path);
            if let Some(secret) = v["secret"].as_str() {
                println!("{secret}");
                eprintln!("That's its signing secret (X-Roll-Signature), shown this once.");
            }
        }
        Syncs::Edit { id, target, keys, prefix, template, keep_removed } => {
            let v = c.call(Method::PUT, &format!("{base}/{}", enc(&id)), Some(sync_definition(target, keys, prefix, template, keep_removed)?)).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("Edited {id} ({} of {}:{}); it pushes at the next pass", s(&v["kind"]), s(&v["environment"]), s(&v["path"]));
        }
        Syncs::Run { id } => {
            c.call(Method::POST, &format!("{base}/{}/run", enc(&id)), None).await?;
            println!("Queued a push of every key of {id}: `roll secrets syncs ls` shows how it went");
        }
        Syncs::Rm { id, remove } => {
            let q = if remove { "?remove=true" } else { "" };
            c.call(Method::DELETE, &format!("{base}/{}{q}", enc(&id)), None).await?;
            match remove {
                true => println!("Removed {id} and the certificate it pushed"),
                false => println!("Removed {id} (what it pushed stays at the target)"),
            }
        }
    }
    Ok(())
}

/// A sync's target and options as `syncs add` and `syncs edit` send them.
fn sync_definition(target: Vec<String>, keys: Vec<String>, prefix: Option<String>, template: Option<String>, keep_removed: bool) -> anyhow::Result<serde_json::Value> {
    let mut t = serde_json::Map::new();
    for kv in target {
        let (k, v) = kv.split_once('=').with_context(|| format!("{kv}: --target is name=value"))?;
        t.insert(k.into(), json!(v));
    }
    let mut body = json!({ "target": t });
    if !keys.is_empty() {
        body["keys"] = json!(keys);
    }
    if let Some(p) = prefix {
        body["prefix"] = json!(p);
    }
    if let Some(t) = template {
        body["template"] = json!(t);
    }
    if keep_removed {
        body["keep_removed"] = json!(true);
    }
    Ok(body)
}

async fn sinks(c: &Client<'_>, cmd: Sinks, json_out: bool) -> anyhow::Result<()> {
    let base = format!("{}/audit/sinks", c.base());
    match cmd {
        Sinks::Ls => {
            let v = c.call(Method::GET, &base, None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            for x in v.as_array().into_iter().flatten() {
                let when = x["delivered_at"].as_i64().map(ago).unwrap_or_else(|| "never".into());
                println!("{}  {:<6} {}  delivered {when}{}", s(&x["id"]), s(&x["status"]), s(&x["url"]), x["error"].as_str().map(|e| format!("  ({e})")).unwrap_or_default());
            }
        }
        Sinks::Add { url, from_start, format } => {
            let mut body = json!({ "url": url, "from_start": from_start });
            if format != "roll" {
                // The SIEM's token: never an argument (it would sit in the shell's history).
                let token = read_secret(&format!("The {format} token"), false)?;
                body["format"] = json!(format);
                body["token"] = json!(token.trim());
            }
            let v = c.call(Method::POST, &base, Some(body)).await?;
            if format == "roll" {
                println!("{}", s(&v["secret"]));
                eprintln!("Streaming the audit log to {url} ({}). That's its signing secret, shown this once.", s(&v["id"]));
            } else {
                // Its batches carry the SIEM's token, not roll's signature: nothing to keep.
                eprintln!("Streaming the audit log to {url} as {format} ({}); the token is sealed in roll.", s(&v["id"]));
            }
        }
        Sinks::Rm { id } => {
            c.call(Method::DELETE, &format!("{base}/{}", enc(&id)), None).await?;
            println!("Removed {id}: it takes the rows up to its removal, then goes");
        }
        Sinks::Test { id } => {
            let v = c.call(Method::POST, &format!("{base}/{}/test", enc(&id)), Some(json!({}))).await?;
            if v["ok"].as_bool() == Some(true) {
                println!("{id} took the test event");
            } else {
                anyhow::bail!("{id} didn't take the test event: {}", s(&v["error"]));
            }
        }
        Sinks::Pause { id } => {
            let v = c.call(Method::PATCH, &format!("{base}/{}", enc(&id)), Some(json!({ "paused": true }))).await?;
            println!("{id} is {}: it holds the rows after its own pause row until you resume it", s(&v["status"]));
        }
        Sinks::Resume { id } => {
            let v = c.call(Method::PATCH, &format!("{base}/{}", enc(&id)), Some(json!({ "paused": false }))).await?;
            println!("{id} is {}: it takes every row since it paused", s(&v["status"]));
        }
    }
    Ok(())
}

/// A random value by a key's password policy (`{length, classes?, symbols?}`, as the server
/// checks it): its length (or `n`, if longer), one of each of its classes and nothing else.
fn policy_value(p: &Value, n: Option<usize>) -> anyhow::Result<String> {
    let classes: Vec<&str> = p["classes"].as_array().map(|c| c.iter().filter_map(Value::as_str).collect()).filter(|c: &Vec<&str>| !c.is_empty()).unwrap_or_else(|| vec!["lower", "upper", "digit"]);
    let symbols = p["symbols"].as_str().unwrap_or("!#%&*+-=?^_~");
    let sets: Vec<&str> = classes
        .iter()
        .map(|c| match *c {
            "lower" => "abcdefghijklmnopqrstuvwxyz",
            "upper" => "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
            "digit" => "0123456789",
            _ => symbols,
        })
        .collect();
    let alphabet: Vec<u8> = sets.concat().into_bytes();
    let len = n.unwrap_or(0).max(p["length"].as_u64().unwrap_or(48) as usize);
    anyhow::ensure!((8..=4096).contains(&len) && !alphabet.is_empty() && alphabet.len() <= 256, "--generate is 8–4096 characters");
    let limit = 256 - 256 % alphabet.len();
    loop {
        let mut out = String::with_capacity(len);
        let mut buf = [0u8; 64];
        while out.len() < len {
            roll_crypto::random(&mut buf);
            for b in buf {
                if (b as usize) < limit && out.len() < len {
                    out.push(alphabet[b as usize % alphabet.len()] as char);
                }
            }
        }
        if sets.iter().all(|s| out.chars().any(|ch| s.contains(ch))) {
            return Ok(out);
        }
    }
}

/// A random value of `n` letters and digits (62 symbols, rejection-sampled: no bias).
fn random_value(n: usize) -> anyhow::Result<String> {
    anyhow::ensure!((8..=4096).contains(&n), "--generate is 8–4096 characters");
    const ALPHABET: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(n);
    let mut buf = [0u8; 64];
    while out.len() < n {
        roll_crypto::random(&mut buf);
        for b in buf {
            if b < 248 && out.len() < n {
                out.push(ALPHABET[(b % 62) as usize] as char);
            }
        }
    }
    Ok(out)
}

/// Write `text` to a new file only its owner can read (never over an existing one).
/// `--pkcs11`'s URI, where roll speaks PKCS#11 (not Windows on Arm: roll-secrets-wrap's Cargo.toml).
#[cfg(not(all(windows, target_arch = "aarch64")))]
fn pkcs11_check(uri: &str) -> Result<(), String> {
    roll_secrets_wrap::pkcs11::check_uri(uri)
}

#[cfg(all(windows, target_arch = "aarch64"))]
fn pkcs11_check(_: &str) -> Result<(), String> {
    Err("roll on Windows on Arm doesn't speak PKCS#11: wrap the key with roll on another machine".into())
}

#[cfg(not(all(windows, target_arch = "aarch64")))]
fn pkcs11_wrapper() -> anyhow::Result<Box<dyn roll_secrets_wrap::Wrapper>> {
    Ok(Box::new(roll_secrets_wrap::pkcs11::Pkcs11::from_env().map_err(anyhow::Error::msg)?))
}

#[cfg(all(windows, target_arch = "aarch64"))]
fn pkcs11_wrapper() -> anyhow::Result<Box<dyn roll_secrets_wrap::Wrapper>> {
    Err(anyhow::anyhow!(pkcs11_check("").unwrap_err()))
}

/// A key from `file`, else stdin (asked for without echo on a terminal).
fn read_key(file: Option<&std::path::Path>, terminal: bool) -> anyhow::Result<zeroize::Zeroizing<String>> {
    let key = zeroize::Zeroizing::new(match file {
        Some(f) => std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?,
        None if terminal => read_hidden("Key: ")?,
        None => {
            let mut k = String::new();
            std::io::stdin().read_to_string(&mut k)?;
            k
        }
    });
    // As rolld reads it: surrounding whitespace isn't part of the key.
    let key = zeroize::Zeroizing::new(key.trim().to_string());
    if key.len() < 32 {
        bail!("the key is shorter than 32 characters: not a deployment key (ROLL_SECRET_KEY) or a backup's secret key");
    }
    Ok(key)
}

/// `roll secrets key split` and `combine` (docs/secrets.md, "Splitting the deployment key"), and
/// `wrap` ("The deployment key from Google Cloud KMS"). A share or the key goes only to stdout or a
/// 0600 file, never to stderr or roll.
async fn key_shares(cmd: KeyCmd) -> anyhow::Result<()> {
    use roll_keyshares as keyshares;
    use std::io::IsTerminal as _;
    let terminal = std::io::stdin().is_terminal();
    match cmd {
        KeyCmd::Wrap { gcp, azure, vault, pkcs11, file } => {
            use roll_secrets_wrap::{Kind, azure as az, gcp as g, vault as v};
            let (kind, target) = match (gcp, azure, vault, pkcs11) {
                (Some(t), ..) => (Kind::GcpKms, t),
                (None, Some(t), ..) => (Kind::AzureKeyVault, t),
                (None, None, Some(t), _) => (Kind::VaultTransit, t),
                (None, None, None, Some(t)) => (Kind::Pkcs11, t),
                (None, None, None, None) => bail!("--gcp <key name>, --azure <key id>, --vault <key URL> or --pkcs11 <URI>"),
            };
            let target = target.trim().to_string();
            let (checked, section) = match kind {
                Kind::GcpKms => (g::check_key_name(&target), "The deployment key from Google Cloud KMS"),
                Kind::AzureKeyVault => (az::check_key_id(&target), "The deployment key from Azure Key Vault"),
                Kind::VaultTransit => (v::check_key_url(&target), "The deployment key from Vault Transit"),
                Kind::Pkcs11 => (pkcs11_check(&target), "The deployment key from a PKCS#11 HSM"),
                Kind::AwsKms => bail!("AWS KMS keys are wrapped with aws kms encrypt (docs/secrets.md, \"The deployment key from AWS KMS\")"),
            };
            checked.map_err(anyhow::Error::msg)?;
            let key = read_key(file.as_deref(), terminal)?;
            let wrapper: Box<dyn roll_secrets_wrap::Wrapper> = match kind {
                Kind::AzureKeyVault => Box::new(az::AzureKeyVault::from_env().map_err(anyhow::Error::msg)?),
                Kind::VaultTransit => Box::new(v::VaultTransit::from_env().map_err(anyhow::Error::msg)?),
                Kind::Pkcs11 => pkcs11_wrapper()?,
                _ => Box::new(g::GcpKms::from_env().map_err(anyhow::Error::msg)?),
            };
            let setting = wrapper.wrap(&target, &key, roll_secrets_wrap::DEPLOYMENT_KEY).await.map_err(anyhow::Error::msg)?;
            println!("{setting}");
            eprintln!("Set it as {} ({} for the previous key of a rotation), in place of ROLL_SECRET_KEY (docs/secrets.md, \"{section}\").", kind.setting(), kind.previous_setting());
        }
        KeyCmd::Split { shares, threshold, file, out_dir } => {
            let key = read_key(file.as_deref(), terminal)?;
            let key = key.as_str();
            let parts = keyshares::split(key.as_bytes(), shares, threshold)?;
            match out_dir {
                Some(dir) => {
                    for (i, share) in parts.iter().enumerate() {
                        write_private(&dir.join(format!("roll-key-share-{}-of-{shares}", i + 1)), &format!("{share}\n"))?;
                    }
                    eprintln!("Wrote {shares} shares to {} (roll-key-share-N-of-{shares}): any {threshold} recover the key. Give each to a different holder, then delete them here.", dir.display());
                }
                None => {
                    for share in &parts {
                        println!("{share}");
                    }
                    eprintln!("{shares} shares, any {threshold} recover the key: give each to a different holder.");
                }
            }
            // What a sealed start names, should this be the deployment key: the split and the key's
            // check, never a share or the key.
            let set: String = keyshares::Share::parse(1, &parts[0])?.set.iter().map(|b| format!("{b:02x}")).collect();
            let check = keyshares::deployment_key_check(key);
            eprintln!("For a deployment key, start rolld sealed with ROLL_SECRET_KEY_SEALED={set}:{threshold}:{check} (docs/secrets.md, \"Starting sealed\").");
        }
        KeyCmd::Combine { out } => {
            let mut given: Vec<zeroize::Zeroizing<String>> = Vec::new();
            if terminal {
                // One at a time, each checked as it's entered, until the split's threshold.
                loop {
                    let need = given.first().and_then(|s| keyshares::Share::parse(1, s).ok()).map(|s| s.threshold as usize);
                    if need.is_some_and(|n| given.len() >= n) {
                        break;
                    }
                    let prompt = match need {
                        Some(n) => format!("Share {} of {n}: ", given.len() + 1),
                        None => "Share 1: ".to_string(),
                    };
                    let share = zeroize::Zeroizing::new(read_hidden(&prompt)?.trim().to_string());
                    if share.is_empty() {
                        bail!("no share entered");
                    }
                    let mut next: Vec<&str> = given.iter().map(|s| s.as_str()).collect();
                    next.push(&share);
                    match keyshares::combine(&next) {
                        Ok(_) | Err(keyshares::KeyShareError::TooFew { .. }) => given.push(share),
                        Err(e @ keyshares::KeyShareError::Mismatch) => return Err(e.into()),
                        Err(e) => eprintln!("{e}; enter it again"),
                    }
                }
            } else {
                let mut text = zeroize::Zeroizing::new(String::new());
                std::io::stdin().read_to_string(&mut text)?;
                given = text.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| zeroize::Zeroizing::new(l.to_string())).collect();
            }
            let key = keyshares::combine(&given)?;
            let key = zeroize::Zeroizing::new(String::from_utf8(key.to_vec()).map_err(|_| anyhow::anyhow!("the combined key isn't text"))?);
            match out {
                Some(path) => {
                    write_private(&path, &key)?;
                    eprintln!("The key is in {} (0600).", path.display());
                }
                None => println!("{}", key.as_str()),
            }
        }
    }
    Ok(())
}

/// `roll secrets unseal`: one share to each node (it never goes anywhere else, and nothing prints
/// it), or each node's progress.
async fn unseal(api: &Api, status: bool, nodes: Vec<String>) -> anyhow::Result<()> {
    use std::io::IsTerminal as _;
    let nodes: Vec<String> = match nodes.is_empty() {
        true => vec![api.base.clone()],
        false => nodes.iter().map(|n| n.trim_end_matches('/').to_string()).collect(),
    };
    let share = match status {
        true => None,
        false => {
            let line = zeroize::Zeroizing::new(match std::io::stdin().is_terminal() {
                true => read_hidden("Share: ")?,
                false => {
                    let mut l = String::new();
                    std::io::stdin().read_line(&mut l)?;
                    l
                }
            });
            let share = zeroize::Zeroizing::new(line.trim().to_string());
            if share.is_empty() {
                bail!("no share entered");
            }
            Some(share)
        }
    };
    let mut failed = 0;
    for node in &nodes {
        let url = format!("{node}/v1/secrets/unseal");
        let req = match &share {
            Some(s) => api.http.post(&url).json(&json!({ "share": s.as_str() })),
            None => api.http.get(&url),
        };
        let line = match req.send().await {
            Err(e) => format!("can't reach it ({})", e.without_url()),
            Ok(res) => {
                let code = res.status();
                let v: Value = res.json().await.unwrap_or(Value::Null);
                match (v["sealed"].as_bool(), v["error"].as_str()) {
                    (Some(false), _) => "unsealed".to_string(),
                    (_, Some(e)) => format!("{e} ({} of {} shares)", v["have"], v["need"]),
                    (Some(true), None) => format!("sealed, {} of {} shares", v["have"], v["need"]),
                    (None, None) => format!("answered {code}, not an unseal"),
                }
            }
        };
        if !line.starts_with("unsealed") && !line.starts_with("sealed,") {
            failed += 1;
        }
        println!("{node}: {line}");
    }
    if failed > 0 {
        bail!("{failed} of {} nodes refused or didn't answer", nodes.len());
    }
    Ok(())
}

/// A line read from the terminal on stdin without echoing it.
pub(crate) fn read_hidden(prompt: &str) -> anyhow::Result<String> {
    Ok(read_unechoed(prompt, false)?.trim_end_matches(['\r', '\n']).to_string())
}

/// What ends input typed at this platform's terminal.
fn eof_hint() -> &'static str {
    if cfg!(windows) { "Ctrl-Z, then Enter" } else { "Ctrl-D" }
}

/// A secret from stdin, never from argv. On a terminal it's asked for by `what` and read without
/// echo: one line, ended by Enter, or with `multiline` everything up to the platform's end of
/// input. Off a terminal (a pipe, a file) it's the whole of stdin, as given.
pub(crate) fn read_secret(what: &str, multiline: bool) -> anyhow::Result<zeroize::Zeroizing<String>> {
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let mut v = zeroize::Zeroizing::new(String::new());
        std::io::stdin().read_to_string(&mut v).with_context(|| format!("reading {what} from stdin"))?;
        return Ok(v);
    }
    let mut v = match multiline {
        true => read_unechoed(&format!("{what} (not shown; paste it, then {}): ", eof_hint()), true)?,
        false => read_unechoed(&format!("{what} (not shown): "), false)?,
    };
    if !multiline {
        let n = v.trim_end_matches(['\r', '\n']).len();
        v.truncate(n);
    }
    Ok(v)
}

/// Stdin read with the terminal's echo off: a line, or with `all` everything up to end of input.
fn read_unechoed(prompt: &str, all: bool) -> anyhow::Result<zeroize::Zeroizing<String>> {
    use std::io::{BufRead as _, Write as _};
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    // SAFETY: tcgetattr fills the termios we own; tcsetattr takes it by pointer, and the guard
    // restores the original on the same descriptor.
    #[cfg(unix)]
    struct Restore(libc::termios);
    #[cfg(unix)]
    impl Drop for Restore {
        fn drop(&mut self) {
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.0) };
        }
    }
    #[cfg(windows)]
    let _guard = crate::sys::console::EchoOff::new().context("can't turn off the terminal's echo")?;
    #[cfg(unix)]
    let _guard = unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
            bail!("can't turn off the terminal's echo");
        }
        let was = t;
        t.c_lflag &= !libc::ECHO;
        t.c_lflag |= libc::ECHONL;
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t);
        Restore(was)
    };
    let mut text = zeroize::Zeroizing::new(String::new());
    match all {
        true => std::io::stdin().lock().read_to_string(&mut text)?,
        false => std::io::stdin().lock().read_line(&mut text)?,
    };
    // Several lines pasted at a one-line prompt: the rest would reach the shell (and its history)
    // once roll exits. Drop them, and keep nothing rather than the first line alone.
    #[cfg(unix)]
    if !all {
        let mut pending: libc::c_int = 0;
        // SAFETY: FIONREAD writes one c_int; tcflush only takes the descriptor.
        if unsafe { libc::ioctl(libc::STDIN_FILENO, libc::FIONREAD, &mut pending) } == 0 && pending > 0 {
            unsafe { libc::tcflush(libc::STDIN_FILENO, libc::TCIFLUSH) };
            bail!("more than one line came in, and none of it was kept: pipe a value of several lines in from a file");
        }
    }
    Ok(text)
}

/// Asks before something that can't be undone: on a terminal it says `what` and the person types
/// `word` to go ahead; off one (a script, CI) it's refused unless `--yes` was passed.
fn confirm_typed(yes: bool, what: &str, word: &str) -> anyhow::Result<()> {
    use std::io::{BufRead as _, Write as _};
    if yes {
        return Ok(());
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        bail!("{what}: pass --yes to go ahead");
    }
    eprintln!("{what}.");
    eprint!("Type {word} to go ahead: ");
    std::io::stderr().flush()?;
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    if typed.trim() != word {
        bail!("nothing changed: that isn't {word}");
    }
    Ok(())
}

/// Whether to replace `path`, which exists: asked at a terminal (`y`), refused off one.
fn confirm_replace(path: &std::path::Path) -> anyhow::Result<()> {
    use std::io::{BufRead as _, Write as _};
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        bail!("{} exists: pass --force to replace it", path.display());
    }
    eprint!("{} exists. Replace it? [y/N] ", path.display());
    std::io::stderr().flush()?;
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    if !matches!(typed.trim(), "y" | "Y" | "yes") {
        bail!("nothing written: {} is as it was", path.display());
    }
    Ok(())
}

/// `text` into a new file at `path` that only this user can open: 0600, or on Windows an access
/// list of the user and the Administrators set before its first byte. Never an existing file.
pub(crate) fn write_private(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    o.mode(0o600);
    #[cfg(windows)]
    crate::sys::acl::exclusive(&mut o);
    let mut f = o.open(path).with_context(|| format!("creating {} (it mustn't exist yet)", path.display()))?;
    #[cfg(windows)]
    crate::sys::acl::private(&f).with_context(|| format!("making {} private", path.display()))?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

/// A workload identity's login (`ROLL_IDENTITY`): the workload's own OIDC token (`oidc_token`:
/// `ROLL_OIDC_TOKEN`, `ROLL_OIDC_TOKEN_FILE`, GitHub Actions or Azure Pipelines); a VM's from its
/// metadata server (`ROLL_IDENTITY_KIND=gcp` or `azure`); a machine identity's credential
/// (`ROLL_IDENTITY_KIND=machine`, or a bootstrap token set: vm_login.rs); without any (or with
/// `ROLL_IDENTITY_KIND=aws`), a `GetCallerIdentity` signed with the machine's AWS credentials
/// (aws_login.rs). A short-lived secrets token and when it ends (ms). `stale`: the token in use
/// (refused, or being renewed), which a machine's kept login mustn't hand back.
pub async fn identity_login(api: &Api, identity: &str, stale: Option<&str>) -> anyhow::Result<(String, i64)> {
    let env = |k: &str| std::env::var(k).ok().filter(|t| !t.trim().is_empty());
    let kind = env("ROLL_IDENTITY_KIND").map(|k| k.trim().to_string());
    if vm_login::is_machine(kind.as_deref()) {
        return vm_login::machine_login(api, identity, stale).await;
    }
    let oidc_source = ["ROLL_OIDC_TOKEN", "ROLL_OIDC_TOKEN_FILE", "ACTIONS_ID_TOKEN_REQUEST_URL", "SYSTEM_OIDCREQUESTURI"].iter().any(|k| env(k).is_some());
    let aws = match kind.as_deref() {
        Some("aws") => true,
        Some("oidc" | "gcp" | "azure") => false,
        Some(k) => anyhow::bail!("ROLL_IDENTITY_KIND is oidc, aws, gcp, azure or machine, not {k}"),
        None => !oidc_source,
    };
    let proof = if let Some(k @ ("gcp" | "azure")) = kind.as_deref() {
        // The server's own URL by default, as GitHub Actions' token: one roll's isn't good at another.
        let audience = env("ROLL_OIDC_AUDIENCE").unwrap_or_else(|| api.base.clone());
        json!({ "identity": identity, "token": vm_login::platform_token(k, &audience).await? })
    } else if aws {
        let signed = crate::aws_login::login_request(&api.http, &api.base)
            .await
            .context("ROLL_IDENTITY is set but there's no OIDC token (ROLL_OIDC_TOKEN, ROLL_OIDC_TOKEN_FILE, GitHub Actions with `permissions: id-token: write`, Azure Pipelines with SYSTEM_ACCESSTOKEN) and no AWS credentials to sign with")?;
        json!({ "identity": identity, "aws": signed })
    } else {
        json!({ "identity": identity, "token": oidc_token(api).await?.trim() })
    };
    post_login(api, proof).await
}

/// `POST /v1/secrets/login` with `proof`: a short-lived secrets token and when it ends (ms).
async fn post_login(api: &Api, proof: Value) -> anyhow::Result<(String, i64)> {
    // A request of its own, without a token (never through `Api::call`, which renews logins).
    let mut req = api.http.post(format!("{}/v1/secrets/login", api.base)).json(&proof);
    for (k, v) in &api.headers {
        req = req.header(k, v);
    }
    let res = req.send().await.with_context(|| format!("can't reach {} to log in", api.base))?;
    crate::refuse_redirect(&api.base, &res)?;
    // The login's grant is read back in a read region: its reads wait for it.
    seen::saw(&api.base, "/v1/secrets/login", res.headers());
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        // Kept as a status: a failing server (5xx) is no answer to `--fallback`, a refusal isn't.
        let message = format!("logging in with the workload identity: {}", v["error"].as_str().map(String::from).unwrap_or_else(|| status.to_string()));
        return Err(anyhow::Error::new(crate::ApiStatus { status, message, code: None }));
    }
    let token = v["token"].as_str().map(str::to_string).context("the login answered no token")?;
    // Without it every request would log in again: an answer that isn't roll's.
    let ends = v["expires_at"].as_i64().context("the login answered no expiry")?;
    Ok((token, ends))
}

/// The workload's OIDC token: `ROLL_OIDC_TOKEN`, `ROLL_OIDC_TOKEN_FILE` (a Kubernetes projected
/// token), GitHub Actions' (`permissions: id-token: write`; audience `ROLL_OIDC_AUDIENCE`, default the
/// server's URL) or Azure Pipelines' (`SYSTEM_ACCESSTOKEN` mapped in).
async fn oidc_token(api: &Api) -> anyhow::Result<String> {
    let env = |k: &str| std::env::var(k).ok().filter(|t| !t.trim().is_empty());
    let oidc = if let Some(t) = env("ROLL_OIDC_TOKEN") {
        t
    } else if let Some(f) = env("ROLL_OIDC_TOKEN_FILE") {
        std::fs::read_to_string(&f).with_context(|| format!("reading ROLL_OIDC_TOKEN_FILE {f}"))?
    } else if let (Some(url), Some(bearer)) = (env("ACTIONS_ID_TOKEN_REQUEST_URL"), env("ACTIONS_ID_TOKEN_REQUEST_TOKEN")) {
        // The server's own URL by default: a token minted for one roll server isn't good at another.
        let audience = env("ROLL_OIDC_AUDIENCE").unwrap_or_else(|| api.base.clone());
        let sep = if url.contains('?') { '&' } else { '?' };
        let r = crate::http().build().expect("an HTTP client").get(format!("{url}{sep}audience={}", enc(&audience))).bearer_auth(bearer).send().await.context("asking GitHub Actions for its OIDC token")?;
        anyhow::ensure!(r.status().is_success(), "GitHub Actions answered {} for its OIDC token (does the job have `permissions: id-token: write`?)", r.status());
        let v: Value = r.json().await?;
        v["value"].as_str().context("GitHub Actions' OIDC answer has no value")?.to_string()
    } else if let (Some(url), Some(bearer)) = (env("SYSTEM_OIDCREQUESTURI"), env("SYSTEM_ACCESSTOKEN")) {
        // Azure Pipelines: the pipeline's own token (`p://org/project/pipeline`), or a service
        // connection's (`sc://…`) with ROLL_AZURE_SERVICE_CONNECTION. Its audience is always
        // Azure's (`api://AzureADTokenExchange`).
        let sep = if url.contains('?') { '&' } else { '?' };
        let mut url = format!("{url}{sep}api-version=7.1");
        if let Some(sc) = env("ROLL_AZURE_SERVICE_CONNECTION") {
            url.push_str(&format!("&serviceConnectionId={}", enc(&sc)));
        }
        let r = crate::http().build().expect("an HTTP client").post(url).bearer_auth(bearer).header("content-type", "application/json").body("").send().await.context("asking Azure Pipelines for its OIDC token")?;
        anyhow::ensure!(r.status().is_success(), "Azure Pipelines answered {} for its OIDC token (is SYSTEM_ACCESSTOKEN mapped from $(System.AccessToken)?)", r.status());
        let v: Value = r.json().await.context("Azure Pipelines' OIDC answer isn't JSON")?;
        v["oidcToken"].as_str().context("Azure Pipelines' OIDC answer has no oidcToken")?.to_string()
    } else {
        anyhow::bail!("ROLL_IDENTITY is set but there's no OIDC token: set ROLL_OIDC_TOKEN or ROLL_OIDC_TOKEN_FILE, run in GitHub Actions with `permissions: id-token: write`, or in Azure Pipelines with SYSTEM_ACCESSTOKEN: $(System.AccessToken)");
    };
    Ok(oidc)
}

/// A workload identity's login that renews itself: a login lasts minutes, and `roll run --watch`
/// in a pod runs for days. A quarter of the way before it ends (at least 30 s), it logs in again in
/// the background, reading the OIDC token again (Kubernetes rotates a projected token's file),
/// while requests go on with the current token. A login that fails or takes over [`LOGIN_TIMEOUT`]
/// leaves the current token in use while it lasts (tried again every [`RETRY`]); a token that has
/// ended, or that the server refused (401), logs in again before the next request.
pub struct Relogin {
    identity: String,
    /// The first login's token.
    pub first: String,
    held: tokio::sync::Mutex<Held>,
}

/// The token in use and its times, on this process's monotonic clock: the server's expiry is
/// read once, as a lifetime, so a wall clock that's off or jumps changes nothing after.
struct Held {
    token: String,
    renew: std::time::Instant,
    ends: std::time::Instant,
    /// After a failed login: not before then.
    retry: Option<std::time::Instant>,
    /// A login running in the background.
    renewing: Option<tokio::task::JoinHandle<()>>,
    /// Counts the logins stored: a background login that finishes after a newer one doesn't
    /// overwrite it.
    generation: u64,
}

const LOGIN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const RETRY: std::time::Duration = std::time::Duration::from_secs(15);

impl Held {
    fn new(token: String, expires_at: i64) -> Held {
        // A login lasts 5 to 60 minutes; a clock that's off by more can't make it zero or days.
        let life = std::time::Duration::from_millis((expires_at - now_ms()).clamp(60_000, 3_660_000) as u64);
        let now = std::time::Instant::now();
        let ends = now + life;
        Held { token, renew: ends - (life / 4).max(std::time::Duration::from_secs(30)), ends, retry: None, renewing: None, generation: 0 }
    }

    /// A new login in place of this one.
    fn store(&mut self, token: String, expires_at: i64) {
        let generation = self.generation + 1;
        *self = Held::new(token, expires_at);
        self.generation = generation;
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// A login with a deadline, never handing back `stale` (the token it replaces).
async fn login_within(api: &Api, identity: &str, stale: &str) -> anyhow::Result<(String, i64)> {
    match tokio::time::timeout(LOGIN_TIMEOUT, identity_login(api, identity, Some(stale).filter(|s| !s.is_empty()))).await {
        Ok(r) => r,
        Err(elapsed) => Err(anyhow::Error::new(elapsed).context(format!("no answer in {} s", LOGIN_TIMEOUT.as_secs()))),
    }
}

impl Relogin {
    pub async fn new(api: &Api, identity: &str) -> anyhow::Result<Relogin> {
        let (token, expires_at) = identity_login(api, identity, None).await?;
        Ok(Relogin { identity: identity.to_string(), first: token.clone(), held: tokio::sync::Mutex::new(Held::new(token, expires_at)) })
    }

    /// No login yet (`roll run --fallback` or `roll secrets agent --fallback` started through an
    /// outage): the first request logs in,
    /// and each one after a failure tries again.
    pub fn pending(identity: &str) -> Relogin {
        let now = std::time::Instant::now();
        let held = Held { token: String::new(), renew: now, ends: now, retry: None, renewing: None, generation: 0 };
        Relogin { identity: identity.to_string(), first: String::new(), held: tokio::sync::Mutex::new(held) }
    }

    pub async fn token(self: &std::sync::Arc<Self>, api: &Api) -> anyhow::Result<String> {
        let mut held = self.held.lock().await;
        let now = std::time::Instant::now();
        if now >= held.ends {
            // Ended (or refused): nothing to go on with. Log in now.
            // The cause is kept: `--fallback` tells no answer from a refusal by it.
            let (token, expires_at) = login_within(api, &self.identity, &held.token).await.with_context(|| format!("logging in again as {} failed", self.identity))?;
            held.store(token, expires_at);
        } else if now >= held.renew && held.retry.is_none_or(|r| now >= r) && held.renewing.as_ref().is_none_or(|h| h.is_finished()) {
            let (me, anon) = (self.clone(), Api { base: api.base.clone(), http: api.http.clone(), key: None, headers: api.headers.clone(), login: None });
            let (started, stale) = (held.generation, held.token.clone());
            held.renewing = Some(tokio::spawn(async move {
                let got = login_within(&anon, &me.identity, &stale).await;
                let mut held = me.held.lock().await;
                if held.generation != started {
                    // A newer login was stored meanwhile (one in the foreground): it stays.
                    return;
                }
                match got {
                    Ok((token, expires_at)) => held.store(token, expires_at),
                    Err(e) => {
                        eprintln!("roll: logging in again as {} failed ({e:#}); the current login lasts a while yet", me.identity);
                        held.retry = Some(std::time::Instant::now() + RETRY);
                    }
                }
            }));
        }
        Ok(held.token.clone())
    }

    /// The server refused `token` (401): log in again before the next request, unless a newer
    /// login has replaced it already (a late answer to a request sent with the old one).
    pub async fn refused(&self, token: &str) {
        let mut held = self.held.lock().await;
        if held.token == token {
            held.ends = std::time::Instant::now();
            // A background login started before this may bring a token revoked with this one.
            held.generation += 1;
        }
    }

    /// Waits for a background login (tests).
    #[cfg(test)]
    async fn settle(&self) {
        let h = self.held.lock().await.renewing.take();
        if let Some(h) = h {
            let _ = h.await;
        }
    }
}

/// Flags that keep an editor from copying the values into files of its own beside the temporary
/// one, or after a crash (as sops does): vim's swap, backup, undo and viminfo files, emacs' backups,
/// auto-saves and lock files. Other editors run as configured.
fn editor_private_flags(editor: &str) -> &'static str {
    let program = editor.split_whitespace().next().unwrap_or_default();
    match std::path::Path::new(program).file_stem().and_then(|n| n.to_str()).unwrap_or_default() {
        "vim" | "nvim" | "gvim" | "mvim" => " -n -i NONE --cmd \"set nobackup nowritebackup noundofile\"",
        "emacs" => " --eval \"(setq make-backup-files nil auto-save-default nil create-lockfiles nil)\"",
        _ => "",
    }
}

/// `roll secrets edit`: the folder's own keys as a `.env` in `$EDITOR` (a file only this user can
/// open, under `$XDG_RUNTIME_DIR` when there is one, removed afterwards), and what changed as one
/// change: a set for each line changed or added, a delete for each removed, never anything about a
/// key the file didn't show.
async fn edit(c: &Client<'_>, env: &str, request: bool, json_out: bool) -> anyhow::Result<()> {
    let read = edit_text(c, env).await?;
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir);
    let file = private_temp(&dir, &read.text)?;
    let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| (if cfg!(windows) { "notepad" } else { "vi" }).into());
    #[cfg(windows)]
    let status = crate::sys::shell(&format!("{editor}{} \"{}\"", editor_private_flags(&editor), file.display())).status().with_context(|| format!("running {editor}"))?;
    #[cfg(not(windows))]
    let status = std::process::Command::new("sh").arg("-c").arg(format!("{editor}{} \"$1\"", editor_private_flags(&editor))).arg("sh").arg(&*file).status().with_context(|| format!("running {editor}"))?;
    anyhow::ensure!(status.success(), "{editor} exited with {status}: nothing applied");
    let edited = std::fs::read_to_string(&file)?;
    drop(file);
    let ops = edit_ops(&read, &edited)?;
    if ops.is_empty() {
        println!("No changes");
        return Ok(());
    }
    // Only over what was edited: a change to the environment meanwhile is retried once when it
    // left this folder as it was, and otherwise nothing is applied.
    let route = format!("{env}/{}", if request { "requests" } else { "changes" });
    let body = |seq: i64| json!({ "path": c.at.path, "message": "edited with roll secrets edit", "ops": ops, "if_seq": seq });
    let v = match c.call(Method::POST, &route, Some(body(read.seq))).await {
        Err(e) if e.to_string().contains("changed after #") => {
            let now = edit_text(c, env).await?;
            anyhow::ensure!(now.text == read.text, "{}:{} changed while you were editing: nothing applied (run roll secrets edit again)", c.at.env, c.at.path);
            c.call(Method::POST, &route, Some(body(now.seq))).await
        }
        v => v,
    }
    .map_err(approval_hint)?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else if request {
        println!("Opened change request {} on {}", s(&v["id"]), c.at.env);
    } else {
        summary(&v);
    }
    Ok(())
}

/// What `edit` read: the environment's last change, the `.env` it opens, and each key that file
/// shows with its value and comment as written there. Keys it doesn't show (linked, or a value the
/// caller can't reveal) are named in its header and never sent.
struct EditRead {
    seq: i64,
    text: String,
    shown: std::collections::BTreeMap<String, (String, String)>,
}

async fn edit_text(c: &Client<'_>, env: &str) -> anyhow::Result<EditRead> {
    let changes = c.call(Method::GET, &format!("{env}/changes?limit=1"), None).await?;
    let seq = changes.as_array().and_then(|a| a.first()).and_then(|ch| ch["seq"].as_i64()).unwrap_or(0);
    let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
    let own: Vec<&Value> = list.as_array().into_iter().flatten().filter(|s| s["source"]["kind"] == "own" && s["type"] == "shared").collect();
    let values = c.call(Method::GET, &format!("{env}/values?{}&resolve=false", c.q()), None).await?;
    let (mut body, mut linked, mut hidden, mut shown) = (String::new(), vec![], vec![], std::collections::BTreeMap::new());
    for s in &own {
        let key = s["key"].as_str().unwrap_or_default();
        if s["link"].is_object() {
            linked.push(key.to_string());
            continue;
        }
        // Not in `/values` (sensitive, or a value this caller may not reveal): left out, so a
        // save can't blank it.
        let Some(v) = values["values"][key].as_str() else {
            let sensitive = s["tags"].as_array().is_some_and(|t| t.iter().any(|t| t == "sensitive"));
            hidden.push(if sensitive { format!("{key} (sensitive)") } else { key.to_string() });
            continue;
        };
        let cm = s["comment"].as_str().unwrap_or_default().replace('\n', " ").trim().to_string();
        if !cm.is_empty() {
            body.push_str(&format!("# {cm}\n"));
        }
        body.push_str(&format!("{key}={}\n", roll_secrets_ref::dotenv_value(v)));
        shown.insert(key.to_string(), (v.to_string(), cm));
    }
    // The notes go in the header, above a blank line, so no key added below takes one as its comment.
    let mut text = format!("# {}:{} of {} (roll secrets edit). Save to apply what changed as one change; remove a line to delete its key.\n", c.at.env, c.at.path, c.project);
    if !hidden.is_empty() {
        text.push_str(&format!("# Not shown, kept as they are: {}\n", hidden.join(", ")));
    }
    if !linked.is_empty() {
        text.push_str(&format!("# Linked, not editable here: {}\n", linked.join(", ")));
    }
    text.push('\n');
    text.push_str(&body);
    Ok(EditRead { seq, text, shown })
}

/// The batch an edit makes: a set for each key whose line changed or was added, a delete for each
/// shown key whose line is gone. A bad line refuses the whole edit, naming its line only.
fn edit_ops(read: &EditRead, edited: &str) -> anyhow::Result<Vec<Value>> {
    let mut now: std::collections::BTreeMap<String, (String, String)> = std::collections::BTreeMap::new();
    let mut order = vec![];
    for e in roll_secrets_ref::parse_dotenv(edited) {
        let e = e.map_err(|e| anyhow::anyhow!("{e}: nothing applied"))?;
        if now.insert(e.key.clone(), (e.value, e.comment)).is_none() {
            order.push(e.key);
        }
    }
    let mut ops = vec![];
    for key in &order {
        let (value, comment) = &now[key];
        match read.shown.get(key) {
            Some((v, cm)) if v == value && cm == comment => {}
            Some((v, cm)) => {
                let mut op = json!({ "op": "set", "key": key });
                if v != value {
                    op["value"] = json!(value);
                }
                if cm != comment {
                    op["comment"] = json!(comment);
                }
                ops.push(op);
            }
            None => {
                let mut op = json!({ "op": "set", "key": key, "value": value });
                if !comment.is_empty() {
                    op["comment"] = json!(comment);
                }
                ops.push(op);
            }
        }
    }
    for key in read.shown.keys().filter(|k| !now.contains_key(*k)) {
        ops.push(json!({ "op": "delete", "key": key }));
    }
    Ok(ops)
}

/// A new temporary file in `dir` holding `text`, that only this user can open: 0600 on Unix, an
/// access list of the user and the Administrators on Windows, set before its first byte (as
/// [`write_private`]). Answered closed, so the editor can open it (on Windows the handle that made
/// it shares nothing), and removed when it's dropped.
fn private_temp(dir: &std::path::Path, text: &str) -> anyhow::Result<tempfile::TempPath> {
    use std::io::Write;
    let mut file = tempfile::Builder::new().prefix("roll-secrets-").suffix(".env").make_in(dir, |path| {
        let mut o = std::fs::OpenOptions::new();
        o.read(true).write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
        #[cfg(windows)]
        crate::sys::acl::exclusive(&mut o);
        o.open(path)
    })?;
    #[cfg(windows)]
    crate::sys::acl::private(file.as_file()).context("making the temporary file private")?;
    file.write_all(text.as_bytes())?;
    file.flush()?;
    Ok(file.into_temp_path())
}

/// A value encrypted for a share: (base64url(nonce ‖ ciphertext), base64url(key)). AES-256-GCM
/// with `roll-share-v1` as associated data, the dashboard's share page's format.
fn share_seal(value: &str) -> (String, String) {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    let key = zeroize::Zeroizing::new(roll_crypto::random_array::<32>());
    let sealed = roll_crypto::aead::Aes256Gcm::new(&key).seal(b"roll-share-v1", value.as_bytes());
    (B64.encode(sealed), B64.encode(key.as_ref()))
}

/// `roll secrets open <link>`: one of the share's opens, decrypted here.
async fn open_share(api: &Api, link: &str) -> anyhow::Result<()> {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
    let (head, key) = link.trim().rsplit_once('#').context("a share's link ends with #<key>")?;
    let id = head.rsplit('/').next().unwrap_or(head);
    let key = B64.decode(key).ok().filter(|k| k.len() == 32).context("the link's key isn't a share key")?;
    let v = api.call(Method::POST, &format!("/v1/secrets/shares/{}/open", enc(id)), None).await?;
    let raw = B64.decode(s(&v["ciphertext"])).context("the share isn't base64url")?;
    anyhow::ensure!(raw.len() > 12, "the share is too short");
    let plain = roll_crypto::aead::Aes256Gcm::new_from_slice(&key)
        .expect("32 bytes")
        .open(b"roll-share-v1", &raw)
        .ok_or_else(|| anyhow::anyhow!("the link's key doesn't open this share"))?;
    print!("{}", String::from_utf8_lossy(&plain));
    if !plain.ends_with(b"\n") {
        println!();
    }
    Ok(())
}

/// The environment a token reaches when `--for-env` names none: the one `-e`, `ROLL_ENV` or the
/// directory's setup for this project chose (not the `development` fallback), never a protected
/// one (that's named with `--for-env`).
async fn token_env(c: &Client<'_>, args: &AtArgs) -> anyhow::Result<String> {
    let chosen = args.env.clone().or_else(|| std::env::current_dir().ok().and_then(|d| setup::nearest(&d)).filter(|d| d.project == c.project).map(|d| d.env));
    let Some(env) = chosen.as_deref() else {
        bail!("which environments may it reach? --for-env ENV (repeatable), or --all-environments; roll secrets setup -e ENV makes one this directory's default");
    };
    let e = c.call(Method::GET, &format!("/v1/secrets/projects/{}/environments/{}", enc(&c.project), enc(env)), None).await?;
    if e["protected"] == true || e["trusted"] == true {
        bail!("{env} is protected: a token reaches it only when you name it, --for-env {env}");
    }
    Ok(env.to_string())
}

/// `roll secrets setup`: remember (or show, or forget) where this directory's secrets are, approve
/// what the repo's `roll.toml` suggests, or pick in a terminal. `-p` names a project, made first
/// when there's none ([`project_or_create`]).
#[allow(clippy::fn_params_excessive_bools)]
async fn setup_dir(api: &Api, args: &AtArgs, show: bool, clear: bool, approve: bool, create: bool, fallback: Option<Option<std::path::PathBuf>>) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let here = std::env::current_dir()?;
    let key = here.to_string_lossy().to_string();
    let mut all = setup::load();
    let found = repo::nearest(&here);
    let approval = found.as_ref().map(setup::approval);
    let table = found.as_ref().filter(|f| !f.table.is_empty());
    if show {
        match setup::nearest(&here) {
            Some(d) => println!("{} ({})  -e {}  --path {}{}", d.name, d.project, d.env, d.path, d.fallback.map(|f| format!("  --fallback {}", f.display())).unwrap_or_default()),
            None => println!("Nothing set up for {key}: roll secrets setup -p <project> -e <environment>"),
        }
        if let (Some(f), Some(a)) = (table, &approval) {
            let state = match a {
                Approval::Approved => "approved",
                Approval::Unapproved => "not approved: roll secrets setup --approve",
                Approval::Changed(_) => "changed since you approved it: roll secrets setup --approve",
            };
            println!("{} suggests {} ({state})", f.shown(), f.table.describe());
        }
        for why in found.iter().flat_map(|f| f.ignored.iter()) {
            println!("  ignored: {why}");
        }
        return Ok(());
    }
    if clear {
        let gone = all.dirs.remove(&key).is_some();
        let unapproved = all.approved.remove(&key).is_some();
        setup::save(&all)?;
        println!("{}", if gone { format!("Forgot the setup of {key}") } else { format!("{key} had no setup of its own") });
        if unapproved {
            println!("Forgot the approval of {key}/roll.toml's [secrets]");
        }
        return Ok(());
    }
    let terminal = std::io::stdin().is_terminal();
    if approve {
        let f = table.context("no roll.toml with a [secrets] table here or above it")?;
        return approve_table(api, &mut all, f).await;
    }
    // A file named relative to here stays this one when `roll run` is started elsewhere under it.
    let fallback = match fallback {
        None => None,
        Some(Some(f)) => Some(std::path::absolute(&f).with_context(|| format!("{}", f.display()))?),
        Some(None) => {
            let f = setup::fallback_file(&here).context("no HOME to keep the fallback in")?;
            let dir = f.parent().expect("a parent");
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(dir).with_context(|| format!("creating {}", dir.display()))?;
            Some(f)
        }
    };
    if let Some(file) = &fallback
        && args.project.is_none() && args.env.is_none() && args.path.is_none()
    {
        let d = all.dirs.get_mut(&key).with_context(|| format!("{key} has no setup of its own to add a fallback to: roll secrets setup -p <project> -e <environment> --fallback"))?;
        d.fallback = Some(file.clone());
        let kept = setup::save(&all)?;
        println!("roll run in {key} keeps a fallback in {}  (kept in {})", file.display(), kept.display());
        return Ok(());
    }
    if args.project.is_none() && args.env.is_none() && args.path.is_none()
        && let (Some(f), Some(a)) = (table, &approval)
    {
        if *a == Approval::Approved {
            println!("{} suggests {}, which you approved for {}.", f.shown(), f.table.describe(), repo::printable(&f.dir.display().to_string()));
            if !terminal || !ask("Choose a project of your own instead (it comes first)?")? {
                return Ok(());
            }
        } else if !terminal {
            bail!("{} suggests {}; approve it with roll secrets setup --approve, or choose: roll secrets setup -p <project> -e <environment>", f.shown(), f.table.describe());
        } else {
            if let Approval::Changed(was) = a {
                println!("{}'s [secrets] changed since you approved it (it was: {}).", f.shown(), was.describe());
            }
            println!("{} suggests {}.", f.shown(), f.table.describe());
            for why in &f.ignored {
                println!("  ignored: {why}");
            }
            if ask(&format!("Use it for {} and the directories under it?", repo::printable(&f.dir.display().to_string())))? {
                return approve_table(api, &mut all, f).await;
            }
            println!("Not approved: choose a project of your own.");
        }
    }
    let (id, display, env) = match &args.project {
        Some(name) => {
            let id = project_or_create(api, name, create).await?;
            (id.clone(), if name.starts_with("prj_") { id } else { name.clone() }, args.env.clone().unwrap_or_else(|| "development".into()))
        }
        None if terminal => pick(api, args.env.as_deref()).await?,
        None => bail!("which project? roll secrets setup -p <project> [-e <environment>] [--path /folder]"),
    };
    let path = args.path.clone().unwrap_or_else(|| "/".into());
    // The environment must exist (and be readable) before it's remembered.
    api.get(&format!("/v1/secrets/projects/{}/environments/{}", enc(&id), enc(&env))).await?;
    let shown = fallback.as_ref().map(|f| format!(", a fallback in {}", f.display())).unwrap_or_default();
    all.dirs.insert(key.clone(), setup::Dir { project: id, name: display.clone(), env: env.clone(), path: path.clone(), fallback });
    let file = setup::save(&all)?;
    println!("{key} → {display}, {env}{}{shown}  (kept in {})", if path == "/" { String::new() } else { format!(" {path}") }, file.display());
    Ok(())
}

/// Keep the approval of the repo's table as it is now (its hash), saying which of the
/// environments it names are protected and so never taken from it.
async fn approve_table(api: &Api, all: &mut setup::File, f: &repo::Found) -> anyhow::Result<()> {
    for why in &f.ignored {
        eprintln!("roll: {} [secrets]: {why}; ignored", f.shown());
    }
    // Best effort: the refusal itself happens on every use.
    if let Ok(id) = project(api, f.table.project.as_deref()).await {
        let named: std::collections::BTreeSet<&String> = f.table.environment.iter().chain(f.table.branches.values()).collect();
        for e in named {
            if let Ok(v) = api.get(&format!("/v1/secrets/projects/{}/environments/{}", enc(&id), enc(e))).await
                && (v["protected"] == true || v["trusted"] == true)
            {
                eprintln!("roll: {e} is protected, so it's never taken from roll.toml: choose it yourself (-e {e})");
            }
        }
    }
    let dir = f.dir.to_string_lossy().to_string();
    all.approved.insert(dir.clone(), setup::Approved { sha256: f.table.digest(), at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true), table: f.table.clone() });
    let file = setup::save(all)?;
    println!("Approved {}'s [secrets] for {dir}: {}  (kept in {}; a changed table asks again)", f.shown(), f.table.describe(), file.display());
    Ok(())
}

/// `2026-11-30 05:00 UTC`.
/// A backup (`{sealed, context}`) opened with the secret key in `key`, on this machine.
fn open_backup(key: &std::path::Path, v: &Value) -> anyhow::Result<Value> {
    let secret = std::fs::read_to_string(key).with_context(|| format!("reading {}", key.display()))?;
    let plain = crate::seal::open(&secret, v["context"].as_str().unwrap_or_default(), &v["sealed"])?;
    Ok(serde_json::from_slice(&plain)?)
}

/// `backup verify`'s answer: each part's counts, then what's missing, changed or new, by name.
fn print_verified(r: &Value, project: &str) {
    println!("A backup of {} from {} (archive v{}), against {project}:", s(&r["project"]), utc_ms(r["at"].as_i64().unwrap_or(0)), r["v"]);
    let names = |v: &Value| v.as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(", ");
    if r["names"] == false {
        println!("  (counts only: a token's verify doesn't name what differs)");
    }
    for part in ["environments", "keys", "registrations", "identities", "syncs"] {
        let d = &r[part];
        let n = &d["counts"];
        let counts = if r["names"] == false { format!(": {} missing here, {} changed since, {} not in the backup", n["missing"], n["changed"], n["extra"]) } else { String::new() };
        println!("  {part}: {} in the backup, {} here{counts}", d["archive"], d["live"]);
        for (what, field) in [("missing here", "missing"), ("changed since", "changed"), ("not in the backup", "extra")] {
            let list = names(&d[field]);
            if !list.is_empty() {
                println!("    {what}: {list}");
            }
        }
    }
    if !names(&r["settings"]).is_empty() {
        println!("  settings that differ: {}", names(&r["settings"]));
    }
    for x in r["refused"].as_array().into_iter().flatten() {
        println!("  a restore would leave out {}", s(x));
    }
    if !names(&r["left_out"]).is_empty() {
        println!("  registrations a backup doesn't carry: {}", names(&r["left_out"]));
    }
    for x in r["machines"].as_array().into_iter().flatten() {
        println!("  {}", s(x));
    }
}

fn utc_ms(at: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default()
}

/// An environment's deletion preview (`GET …/deletion`), on stderr: what goes, for how long, and
/// what stops working.
fn print_deletion(p: &Value) {
    let env = s(&p["environment"]);
    eprintln!("Deleting {env}: its {} secret{} become unreadable, kept {} days (`roll secrets envs recover {env}`).", p["secrets"], if p["secrets"] == 1 { "" } else { "s" }, p["window_days"]);
    let breaks = p["breaks"].as_array().cloned().unwrap_or_default();
    if !breaks.is_empty() {
        eprintln!("These stop working until it's recovered or they're changed:");
    }
    for b in &breaks {
        let name = b["name"].as_str().unwrap_or("(name for admins)");
        let at = match (b["key"].as_str(), s(&b["path"])) {
            (Some(k), p) if p == "/" => format!("/{k}"),
            (Some(k), p) => format!("{p}/{k}"),
            (None, p) => p,
        };
        let line = match b["via"].as_str().unwrap_or_default() {
            "service" => format!("service {name} ({})", s(&b["environment"])),
            "sandbox" => format!("sandbox {name}, which copies from {}:{at} (it loses those values)", s(&b["environment"])),
            "sync" => format!("sync to {name} (what it pushed stays there)"),
            "identity" => format!("identity {name}"),
            "token" => format!("token {name}"),
            "import" => format!("{}{}:{at} (imports it)", b["project"].as_str().map(|p| format!("{p}/")).unwrap_or_default(), s(&b["environment"])),
            _ => format!("{}:{at}", s(&b["environment"])),
        };
        eprintln!("  {line}");
    }
    if p["needs_request"] == true {
        eprintln!("{env} needs {} approval{}: deleting it opens a change request.", p["approvals"], if p["approvals"] == 1 { "" } else { "s" });
    }
}

/// A yes or no on the terminal (default no).
fn ask(question: &str) -> anyhow::Result<bool> {
    use std::io::Write;
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes"))
}

/// One of `n` numbered choices on the terminal.
fn choose(what: &str, n: usize) -> anyhow::Result<usize> {
    use std::io::Write;
    for _ in 0..3 {
        eprint!("{what} [1-{n}]: ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line)? == 0 {
            break;
        }
        match line.trim().parse::<usize>() {
            Ok(i) if (1..=n).contains(&i) => return Ok(i - 1),
            _ => eprintln!("a number from 1 to {n}"),
        }
    }
    bail!("no {} chosen", what.to_lowercase())
}

/// `setup` in a terminal: a project the login can see, then one of its environments (unless `-e`).
async fn pick(api: &Api, env: Option<&str>) -> anyhow::Result<(String, String, String)> {
    let list = api.get("/v1/workspace/projects").await.context("listing the projects you can see")?;
    let projects: Vec<(String, String)> = list.as_array().into_iter().flatten().filter_map(|p| Some((p["id"].as_str()?.to_string(), p["name"].as_str()?.to_string()))).collect();
    if projects.is_empty() {
        bail!("no projects you can see: make one in the dashboard, then roll secrets setup");
    }
    for (i, (id, name)) in projects.iter().enumerate() {
        println!("  {:>2}) {name}  {id}", i + 1);
    }
    let (id, name) = projects[choose("Project", projects.len())?].clone();
    if let Some(e) = env {
        return Ok((id, name, e.to_string()));
    }
    let list = api.get(&format!("/v1/secrets/projects/{}/environments", enc(&id))).await?;
    let envs: Vec<(String, bool)> = list.as_array().into_iter().flatten().filter_map(|e| Some((e["slug"].as_str()?.to_string(), e["protected"] == true))).collect();
    if envs.is_empty() {
        bail!("{name} has no environments you can read");
    }
    for (i, (slug, protected)) in envs.iter().enumerate() {
        println!("  {:>2}) {slug}{}", i + 1, if *protected { "  (protected)" } else { "" });
    }
    let env = envs[choose("Environment", envs.len())?].0.clone();
    Ok((id, name, env))
}

/// `setup -p NAME`'s project, made first when there's none by that name: with `--create`, or after
/// a yes in a terminal. It's made through the workspace's own route (the dashboard's), as whoever
/// this CLI is signed in as.
async fn project_or_create(api: &Api, name: &str, create: bool) -> anyhow::Result<String> {
    if !name.starts_with("prj_") {
        let list = api.get("/v1/workspace/projects").await.context("finding the project by name (pass its prj_… id with a scoped token)")?;
        if !list.as_array().into_iter().flatten().any(|p| p["name"] == name) {
            let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
            if !create && !(terminal && ask(&format!("No project named {name}. Create project \"{name}\"?"))?) {
                bail!("no project named {name}: roll secrets setup -p {name} --create makes it");
            }
            let p = api.call(Method::POST, "/v1/workspace/projects", Some(json!({ "name": name }))).await.with_context(|| format!("creating project {name}"))?;
            let id = p["id"].as_str().map(String::from).context("the new project's answer has no id")?;
            eprintln!("Created project {name} ({id})");
            return Ok(id);
        }
    }
    project(api, Some(name)).await
}

/// The template filled from the environment, and the leases of the dynamic credentials in it.
/// `watch`: the answers carry their digests (`digest=1`), for a watch to compare from.
async fn render_env(c: &Client<'_>, env: &str, file: &str, tpl: &str, watch: bool) -> anyhow::Result<(String, Vec<leases::Lease>, Digests)> {
    let v = c.call(Method::GET, &format!("{env}/values?{}{}", c.q(), if watch { "&digest=1" } else { "" }), None).await?;
    let unresolved: std::collections::BTreeMap<String, String> = v["problems"].as_array().into_iter().flatten().map(|p| (s(&p["key"]), s(&p["problem"]))).collect();
    // `roll://…` references are resolved where they stand; `${KEY}` is filled only around them,
    // so neither kind of value is read again as a template.
    let spans = crate::secret_refs::find_in_text(tpl);
    let refs: Vec<crate::secret_refs::Ref> = spans.iter().map(|(a, b)| crate::secret_refs::Ref::parse(&tpl[*a..*b])).filter_map(Result::transpose).collect::<anyhow::Result<_>>()?;
    let (resolved, mut leases, mut follow, _) = resolve_refs(c, &refs, watch).await?;
    let fill = |part: &str| {
        render(part, |k| v["values"][k].as_str().map(String::from)).map_err(|missing| {
            let why: Vec<String> = missing.iter().map(|k| unresolved.get(k).map_or_else(|| format!("{k} isn't set in {}:{}", c.at.env, c.at.path), |p| format!("{k}: {p}"))).collect();
            anyhow::anyhow!("{file} names keys that have no value:\n  {}", why.join("\n  "))
        })
    };
    let mut text = String::with_capacity(tpl.len());
    let mut at = 0;
    for (a, b) in &spans {
        text.push_str(&fill(&tpl[at..*a])?);
        let rf = crate::secret_refs::Ref::parse(&tpl[*a..*b])?.expect("a found reference parses");
        text.push_str(&resolved[&rf]);
        at = *b;
    }
    text.push_str(&fill(&tpl[at..])?);
    leases.extend(leases::of_answer(&v, &format!("{}/leases", c.base())));
    follow.insert(format!("{env}/digest?{}", c.q()), answered(&v));
    Ok((text, leases, follow))
}

/// Replace `path` whole (a file beside it, then a rename), readable only by its owner: a reader
/// never sees half a file.
fn replace_private(path: &str, text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let target = std::path::Path::new(path);
    let name = target.file_name().with_context(|| format!("{path}: not a file name"))?.to_string_lossy();
    // A fresh, unguessable name, created new: never one someone else made (or a link to one).
    let tmp = target.with_file_name(format!(".{name}.roll-{}", random_value(16)?));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    #[cfg(windows)]
    crate::sys::acl::exclusive(&mut o);
    let written = o.open(&tmp).and_then(|mut f| {
        #[cfg(windows)]
        crate::sys::acl::private(&f)?;
        f.write_all(text.as_bytes()).and_then(|_| f.sync_all())
    });
    let written = written.and_then(|_| std::fs::rename(&tmp, target));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.with_context(|| format!("writing {path}"))
}

/// `roll secrets render --watch`: write the file again when the environment's digest changes and
/// the text with it, then run `exec`; renew dynamic credentials' leases before they end
/// (`leases::Renewals`).
#[allow(clippy::too_many_arguments)]
async fn render_watch(c: &Client<'_>, env: &str, file: &str, tpl: &str, out: &str, mut text: String, leases: Vec<leases::Lease>, follow: Digests, interval: u64, exec: Option<&str>) -> anyhow::Result<()> {
    // The environment's digest, and every one its references read, as the first render's answers
    // gave them (a second render would read and issue everything again).
    let mut last = digests_since(c, &Digests::new(), &follow).await;
    let mut follow: Vec<String> = follow.into_keys().collect();
    let every = std::time::Duration::from_secs(interval.max(1));
    // Each lease at its own project (a reference may read another one's).
    let mut renewals = leases::Renewals::new(&leases);
    // A change whose read failed: read again at the deadline, backing off.
    let mut retry: Option<(Digests, tokio::time::Instant)> = None;
    let mut backoff = Backoff::new(every);
    loop {
        let at = retry.as_ref().map_or_else(tokio::time::Instant::now, |r| r.1);
        let due = renewals.next();
        // A lease that can't be renewed: read again for a new credential, the digest unmoved.
        let mut reread = false;
        let now = tokio::select! {
            _ = tokio::signal::ctrl_c() => return Ok(()),
            _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => match renewals.renew_due(c, "roll secrets render").await {
                Ok(true) => {
                    reread = true;
                    last.clone()
                }
                Ok(false) => continue,
                Err(e) => {
                    refused_ends_watch(&e)?;
                    continue;
                }
            },
            _ = tokio::time::sleep_until(at), if retry.is_some() => retry.take().map(|r| r.0).unwrap_or_default(),
            now = next_digests(c, &follow, &last, every), if retry.is_none() => match now {
                Ok(d) if d != last => d,
                Ok(_) => continue,
                Err(e) => {
                    refused_ends_watch(&e)?;
                    eprintln!("roll secrets render: couldn't check {} ({e}); {out} stays as it is", c.at.env);
                    continue;
                }
            },
        };
        let which = if reread { "a lease that can't be renewed".to_string() } else { format!("{} changed", moved(c, &last, &now)) };
        // `last` moves only once the read worked: a failed one is tried again.
        let (next, next_leases, next_follow) = match render_env(c, env, file, tpl, true).await {
            Ok(r) => r,
            Err(e) => {
                refused_ends_watch(&e)?;
                let wait = backoff.next();
                eprintln!("roll secrets render: {which}, but {e}; {out} stays as it is, trying again in {}", secs(wait));
                retry = Some((now, tokio::time::Instant::now() + wait));
                continue;
            }
        };
        backoff.reset();
        renewals.replace(&next_leases);
        // As this read's answers gave them; references may have changed.
        last = digests_since(c, &now, &next_follow).await;
        follow = next_follow.into_keys().collect();
        if next == text {
            continue;
        }
        replace_private(out, &next)?;
        text = next;
        eprintln!("roll secrets render: {which}, wrote {out}");
        if let Some(cmd) = exec {
            #[cfg(windows)]
            let mut c = tokio::process::Command::from(crate::sys::shell(cmd));
            #[cfg(not(windows))]
            let mut c = {
                let mut c = tokio::process::Command::new("sh");
                c.arg("-c").arg(cmd);
                c
            };
            for k in crate::sys::roll_credentials(&|_| false) {
                c.env_remove(k);
            }
            let ran = c.status().await;
            match ran {
                Ok(st) if st.success() => {}
                Ok(st) => eprintln!("roll secrets render: {cmd} exited with {st}"),
                Err(e) => eprintln!("roll secrets render: running {cmd}: {e}"),
            }
        }
    }
}

/// `roll secrets doctor`: each check, ok or not, and why.
async fn doctor(api: &Api, args: &AtArgs) -> anyhow::Result<()> {
    let mut checks: Vec<(bool, String)> = vec![];
    // Who this is.
    let who = match api.get("/v1/secrets/whoami").await {
        Ok(w) => w,
        Err(e) => {
            println!("FAIL roll secrets at {}: {e}", api.base);
            bail!("can't go on without the API (ROLL_API_URL, ROLL_TOKEN or ROLL_IDENTITY)");
        }
    };
    checks.push((true, format!("signed in at {} as {}{}", api.base, s(&who["principal"]), who["project"].as_str().map(|p| format!(", limited to {p}")).unwrap_or_default())));
    // Where this directory's secrets are, and where each choice came from.
    let at = args.resolve();
    checks.push(match at.label.as_deref().or(who["project"].as_str()) {
        None => (false, "no project for this directory: roll secrets setup (or -p <project> -e <environment>)".into()),
        Some(name) => {
            let (p, e, d) = (at.said(0), at.said(1), at.said(2));
            let whence = if p == e && e == d { format!("all from {p}") } else { format!("project from {p}, environment from {e}, path from {d}") };
            (true, format!("using {name} {}:{} ({whence})", at.env, at.path))
        }
    });
    // The repo's table: approved or not, used or not, and what it left out.
    if let Some(r) = &at.repo {
        let file = r.found.shown();
        if !r.found.table.is_empty() {
            let t = r.found.table.describe();
            checks.push(match (&r.approval, r.wanted) {
                (Approval::Approved, true) => (true, format!("{file} suggests {t}: approved")),
                (Approval::Approved, false) => (true, format!("{file} suggests {t}: approved, but flags or your setup come first")),
                (a, wanted) => {
                    let state = if matches!(a, Approval::Changed(_)) { "changed since you approved it" } else { "not approved" };
                    let used = if wanted { ", so it isn't used" } else { " (flags or your setup come first)" };
                    (!wanted, format!("{file} suggests {t}: {state}{used}; roll secrets setup (or --approve)"))
                }
            });
        }
        for why in &r.found.ignored {
            checks.push((false, format!("{file} [secrets]: {why}; ignored")));
        }
    }
    let mut keys: Option<std::collections::BTreeSet<String>> = None;
    match project(api, at.project.as_deref()).await {
        Err(e) => checks.push((false, format!("the project: {e}"))),
        Ok(id) => {
            if let Err(e) = refuse_protected(api, &id, &at).await {
                checks.push((false, format!("{e:#}")));
            }
            let env = format!("/v1/secrets/projects/{}/environments/{}", enc(&id), enc(&at.env));
            match api.get(&format!("{env}/secrets?path={}", enc(&at.path))).await {
                Err(e) => checks.push((false, format!("{}:{}: {e}", at.env, at.path))),
                Ok(list) => {
                    let names: std::collections::BTreeSet<String> = list.as_array().into_iter().flatten().filter_map(|x| x["key"].as_str().map(String::from)).collect();
                    checks.push((true, format!("{}:{} has {} key(s) you can read", at.env, at.path, names.len())));
                    keys = Some(names);
                }
            }
            // A local .env, if any, still matches (by fingerprint, never printing a value).
            if let Ok(text) = std::fs::read_to_string(".env") {
                match api.call(Method::POST, &format!("{env}/diff"), Some(import_body(&text, &at.path, false, false)?)).await {
                    Ok(d) => {
                        let names = |k: &str| d[k].as_array().into_iter().flatten().map(s).collect::<Vec<_>>();
                        let (changed, added, missing) = (names("changed"), names("added"), names("missing"));
                        checks.push(if changed.is_empty() && added.is_empty() && missing.is_empty() {
                            (true, format!(".env matches {}:{}", at.env, at.path))
                        } else {
                            let mut parts = vec![];
                            for (what, list) in [("differs", &changed), ("only in .env", &added), ("missing from .env", &missing)] {
                                if !list.is_empty() {
                                    parts.push(format!("{what}: {}", list.join(", ")));
                                }
                            }
                            (false, format!(".env is stale against {} ({}); run the app with `roll run -- <command>` instead of keeping values in a file", at.env, parts.join("; ")))
                        });
                    }
                    Err(e) => checks.push((false, format!("comparing .env: {e}"))),
                }
            }
            // Nothing in this environment needs fixing now.
            if let Ok(found) = api.get(&format!("/v1/secrets/projects/{}/health", enc(&id))).await {
                let serious: Vec<String> = found
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|f| f["environment"] == at.env.as_str() && !f["dismissed"].is_object() && f["level"].as_str().is_some_and(|l| l != "warning"))
                    .map(|f| format!("{} {} ({})", s(&f["issue"]), s(&f["key"]), s(&f["detail"])))
                    .collect();
                checks.push(if serious.is_empty() { (true, format!("nothing in {} needs fixing now", at.env)) } else { (false, format!("{} needs fixing: {}", at.env, serious.join("; "))) });
            }
            // Staged files hold none of the project's values.
            if let Some(files) = staged_files().ok().filter(|f| !f.is_empty()) {
                let mut cands = std::collections::HashSet::new();
                for (_, text) in &files {
                    text.lines().for_each(|l| line_candidates(l, &mut cands));
                }
                let cands: Vec<String> = cands.into_iter().take(20_000).collect();
                match api.call(Method::POST, &format!("/v1/secrets/projects/{}/leaks", enc(&id)), Some(json!({ "candidates": cands }))).await {
                    Ok(v) if v.as_array().is_some_and(|a| a.is_empty()) => checks.push((true, format!("{} staged file(s) hold none of the project's values", files.len()))),
                    Ok(v) => checks.push((false, format!("staged files hold {} of the project's values: roll secrets scan --staged says where", v.as_array().map_or(0, Vec::len)))),
                    Err(e) => checks.push((false, format!("scanning the staged files: {e}"))),
                }
            }
        }
    }
    // The template the code reads from, if there is one.
    if let (Some(have), Ok(text)) = (&keys, std::fs::read_to_string(".env.example")) {
        let missing: Vec<String> = template_keys(&text).into_iter().filter(|k| !have.contains(k)).collect();
        checks.push(if missing.is_empty() { (true, ".env.example's keys are all set".into()) } else { (false, format!(".env.example names {} that {} doesn't set", missing.join(", "), at.env)) });
    }
    for (ok, what) in &checks {
        println!("{} {what}", if *ok { "ok  " } else { "FAIL" });
    }
    let failed = checks.iter().filter(|c| !c.0).count();
    if failed > 0 {
        bail!("{failed} check(s) failed");
    }
    Ok(())
}

/// Print findings, and fail on open ones at `fail_on`'s level or worse (default serious);
/// `projects`: say which project each is in. A dismissed one says why.
fn report_health(found: &[Value], projects: bool, fail_on: Option<&str>) -> anyhow::Result<()> {
    for f in found {
        let project = if projects { format!("{:<16} ", s(&f["project_name"])) } else { String::new() };
        let dismissed = if f["dismissed"].is_object() { format!("  [dismissed: {}]", s(&f["dismissed"]["reason"])) } else { String::new() };
        println!("{:<9} {project}{:<14} {:<28} {}{}{dismissed}", s(&f["issue"]).to_uppercase(), s(&f["environment"]), s(&f["key"]), s(&f["detail"]), if f["path"] == "/" { String::new() } else { format!("  ({})", s(&f["path"])) });
    }
    if found.iter().all(|f| f["dismissed"].is_object()) {
        eprintln!("Nothing to fix");
    }
    fail_health(found, Some(fail_on.unwrap_or("serious")))
}

/// Fail when an open (undismissed) finding is at `fail_on`'s level or worse; nothing to check
/// without one (`--json` without `--fail-on`).
fn fail_health(found: &[Value], fail_on: Option<&str>) -> anyhow::Result<()> {
    let rank = |l: &str| ["critical", "serious", "warning"].iter().position(|x| *x == l);
    let Some(worst) = fail_on.and_then(rank) else { return Ok(()) };
    let open = found.iter().filter(|f| !f["dismissed"].is_object() && rank(f["level"].as_str().unwrap_or("warning")).is_some_and(|r| r <= worst)).count();
    if open > 0 {
        bail!("{open} open finding(s) at {} or worse to fix (roll secrets dismiss ISSUE KEY --reason … if one isn't)", fail_on.unwrap_or_default());
    }
    Ok(())
}

/// The keys a `.env`-style template names: `KEY=…`, `export KEY=…` and a bare `KEY`, not comments,
/// and not the inner lines of a quoted value (`roll_secrets_ref::dotenv_names`, the `.env` reader).
fn template_keys(text: &str) -> std::collections::BTreeSet<String> {
    roll_secrets_ref::dotenv_names(text, true).into_iter().collect()
}

/// A line's candidates, as roll code's scan takes them: runs of `[A-Za-z0-9_\-+/=.:@~]`, the whole
/// trimmed line, and the right-hand side of `KEY=VALUE` or `key: value` (unquoted). The server
/// never matches anything under 8 characters.
fn line_candidates(line: &str, out: &mut std::collections::HashSet<String>) {
    let mut add = |s: &str| {
        if (8..=4096).contains(&s.chars().count()) {
            out.insert(s.to_string());
        }
    };
    for run in line.split(|ch: char| !(ch.is_ascii_alphanumeric() || "_-+/=.:@~".contains(ch))) {
        add(run);
    }
    let trimmed = line.trim();
    add(trimmed);
    if let Some(i) = trimmed.find(['=', ':']) {
        let rhs = trimmed[i + 1..].trim().trim_end_matches([',', ';']).trim();
        add(['"', '\'', '`'].iter().find_map(|q| rhs.strip_prefix(*q).and_then(|s| s.strip_suffix(*q))).unwrap_or(rhs));
    }
}

/// `4s`, `1500ms` or a number of seconds.
fn duration_ms(s: &str) -> anyhow::Result<std::time::Duration> {
    let bad = || anyhow::anyhow!("{s}: a duration like 4s or 1500ms");
    let ms = if let Some(n) = s.strip_suffix("ms") {
        n.parse::<u64>().map_err(|_| bad())?
    } else {
        s.strip_suffix('s').unwrap_or(s).parse::<u64>().map_err(|_| bad())?.checked_mul(1000).ok_or_else(bad)?
    };
    anyhow::ensure!((1..=600_000).contains(&ms), "{s}: between 1ms and 10 minutes");
    Ok(std::time::Duration::from_millis(ms))
}

/// The most `old new ref` input a pre-receive hook reads.
const PUSH_INPUT_MAX: u64 = 1 << 20;
/// The most of `git log -p` a pre-receive scan reads, and the most candidate bytes it keeps.
const PUSH_PATCH_MAX: u64 = 256 << 20;
const PUSH_CANDIDATES_MAX: usize = 32 << 20;
/// The longest added line read (a minified bundle's): one longer makes the scan incomplete.
const PUSH_LINE_MAX: usize = 8 << 20;
/// The places one candidate is reported at.
const PUSH_PLACES_MAX: usize = 20;

/// A value a push adds: where, and which key it is.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct PushHit {
    file: String,
    line: usize,
    commit: String,
    /// Only for a token that may also `read` there.
    key: Option<String>,
    environment: String,
    path: String,
}

/// `roll secrets scan --pre-receive` (docs/secrets.md, "On the git server: a pre-receive hook").
/// git runs the hook with the pushed objects in quarantine (`GIT_QUARANTINE_PATH`,
/// `GIT_OBJECT_DIRECTORY`, `GIT_ALTERNATE_OBJECT_DIRECTORIES`); the git it runs inherits them,
/// so it reads the new commits before any ref points at them. Commits reachable from a branch or
/// a tag were checked when they came through a push, so only the rest are read (`--not --branches
/// --tags`): a new branch's own commits, an update's new ones, nothing for a deletion. Refs a push
/// doesn't make (a fork's `refs/pull/<n>/head`, GitLab's `refs/merge-requests/<n>/head`) count
/// for nothing: a merge of them is read. Each commit's added lines (a merge's: those new against
/// every parent) are cut into candidates as `roll secrets scan` cuts them and checked with
/// `POST …/scan`, which a scan-only token may call: it answers which are values, never a value.
/// Each call names the pusher (as the git server tells the hook) and the refs. A breakglass push
/// is recorded (and allowed by the project) before anything else, and refused when roll can't
/// record it, unless `breakglass_unrecorded`.
async fn pre_receive(api: &Api, project: &str, budget: std::time::Duration, fail_open: bool, breakglass_unrecorded: bool) -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::stdin().take(PUSH_INPUT_MAX + 1).read_to_string(&mut input).context("reading the push's `old new ref` lines")?;
    anyhow::ensure!(input.len() as u64 <= PUSH_INPUT_MAX, "more than {PUSH_INPUT_MAX} bytes of ref updates");
    let hex = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
    let mut news: Vec<String> = vec![];
    let mut refs: Vec<String> = vec![];
    for line in input.lines().filter(|l| !l.trim().is_empty()) {
        let mut f = line.split_whitespace();
        let (Some(old), Some(new), Some(name)) = (f.next(), f.next(), f.next()) else { bail!("not an `old new ref` line: {line}") };
        anyhow::ensure!(hex(old) && hex(new), "not an `old new ref` line: {line}");
        if refs.len() < 100 && !refs.iter().any(|r| r == name) {
            refs.push(name.chars().filter(|c| !c.is_control()).take(256).collect());
        }
        // A deletion adds nothing.
        if new.bytes().any(|b| b != b'0') && !news.iter().any(|n| n == new) {
            news.push(new.to_string());
        }
    }
    let breakglass = push_option("breakglass");
    let base = format!("/v1/secrets/projects/{}", enc(project));
    let pusher = pusher();
    if breakglass && pusher.is_none() {
        eprintln!("roll secrets: this git server doesn't name pushers, so break glass is the project's list's `token:<id>` or `*`, and the audit row names no one");
    }
    let push = json!({ "breakglass": breakglass, "pusher": pusher, "refs": refs });
    let started = std::time::Instant::now();
    if breakglass {
        // Recorded, and allowed by the project, before anything is read: a scan that can't finish
        // still has its row, and roll's "no" refuses the push whatever the hook's settings.
        let body = json!({ "candidates": [], "breakglass": true, "pusher": push["pusher"], "refs": push["refs"] });
        let why = match tokio::time::timeout(budget, api.answer(Method::POST, &format!("{base}/scan"), Some(body))).await {
            Ok(Ok(Ok(_))) => None,
            Ok(Ok(Err((status, message)))) if status.is_client_error() => bail!("break glass refused: {message}"),
            Ok(Ok(Err((status, message)))) => Some(format!("{status}: {message}")),
            Ok(Err(e)) => Some(format!("{e:#}")),
            Err(_) => Some(format!("no answer in its {} ms budget", budget.as_millis())),
        };
        if let Some(why) = why {
            if breakglass_unrecorded {
                eprintln!("roll secrets: let through with breakglass, unrecorded: roll couldn't record it ({why}; --breakglass-unrecorded)");
                return Ok(());
            }
            bail!("break glass needs roll to record it, and roll couldn't ({why}): refused (--breakglass-unrecorded on the hook lets such a push through)");
        }
    }
    let hits = std::sync::Mutex::new(Vec::<PushHit>::new());
    let ran = tokio::time::timeout(budget.saturating_sub(started.elapsed()), scan_push(api, &base, &news, &push, &hits)).await;
    let mut hits = hits.into_inner().unwrap_or_else(|p| p.into_inner());
    hits.sort();
    hits.dedup();
    let unfinished = match ran {
        Ok(Ok(true)) => None,
        Ok(Ok(false)) => Some("the push is bigger than a scan reads".to_string()),
        Ok(Err(e)) => Some(format!("{e:#}")),
        Err(_) => Some(format!("it ran out of its {} ms budget", budget.as_millis())),
    };
    for h in &hits {
        // A scan-only token isn't told the key's name: the environment says enough.
        let what = match (&h.key, h.path.as_str()) {
            (None, _) => format!("a value of {}", h.environment),
            (Some(key), "/" | "") => format!("{key} ({})", h.environment),
            (Some(key), folder) => format!("{key} ({} {folder})", h.environment),
        };
        eprintln!("{}:{}  {what} in {}", h.file, h.line, &h.commit[..h.commit.len().min(12)]);
    }
    if breakglass {
        let scanned = unfinished.as_deref().map(|why| format!("; not fully scanned: {why}")).unwrap_or_default();
        let leaked = match hits.len() {
            0 => String::new(),
            1 => ": the value is leaked now, and roll handles it as one (reported, and rotated where the project's leaks.rotate is managed); remove it from the commits".to_string(),
            n => format!(": the {n} values are leaked now, and roll handles them as such (reported, and rotated where the project's leaks.rotate is managed); remove them from the commits"),
        };
        eprintln!("roll secrets: let through with breakglass (roll recorded it{scanned}){leaked}");
        return Ok(());
    }
    if !hits.is_empty() {
        let (what, it) = if hits.len() == 1 { ("a value of this project".to_string(), "it") } else { (format!("{} values of this project", hits.len()), "them") };
        bail!("this push adds {what}: refused. Remove {it} from the commits and rotate {it} if they went anywhere else; `git push -o breakglass` lets the push through (audited)");
    }
    if let Some(why) = unfinished {
        if fail_open {
            eprintln!("roll secrets: the push wasn't fully scanned ({why}); let through (--fail-open)");
            return Ok(());
        }
        bail!("the push wasn't fully scanned ({why}): refused (the hook fails closed; --fail-open lets such a push through, `git push -o breakglass` lets this one)");
    }
    Ok(())
}

/// Who pushed, as the git server tells its hooks: GitHub Enterprise Server's `GITHUB_USER_LOGIN`,
/// GitLab's `GL_USERNAME`, Gitea's and Forgejo's `GITEA_PUSHER_NAME`, or the web server's
/// `REMOTE_USER` (git over HTTP). Never `USER`: over SSH that's the account git runs as (`git`),
/// shared by every pusher, so a break-glass list naming it would let anyone through.
fn pusher() -> Option<String> {
    ["GITHUB_USER_LOGIN", "GL_USERNAME", "GITEA_PUSHER_NAME", "REMOTE_USER"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .map(|v| v.chars().filter(|c| !c.is_control()).take(100).collect::<String>())
        .find(|v| !v.trim().is_empty())
}

/// Whether the pusher gave push option `name` (`git push -o <name>`; the server repo needs
/// `receive.advertisePushOptions`).
fn push_option(name: &str) -> bool {
    let n: usize = std::env::var("GIT_PUSH_OPTION_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
    (0..n.min(100)).any(|i| std::env::var(format!("GIT_PUSH_OPTION_{i}")).is_ok_and(|v| v == name))
}

/// Read what `news` adds and check it, pushing each value found into `hits` as it's found (so a
/// budget that runs out still reports them). `Ok(false)`: a bound stopped the read first.
async fn scan_push(api: &Api, base: &str, news: &[String], push: &Value, hits: &std::sync::Mutex<Vec<PushHit>>) -> anyhow::Result<bool> {
    let mut by: std::collections::HashMap<String, Vec<(String, usize, String)>> = Default::default();
    let mut kept = 0usize;
    let mut complete = true;
    if !news.is_empty() {
        complete = read_pushed(news, |file, line, commit, text| {
            let mut found = std::collections::HashSet::new();
            line_candidates(text, &mut found);
            for c in found.into_iter().filter(|c| c.chars().count() >= 16) {
                let len = c.len();
                let places = by.entry(c).or_insert_with(|| {
                    kept += len;
                    vec![]
                });
                if places.len() < PUSH_PLACES_MAX {
                    places.push((file.to_string(), line, commit.to_string()));
                }
            }
            kept <= PUSH_CANDIDATES_MAX
        })
        .await?;
    }
    let all: Vec<String> = by.keys().cloned().collect();
    for chunk in all.chunks(20_000) {
        let mut body = push.clone();
        body["candidates"] = json!(chunk);
        let v = api.call(Method::POST, &format!("{base}/scan"), Some(body)).await?;
        for f in v.as_array().into_iter().flatten() {
            let Some(cand) = f["index"].as_u64().and_then(|i| chunk.get(i as usize)) else { continue };
            let mut h = hits.lock().unwrap_or_else(|p| p.into_inner());
            for (file, line, commit) in &by[cand] {
                h.push(PushHit { file: file.clone(), line: *line, commit: commit.clone(), key: f["key"].as_str().map(str::to_string), environment: s(&f["environment"]), path: s(&f["path"]) });
            }
        }
    }
    Ok(complete)
}

/// Each line the commits reachable from `news` and from no branch or tag add, as `(file, line,
/// commit, text)`: `git log -p --cc -U0`, read in bounded pieces (at most [`PUSH_PATCH_MAX`], and
/// lines of at most [`PUSH_LINE_MAX`]). `each` answers false to stop. `Ok(false)`: stopped by a
/// bound before the end, a line too long to read among them.
async fn read_pushed(news: &[String], mut each: impl FnMut(&str, usize, &str, &str) -> bool) -> anyhow::Result<bool> {
    use tokio::io::AsyncReadExt;
    let mut cmd = tokio::process::Command::new("git");
    cmd.args(["-c", "core.quotePath=false", "log", "-p", "--cc", "-U0", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", "--format=%x00%H"])
        .args(news)
        .args(["--not", "--branches", "--tags", "--"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().context("running git (the hook runs in the repository)")?;
    let mut out = child.stdout.take().context("git's output")?;
    let mut err = child.stderr.take().context("git's errors")?;
    let errs = tokio::spawn(async move {
        let mut b = vec![];
        let _ = (&mut err).take(64 << 10).read_to_end(&mut b).await;
        // The rest is dropped, so git never waits on a full pipe.
        let _ = tokio::io::copy(&mut err, &mut tokio::io::sink()).await;
        String::from_utf8_lossy(&b).trim().to_string()
    });
    let mut diff = PatchLines::default();
    let (mut buf, mut line, mut read) = (vec![0u8; 64 << 10], Vec::new(), 0u64);
    let mut stopped = false;
    'read: loop {
        let n = out.read(&mut buf).await.context("reading git's output")?;
        if n == 0 {
            break;
        }
        read += n as u64;
        if read > PUSH_PATCH_MAX {
            stopped = true;
            break;
        }
        for &b in &buf[..n] {
            if b == b'\n' {
                if !diff.line(&line, &mut each) {
                    stopped = true;
                    break 'read;
                }
                line.clear();
            } else if line.len() < PUSH_LINE_MAX {
                line.push(b);
            } else {
                // A line it can't read whole: the scan isn't complete.
                stopped = true;
                break 'read;
            }
        }
    }
    if stopped {
        let _ = child.kill().await;
        return Ok(false);
    }
    if !line.is_empty() {
        diff.line(&line, &mut each);
    }
    let status = child.wait().await.context("waiting for git")?;
    if !status.success() {
        bail!("git log: {}", errs.await.unwrap_or_default());
    }
    Ok(true)
}

/// Where `git log -p --cc -U0` is: the commit, the file, and the next line's number in it.
#[derive(Default)]
struct PatchLines {
    commit: String,
    file: Option<String>,
    /// In a hunk: how many parents its lines have a column for (2 and more: a merge's).
    cols: usize,
    next: usize,
}

impl PatchLines {
    fn line(&mut self, raw: &[u8], each: &mut impl FnMut(&str, usize, &str, &str) -> bool) -> bool {
        if let Some(rest) = raw.strip_prefix(b"\0") {
            self.commit = String::from_utf8_lossy(rest).into_owned();
            (self.file, self.cols) = (None, 0);
            return true;
        }
        if raw.starts_with(b"diff ") {
            (self.file, self.cols) = (None, 0);
            return true;
        }
        if raw.starts_with(b"@@") {
            let at = raw.iter().take_while(|b| **b == b'@').count();
            let head = String::from_utf8_lossy(raw);
            let start = head.split_whitespace().find_map(|t| t.strip_prefix('+')).and_then(|t| t.split(',').next()).and_then(|n| n.parse::<usize>().ok());
            match start {
                Some(n) if at >= 2 => (self.cols, self.next) = (at - 1, n),
                _ => self.cols = 0,
            }
            return true;
        }
        if self.cols == 0 {
            // A file's header: `+++ b/path` names what the lines are added to.
            if let Some(name) = raw.strip_prefix(b"+++ ") {
                let name = String::from_utf8_lossy(name);
                self.file = name.strip_prefix("b/").map(str::to_string);
            }
            return true;
        }
        if raw.first() == Some(&b'\\') || raw.len() < self.cols {
            return true;
        }
        let (marks, text) = raw.split_at(self.cols);
        if marks.contains(&b'-') {
            return true;
        }
        let at = self.next;
        self.next += 1;
        // Added against every parent: a merge's lines from one side were checked in that side's commits.
        match &self.file {
            Some(file) if marks.iter().all(|m| *m == b'+') => each(file, at, &self.commit, &String::from_utf8_lossy(text)),
            _ => true,
        }
    }
}

/// Text files under `paths` (skipping `.git`, `node_modules`, `target`, binaries and files over 1 MiB).
fn walk(paths: Vec<String>) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = vec![];
    let mut todo: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    while let Some(p) = todo.pop() {
        let meta = std::fs::symlink_metadata(&p).with_context(|| format!("reading {}", p.display()))?;
        if meta.is_dir() {
            if p.file_name().is_some_and(|n| [".git", "node_modules", "target"].contains(&n.to_string_lossy().as_ref())) {
                continue;
            }
            for e in std::fs::read_dir(&p)? {
                todo.push(e?.path());
            }
        } else if meta.is_file() && meta.len() <= 1 << 20 {
            let bytes = std::fs::read(&p)?;
            if !bytes.contains(&0) {
                out.push((p.display().to_string().trim_start_matches("./").to_string(), String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    Ok(out)
}

/// A credential in a file roll secrets may not hold (`roll_auth::credentials`), not a placeholder.
struct Credential {
    /// 1-based.
    line: usize,
    kind: &'static str,
    value: String,
    /// An AWS access key id's secret access key, when one is next to it (its validity check signs
    /// with it).
    pair: Option<String>,
    fingerprint: String,
    /// The key it would be stored as.
    key: String,
}

/// What the project's validity checks say about `creds` (docs/secrets.md, "Is it live?"), by
/// fingerprint: nothing is sent unless the project has them on, and only kinds a provider can be
/// asked about.
async fn credential_validity(c: &Client<'_>, creds: &[(String, Credential)]) -> anyhow::Result<std::collections::HashMap<String, Value>> {
    let probes: Vec<Value> = creds.iter().filter(|(_, cred)| roll_auth::credentials::VERIFIABLE.contains(&cred.kind)).map(|(_, cred)| json!({ "value": cred.value, "pair": cred.pair })).collect();
    if probes.is_empty() || c.call(Method::GET, &c.base(), None).await?["validity_checks"] != "on" {
        return Ok(Default::default());
    }
    let mut out = std::collections::HashMap::new();
    for chunk in probes.chunks(200) {
        let v = c.call(Method::POST, &format!("{}/validity", c.base()), Some(json!({ "credentials": chunk }))).await?;
        for r in v["results"].as_array().into_iter().flatten() {
            if let Some(fp) = r["fingerprint"].as_str() {
                out.insert(fp.to_string(), r.clone());
            }
        }
    }
    Ok(out)
}

/// The credentials in `text` that aren't placeholders, each with its line.
fn credentials_in(text: &str) -> Vec<Credential> {
    let (mut line, mut seen) = (1, 0);
    let mut out = vec![];
    for m in roll_auth::credentials::find_all(text) {
        let value = &text[m.start..m.end];
        line += text[seen..m.start].matches('\n').count();
        seen = m.start;
        if roll_auth::credentials::placeholder(value) {
            continue;
        }
        let line_start = text[..m.start].rfind('\n').map_or(0, |i| i + 1);
        let pair = (m.kind == "an AWS access key").then(|| roll_auth::credentials::aws_secret_near(text, &m)).flatten().map(str::to_string);
        out.push(Credential { line, kind: m.kind, value: value.to_string(), pair, fingerprint: roll_auth::credentials::fingerprint(value), key: roll_auth::credentials::suggested_key(m.kind, &text[line_start..m.start]) });
    }
    out
}

/// The working tree's top (git's, else this directory) and its `.roll/secrets-allow`.
fn allow_list() -> (std::path::PathBuf, roll_auth::credentials::Allow) {
    let top = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| std::path::PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .unwrap_or_else(|| ".".into());
    let top = std::fs::canonicalize(&top).unwrap_or(top);
    let file = top.join(roll_auth::credentials::ALLOW_FILE);
    let allow = match std::fs::symlink_metadata(&file) {
        Ok(m) if m.is_file() => std::fs::read_to_string(&file).map(|t| roll_auth::credentials::Allow::parse(&t)).unwrap_or_default(),
        _ => Default::default(),
    };
    (top, allow)
}

/// `roll secrets scan --store [KEY=]FILE:LINE`: the credential at that line, read from the file
/// here (never typed or pasted), set as a new key of the environment, and the line to write
/// instead. Refuses a key the folder already has.
async fn store_credential(c: &Client<'_>, env: &str, spec: &str, json_out: bool) -> anyhow::Result<()> {
    let is_key = |k: &str| k.chars().next().is_some_and(|ch| ch.is_ascii_alphabetic() || ch == '_') && k.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    let (key, at) = match spec.split_once('=') {
        Some((k, rest)) if is_key(k) => (Some(k.to_string()), rest),
        _ => (None, spec),
    };
    let (file, line) = at.rsplit_once(':').and_then(|(f, l)| Some((f, l.parse::<usize>().ok()?))).context("--store takes [KEY=]FILE:LINE")?;
    let meta = std::fs::symlink_metadata(file).with_context(|| format!("reading {file}"))?;
    if !meta.is_file() || meta.len() > 1 << 20 {
        bail!("{file} isn't a regular file of at most 1 MiB");
    }
    let text = std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
    let cred = credentials_in(&text).into_iter().find(|f| f.line == line).with_context(|| format!("{file}:{line} holds no credential to store (placeholders are left out)"))?;
    let key = key.unwrap_or(cred.key);
    let list = c.call(Method::GET, &format!("{env}/secrets?{}", c.q()), None).await?;
    if list.as_array().into_iter().flatten().any(|x| x["key"] == key.as_str()) {
        bail!("{key} is already set in {}:{}: name another (--store OTHER_KEY={file}:{line})", c.at.env, c.at.path);
    }
    let body = json!({ "path": c.at.path, "message": format!("stored {} from {file}:{line}", cred.kind), "ops": [{ "op": "set", "key": key, "value": cred.value }] });
    let v = c.call(Method::POST, &format!("{env}/changes"), Some(body)).await.map_err(approval_hint)?;
    let read = roll_auth::credentials::env_read(file, &key);
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "key": key, "environment": c.at.env, "file": file, "line": line, "replacement": read, "change": v }))?);
        return Ok(());
    }
    println!("Stored {} from {file}:{line} as {key} in {}:{}", cred.kind, c.at.env, c.at.path);
    println!("Replace it with {read} (roll run puts {key} in the environment), and rotate it if it was ever pushed");
    Ok(())
}

/// What `git commit` would record: each staged file's staged content.
fn staged_files() -> anyhow::Result<Vec<(String, String)>> {
    let git = |args: &[&str]| -> anyhow::Result<Vec<u8>> {
        let o = std::process::Command::new("git").args(args).output().context("running git")?;
        if !o.status.success() {
            bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
        }
        Ok(o.stdout)
    };
    let names = git(&["diff", "--cached", "--name-only", "--diff-filter=ACMR", "-z"])?;
    let mut out = vec![];
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        let name = String::from_utf8_lossy(name).into_owned();
        let bytes = git(&["show", &format!(":{name}")])?;
        if bytes.len() <= 1 << 20 && !bytes.contains(&0) {
            out.push((name, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    Ok(out)
}

/// `${KEY}` → its value; `\${` is a literal `${`. Anything else (`$KEY`, `${a:-b}`) stays as
/// written, so shell snippets in the file survive. Fails with every key that has no value.
fn render(tpl: &str, get: impl Fn(&str) -> Option<String>) -> Result<String, Vec<String>> {
    let (mut out, mut missing, mut rest) = (String::with_capacity(tpl.len()), Vec::new(), tpl);
    while let Some(i) = rest.find("${") {
        if rest[..i].ends_with('\\') {
            out.push_str(&rest[..i - 1]);
            out.push_str("${");
            rest = &rest[i + 2..];
            continue;
        }
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let end = after.find('}').filter(|&e| {
            let k = &after[..e];
            k.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
        match end {
            Some(e) => {
                let k = &after[..e];
                match get(k) {
                    Some(v) => out.push_str(&v),
                    None if !missing.iter().any(|m| m == k) => missing.push(k.to_string()),
                    None => {}
                }
                rest = &after[e + 1..];
            }
            None => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    if missing.is_empty() { Ok(out) } else { Err(missing) }
}

/// The variables `roll run` adds: the environment's resolved values, minus the ones the shell
/// already sets (unless `--override`). Fails on a problem unless `--allow-unresolved`.
/// `held`: the folder's last answer under `--watch` (its values, stamps, digest and basis), so a
/// read after a change asks only for what changed (`…/values/delta`).
async fn run_env(c: &Client<'_>, at: &At, r: &Run, held: &mut Option<Value>) -> anyhow::Result<(Vec<Var>, Vec<leases::Lease>, Digests)> {
    let digest = if r.watch { "&digest=1" } else { "" };
    let codes = if r.totp_codes { "&codes=1" } else { "" };
    let path = format!("{}/values?{}{digest}{codes}", c.env(&at.env), c.q());
    let digest_path = format!("{}/digest?{}", c.env(&at.env), c.q());
    let header = |fetched_at| crate::fallback::Header { v: 1, asked: at.project.clone().unwrap_or_default(), project: c.project.clone(), environment: at.env.clone(), path: at.path.clone(), fetched_at };
    // Env files, read first: their entries win over the environment's.
    let mut files = vec![];
    for file in &r.env_files {
        let text = std::fs::read_to_string(file).with_context(|| format!("reading {file}"))?;
        files.push(crate::secret_refs::parse_env_file(&text, file)?);
    }
    let shell = shell_refs(&files, r)?;
    if !shell.is_empty() && held.is_none() {
        eprintln!("roll run: resolving this shell's roll:// references: {}", shell.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", "));
    }
    let refs: Vec<crate::secret_refs::Ref> = files.iter().flatten().filter_map(|(_, v)| crate::secret_refs::Ref::parse(v).transpose()).chain(shell.iter().map(|(_, rf)| Ok(rf.clone()))).collect::<anyhow::Result<_>>()?;
    // `codes=1` moves without the digest: always the full read.
    let read = if r.watch && !r.totp_codes { read_delta(c, &format!("{}/values/delta?{}", c.env(&at.env), c.q()), &path, held).await } else { c.api.answer(Method::GET, &path, None).await };
    let v = match (read, &r.fallback) {
        (Ok(Ok(v)), _) => v,
        // Refused (a revoked token, no such environment): never the fallback.
        // As the status it was, so a watch can tell its token refused (`refused_ends_watch`).
        (Ok(Err((status, message))), _) if !status.is_server_error() => return Err(crate::ApiStatus { status, message, code: None }.into()),
        (Ok(Err((status, message))), None) => return Err(crate::ApiStatus { status, message, code: None }.into()),
        (Err(e), None) => return Err(e),
        (Err(e), Some(_)) if !no_answer(&e) => return Err(e),
        // No answer, or rolld failing: start from the last values fetched, saying so.
        (failed, Some(file)) => {
            let why = match failed {
                Err(e) => e.to_string(),
                Ok(Err((_, m))) => m,
                Ok(Ok(_)) => unreachable!(),
            };
            return from_fallback(c, r, file, &header(0), &why, &files, &shell, &refs, digest_path);
        }
    };
    let problems: Vec<String> = v["problems"].as_array().into_iter().flatten().map(|p| format!("{}: {}", s(&p["key"]), s(&p["problem"]))).collect();
    if !problems.is_empty() && !r.allow_unresolved {
        bail!("{} of {}:{} didn't resolve (pass --allow-unresolved to run anyway):\n  {}", problems.len(), at.env, at.path, problems.join("\n  "));
    }
    let values: Vec<(String, String)> = v["values"].as_object().into_iter().flatten().map(|(k, val)| (k.clone(), val.as_str().unwrap_or_default().to_string())).collect();
    let mut leases = leases::of_answer(&v, &format!("{}/leases", c.base()));
    let mut follow = Digests::from([(digest_path.clone(), answered(&v))]);
    let withheld: Vec<&str> = v["withheld"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
    if !withheld.is_empty() {
        eprintln!("roll run: left out {} (sensitive: only roll's runtimes read them)", withheld.join(", "));
    }
    let (resolved, more_leases, more_follow, ref_ends) = match (resolve_refs(c, &refs, r.watch).await, &r.fallback) {
        (Ok(x), _) => x,
        // A referenced folder's read got no answer: the whole run starts from the file, as one
        // consistent fetch (this read's leases end with their time).
        (Err(e), Some(file)) if no_answer(&e) => return from_fallback(c, r, file, &header(0), &format!("{e:#}"), &files, &shell, &refs, digest_path),
        (Err(e), _) => return Err(e),
    };
    leases.extend(more_leases);
    follow.extend(more_follow);
    // Only what resolved cleanly is kept for an outage: the values, and the env files' references
    // under their `roll://…` text. A dynamic credential is kept with when its lease ends (or not at
    // all, when the answer didn't say), under `LEASE_ENDS`.
    if let (Some(file), true) = (&r.fallback, problems.is_empty()) {
        let mut ends = crate::fallback::lease_ends_of(&v);
        ends.extend(ref_ends);
        let written = crate::fallback::keys(&c.api.base, c.api.key.as_deref()).and_then(|keys| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
            let live = |k: &String| ends.get(k).is_none_or(|end| *end > now);
            let mut kept: serde_json::Map<String, Value> = values.iter().filter(|(k, _)| live(k)).map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
            kept.extend(resolved.iter().map(|(rf, v)| (rf.text(), v)).filter(|(k, _)| live(k)).map(|(k, v)| (k, Value::String(v.clone()))));
            ends.retain(|k, _| kept.contains_key(k));
            if !ends.is_empty() {
                kept.insert(crate::fallback::LEASE_ENDS.into(), serde_json::to_value(&ends)?);
            }
            crate::fallback::write(file, &keys[0], header(now), &kept)
        });
        if let Err(e) = written {
            eprintln!("roll run: couldn't keep the fallback ({e:#})");
        }
    }
    Ok((with_env_files(values, &files, &shell, &resolved, r)?, leases, follow))
}

/// This shell's own variables whose value is a `roll://` reference (`docker run -e
/// DB_URL=roll://…`, a CI job's `env:`, a manifest's), resolved as `op run` resolves `op://` ones:
/// they're this machine's settings, as trusted as an env file. Decided by the one parser, exactly:
/// a malformed one is an error naming the variable. Under `--override` an env file's entry wins, so
/// a name one sets isn't read for the shell.
fn shell_refs(files: &[Vec<(String, String)>], r: &Run) -> anyhow::Result<Vec<(String, crate::secret_refs::Ref)>> {
    let mut out = vec![];
    for (k, v) in std::env::vars_os() {
        let (Some(k), Some(v)) = (k.to_str(), v.to_str()) else { continue };
        if r.override_env && files.iter().flatten().any(|(name, _)| name == k) {
            continue;
        }
        match roll_secrets_ref::Reference::parse(v) {
            Ok(None) => {}
            Ok(Some(rf)) => out.push((k.to_string(), crate::secret_refs::Ref { project: rf.project, env: rf.env, path: rf.path, key: rf.key })),
            Err(e) => bail!("{k} in this shell: {e}"),
        }
    }
    out.sort();
    Ok(out)
}

/// A watch's read of a folder's values (`get`) through its delta route (`delta`): with the answer
/// it holds (no problems, a basis), only what changed, merged into it; otherwise, or when rolld
/// answers the full set, the whole answer, kept for next time. A rolld without the route: `get`.
async fn read_delta(c: &Client<'_>, delta: &str, get: &str, held: &mut Option<Value>) -> anyhow::Result<Result<Value, (reqwest::StatusCode, String)>> {
    let claim = match held.as_ref() {
        Some(h) if h["problems"].as_array().is_some_and(|p| p.is_empty()) && h["basis"].is_string() => json!({ "digest": h["digest"], "basis": h["basis"], "stamps": h["stamps"] }),
        _ => json!({}),
    };
    let d = match c.api.answer(Method::POST, delta, Some(claim)).await? {
        Ok(d) => d,
        Err((reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED | reqwest::StatusCode::PAYLOAD_TOO_LARGE, _)) => {
            *held = None;
            return c.api.answer(Method::GET, get, None).await;
        }
        Err(e) => return Ok(Err(e)),
    };
    // A delta's values and stamps are the changed keys': the rest are the held answer's.
    let merged = match held.take() {
        Some(h) if d["delta"] == true => {
            let mut values = h["values"].as_object().cloned().unwrap_or_default();
            let mut stamps = h["stamps"].as_object().cloned().unwrap_or_default();
            for gone in d["removed"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                values.remove(gone);
                stamps.remove(gone);
            }
            values.extend(d["values"].as_object().cloned().unwrap_or_default());
            stamps.extend(d["stamps"].as_object().cloned().unwrap_or_default());
            let mut m = d;
            m["values"] = Value::Object(values);
            m["stamps"] = Value::Object(stamps);
            m
        }
        _ => d,
    };
    *held = Some(merged.clone());
    Ok(Ok(merged))
}

/// `roll run` started from the fallback file (`why`: what rolld didn't answer): the values kept
/// for `want`, and the env files' references as they resolved then.
#[allow(clippy::too_many_arguments)]
fn from_fallback(c: &Client<'_>, r: &Run, file: &std::path::Path, want: &crate::fallback::Header, why: &str, files: &[Vec<(String, String)>], shell: &[(String, crate::secret_refs::Ref)], refs: &[crate::secret_refs::Ref], digest_path: String) -> anyhow::Result<(Vec<Var>, Vec<leases::Lease>, Digests)> {
    let keys = crate::fallback::keys(&c.api.base, c.api.key.as_deref())?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
    let (mut values, h) = crate::fallback::read(file, &keys, want, now, crate::fallback::duration_ms(&r.fallback_max_age)?).with_context(|| format!("{why}; and the fallback didn't do"))?;
    eprintln!("roll run: {why}; starting from {} (fetched {} minutes ago)", file.display(), (now - h.fetched_at) / 60_000);
    // A dynamic credential is never served past its lease: left out, as a key that doesn't resolve.
    let ends = values.remove(crate::fallback::LEASE_ENDS);
    let ended: Vec<String> = ends.as_ref().and_then(Value::as_object).into_iter().flatten().filter_map(|(k, end)| {
        let end = end.as_i64().unwrap_or(0);
        (end <= now && values.remove(k).is_some()).then(|| format!("{k}: {}", crate::fallback::ended(end, now)))
    }).collect();
    if !ended.is_empty() && !r.allow_unresolved {
        bail!("{why}; and the fallback's dynamic credentials have ended (pass --allow-unresolved to run anyway):\n  {}", ended.join("\n  "));
    }
    if !ended.is_empty() {
        eprintln!("roll run: left out of the fallback:\n  {}", ended.join("\n  "));
    }
    // The file keeps the env files' references as they resolved, under their `roll://…` text (no
    // variable's name has `://`).
    let (kept, values): (Vec<_>, Vec<_>) = values.into_iter().map(|(k, v)| (k, v.as_str().unwrap_or_default().to_string())).partition(|(k, _)| k.starts_with("roll://"));
    let kept: std::collections::HashMap<String, String> = kept.into_iter().collect();
    let resolved = refs.iter().map(|rf| kept.get(&rf.text()).map(|v| (rf.clone(), v.clone())).ok_or_else(|| anyhow::anyhow!("{why}; and {} isn't in the fallback (added after its last fetch)", rf.text()))).collect::<anyhow::Result<_>>()?;
    // A digest no folder has: the first one rolld answers reloads the command (`--watch`).
    Ok((with_env_files(values, files, shell, &resolved, r)?, Vec::new(), Digests::from([(digest_path, "fallback".into())])))
}

/// The variables to set: the environment's values, then the env files' entries over them (plain
/// values as written, references as `resolved` has them); the shell's own win unless `--override`,
/// and so do its references (`shell`), resolved. Each says whether its value came from roll (what
/// masking conceals) or is an env file's own.
fn with_env_files(env: Vec<(String, String)>, files: &[Vec<(String, String)>], shell: &[(String, crate::secret_refs::Ref)], resolved: &std::collections::HashMap<crate::secret_refs::Ref, String>, r: &Run) -> anyhow::Result<Vec<Var>> {
    let mut env: Vec<Var> = env.into_iter().map(|(name, value)| Var { name, value, from_roll: true }).collect();
    for (k, raw) in files.iter().flatten() {
        let (value, from_roll) = match crate::secret_refs::Ref::parse(raw)? {
            Some(rf) => (resolved[&rf].clone(), true),
            None => (raw.clone(), false),
        };
        env.push(Var { name: k.clone(), value, from_roll });
    }
    // The shell's references stand where its variables do: over roll's values, or, with
    // `--override`, under them.
    let theirs = shell.iter().map(|(k, rf)| Var { name: k.clone(), value: resolved[rf].clone(), from_roll: true });
    if r.override_env {
        env.splice(0..0, theirs);
    } else {
        env.extend(theirs);
    }
    // A name set again (a file over the environment, a later file over an earlier one) is there
    // once, at its last place.
    let last: std::collections::HashMap<String, usize> = env.iter().enumerate().map(|(i, v)| (v.name.clone(), i)).collect();
    let mut at = 0;
    env.retain(|v| {
        at += 1;
        last[&v.name] == at - 1 && (r.override_env || std::env::var_os(&v.name).is_none() || shell.iter().any(|(k, _)| *k == v.name))
    });
    // A folder's writer is often narrower than whoever runs the command here: roll's values never
    // steer this machine's programs unless `--allow` says so (an env file's own values are this
    // machine's, and stay).
    crate::sys::without_steering(&mut env, |v| v.from_roll.then_some(v.name.as_str()), &r.allow);
    Ok(env)
}

/// A variable `roll run` sets.
#[derive(Clone)]
pub(crate) struct Var {
    pub name: String,
    pub value: String,
    /// From the environment or a `roll://` reference, not an env file's plain value.
    pub from_roll: bool,
}

/// Resolve `roll://` references: one read per project, environment and folder. Their values,
/// the leases those hold (each as its renew route, at its own project), and the digests to follow
/// (`--watch`), and when each dynamic credential they read ends, by the reference's text
/// (`crate::fallback::lease_ends`).
#[allow(clippy::type_complexity)]
async fn resolve_refs(c: &Client<'_>, refs: &[crate::secret_refs::Ref], watch: bool) -> anyhow::Result<(std::collections::HashMap<crate::secret_refs::Ref, String>, Vec<leases::Lease>, Digests, std::collections::BTreeMap<String, i64>)> {
    let mut groups: std::collections::BTreeMap<(Option<String>, String, String), Vec<&crate::secret_refs::Ref>> = Default::default();
    for rf in refs {
        groups.entry((rf.project.clone(), rf.env.clone(), rf.path.clone())).or_default().push(rf);
    }
    let (mut values, mut leases, mut follow, mut ends) = (std::collections::HashMap::new(), vec![], Digests::new(), std::collections::BTreeMap::new());
    for ((named, env, path), group) in groups {
        let id = match &named {
            None => c.project.clone(),
            Some(p) => project(c.api, Some(p)).await?,
        };
        let base = format!("/v1/secrets/projects/{}/environments/{}", enc(&id), enc(&env));
        let v = c.call(Method::GET, &format!("{base}/values?path={}{}", enc(&path), if watch { "&digest=1" } else { "" }), None).await.with_context(|| format!("reading roll://{}{env}{}", named.as_ref().map(|p| format!("{p}@")).unwrap_or_default(), if path == "/" { String::new() } else { path.clone() }))?;
        for rf in &group {
            let value = v["values"][&rf.key].as_str().ok_or_else(|| {
                let problem = v["problems"].as_array().into_iter().flatten().find(|p| p["key"] == rf.key.as_str()).map(|p| s(&p["problem"]).to_string());
                let withheld = v["withheld"].as_array().is_some_and(|w| w.iter().any(|k| k == rf.key.as_str()));
                let why = match problem {
                    Some(p) => p,
                    None if withheld => "sensitive: only roll's runtimes read it".into(),
                    None => "not set there".into(),
                };
                anyhow::anyhow!("{}: {why}", rf.text())
            })?;
            values.insert((*rf).clone(), value.to_string());
        }
        let folder_ends = crate::fallback::lease_ends_of(&v);
        ends.extend(group.iter().filter_map(|rf| Some((rf.text(), *folder_ends.get(&rf.key)?))));
        // A lease is renewed where it was issued: its project's own route.
        leases.extend(leases::of_answer(&v, &format!("/v1/secrets/projects/{}/leases", enc(&id))));
        follow.insert(format!("{base}/digest?path={}", enc(&path)), answered(&v));
    }
    Ok((values, leases, follow, ends))
}

/// The digest at each of `follow`'s paths.
async fn digests(c: &Client<'_>, follow: &[String]) -> anyhow::Result<Digests> {
    // Asked together: a run referencing ten folders waits for the slowest, not their sum.
    let asked = follow.iter().map(|p| async move { anyhow::Ok((p.clone(), s(&c.call(Method::GET, p, None).await?["digest"]))) });
    Ok(futures::future::try_join_all(asked).await?.into_iter().collect())
}

type Digests = std::collections::BTreeMap<String, String>;

/// The followed folders' digests, once they may have moved. One folder (the usual case) is
/// long-polled: the answer comes as soon as it moves (or after 25 s unchanged); a server that
/// answers at once is asked again after `every`. Several are checked every `every`.
async fn next_digests(c: &Client<'_>, follow: &[String], last: &Digests, every: std::time::Duration) -> anyhow::Result<Digests> {
    if let [p] = follow
        && let Some(d) = last.get(p)
    {
        let asked = std::time::Instant::now();
        let sep = if p.contains('?') { '&' } else { '?' };
        let url = format!("{p}{sep}since={}&wait=25", enc(d));
        let poll = c.call(Method::GET, &url, None);
        // Held at most 25 s: past 40 the server (or what's between) isn't answering.
        let answer = match tokio::time::timeout(std::time::Duration::from_secs(40), poll).await {
            Ok(a) => a,
            Err(_) => Err(anyhow::anyhow!("no answer in 40 s")),
        };
        // A failure (rolld restarting, a revoked token) waits `every` like any check, never spins.
        let now = match answer {
            Ok(v) => Digests::from([(p.clone(), s(&v["digest"]))]),
            Err(e) => {
                tokio::time::sleep(every).await;
                return Err(e);
            }
        };
        if now == *last && asked.elapsed() < std::time::Duration::from_secs(1) {
            tokio::time::sleep(every).await;
        }
        return Ok(now);
    }
    tokio::time::sleep(every).await;
    digests(c, follow).await
}

/// Which followed folders moved between two polls, as `env:/path` (another project's as
/// `prj_…@env:/path`), for a watch's message.
fn moved(c: &Client<'_>, last: &Digests, now: &Digests) -> String {
    let label = |p: &str| -> String {
        let (Some(rest), Some(q)) = (p.strip_prefix("/v1/secrets/projects/"), p.split_once("/digest?path=").map(|(_, q)| q)) else { return p.to_string() };
        let mut parts = rest.split('/');
        let (project, env) = (parts.next().unwrap_or_default(), parts.nth(1).unwrap_or_default());
        let path = urlencoding::decode(q).map(|p| p.into_owned()).unwrap_or_else(|_| q.to_string());
        let env = urlencoding::decode(env).map(|e| e.into_owned()).unwrap_or_else(|_| env.to_string());
        if urlencoding::decode(project).is_ok_and(|p| p == c.project) { format!("{env}:{path}") } else { format!("{project}@{env}:{path}") }
    };
    let list: Vec<String> = now.iter().filter(|(p, d)| last.get(*p) != Some(*d)).map(|(p, _)| label(p)).collect();
    if list.is_empty() { "the environment".into() } else { list.join(", ") }
}

/// A values answer's digest: the folder's, taken by the server just before it read them.
fn answered(v: &Value) -> String {
    v["digest"].as_str().unwrap_or_default().to_string()
}

/// What a watch compares from now on, after a read whose answers gave `follow` (each followed
/// path's digest, taken just before it was read: a write after that is a change). A server that
/// doesn't send one: the digest polled before the read (`before`), else polled now; one that
/// can't be is left empty, which the next poll sees as a change.
async fn digests_since(c: &Client<'_>, before: &Digests, follow: &Digests) -> Digests {
    let mut out = Digests::new();
    for (p, answered) in follow {
        let d = match (answered.is_empty(), before.get(p)) {
            (false, _) => answered.clone(),
            (true, Some(d)) => d.clone(),
            (true, None) => c.call(Method::GET, p, None).await.map(|v| s(&v["digest"])).unwrap_or_default(),
        };
        out.insert(p.clone(), d);
    }
    out
}

/// No answer from rolld, or a failing one (a 5xx): what `--fallback` starts through. A refusal
/// (a 4xx: a revoked token, a customer's key that refused, 423) never is.
pub(crate) fn no_answer(e: &anyhow::Error) -> bool {
    e.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some() || c.downcast_ref::<tokio::time::error::Elapsed>().is_some() || c.downcast_ref::<crate::ApiStatus>().is_some_and(|s| s.status.is_server_error()))
}

/// `roll run`: resolve, then exec the command with the values in its environment; with
/// `--watch`, run it as a child and restart it when the environment's digest changes.
pub async fn run_command(api: &Api, r: Run) -> anyhow::Result<()> {
    let at = r.at.resolve();
    at.hint();
    // Finding the project may ask rolld (a name, or the token's own): in an outage, the fallback
    // file's own (checked again when it's opened) for the environment and folder asked.
    let project = match (project(api, at.project.as_deref()).await, &r.fallback) {
        (Ok(p), _) => p,
        (Err(e), Some(file)) if no_answer(&e) => crate::fallback::header(file).map(|h| h.project).map_err(|_| e)?,
        (Err(e), _) => return Err(e),
    };
    // Never in an outage either: a repo can't route a protected environment's values to its code.
    refuse_protected(api, &project, &at).await?;
    let c = Client { project, api, at: at.clone() };
    // Where a person's reveals wait on another person's approval, one approval is one read: a
    // watch reads again at every change, so say plainly it stops after its first.
    if r.watch
        && let Ok(e) = api.get(&c.env(&at.env)).await
        && e["reveal_approval"] == true
    {
        eprintln!(
            "roll: {} asks another person to approve each reveal a person makes there: if you're one (your sign-in or a token of yours), --watch reads once, then stops at the next change (each read needs its own approval; docs/secrets.md, \"Approved reveals\")",
            at.env
        );
    }
    let mut held = None;
    let (env, leases, follow) = run_env(&c, &at, &r, &mut held).await?;
    let streams = crate::mask::Streams::choose(r.mask, r.no_mask);
    if r.watch {
        return watch(&c, &at, &r, env, leases, follow, streams, held).await;
    }
    unrenewed(&c, &leases::routes(&leases), &r.command[0]).await;
    if streams.any() {
        return run_masked(&r, &env, streams).await;
    }
    let drop = roll_credentials_to_drop(&r, &env);
    let mut cmd = std::process::Command::new(crate::sys::program(&r.command[0]));
    cmd.args(&r.command[1..]).envs(env.into_iter().map(|v| (v.name, v.value)));
    for k in &drop {
        cmd.env_remove(k);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec();
        bail!("running {}: {e}", r.command[0]);
    }
    // Windows has no exec: the command runs as roll's child (its environment still by name), and
    // roll waits for it through the console's events.
    #[cfg(not(unix))]
    {
        let mut child = tokio::process::Command::from(cmd).spawn().with_context(|| format!("running {}", r.command[0]))?;
        let mut signals = crate::mask::Signals::new()?;
        loop {
            tokio::select! {
                status = child.wait() => crate::mask::exit_as(status?),
                sig = signals.next() => crate::mask::Signals::pass(&mut child, sig),
            }
        }
    }
}

/// `roll ssh`: resolve the certificate and key (a dynamic link gets a new pair, for this session),
/// write them to a private temporary directory, run `ssh` with them, and delete both when it exits.
pub async fn ssh_command(api: &Api, a: Ssh) -> anyhow::Result<()> {
    // Held from before the key is written: a Ctrl-C while it's read, SIGTERM or SIGHUP (a closed
    // terminal) removes it before roll goes, and once ssh runs, they're passed on as `roll run`'s are.
    let mut signals = crate::mask::Signals::new()?;
    // The directory is the user's alone (0700) and goes when roll does, key and all.
    let dir = tempfile::Builder::new().prefix("roll-ssh-").tempdir().context("making a private directory for the key")?;
    let prepared = tokio::select! {
        cmd = ssh_prepared(api, &a, dir.path()) => Ok(cmd),
        sig = signals.ending() => Err(sig),
    };
    let mut cmd = match prepared {
        Ok(cmd) => cmd?,
        Err(sig) => {
            drop(dir);
            crate::mask::die_by(sig);
        }
    };
    let mut child = cmd.spawn().context("running ssh")?;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            sig = signals.next() => crate::mask::Signals::pass(&mut child, sig),
        }
    };
    drop(dir);
    crate::mask::exit_as(status);
}

/// `roll ssh`'s certificate and key written in `dir`, and the `ssh` command that uses them.
async fn ssh_prepared(api: &Api, a: &Ssh, dir: &std::path::Path) -> anyhow::Result<tokio::process::Command> {
    let (at, project) = locate(api, &a.at).await?;
    let c = Client { project, api, at: at.clone() };
    let cert_path = dir.join("id-cert.pub");
    // The identity ssh uses: the session's own key, or the user's (whose private half roll never reads).
    let id = if let Some(public) = &a.key {
        let (line, public) = read_public_key(public)?;
        let public = public.to_string_lossy().into_owned();
        let ca = ca_named(&c, a.ca.as_deref().unwrap_or_default(), "ssh-cas").await?;
        let v = c.call(Method::POST, &format!("{}/ssh-cas/{}/sign-user", c.base(), enc(&ca)), Some(json!({ "public_key": line.trim(), "principals": &a.principals }))).await?;
        std::fs::write(&cert_path, format!("{}\n", s(&v["certificate"]).trim())).context("writing the certificate")?;
        // The private file when it's there; else the public one, which tells ssh to use the
        // agent's key (a hardware token's) that matches it.
        let private = std::path::PathBuf::from(public.strip_suffix(".pub").unwrap_or(&public));
        if private.exists() && private.as_os_str() != public.as_str() { private } else { std::path::PathBuf::from(&public) }
    } else {
        let v = c.call(Method::GET, &format!("{}/values?{}", c.env(&at.env), c.q()), None).await?;
        let get = |k: &str| -> anyhow::Result<String> {
            v["values"][k].as_str().map(str::to_string).ok_or_else(|| anyhow::anyhow!("{}:{} doesn't set {k}: link it to an SSH CA (roll secrets ssh-cas), or pass --key", at.env, at.path))
        };
        let (cert, key) = (get(&a.cert)?, get(&a.identity)?);
        let id = dir.join("id");
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new();
        f.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut f, 0o600);
        #[cfg(windows)]
        crate::sys::acl::exclusive(&mut f);
        f.open(&id)
            .and_then(|mut file| {
                #[cfg(windows)]
                crate::sys::acl::private(&file)?;
                file.write_all(key.as_bytes())
            })
            .context("writing the key")?;
        std::fs::write(&cert_path, format!("{}\n", cert.trim())).context("writing the certificate")?;
        id
    };
    // Hosts the project's SSH CAs sign are trusted by their CA, not on first use: their
    // @cert-authority lines go first, then the user's own known_hosts.
    let trusted: Vec<String> = match c.call(Method::GET, &format!("{}/ssh-cas", c.base()), None).await {
        Ok(cas) => cas.as_array().into_iter().flatten().filter_map(|ca| ca["known_hosts"].as_str().map(str::to_string)).collect(),
        Err(_) => vec![],
    };
    let mut cmd = tokio::process::Command::new("ssh");
    cmd.arg("-i").arg(&id).arg("-o").arg(format!("CertificateFile={}", cert_path.display())).arg("-o").arg("IdentitiesOnly=yes");
    if !trusted.is_empty() {
        let known = dir.join("known_hosts");
        std::fs::write(&known, trusted.join("\n") + "\n").context("writing the CA's known_hosts")?;
        // The user's own file first: ssh records a newly accepted host there, not in this one
        // (which goes); it checks every file listed either way.
        cmd.arg("-o").arg(format!("UserKnownHostsFile=~/.ssh/known_hosts \"{}\"", known.display()));
    }
    cmd.args(&a.args);
    Ok(cmd)
}

/// `roll run` with masked output: the command as a child (roll can't exec it and still read its
/// output), exiting as it did. Signals are passed on ([`crate::mask::Signals`]).
async fn run_masked(r: &Run, env: &[Var], streams: crate::mask::Streams) -> anyhow::Result<()> {
    let mut run = spawn_masked(r, env, streams)?;
    let mut signals = crate::mask::Signals::new()?;
    loop {
        tokio::select! {
            status = run.child.wait() => {
                let status = status?;
                run.drain().await;
                crate::mask::exit_as(status);
            }
            sig = signals.next() => run.signal(sig),
        }
    }
}

/// `roll run --watch`: the command as a child, restarted (SIGTERM, then SIGKILL after 10 s) when
/// the environment changes. A change that doesn't resolve keeps the running command. Signals are
/// passed on as `roll run`'s are, and it exits as the command did.
/// The command with `env`, its output masked for the values from roll ([`crate::mask::spawn`]).
fn spawn_masked(r: &Run, env: &[Var], streams: crate::mask::Streams) -> anyhow::Result<crate::mask::Running> {
    let pairs: Vec<(String, String)> = env.iter().map(|v| (v.name.clone(), v.value.clone())).collect();
    let conceal: Vec<&str> = env.iter().filter(|v| v.from_roll).map(|v| v.value.as_str()).collect();
    crate::mask::spawn(&r.command, &pairs, &roll_credentials_to_drop(r, env), &conceal, streams).with_context(|| format!("running {}", r.command[0]))
}

/// roll's own credentials in this process's environment, which the command doesn't get unless
/// the project sets the name itself or `--keep-roll-credentials` says so.
fn roll_credentials_to_drop(r: &Run, env: &[Var]) -> Vec<std::ffi::OsString> {
    if r.keep_roll_credentials {
        return Vec::new();
    }
    let set: std::collections::HashSet<&str> = env.iter().map(|v| v.name.as_str()).collect();
    crate::sys::roll_credentials(&|n| set.contains(n))
}

#[allow(clippy::too_many_arguments)]
async fn watch(c: &Client<'_>, at: &At, r: &Run, mut env: Vec<Var>, mut leases: Vec<leases::Lease>, follow: Digests, streams: crate::mask::Streams, mut held: Option<Value>) -> anyhow::Result<()> {
    // The environment's digest, and every referenced one's (an env file's `roll://…`), as the
    // first read's answers gave them (started from a fallback: one that reloads at the first
    // answer).
    let mut last = digests_since(c, &Digests::new(), &follow).await;
    let mut follow: Vec<String> = follow.into_keys().collect();
    let every = std::time::Duration::from_secs(r.interval.max(1));
    // Dynamic credentials outlive their first lease: each renewed at two thirds of the life it has
    // left while the command runs, a failed renewal tried again well before it ends.
    let mut renewals = leases::Renewals::new(&leases);
    let mut signals = crate::mask::Signals::new()?;
    // A change whose read failed: read again at the deadline, backing off.
    let mut retry: Option<(Digests, tokio::time::Instant)> = None;
    let mut backoff = Backoff::new(every);
    loop {
        let mut run = spawn_masked(r, &env, streams)?;
        // A refusal of roll's token (revoked, suspended, expired) ends the command and roll.
        macro_rules! refused {
            ($e:expr) => {
                if let Err(why) = refused_ends_watch($e) {
                    run.stop().await;
                    run.drain().await;
                    return Err(anyhow::anyhow!("{why}; stopped {}", r.command[0]));
                }
            };
        }
        loop {
            let deadline = retry.as_ref().map_or_else(tokio::time::Instant::now, |r| r.1);
            let due = renewals.next();
            // A lease that can't be renewed: read again for a new credential, the digest unmoved.
            let mut reread = false;
            let now = tokio::select! {
                status = run.child.wait() => {
                    let status = status?;
                    run.drain().await;
                    if !r.keep_leases {
                        revoke_leases(c, &leases).await;
                    }
                    crate::mask::exit_as(status);
                }
                // Passed on to its group: the command's exit ends roll.
                sig = signals.next() => {
                    run.signal(sig);
                    continue;
                }
                _ = tokio::time::sleep_until(due.unwrap_or_else(tokio::time::Instant::now)), if due.is_some() => match renewals.renew_due(c, "roll run").await {
                    Ok(true) => {
                        reread = true;
                        last.clone()
                    }
                    Ok(false) => continue,
                    Err(e) => {
                        refused!(&e);
                        continue;
                    }
                },
                _ = tokio::time::sleep_until(deadline), if retry.is_some() => retry.take().map(|r| r.0).unwrap_or_default(),
                now = next_digests(c, &follow, &last, every), if retry.is_none() => match now {
                    Ok(d) if d != last => d,
                    Ok(_) => continue,
                    Err(e) => {
                        refused!(&e);
                        eprintln!("roll run: couldn't check {} ({e}); still running", at.env);
                        continue;
                    }
                },
            };
            let which = if reread { "a lease that can't be renewed".to_string() } else { format!("{} changed", moved(c, &last, &now)) };
            // A repo-chosen environment that became protected while this ran: its values stop
            // reaching the command, as a new `roll run` would refuse them, and the command's group
            // is stopped. A check that fails is tried again as a failed read is.
            if at.from.1 == Source::Repo {
                match c.api.get(&format!("/v1/secrets/projects/{}/environments/{}", enc(&c.project), enc(&at.env))).await {
                    Ok(e) => {
                        if let Some(why) = repo_refusal(&c.project, at, &e) {
                            run.stop().await;
                            run.drain().await;
                            if !r.keep_leases {
                                revoke_leases(c, &leases).await;
                            }
                            bail!("{why} (it became protected while this ran: stopped {})", r.command[0]);
                        }
                    }
                    Err(e) => {
                        refused!(&e);
                        let wait = backoff.next();
                        eprintln!("roll run: {which}, but couldn't check whether {} is protected ({e}); keeping the running command, trying again in {}", at.env, secs(wait));
                        retry = Some((now, tokio::time::Instant::now() + wait));
                        continue;
                    }
                }
            }
            // `last` moves only once the read worked: a failed one is tried again.
            match run_env(c, at, r, &mut held).await {
                Ok((next, next_leases, next_follow)) => {
                    eprintln!("roll run: {which}, restarting {}", r.command[0]);
                    backoff.reset();
                    env = next;
                    // The command that held the old credentials is stopped before they're ended.
                    let superseded: Vec<leases::Lease> = leases.drain(..).filter(|l| !next_leases.iter().any(|n| n.route == l.route)).collect();
                    renewals.replace(&next_leases);
                    leases = next_leases;
                    // As this read's answers gave them; references may have changed.
                    last = digests_since(c, &now, &next_follow).await;
                    follow = next_follow.into_keys().collect();
                    run.stop().await;
                    run.drain().await;
                    if !r.keep_leases {
                        revoke_leases(c, &superseded).await;
                    }
                    break;
                }
                Err(e) => {
                    refused!(&e);
                    let wait = backoff.next();
                    eprintln!("roll run: {which}, but {e}; keeping the running command, trying again in {}", secs(wait));
                    retry = Some((now, tokio::time::Instant::now() + wait));
                }
            }
        }
    }
}

/// Ends `leases` now, once nothing uses them: best effort, a failure said by the lease's route,
/// never the run's.
async fn revoke_leases(c: &Client<'_>, leases: &[leases::Lease]) {
    for leases::Lease { route: l, .. } in leases {
        if let Err(e) = c.call(Method::DELETE, l, None).await {
            eprintln!("roll run: couldn't revoke lease {l} ({e}); it ends with its TTL");
        }
    }
}

/// `roll run` without `--watch` hands dynamic credentials to a command nothing renews them for
/// (exec replaces roll): one stderr line naming them and when each lease ends, as the lease list
/// says (each lease's route is its project's list and its id); just how many when it can't be read.
async fn unrenewed(c: &Client<'_>, leases: &[String], command: &str) {
    if leases.is_empty() {
        return;
    }
    let mut lists: std::collections::BTreeMap<&str, Vec<String>> = Default::default();
    for l in leases {
        if let Some((list, id)) = l.rsplit_once('/') {
            lists.entry(list).or_default().push(urlencoding::decode(id).map(|d| d.into_owned()).unwrap_or_else(|_| id.to_string()));
        }
    }
    let mut named = vec![];
    for (list, ids) in lists {
        // Only to say when: never held up (a token whose rules ask a person waits on one).
        let Ok(Ok(all)) = tokio::time::timeout(std::time::Duration::from_secs(5), c.call(Method::GET, list, None)).await else { continue };
        named.extend(all.as_array().into_iter().flatten().filter(|l| ids.iter().any(|id| l["id"] == id.as_str())).map(|l| format!("{} (its lease ends {})", s(&l["key"]), utc_ms(l["expires_at"].as_i64().unwrap_or(0)))));
    }
    let which = if named.is_empty() { format!("{} dynamic credential{}", leases.len(), if leases.len() == 1 { "" } else { "s" }) } else { named.join(", ") };
    eprintln!("roll run: {which}: nothing renews a dynamic credential once {command} runs (roll hands over to it), so it stops working when its lease ends. Use --watch to keep it renewed, or link it with a longer ttl");
}

/// A watch's waits after failed reads: 1 s doubling up to its interval, each with jitter (between
/// half and all of it), as the runtime clients' watches back off.
struct Backoff {
    next: std::time::Duration,
    cap: std::time::Duration,
}

impl Backoff {
    const FIRST: std::time::Duration = std::time::Duration::from_secs(1);

    fn new(cap: std::time::Duration) -> Backoff {
        Backoff { next: Self::FIRST, cap: cap.max(Self::FIRST) }
    }

    fn next(&mut self) -> std::time::Duration {
        use std::hash::{BuildHasher, Hasher};
        let base = self.next.min(self.cap);
        self.next = (base * 2).min(self.cap);
        let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
        base / 2 + base.mul_f64((random % 1000) as f64 / 2000.0)
    }

    fn reset(&mut self) {
        self.next = Self::FIRST;
    }
}

/// A wait as people read it: `1.4 s`.
fn secs(d: std::time::Duration) -> String {
    format!("{:.1} s", d.as_secs_f64())
}

/// A watch ends when rolld refuses roll's token itself: a 401 (revoked, suspended, unknown), or a
/// 403 that says it was revoked or has expired. Anything else (no answer, a 5xx, a refusal of one
/// read) keeps it running and trying. The error says what happened, for roll to exit with.
fn refused_ends_watch(e: &anyhow::Error) -> anyhow::Result<()> {
    let refusal = e.chain().filter_map(|c| c.downcast_ref::<crate::ApiStatus>()).find(|s| {
        let said = format!("{} {}", s.code.as_deref().unwrap_or_default(), s.message).to_lowercase();
        s.status == reqwest::StatusCode::UNAUTHORIZED || (s.status == reqwest::StatusCode::FORBIDDEN && (said.contains("revoked") || said.contains("expired") || said.contains("reveal_approval_required")))
    });
    match refusal {
        Some(s) if s.code.as_deref() == Some("reveal_approval_required") => Err(anyhow::anyhow!("the next read needs another person's approval ({}): a watch stops after the read its approval covered", s.message)),
        Some(s) => Err(anyhow::anyhow!("roll's token was refused ({}: {}): it can't follow changes any more", s.status.as_u16(), s.message)),
        None => Ok(()),
    }
}

/// `roll secrets cas acme …`: a CA's ACME directory, bindings and pre-authorization.
/// The public CAs by short name (docs/secrets.md, "Publicly trusted certificates").
const PUBLIC_CAS: &[(&str, &str)] = &[
    ("letsencrypt", "https://acme-v02.api.letsencrypt.org/directory"),
    ("letsencrypt-staging", "https://acme-staging-v02.api.letsencrypt.org/directory"),
    ("zerossl", "https://acme.zerossl.com/v2/DV90"),
    ("google", "https://dv.acme-v02.api.pki.goog/directory"),
    ("google-test", "https://dv.acme-v02.test-api.pki.goog/directory"),
];

/// A credential from stdin, never argv: asked for without echo on a terminal, else the next line.
fn credential_line(prompt: &str) -> anyhow::Result<zeroize::Zeroizing<String>> {
    use std::io::BufRead as _;
    let line = if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        read_hidden(prompt)?
    } else {
        let mut l = String::new();
        std::io::stdin().lock().read_line(&mut l).context("reading the credential from stdin")?;
        l
    };
    let line = zeroize::Zeroizing::new(line.trim().to_string());
    anyhow::ensure!(!line.is_empty(), "{} (on stdin)", prompt.trim_end_matches([':', ' ']));
    Ok(line)
}

async fn public_cert_id(c: &Client<'_>, id: &str) -> anyhow::Result<String> {
    let list = c.call(Method::GET, &format!("{}/public-certs", c.base()), None).await?;
    let p = list.as_array().into_iter().flatten().find(|p| p["id"] == id || p["name"] == id).ok_or_else(|| anyhow::anyhow!("no public certificate {id}"))?;
    Ok(s(&p["id"]))
}

/// What the renewal caps allow now: `3 of 3 asked this week` and when the next may come.
fn caps(p: &Value) -> String {
    let asked = p["renewals_asked"].as_u64().unwrap_or_default();
    match p["renew_after"].as_i64() {
        Some(t) => format!("renewals held until {} ({asked} of 3 asked this week)", chrono::DateTime::from_timestamp_millis(t).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default()),
        None => format!("{asked} of 3 renewals asked this week"),
    }
}

async fn public_certs(c: &Client<'_>, cmd: PublicCertsCmd, json_out: bool) -> anyhow::Result<()> {
    let base = format!("{}/public-certs", c.base());
    let print = |v: &Value| -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    let names = |p: &Value| p["domains"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(",");
    let renews = |p: &Value| match (p["status"].as_str(), p["renews_at"].as_i64()) {
        (_, Some(0)) => "renewing now".to_string(),
        (_, Some(t)) => format!("renews {}", day(t)),
        (Some("failing"), None) => "retried hourly".to_string(),
        _ => "ordering".to_string(),
    };
    match cmd {
        PublicCertsCmd::Ls => {
            let v = c.call(Method::GET, &base, None).await?;
            if json_out {
                return print(&v);
            }
            for p in v.as_array().into_iter().flatten() {
                let until = p["not_after"].as_i64().map(|t| format!("until {}  ", day(t))).unwrap_or_default();
                println!("{}  {:<16} {:<8} {}  {until}{}  {}", s(&p["id"]), s(&p["name"]), s(&p["status"]), names(p), renews(p), caps(p));
            }
        }
        PublicCertsCmd::Add { name, domains, dns, aws_role, rfc2136, ca, eab_kid, rotate_days } => {
            let directory = PUBLIC_CAS.iter().find(|(n, _)| *n == ca).map_or(ca.clone(), |(_, url)| url.to_string());
            let mut body = json!({ "name": name, "directory_url": directory, "domains": domains, "dns_provider": dns });
            if rfc2136.given() && dns != "rfc2136" {
                bail!("--server, --zone and --tsig-key are RFC 2136's (--dns rfc2136)");
            }
            match (&aws_role, dns.as_str()) {
                (Some(role), "route53") => body["aws_role"] = json!(role),
                (Some(_), _) => bail!("--aws-role is Route 53's"),
                (None, "route53") => body["dns_credential"] = json!(*credential_line("Route 53 access key (ACCESS_KEY_ID:SECRET_ACCESS_KEY): ")?),
                (None, "rfc2136") => {
                    body["rfc2136"] = rfc2136.over(&Value::Null)?;
                    body["dns_credential"] = json!(*credential_line("TSIG secret (base64, as tsig-keygen prints it): ")?);
                }
                (None, _) => body["dns_credential"] = json!(*credential_line("Cloudflare API token (Zone DNS edit on the names' zones): ")?),
            }
            if let Some(kid) = eab_kid {
                body["eab_kid"] = json!(kid);
                body["eab_hmac_key"] = json!(*credential_line("EAB HMAC key: ")?);
            }
            if let Some(d) = rotate_days {
                body["rotate_days"] = json!(d);
            }
            let v = c.call(Method::POST, &base, Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("Registered {} ({}) for {}: roll orders it in the background; link TLS_CERT, TLS_KEY and TLS_FULLCHAIN to it once `roll secrets public-certs show {}` says issued.", s(&v["name"]), s(&v["id"]), names(&v), s(&v["name"]));
        }
        PublicCertsCmd::Show { id } => {
            let id = public_cert_id(c, &id).await?;
            let v = c.call(Method::GET, &base, None).await?;
            let p = v.as_array().into_iter().flatten().find(|p| p["id"] == id.as_str()).cloned().unwrap_or_default();
            if json_out {
                return print(&p);
            }
            let t = &p["rfc2136"];
            let dns = match (p["aws_role"].as_str(), t.is_object()) {
                (Some(role), _) => format!("route53 as AWS role {role}"),
                (None, true) => format!("rfc2136 at {}, zone {}, TSIG key {} ({})", s(&t["server"]), s(&t["zone"]), s(&t["key_name"]), s(&t["algorithm"])),
                (None, false) => s(&p["dns_provider"]),
            };
            println!("{}  {}  {}", s(&p["id"]), s(&p["name"]), s(&p["status"]));
            println!("  names     {}", names(&p).replace(',', ", "));
            println!("  CA        {}", s(&p["directory_url"]));
            println!("  DNS       {dns}");
            if let Some(serial) = p["serial"].as_str() {
                println!("  serial    {serial}, issued {}, until {}", day(p["issued_at"].as_i64().unwrap_or_default()), day(p["not_after"].as_i64().unwrap_or_default()));
            }
            if let Some(serial) = p["previous_serial"].as_str() {
                println!("  previous  {serial} (revocable until it ends)");
            }
            println!("  renewal   {}; {}", renews(&p), caps(&p));
            for r in p["revocations"].as_array().into_iter().flatten() {
                let why = r["last_error"].as_str().map(|e| format!(": {e}")).unwrap_or_default();
                println!("  revoked   {} ({}) {}{why}", s(&r["serial"]), s(&r["reason"]), s(&r["state"]));
            }
            if let Some(e) = p["last_error"].as_str() {
                println!("  failing   {e}");
            }
            println!("  made by   {}, {}", s(&p["created_by"]), day(p["created_at"].as_i64().unwrap_or_default()));
        }
        PublicCertsCmd::Set { id, name, domains, rotate_days, credential, aws_role, rfc2136 } => {
            let id = public_cert_id(c, &id).await?;
            let mut body = json!({});
            if rfc2136.given() {
                let list = c.call(Method::GET, &base, None).await?;
                let current = list.as_array().into_iter().flatten().find(|p| p["id"] == id.as_str()).map(|p| p["rfc2136"].clone()).unwrap_or_default();
                anyhow::ensure!(current.is_object(), "--server, --zone and --tsig-key are an RFC 2136 registration's");
                body["rfc2136"] = rfc2136.over(&current)?;
            }
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            if !domains.is_empty() {
                body["domains"] = json!(domains);
            }
            match rotate_days.as_deref() {
                Some("default") => body["rotate_days"] = Value::Null,
                Some(d) => body["rotate_days"] = json!(d.parse::<u64>().map_err(|_| anyhow::anyhow!("--rotate-days is a number of days or default"))?),
                None => {}
            }
            if let Some(role) = aws_role {
                body["aws_role"] = json!(role);
            }
            if credential {
                body["dns_credential"] = json!(*credential_line("The DNS provider's new credential: ")?);
            }
            anyhow::ensure!(body.as_object().is_some_and(|b| !b.is_empty()), "nothing to change: --name, --domain, --rotate-days, --credential, --aws-role, --server, --zone or --tsig-key");
            let v = c.call(Method::PATCH, &format!("{base}/{}", enc(&id)), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            println!("Changed {}: {}, {}", s(&v["name"]), names(&v), renews(&v));
        }
        PublicCertsCmd::Renew { id } => {
            let id = public_cert_id(c, &id).await?;
            let v = c.call(Method::POST, &format!("{base}/{}/renew", enc(&id)), None).await?;
            if json_out {
                return print(&v);
            }
            println!("Ordering a new certificate for {}: linked keys rotate once the CA issues it ({}).", s(&v["name"]), caps(&v));
        }
        PublicCertsCmd::Revoke { id, previous, reason } => {
            let id = public_cert_id(c, &id).await?;
            let mut body = json!({ "serial": if previous { "previous" } else { "current" } });
            if let Some(r) = reason {
                body["reason"] = json!(r);
            }
            let v = c.call(Method::POST, &format!("{base}/{}/revoke", enc(&id)), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            let r = &v["revocations"][0];
            println!("Revoked {} of {} ({}){}", s(&r["serial"]), s(&v["name"]), s(&r["reason"]), if previous { "" } else { "; a new certificate is on its way" });
        }
        PublicCertsCmd::Rm { id } => {
            let id = public_cert_id(c, &id).await?;
            c.call(Method::DELETE, &format!("{base}/{}", enc(&id)), None).await?;
            println!("Removed {id}");
        }
    }
    Ok(())
}

async fn acme(c: &Client<'_>, cmd: AcmeCmd, json_out: bool) -> anyhow::Result<()> {
    let at = |ca: &str| format!("{}/cas/{}/acme", c.base(), enc(ca));
    let print = |v: &Value| -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    match cmd {
        AcmeCmd::PreAuthorize { ca, state } => {
            let id = ca_id(c, &ca).await?;
            let v = c.call(Method::PATCH, &at(&id), Some(json!({ "pre_authorize": state == "on" }))).await?;
            if json_out {
                return print(&v);
            }
            if state == "on" {
                println!("{ca}: a binding's names are valid without a challenge; its HMAC key is the whole proof.");
            } else {
                println!("{ca}: every name is proven with http-01, dns-01 or tls-alpn-01.");
            }
        }
        AcmeCmd::Eab(EabCmd::Add { ca, names, days, label }) => {
            let id = ca_id(c, &ca).await?;
            let body = json!({ "names": (!names.is_empty()).then_some(names), "days": days, "label": label });
            let v = c.call(Method::POST, &format!("{}/eab", at(&id)), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            let (key_id, hmac, directory) = (s(&v["key_id"]), s(&v["hmac_key"]), s(&v["directory"]));
            println!("Directory  {directory}");
            println!("Key id     {key_id}");
            println!("HMAC key   {hmac}");
            eprintln!("The HMAC key isn't shown again. certbot: --server {directory} --eab-kid {key_id} --eab-hmac-key <HMAC key>; lego: --server {directory} --eab --kid {key_id} --hmac <HMAC key>.");
            println!("\n# cert-manager: kubectl -n cert-manager create secret generic roll-{ca}-eab --from-literal secret=<HMAC key>\n{}", cluster_issuer(&ca, &directory, &key_id));
        }
        AcmeCmd::Eab(EabCmd::Ls { ca }) => {
            let id = ca_id(c, &ca).await?;
            let v = c.call(Method::GET, &at(&id), None).await?;
            if json_out {
                return print(&v);
            }
            println!("Directory  {}", s(&v["directory"]));
            println!("Pre-authorized names: {}", if v["pre_authorize"] == true { "on (a binding's key is the whole proof)" } else { "off" });
            for b in v["bindings"].as_array().into_iter().flatten() {
                let names: Vec<&str> = b["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let state = match (b["revoked_at"].as_i64(), b["expires_at"].as_i64()) {
                    (Some(t), _) => format!("revoked {}", day(t)),
                    (None, Some(t)) => format!("until {}", day(t)),
                    (None, None) => "live".into(),
                };
                let scope = if names.is_empty() { "the CA's names".to_string() } else { names.join(",") };
                println!("{}  {:<16} {}  {} account(s)  {state}", s(&b["id"]), s(&b["label"]), scope, b["accounts"]);
            }
        }
        AcmeCmd::Eab(EabCmd::Rm { ca, id }) => {
            let ca_id = ca_id(c, &ca).await?;
            c.call(Method::DELETE, &format!("{}/eab/{}", at(&ca_id), enc(&id)), None).await?;
            println!("Revoked {id}: its accounts stop at once");
        }
    }
    Ok(())
}

/// The server's limit on devices a call.
const DEVICES_PER_CALL: usize = 10_000;

/// A line of a device file.
struct DeviceLine {
    identifier: String,
    label: Option<String>,
    /// Its end (ms).
    end: Option<i64>,
}

/// A device file: one identifier a line, or CSV `identifier,label,end` (the end YYYY-MM-DD).
/// Blank lines, `#` comments and a header line are skipped.
fn device_lines(text: &str) -> anyhow::Result<Vec<DeviceLine>> {
    let mut out = vec![];
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || (i == 0 && line.to_ascii_lowercase().starts_with("identifier")) {
            continue;
        }
        let mut fields = line.split(',').map(|f| f.trim().trim_matches('"'));
        let identifier = fields.next().unwrap_or_default().to_string();
        let label = fields.next().filter(|l| !l.is_empty()).map(str::to_string);
        let end = match fields.next().filter(|e| !e.is_empty()) {
            None => None,
            Some(e) => {
                let d = chrono::NaiveDate::parse_from_str(e, "%Y-%m-%d").with_context(|| format!("line {}: {e} isn't a date (YYYY-MM-DD)", i + 1))?;
                Some(d.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp_millis())
            }
        };
        out.push(DeviceLine { identifier, label, end });
    }
    Ok(out)
}

fn read_device_file(path: &std::path::Path) -> anyhow::Result<String> {
    if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        return Ok(s);
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

async fn devices(c: &Client<'_>, cmd: DevicesCmd, json_out: bool) -> anyhow::Result<()> {
    let at = |ca: &str| format!("{}/cas/{}/acme/devices", c.base(), enc(ca));
    match cmd {
        DevicesCmd::Add { ca, file, label, days } => {
            let lines = device_lines(&read_device_file(&file)?)?;
            if lines.is_empty() {
                bail!("{} names no device: one identifier a line, or CSV identifier,label,end", file.display());
            }
            let id = ca_id(c, &ca).await?;
            let end = days.map(|d| chrono::Utc::now().timestamp_millis() + i64::from(d) * 86_400_000);
            let (mut added, mut updated, mut revoked, mut total) = (0, 0, 0, 0);
            for chunk in lines.chunks(DEVICES_PER_CALL) {
                let list: Vec<Value> = chunk.iter().map(|d| json!({ "identifier": d.identifier, "label": d.label.clone().or_else(|| label.clone()), "expires_at": d.end.or(end) })).collect();
                let v = c.call(Method::POST, &at(&id), Some(json!({ "devices": list }))).await?;
                added += v["added"].as_u64().unwrap_or_default();
                updated += v["updated"].as_u64().unwrap_or_default();
                revoked += v["revoked"].as_u64().unwrap_or_default();
                total = v["total"].as_i64().unwrap_or_default();
            }
            if json_out {
                println!("{}", json!({ "added": added, "updated": updated, "revoked": revoked, "total": total }));
            } else {
                // Certificates that ended after a device's new, earlier end.
                let revoked = if revoked > 0 { format!("; {revoked} certificate{} revoked", if revoked == 1 { "" } else { "s" }) } else { String::new() };
                println!("{ca}: {added} added, {updated} updated; {total} on the inventory{revoked}");
            }
        }
        DevicesCmd::Ls { ca, prefix } => {
            let id = ca_id(c, &ca).await?;
            let mut after = String::new();
            let mut all = vec![];
            loop {
                let mut url = format!("{}?limit=1000&after={}", at(&id), enc(&after));
                if let Some(p) = &prefix {
                    url.push_str(&format!("&prefix={}", enc(p)));
                }
                let v = c.call(Method::GET, &url, None).await?;
                let page = v["devices"].as_array().cloned().unwrap_or_default();
                if !json_out {
                    for d in &page {
                        let state = d["expires_at"].as_i64().map(|t| format!("until {}", day(t))).unwrap_or_default();
                        println!("{:<24} {:<24} {state}", s(&d["identifier"]), s(&d["label"]));
                    }
                }
                all.extend(page);
                match v["next"].as_str() {
                    Some(n) => after = n.to_string(),
                    None => {
                        if !json_out {
                            eprintln!("{} device(s) on {ca}'s inventory", v["total"]);
                        }
                        break;
                    }
                }
            }
            if json_out {
                println!("{}", serde_json::to_string_pretty(&all)?);
            }
        }
        DevicesCmd::Rm { ca, mut identifiers, file } => {
            if let Some(f) = &file {
                identifiers.extend(device_lines(&read_device_file(f)?)?.into_iter().map(|d| d.identifier));
            }
            if identifiers.is_empty() {
                bail!("name the devices to take off, or --file");
            }
            let id = ca_id(c, &ca).await?;
            let (mut removed, mut revoked, mut total) = (0, 0, 0);
            for chunk in identifiers.chunks(DEVICES_PER_CALL) {
                let v = c.call(Method::POST, &format!("{}/remove", at(&id)), Some(json!({ "identifiers": chunk }))).await?;
                removed += v["removed"].as_u64().unwrap_or_default();
                revoked += v["revoked"].as_u64().unwrap_or_default();
                total = v["total"].as_i64().unwrap_or_default();
            }
            if json_out {
                println!("{}", json!({ "removed": removed, "revoked": revoked, "total": total }));
            } else {
                println!("{ca}: {removed} taken off ({revoked} certificate(s) revoked); {total} on the inventory");
            }
        }
    }
    Ok(())
}

async fn est(c: &Client<'_>, cmd: EstCmd, json_out: bool) -> anyhow::Result<()> {
    let at = |ca: &str| format!("{}/cas/{}/est", c.base(), enc(ca));
    match cmd {
        EstCmd::Add { ca, names, days, max_uses, reusable, count, out, label, allow_new_key, proxy_only, client_cert, client_issuer } => {
            // Codes go to a terminal or a file of the caller's, never into a pipe or a log: checked
            // before anything is made, so no code is made that can't be shown.
            if out.is_none() && !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                bail!("EST codes are shown once and only to a terminal: give --out FILE to write them to a file only you can read");
            }
            if let Some(path) = &out
                && std::fs::symlink_metadata(path).is_ok()
            {
                bail!("{} exists: --out writes a new file", path.display());
            }
            let issuer = match &client_issuer {
                Some(path) => Some(std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?),
                None => None,
            };
            let id = ca_id(c, &ca).await?;
            let body = json!({ "names": (!names.is_empty()).then_some(names), "days": days, "max_uses": max_uses, "reusable": reusable, "count": count, "label": label, "renew_same_key": !allow_new_key, "proxied_only": proxy_only.then_some(true), "client_cert": client_cert, "client_issuer": issuer });
            let v = c.call(Method::POST, &format!("{}/bindings", at(&id)), Some(body)).await?;
            let mut made: Vec<Value> = match v {
                Value::Array(list) => list,
                one => vec![one],
            };
            if let Some(path) = &out {
                let mut csv = String::from("username,password,base\n");
                for k in &made {
                    csv.push_str(&format!("{},{},{}\n", s(&k["username"]), s(&k["password"]), s(&k["base"])));
                }
                write_private(path, &csv).with_context(|| format!("the codes were made but not written: revoke them (roll secrets cas est rm {ca} ID; ids in roll secrets cas est ls {ca})"))?;
                for k in &mut made {
                    if let Some(o) = k.as_object_mut() {
                        o.remove("password");
                    }
                }
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&made)?);
                    return Ok(());
                }
                let n = made.len();
                println!("Wrote {n} EST code{} to {} (only you can read it; they aren't shown again)", if n == 1 { "" } else { "s" }, path.display());
                println!("EST base   {}", s(&made[0]["base"]));
                return Ok(());
            }
            if json_out {
                let v = if count.is_some() { Value::Array(made) } else { made.remove(0) };
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            let base = s(&made[0]["base"]).to_string();
            println!("EST base   {base}");
            if made.len() == 1 && count.is_none() {
                let user = s(&made[0]["username"]);
                println!("Username   {user}");
                println!("Password   {}", s(&made[0]["password"]));
                eprintln!("The password isn't shown again. curl: --user {user}:<password> --data-binary @req.b64 -H 'Content-Type: application/pkcs10' {base}/simpleenroll");
            } else {
                for k in &made {
                    println!("{}  {}", s(&k["username"]), s(&k["password"]));
                }
                eprintln!("These passwords aren't shown again. Each enrols once; its device renews with it after.");
            }
        }
        EstCmd::Ls { ca } => {
            let id = ca_id(c, &ca).await?;
            let v = c.call(Method::GET, &at(&id), None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("EST base     {}", s(&v["base"]));
            println!("RFC 7030     {}", s(&v["well_known"]));
            for b in v["bindings"].as_array().into_iter().flatten() {
                let names: Vec<&str> = b["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let state = match (b["revoked_at"].as_i64(), b["expires_at"].as_i64()) {
                    (Some(t), _) => format!("revoked {}", day(t)),
                    (None, Some(t)) => format!("until {}", day(t)),
                    (None, None) => "live".into(),
                };
                let scope = if names.is_empty() { "the CA's names".to_string() } else { names.join(",") };
                let uses = match b["max_uses"].as_i64() {
                    Some(m) => format!("{}/{m} enrolments", b["uses"]),
                    None => format!("{} enrolment(s)", b["uses"]),
                };
                let rekey = if b["renew_same_key"] == true { "same key" } else { "new key allowed" };
                let rekey = if b["proxied_only"] == true { format!("{rekey}  proxy-only") } else { rekey.to_string() };
                let device = match b["client_cert"].as_str() {
                    Some(m) => format!("  device certificate {m}"),
                    None => String::new(),
                };
                println!("{}  {:<16} {}  {uses}  {rekey}{device}  {state}", s(&b["id"]), s(&b["label"]), scope);
            }
            for p in v["proxies"].as_array().into_iter().flatten() {
                let how = match p["addresses"].as_array() {
                    Some(a) => format!("from {}", a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")),
                    None => "hmac".into(),
                };
                let wide: Vec<&str> = p["too_wide"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let wide = if wide.is_empty() { String::new() } else { format!("  ranges that match nothing now: {} (add it again with single hosts)", wide.join(",")) };
                println!("proxy {}  {:<16} {how}  {}{wide}", s(&p["id"]), s(&p["label"]), s(&p["header"]));
            }
        }
        EstCmd::Proxy(EstProxyCmd::Add { ca, label, header, addresses }) => {
            let hmac = addresses.is_empty();
            // A secret goes to a terminal only, never into a pipe or a log.
            if hmac && !json_out && !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                bail!("a proxy's secret is shown once and only to a terminal: run it in one, or give --json to take it in a script");
            }
            let id = ca_id(c, &ca).await?;
            let body = json!({ "label": label, "header": header, "proof": if hmac { "hmac" } else { "address" }, "addresses": (!hmac).then_some(addresses) });
            let v = c.call(Method::POST, &format!("{}/proxies", at(&id)), Some(body)).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("Proxy        {}", s(&v["id"]));
            println!("Certificate  {}", s(&v["cert_header"]));
            if hmac {
                println!("Secret       {}", s(&v["secret"]));
                eprintln!("The secret isn't shown again. The proxy signs each request with it in {} (docs/secrets.md, \"Behind your own TLS proxy\").", s(&v["proof_header"]));
            }
        }
        EstCmd::Proxy(EstProxyCmd::Rm { ca, id }) => {
            let ca_id = ca_id(c, &ca).await?;
            c.call(Method::DELETE, &format!("{}/proxies/{}", at(&ca_id), enc(&id)), None).await?;
            println!("Removed {id}: the CA no longer trusts it");
        }
        EstCmd::Set { ca, id, same_key, allow_new_key, proxy_only, allow_direct } => {
            let ca_id = ca_id(c, &ca).await?;
            let renew_same_key = (same_key || allow_new_key).then_some(same_key);
            let proxied_only = (proxy_only || allow_direct).then_some(proxy_only);
            let v = c.call(Method::PATCH, &format!("{}/bindings/{}", at(&ca_id), enc(&id)), Some(json!({ "renew_same_key": renew_same_key, "proxied_only": proxied_only }))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            match renew_same_key {
                Some(true) => println!("{id} renews onto the same key only: a reenroll's CSR carries the key of the certificate it renews"),
                Some(false) => println!("{id} renews onto a new key too: where it isn't proxy-only, its password is the only proof a reenroll comes from the device"),
                None => {}
            }
            match proxied_only {
                Some(true) => println!("{id} is proxy-only: it takes requests only through a TLS proxy the CA trusts"),
                Some(false) => println!("{id} takes requests straight to roll again, with its password"),
                None => {}
            }
        }
        EstCmd::Rm { ca, id } => {
            let ca_id = ca_id(c, &ca).await?;
            c.call(Method::DELETE, &format!("{}/bindings/{}", at(&ca_id), enc(&id)), None).await?;
            println!("Revoked {id}: it enrols nothing more");
        }
    }
    Ok(())
}

async fn scep(c: &Client<'_>, cmd: ScepCmd, json_out: bool) -> anyhow::Result<()> {
    let at = |ca: &str| format!("{}/cas/{}/scep", c.base(), enc(ca));
    match cmd {
        ScepCmd::Add { ca, names, days, max_uses, reusable, count, webhook, out, label, same_key } => {
            // Challenges go to a terminal or a file of the caller's, never into a pipe or a log:
            // checked before anything is made.
            if out.is_none() && !std::io::IsTerminal::is_terminal(&std::io::stdout()) {
                bail!("SCEP challenges are shown once and only to a terminal: give --out FILE to write them to a file only you can read");
            }
            if let Some(path) = &out
                && std::fs::symlink_metadata(path).is_ok()
            {
                bail!("{} exists: --out writes a new file", path.display());
            }
            let id = ca_id(c, &ca).await?;
            let body = json!({ "names": (!names.is_empty()).then_some(names), "days": days, "max_uses": max_uses, "reusable": reusable, "count": count, "webhook": webhook, "label": label, "renew_same_key": same_key.then_some(true) });
            let v = c.call(Method::POST, &format!("{}/bindings", at(&id)), Some(body)).await?;
            let mut made: Vec<Value> = match v {
                Value::Array(list) => list,
                one => vec![one],
            };
            if let Some(path) = &out {
                let mut csv = String::from("id,challenge,webhook_secret,url\n");
                for k in &made {
                    csv.push_str(&format!("{},{},{},{}\n", s(&k["id"]), s(&k["challenge"]), s(&k["webhook_secret"]), s(&k["url"])));
                }
                write_private(path, &csv).with_context(|| format!("the bindings were made but not written: revoke them (roll secrets cas scep rm {ca} ID; ids in roll secrets cas scep ls {ca})"))?;
                for k in &mut made {
                    if let Some(o) = k.as_object_mut() {
                        o.remove("challenge");
                        o.remove("webhook_secret");
                    }
                }
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&made)?);
                    return Ok(());
                }
                let n = made.len();
                println!("Wrote {n} SCEP binding{} to {} (only you can read it; they aren't shown again)", if n == 1 { "" } else { "s" }, path.display());
                println!("SCEP URL   {}", s(&made[0]["url"]));
                return Ok(());
            }
            if json_out {
                let v = if count.is_some() { Value::Array(made) } else { made.remove(0) };
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("SCEP URL   {}", s(&made[0]["url"]));
            if made.len() == 1 && count.is_none() {
                println!("Binding    {}", s(&made[0]["id"]));
                if made[0]["webhook_secret"].is_string() {
                    println!("Secret     {}", s(&made[0]["webhook_secret"]));
                    eprintln!("The secret isn't shown again. Each request's challenge is posted to the webhook, signed with it (X-Roll-Signature-256; docs/secrets.md, \"SCEP\").");
                } else {
                    println!("Challenge  {}", s(&made[0]["challenge"]));
                    eprintln!("The challenge isn't shown again. Put it and the URL in the MDM's SCEP profile.");
                }
            } else {
                for k in &made {
                    println!("{}  {}", s(&k["id"]), s(&k["challenge"]));
                }
                eprintln!("These challenges aren't shown again. Each enrols once; its device renews with its certificate after.");
            }
        }
        ScepCmd::Ls { ca } => {
            let id = ca_id(c, &ca).await?;
            let v = c.call(Method::GET, &at(&id), None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("SCEP URL   {}", s(&v["url"]));
            if let Some(serial) = v["ra"]["serial"].as_str() {
                println!("RA         {serial} until {}", day(v["ra"]["not_after"].as_i64().unwrap_or_default()));
            }
            for b in v["bindings"].as_array().into_iter().flatten() {
                let names: Vec<&str> = b["names"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                let state = match (b["revoked_at"].as_i64(), b["expires_at"].as_i64()) {
                    (Some(t), _) => format!("revoked {}", day(t)),
                    (None, Some(t)) => format!("until {}", day(t)),
                    (None, None) => "live".into(),
                };
                let scope = if names.is_empty() { "the CA's names".to_string() } else { names.join(",") };
                let uses = match b["max_uses"].as_i64() {
                    Some(m) => format!("{}/{m} enrolments", b["uses"]),
                    None => format!("{} enrolment(s)", b["uses"]),
                };
                let how = match b["webhook"].as_str() {
                    Some(h) => format!("  webhook {h}"),
                    None => String::new(),
                };
                let rekey = if b["renew_same_key"] == true { "  same key" } else { "" };
                println!("{}  {:<16} {}  {uses}{rekey}{how}  {state}", s(&b["id"]), s(&b["label"]), scope);
            }
        }
        ScepCmd::Rm { ca, id } => {
            let ca_id = ca_id(c, &ca).await?;
            c.call(Method::DELETE, &format!("{}/bindings/{}", at(&ca_id), enc(&id)), None).await?;
            println!("Revoked {id}: it enrols and renews nothing more");
        }
    }
    Ok(())
}

/// A cert-manager ClusterIssuer for a CA's ACME directory, with a binding's key id (its HMAC key
/// in the Secret `roll-<ca>-eab`).
fn cluster_issuer(ca: &str, directory: &str, key_id: &str) -> String {
    format!(
        "apiVersion: cert-manager.io/v1
kind: ClusterIssuer
metadata:
  name: roll-{ca}
spec:
  acme:
    server: {directory}
    privateKeySecretRef:
      name: roll-{ca}-acme-account
    externalAccountBinding:
      keyID: {key_id}
      keySecretRef:
        name: roll-{ca}-eab
        key: secret
    solvers:
      - http01:
          ingress:
            ingressClassName: nginx"
    )
}

/// A CA's id from its id or its name.
/// CAs' ids from their ids or names, listing the project's CAs once.
async fn ca_ids(c: &Client<'_>, names: &[String]) -> anyhow::Result<Vec<String>> {
    let list = c.call(Method::GET, &format!("{}/cas", c.base()), None).await?;
    names
        .iter()
        .map(|id| list.as_array().into_iter().flatten().find(|a| a["id"] == id.as_str() || a["name"] == id.as_str()).map(|a| s(&a["id"]).to_string()).ok_or_else(|| anyhow::anyhow!("no CA {id}")))
        .collect()
}

async fn ca_id(c: &Client<'_>, id: &str) -> anyhow::Result<String> {
    let list = c.call(Method::GET, &format!("{}/cas", c.base()), None).await?;
    let ca = list.as_array().into_iter().flatten().find(|a| a["id"] == id || a["name"] == id).ok_or_else(|| anyhow::anyhow!("no CA {id}"))?;
    Ok(s(&ca["id"]).to_string())
}

/// An SSH CA's or CA's id from its id or its name (`kind`: `ssh-cas` or `cas`).
async fn ca_named(c: &Client<'_>, id: &str, kind: &str) -> anyhow::Result<String> {
    let list = c.call(Method::GET, &format!("{}/{kind}", c.base()), None).await?;
    let ca = list.as_array().into_iter().flatten().find(|a| a["id"] == id || a["name"] == id).ok_or_else(|| anyhow::anyhow!("no CA {id}"))?;
    Ok(s(&ca["id"]).to_string())
}

/// A public key line from `path` (or `<path>.pub` when given a private key's path), and the file
/// it came from. Anything that isn't one public key line is refused before it can leave the
/// machine: a private key never goes to roll.
fn read_public_key(path: &str) -> anyhow::Result<(String, std::path::PathBuf)> {
    let mut file = std::path::PathBuf::from(path);
    if !path.ends_with(".pub") {
        let public = std::path::PathBuf::from(format!("{path}.pub"));
        if public.exists() {
            file = public;
        }
    }
    let text = std::fs::read_to_string(&file).with_context(|| format!("reading {}", file.display()))?;
    Ok((public_line(&text, &file.display().to_string())?, file))
}

fn public_line(text: &str, from: &str) -> anyhow::Result<String> {
    let line = text.trim();
    let kind = line.split_whitespace().next().unwrap_or_default();
    let known = ["ssh-ed25519", "ssh-rsa", "ecdsa-sha2-nistp256", "ecdsa-sha2-nistp384", "ecdsa-sha2-nistp521"].contains(&kind);
    if line.contains("PRIVATE KEY") || !known || line.lines().count() != 1 {
        bail!("{from} isn't a public key line (ssh-ed25519 AAAA…): give the .pub file; a private key never goes to roll");
    }
    Ok(line.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_private_key_never_leaves_the_machine() {
        let private = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA\n-----END OPENSSH PRIVATE KEY-----\n";
        assert!(super::public_line(private, "id_ed25519").is_err());
        assert!(super::public_line("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA me@laptop\n", "id_ed25519.pub").is_ok());
    }
}

/// Sign or HMAC stdin's bytes with a transit key; the answer's `field`.
/// `transit rewrap`: stdin's ciphertexts in batches (1,000 items and 3 MiB at most each, under the
/// route's limits), each answered on its own line.
async fn transit_rewrap(c: &Client<'_>, name: &str, context: Option<String>, json_out: bool) -> anyhow::Result<()> {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).context("reading stdin")?;
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        bail!("no ciphertext on stdin (one per line)");
    }
    let mut answers: Vec<Value> = Vec::with_capacity(lines.len());
    let mut batch: Vec<&str> = vec![];
    let mut bytes = 0;
    let mut send = async |batch: &mut Vec<&str>| -> anyhow::Result<()> {
        let items: Vec<Value> = batch.iter().map(|ct| json!({ "ciphertext": ct, "context": context })).collect();
        let v = c.call(Method::POST, &format!("{}/transit/{}/rewrap", c.base(), enc(name)), Some(json!({ "items": items }))).await?;
        answers.extend(v["items"].as_array().cloned().unwrap_or_default());
        batch.clear();
        Ok(())
    };
    for ct in lines {
        if batch.len() == 1000 || (!batch.is_empty() && bytes + ct.len() > 3 << 20) {
            send(&mut batch).await?;
            bytes = 0;
        }
        bytes += ct.len();
        batch.push(ct);
    }
    send(&mut batch).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&Value::Array(answers))?);
        return Ok(());
    }
    let mut failed = 0;
    for (n, a) in answers.iter().enumerate() {
        match a["ciphertext"].as_str() {
            Some(ct) => println!("{ct}"),
            None => {
                failed += 1;
                println!();
                eprintln!("line {}: {}", n + 1, s(&a["error"]));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} of {} didn't rewrap", answers.len());
    }
    Ok(())
}

/// `roll secrets rotators …` (docs/secrets.md, "Rotators").
async fn rotators(c: &Client<'_>, cmd: RotatorsCmd, json_out: bool) -> anyhow::Result<()> {
    let print = |v: &Value| -> anyhow::Result<()> {
        println!("{}", serde_json::to_string_pretty(v)?);
        Ok(())
    };
    let url_from_stdin = || -> anyhow::Result<String> {
        let url = read_secret("The rotator's URL", false)?;
        let url = url.trim().to_string();
        if url.is_empty() {
            bail!("no URL on stdin");
        }
        Ok(url)
    };
    let id_of = async |id: &str| -> anyhow::Result<String> {
        let list = c.call(Method::GET, &format!("{}/rotators", c.base()), None).await?;
        let r = list.as_array().into_iter().flatten().find(|r| r["id"] == id || r["name"] == id).ok_or_else(|| anyhow::anyhow!("no rotator {id}"))?;
        Ok(s(&r["id"]).to_string())
    };
    let shown_once = |v: &Value, what: &str| {
        println!("{}", s(&v["secret"]));
        eprintln!("{what} {} ({}), calling {}. That's its signing secret, shown this once: put it in the endpoint.", s(&v["name"]), s(&v["id"]), s(&v["host"]));
    };
    match cmd {
        RotatorsCmd::Ls => {
            let v = c.call(Method::GET, &format!("{}/rotators", c.base()), None).await?;
            if json_out {
                return print(&v);
            }
            for r in v.as_array().into_iter().flatten() {
                let tested = if r["test"] == true { "  (tests each value)" } else { "" };
                println!("{}  {:<20} {}  by {}{tested}", s(&r["id"]), s(&r["name"]), s(&r["host"]), s(&r["created_by"]));
            }
        }
        RotatorsCmd::Add { name, test } => {
            let url = url_from_stdin()?;
            let v = c.call(Method::POST, &format!("{}/rotators", c.base()), Some(json!({ "name": name, "url": url, "test": test }))).await?;
            if json_out {
                return print(&v);
            }
            shown_once(&v, "Added");
            eprintln!("Link a key to it (kind rotator, mode managed) and roll asks it for each new value.");
        }
        RotatorsCmd::Update { id, name, url, test } => {
            if name.is_none() && !url && test.is_none() {
                bail!("nothing to change: --name NAME, --test true|false, or --url with the new URL on stdin");
            }
            let mut body = json!({});
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            if let Some(t) = test {
                body["test"] = json!(t);
            }
            if url {
                body["url"] = json!(url_from_stdin()?);
            }
            let v = c.call(Method::PATCH, &format!("{}/rotators/{}", c.base(), enc(&id_of(&id).await?)), Some(body)).await?;
            if json_out {
                return print(&v);
            }
            let tested = if v["test"] == true { ", testing each value it issues" } else { "" };
            println!("{} ({}) calls {}, made by {}{tested}", s(&v["name"]), s(&v["id"]), s(&v["host"]), s(&v["created_by"]));
        }
        RotatorsCmd::Rotate { id } => {
            let v = c.call(Method::POST, &format!("{}/rotators/{}/rotate-secret", c.base(), enc(&id_of(&id).await?)), None).await?;
            if json_out {
                return print(&v);
            }
            shown_once(&v, "Rotated the signing secret of");
        }
        RotatorsCmd::Rm { id } => {
            c.call(Method::DELETE, &format!("{}/rotators/{}", c.base(), enc(&id_of(&id).await?)), None).await?;
            println!("Removed {id}");
        }
    }
    Ok(())
}

/// Seconds as people say them: 30 days, 24 hours.
fn period(s: u64) -> String {
    let (n, unit) = if s.is_multiple_of(86_400) { (s / 86_400, "day") } else if s.is_multiple_of(3600) { (s / 3600, "hour") } else if s.is_multiple_of(60) { (s / 60, "minute") } else { (s, "second") };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

async fn transit_stdin(c: &Client<'_>, name: &str, route: &str, field: &str) -> anyhow::Result<String> {
    use base64::Engine;
    use std::io::Read;
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).context("reading stdin")?;
    let v = c.call(Method::POST, &format!("{}/transit/{}/{route}", c.base(), enc(name)), Some(json!({ "input": base64::engine::general_purpose::STANDARD.encode(&input) }))).await?;
    Ok(s(&v[field]).to_string())
}

/// The user's `aws` CLI's JSON (errors name the command, never its output).
async fn aws(args: &[&str]) -> anyhow::Result<Value> {
    crate::managers::aws(args).await
}

/// A Secrets Manager secret as keys: a JSON object's fields as they are; anything else one key
/// named after the secret's last segment (`prod/app/db-url` → `DB_URL`).
fn aws_entries(name: &str, prefix: &str, text: &str) -> Vec<(String, String)> {
    if let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(text) {
        return fields.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect();
    }
    let last = name.strip_prefix(prefix).unwrap_or(name).rsplit('/').next().unwrap_or(name);
    vec![(crate::managers::upper_key(last), text.to_string())]
}

/// Vault answered with this status (matched by the status, never by an error's text).
#[derive(Debug)]
struct VaultRefused(reqwest::StatusCode);

impl std::fmt::Display for VaultRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Vault answered {}", self.0)
    }
}

impl std::error::Error for VaultRefused {}

/// Every secret of a Vault KV v2 tree under `mount/path`, by the folder it goes to (its path
/// under `path`; the secret at `path` itself goes to `""`). At most 500 secrets, 8 levels.
async fn vault_tree(source: &str) -> anyhow::Result<Vec<(String, serde_json::Map<String, Value>)>> {
    let (mount, base) = source.split_once('/').map(|(m, p)| (m.to_string(), p.trim_matches('/').to_string())).unwrap_or((source.to_string(), String::new()));
    let addr = std::env::var("VAULT_ADDR").context("set VAULT_ADDR")?;
    let token = std::env::var("VAULT_TOKEN").context("set VAULT_TOKEN")?;
    let http = crate::http().timeout(std::time::Duration::from_secs(30)).build()?;
    let url = |kind: &str, p: &str| format!("{}/v1/{mount}/{kind}/{}", addr.trim_end_matches('/'), p.trim_matches('/'));
    let segment = |s: &str| !s.is_empty() && s.len() <= 64 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    // An answer read whole, up to 4 MiB; `None` for a 404 (nothing there). Anything else stops
    // it: a secret the token can't read must not be left out unsaid.
    let fetch = |req: reqwest::RequestBuilder, what: String| async move {
        let mut res = req.send().await.with_context(|| what.clone())?;
        if res.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok::<_, anyhow::Error>(None);
        }
        if !res.status().is_success() {
            return Err(anyhow::Error::new(VaultRefused(res.status())).context(format!("{what}: {} (the token needs read and list on it)", res.status())));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.with_context(|| what.clone())? {
            anyhow::ensure!(body.len() + chunk.len() <= 4 << 20, "{what}: the answer is over 4 MiB");
            body.extend_from_slice(&chunk);
        }
        Ok(Some(serde_json::from_slice::<Value>(&body).with_context(|| format!("{what}: not JSON"))?))
    };
    let mut out = vec![];
    let mut visits = 0usize;
    // (path under the mount, folder under the source, depth, a secret to read, a folder to list).
    // Vault lists a secret as `name` and a folder as `name/`: each is read only as what it is,
    // so a token with read on `app/*` but not on `app` itself still imports `app/…`.
    let mut queue = vec![(base.clone(), String::new(), 0usize, true, true)];
    while let Some((at, folder, depth, secret, listed)) = queue.pop() {
        visits += 1;
        anyhow::ensure!(visits <= 2_000, "vault {mount}/{base}: more than 2,000 paths; import it in parts");
        if secret {
            let read = fetch(http.get(url("data", &at)).header("x-vault-token", &token), format!("vault {mount}/{at}")).await;
            // The source itself may be only a folder the token can't read as a secret.
            let read = match read {
                Err(e) if at == base && e.downcast_ref::<VaultRefused>().is_some_and(|r| r.0 == reqwest::StatusCode::FORBIDDEN) => {
                    eprintln!("vault {mount}/{at}: not readable as a secret itself, its folders only");
                    None
                }
                other => other?,
            };
            if let Some(v) = read {
                let fields: serde_json::Map<String, Value> = v["data"]["data"].as_object().into_iter().flatten().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k.clone(), Value::String(x.as_str().map(String::from).unwrap_or_else(|| x.to_string())))).collect();
                if !fields.is_empty() {
                    out.push((folder.clone(), fields));
                }
            }
        }
        if !listed {
            continue;
        }
        let Some(v) = fetch(http.request(reqwest::Method::from_bytes(b"LIST").expect("LIST"), url("metadata", &at)).header("x-vault-token", &token), format!("vault {mount}/{at} (list)")).await? else {
            continue;
        };
        for k in v["data"]["keys"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let name = k.trim_end_matches('/');
            anyhow::ensure!(segment(name), "vault {mount}/{at}/{name}: a roll folder is letters, digits, _ and - (rename it, or import it alone)");
            anyhow::ensure!(depth < 8 && out.len() + queue.len() < 500, "vault {mount}/{base}: more than 500 secrets or 8 levels; import it in parts");
            let child_at = if at.is_empty() { name.to_string() } else { format!("{at}/{name}") };
            let child_folder = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
            let is_folder = k.ends_with('/');
            queue.push((child_at, child_folder, depth + 1, !is_folder, is_folder));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

#[cfg(test)]
mod migrate_tests {
    #[test]
    fn an_aws_secret_becomes_keys() {
        assert_eq!(super::aws_entries("prod/app/db", "prod/app/", "{\"DB_USER\":\"app\",\"DB_PORT\":5432}"), [("DB_PORT".to_string(), "5432".to_string()), ("DB_USER".to_string(), "app".to_string())]);
        assert_eq!(super::aws_entries("prod/app/stripe-key", "prod/app/", "sk_live_x"), [("STRIPE_KEY".to_string(), "sk_live_x".to_string())]);
    }
}

#[cfg(test)]
mod relogin_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// A long-running workload's login renews itself before it ends, with the OIDC token as the
    /// file holds it then (Kubernetes rotates it); a failed login keeps the current token while it
    /// lasts; a 401 logs in again at once.
    #[tokio::test]
    async fn an_identity_login_renews_itself_and_survives_a_failed_login() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let (down, refuse) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(String::new())));
        let (s, d, f) = (seen.clone(), down.clone(), refuse.clone());
        let router = axum::Router::new()
            .route(
                "/v1/secrets/login",
                axum::routing::post(move |axum::Json(b): axum::Json<Value>| async move {
                    if d.load(Ordering::SeqCst) {
                        return (axum::http::StatusCode::BAD_GATEWAY, axum::Json(json!({ "error": "down" })));
                    }
                    let mut s = s.lock().unwrap();
                    s.push(b["token"].as_str().unwrap_or_default().to_string());
                    (axum::http::StatusCode::OK, axum::Json(json!({ "token": format!("rlt_{}", s.len()), "expires_at": now_ms() + 3_600_000 })))
                }),
            )
            .route(
                "/v1/echo",
                axum::routing::get(move |h: axum::http::HeaderMap| async move {
                    let auth = h["authorization"].to_str().unwrap().to_string();
                    if *f.lock().unwrap() == auth {
                        return (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({ "error": "unknown token" })));
                    }
                    (axum::http::StatusCode::OK, axum::Json(json!({ "auth": auth })))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("token");
        std::fs::write(&file, "jwt-1\n").unwrap();
        // SAFETY: only this test reads ROLL_OIDC_TOKEN_FILE.
        unsafe { std::env::set_var("ROLL_OIDC_TOKEN_FILE", &file) };
        let anon = Api { base, http: crate::http().build().expect("an HTTP client"), key: None, headers: vec![], login: None };
        let login = Arc::new(Relogin::new(&anon, "idn_1").await.unwrap());
        let api = Api { key: Some(login.first.clone()), login: Some(login.clone()), ..anon };
        let auth = |v: Value| v["auth"].as_str().unwrap().to_string();
        let due = || async { login.held.lock().await.renew = std::time::Instant::now() };

        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_1");
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_1", "not yet");
        std::fs::write(&file, "jwt-2\n").unwrap();
        due().await;
        // Renewed in the background: this request goes on with the current token, the next has the new one.
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_1");
        login.settle().await;
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_2");
        // roll is down when it's time to renew: the current token goes on.
        down.store(true, Ordering::SeqCst);
        due().await;
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_2");
        login.settle().await;
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_2");
        // A 401 (its clock ran ahead): logs in again and the request goes through.
        down.store(false, Ordering::SeqCst);
        *refuse.lock().unwrap() = "Bearer rlt_2".into();
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_3");
        assert_eq!(*seen.lock().unwrap(), ["jwt-1", "jwt-2", "jwt-2"]);
        // Started through an outage (`roll run --fallback`): no login yet. While roll is down a
        // request is no answer (so the fallback is used), and the first one it answers logs in.
        let later = Arc::new(Relogin::pending("idn_1"));
        let api = Api { base: api.base.clone(), http: crate::http().build().expect("an HTTP client"), key: None, headers: vec![], login: Some(later) };
        down.store(true, Ordering::SeqCst);
        assert!(no_answer(&api.get("/v1/echo").await.unwrap_err()));
        down.store(false, Ordering::SeqCst);
        assert_eq!(auth(api.get("/v1/echo").await.unwrap()), "Bearer rlt_4");
    }
}

/// `roll secrets gateways up`: the gateway's loop (roll-gateway's agent) until its credential
/// stops working. Log lines go to stderr; never the token or a stream's bytes.
async fn gateway_up(api: &Api, gateway: String, allow: Vec<String>, allow_file: Option<std::path::PathBuf>, token_file: Option<std::path::PathBuf>, identity: Option<String>, oidc_token_file: Option<std::path::PathBuf>) -> anyhow::Result<()> {
    use roll_gateway::agent::{Agent, Auth};
    let mut entries = allow;
    if let Some(f) = &allow_file {
        entries.extend(std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?.lines().map(str::to_string));
    }
    let allow = roll_gateway::allow::AllowList::parse(entries.iter().map(String::as_str)).map_err(|e| anyhow::anyhow!(e))?;
    let auth = match (identity, oidc_token_file, token_file) {
        (Some(identity), Some(oidc_file), _) => Auth::Identity { identity, oidc_file },
        (_, _, Some(f)) => Auth::Token(std::fs::read_to_string(&f).with_context(|| format!("reading {}", f.display()))?.trim().to_string()),
        _ => Auth::Token(std::env::var("ROLL_GATEWAY_TOKEN").ok().filter(|t| !t.trim().is_empty()).map(|t| t.trim().to_string()).context("give the gateway's token in ROLL_GATEWAY_TOKEN or --token-file, or --identity with --oidc-token-file")?),
    };
    eprintln!("roll gateway {gateway}: allowing {}", allow.entries().join(", "));
    let log = std::sync::Arc::new(|line: &str| eprintln!("{} {line}", chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")));
    let agent = Agent { url: api.base.clone(), gateway, auth, allow, version: env!("CARGO_PKG_VERSION").to_string(), log };
    tokio::select! {
        r = roll_gateway::agent::run(agent) => r.map_err(|e| anyhow::anyhow!(e)),
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}
