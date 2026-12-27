//! `roll token …` and `roll mcp …`: scoped tokens, approvals and connecting MCP clients
//! (docs/permissions.md, docs/mcp.md), and the parts of `roll access …` that read and change
//! access (who-can, policy, audit, sinks; their old names under `token` and `mcp` still work).

use crate::mcp_upstream::line;
use crate::{Api, ago, s};
use anyhow::{Context, bail};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum Token {
    /// Create a scoped token from a preset, rules of your own, or both. The token is shown once.
    ///
    /// Examples:
    ///   roll token create ci --preset read-only --expires 90d
    ///   roll token create agent --preset project --project prj_x4k9…
    ///   roll token create migrate --product postgres --resource prj_ab… --allow read,write --ask delete
    Create(Box<Create>),
    /// List tokens and OAuth connections, newest first.
    ///   roll token list --product secrets --resource prj_x4k9…   (the ones made for it)
    ///   roll token list --workloads                               (workloads' tokens for minutes)
    ///   roll token list --pending                                 (people's, waiting for an admin)
    #[command(alias = "ls")]
    List {
        /// Only tokens with a rule on this product by name.
        #[arg(long)]
        product: Option<String>,
        /// With --product: only those whose rule names this resource (an id or project).
        #[arg(long, requires = "product")]
        resource: Option<String>,
        /// Workload tokens instead (a CI job's, for minutes).
        #[arg(long, conflicts_with_all = ["product", "resource"])]
        workloads: bool,
        /// Only people's tokens waiting for an admin's approval (the policy's approve_people).
        #[arg(long, conflicts_with = "workloads")]
        pending: bool,
        /// Only those whose name, id or hint holds this.
        #[arg(long)]
        search: Option<String>,
        /// Only this person's (usr_…).
        #[arg(long)]
        user: Option<String>,
        /// live, suspended, revoked or expired; several joined by commas.
        #[arg(long)]
        status: Option<String>,
        /// Only the token with this hint (rlt_…a1b2, as lists show it).
        #[arg(long)]
        hint: Option<String>,
        /// Rows a page (500 unless given, at most 1000).
        #[arg(long)]
        limit: Option<usize>,
        /// Every page, not only the first.
        #[arg(long)]
        all: bool,
        /// The page after this one (the cursor a page ends with).
        #[arg(long, conflicts_with = "all")]
        after: Option<String>,
    },
    /// Show a token's rules, expiry and last use.
    Show { id: String },
    /// What an agent connected with a token is offered over MCP: its tools (those that change
    /// things marked), prompts, and what the list costs an agent's context.
    Tools { id: String },
    /// Revoke a token or connection: every request with it fails from now on.
    Revoke { id: String },
    /// Let a person's pending token work (an admin's; the person is mailed).
    Approve { id: String },
    /// Refuse a person's pending token: it's revoked, and they're mailed.
    Deny { id: String },
    /// Stop a token now, keeping everything: refused (401 suspended) until it's resumed. An
    /// admin's, or its owner's or sponsor's.
    Suspend {
        id: String,
        /// Why, for whoever resumes it.
        #[arg(long)]
        note: Option<String>,
    },
    /// Let a suspended token work again (an admin; its owner or sponsor for a person's suspension,
    /// its sponsor after a missed review).
    Resume { id: String },
    /// Name the person who answers for a token no person owns (an admin's): `usr_…`, someone who
    /// can sign in. Resumes one suspended because its sponsor was offboarded.
    Sponsor { id: String, sponsor: String },
    /// Confirm, as its sponsor, that a token still needs what it has (an access review): the
    /// clock starts again, and one suspended for a missed review works again.
    Confirm { id: String },
    /// A new secret for a token, with the same rules; the old one stops working at once.
    Rotate {
        id: String,
        /// The old secret keeps working this long (1h, 2d; at most 7d) while deployments switch.
        #[arg(long)]
        keep_old: Option<String>,
    },
    /// Change a token: its name, expiry, addresses, or (with --preset/--allow/--ask) its rules.
    Edit(Box<Edit>),
    /// Its rules narrowed to the actions and resources its requests used (never wider); `--apply`
    /// makes them its rules.
    ///
    /// Examples:
    ///   roll token tighten tok_…            what it would keep
    ///   roll token tighten tok_… --apply    keep only that
    Tighten {
        id: String,
        /// Days of activity to go by (1-90).
        #[arg(long, default_value_t = 30)]
        days: u32,
        #[arg(long)]
        apply: bool,
    },
    /// Take back what an approval allowed a token for a while (`roll token show` lists them).
    TakeBack { id: String, approval: String },
    /// Ask a person, with the token you're using (ROLL_TOKEN), for one more rule for a while,
    /// saying why; `--wait` waits for the decision.
    ///
    /// Example:
    ///   roll token request --product postgres --allow delete --resource prj_ab… --for 1h \
    ///     --reason "drop the scratch database" --wait
    Request {
        #[arg(long)]
        product: String,
        /// One action: read, write, delete, reveal, deploy or admin.
        #[arg(long)]
        allow: String,
        /// One resource (every resource of the product when left out).
        #[arg(long)]
        resource: Option<String>,
        #[arg(long)]
        environment: Option<String>,
        /// 15m, 1h, 8h or 1d.
        #[arg(long = "for", default_value = "1h")]
        for_: String,
        /// Why: the person deciding reads it.
        #[arg(long)]
        reason: String,
        /// Wait (up to 10 minutes) until a person decides.
        #[arg(long)]
        wait: bool,
    },
    /// Which tokens need attention and why (admin over everything, never expiring, unused,
    /// narrower than their rules, roaming), each with its fix.
    Checkup,
    /// The old name of `roll access who-can`.
    #[command(hide = true)]
    WhoCan(WhoCan),
    /// Run a file of assertions about what tokens may do (YAML): each test names a token (`self`,
    /// a `tok_…` id, or rules under `tokens:` nobody made yet), a request and the decision
    /// expected (allow, ask or deny). roll decides each without running it; any that differs
    /// exits 1, so a change that grants too much fails in CI.
    ///
    /// Example:
    ///   roll token test access-tests.yaml
    Test {
        /// The file of tests (docs/permissions.md, "Testing access as code").
        file: std::path::PathBuf,
    },
    /// Which credential this CLI uses and where it came from (`ROLL_TOKEN`, `ROLL_ADMIN_TOKEN`,
    /// `roll login`), what it may do, and any other credential set that loses to it.
    Whoami,
    /// A narrower child of the token you use (ROLL_TOKEN or `roll login`) for a sub-agent: rules
    /// within its own, for an hour at most and never past it (RFC 8693 token exchange). The child
    /// token goes to stdout, once; revoking yours revokes it.
    ///
    /// Example:
    ///   SUB=$(roll token narrow --rules '[{"product":"code","resources":[{"id":"acme/site"}],"actions":{"read":"allow"}}]' --minutes 20)
    Narrow {
        /// The child's rules: a file, or the JSON itself (a list of rules, as `roll token show
        /// --json` prints them).
        #[arg(long)]
        rules: String,
        /// How long it lives (1-60; at most what's left of yours).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=60))]
        minutes: Option<u32>,
        /// Its name (default: yours, narrowed).
        #[arg(long)]
        name: Option<String>,
    },
    /// The products, actions and presets the builder offers.
    Presets,
    /// Machine clients: automation with no person (CI, a scheduled agent) that trades a JWT it
    /// signed with its key, or a secret, for an hour's token its rules bound (OAuth client
    /// credentials). The operator's, or, signed in, a person's own acting as them.
    #[command(subcommand)]
    Client(MachineCmd),
    /// Enterprise sign-in (SEP-990, ID-JAG): the identity providers roll trusts to vouch for
    /// their people, and the apps they may sign people in to. Nothing to show them.
    ///
    /// Examples:
    ///   roll token enterprise trust https://acme.okta.com --name Okta --domain acme.com
    ///   roll token enterprise app create Claude --product code,workspace --allow read,write
    Enterprise {
        #[command(subcommand)]
        what: Option<EnterpriseCmd>,
    },
    /// The old name of `roll access policy`.
    #[command(hide = true)]
    Policy(Box<AccessPolicy>),
}

/// Who can do an action on a resource: every token, connection, machine client, enterprise
/// app, workload and person whose rules reach it (allow, or ask), with the rule or the project
/// role that gives it. An admin's; anyone else sees only their own.
///
/// Examples:
///   roll access who-can postgres prj_ab… delete
///   roll access who-can secrets prj_x4k9… reveal --environment production
#[derive(Args)]
pub struct WhoCan {
    product: String,
    /// The product's own id (`owner/repo` for code, `queue:emails` for tasks).
    resource: String,
    /// read, write, delete, reveal, deploy, admin or scan.
    action: String,
    /// Part of it: search's indices, secrets' encryption keys, an MCP upstream's tools.
    #[arg(long)]
    index: Option<String>,
    /// The environment (secrets', apps').
    #[arg(long)]
    environment: Option<String>,
}

/// roll's rules for every token: `--max-days 90`, `--require-expiry`, `--no-limit`,
/// `--max-idle-days 60` (`0` for no idle limit), `--max-rate-per-minute 600` and
/// `--max-tokens-per-person 20` (caps per person; `0` for none), `--approval-rule secrets:reveal@production=2`
/// (what needs several approvers), `--unusual ask` (a token's unusual request asks a person);
/// nothing to show them.
#[derive(Args)]
pub struct AccessPolicy {
    #[arg(long)]
    max_days: Option<u32>,
    #[arg(long)]
    require_expiry: Option<bool>,
    #[arg(long, conflicts_with = "max_days")]
    no_limit: bool,
    /// Tokens unused this many days stop working (0: no limit).
    #[arg(long)]
    max_idle_days: Option<u32>,
    /// The most requests a minute a token made or changed from now on may make (0: no cap).
    #[arg(long)]
    max_rate_per_minute: Option<u32>,
    /// The most live tokens and connections one person holds, 1 to 100 (0: roll's own 100).
    #[arg(long)]
    max_tokens_per_person: Option<u32>,
    /// Add a rule asking several people to approve: `product[:action][@env,…]=N[/approver,…]`,
    /// e.g. `secrets:reveal@production=2` or `postgres:delete=2/usr_a,usr_b`. Repeatable.
    #[arg(long = "approval-rule", value_parser = approval_rule)]
    approval_rules: Vec<Value>,
    /// Remove every approval rule (one person decides each request again).
    #[arg(long, conflicts_with = "approval_rules")]
    no_approval_rules: bool,
    /// A token's unusual request (its first use in 30 days of a product, an action or an
    /// upstream tool, or a spike against its own month): `alert` (the default) or `ask`, which
    /// also asks a person first.
    #[arg(long, value_parser = ["alert", "ask"])]
    unusual: Option<String>,
}

/// `--approver` values: chat ids, and the roll accounts of those given as `U…=usr_…`.
fn chat_approvers(given: &[String]) -> (Vec<String>, std::collections::BTreeMap<String, String>) {
    let mut ids = Vec::new();
    let mut people = std::collections::BTreeMap::new();
    for a in given {
        let (id, user) = a.split_once('=').map_or((a.as_str(), None), |(i, u)| (i, Some(u)));
        let id = id.trim().trim_start_matches('@').to_string();
        if let Some(u) = user {
            people.insert(id.clone(), u.trim().to_string());
        }
        ids.push(id);
    }
    (ids, people)
}

/// `product[:action][@env,…]=N[/approver,…]` as a policy approval rule.
fn approval_rule(s: &str) -> Result<Value, String> {
    let bad = || format!("{s:?}: product[:action][@env,…]=N[/approver,…], e.g. secrets:reveal@production=2");
    let (what, rest) = s.split_once('=').ok_or_else(bad)?;
    let (n, approvers) = rest.split_once('/').map_or((rest, None), |(n, a)| (n, Some(a)));
    let approvals: u8 = n.trim().parse().map_err(|_| bad())?;
    let (what, envs) = what.split_once('@').map_or((what, None), |(w, e)| (w, Some(e)));
    let (product, action) = what.split_once(':').map_or((what, None), |(p, a)| (p, Some(a)));
    if product.trim().is_empty() {
        return Err(bad());
    }
    let list = |l: &str| l.split(',').map(str::trim).filter(|x| !x.is_empty()).map(String::from).collect::<Vec<_>>();
    let mut rule = json!({ "product": product.trim(), "approvals": approvals });
    if let Some(a) = action {
        rule["actions"] = json!(list(a));
    }
    if let Some(e) = envs {
        rule["environments"] = json!(list(e));
    }
    if let Some(a) = approvers {
        rule["approvers"] = json!(list(a));
    }
    Ok(rule)
}

#[derive(Args)]
pub struct Create {
    /// A name you'll recognise it by ("ci", "cursor on my laptop").
    name: String,
    #[command(flatten)]
    rules: RuleArgs,
    /// Lifetime: 30d, 12h, 90m, or never (default 30d); from its start with --starts.
    #[arg(long, default_value = "30d")]
    expires: String,
    /// It works only from this far on (2h, 1d): refused until then.
    #[arg(long)]
    starts: Option<String>,
    /// Addresses it may be used from (CIDRs), repeatable.
    #[arg(long = "ip", value_delimiter = ',')]
    ip_allow: Vec<String>,
    /// Requests a minute it may make (per node; over it, 429 with Retry-After).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    rate: Option<u32>,
    /// What the rules don't allow asks you instead of being refused.
    #[arg(long)]
    ask_otherwise: bool,
}

#[derive(Subcommand)]
pub enum MachineCmd {
    /// Make a machine client with rules, as a token has. With --public-key it proves itself with
    /// JWTs its private key signs (nothing secret is kept); without, roll makes a secret, shown once.
    ///
    /// Examples:
    ///   roll token client create nightly --preset read-only --public-key ci.pub.pem
    ///   roll token client create deploy --product apps --allow read,deploy --expires 90d
    Create(Box<ClientCreate>),
    /// List machine clients, newest first.
    #[command(alias = "ls")]
    List,
    /// Revoke a machine client: its tokens stop working at once, and it gets no more.
    Revoke { id: String },
    /// A new credential for a machine client, keeping its id and rules: a new key with
    /// --public-key, CI's own identity with --github, --gitlab or --issuer, else a new secret
    /// (shown once). The old one stops now, with the tokens it
    /// got, unless --keep-old keeps it working while the automation moves over.
    ///
    /// Examples:
    ///   roll token client rotate mcl_… --keep-old 1h
    ///   roll token client rotate mcl_… --public-key ci-2026.pub.pem
    ///   roll token client rotate mcl_… --github acme/web --ref refs/heads/main   (CI's own identity)
    Rotate(Box<ClientRotate>),
}

#[derive(Subcommand)]
pub enum EnterpriseCmd {
    /// Trust an identity provider (its issuer, an https URL); again to change how it's set up.
    Trust {
        issuer: String,
        /// What people call it ("Okta").
        #[arg(long)]
        name: Option<String>,
        /// Its keys pinned (a JWKS file), for a provider roll can't reach.
        #[arg(long)]
        jwks: Option<std::path::PathBuf>,
        /// How a person is found: by their verified email (default), or by `aud_sub` naming
        /// their roll account.
        #[arg(long = "match", value_parser = ["email", "aud_sub"], default_value = "email")]
        matching: String,
        /// An email domain it vouches for (acme.com); repeat for more. Email matching needs one.
        #[arg(long = "domain")]
        domains: Vec<String>,
        /// Let it sign in roll's admins too (they act as the operator).
        #[arg(long)]
        admins: bool,
        /// A multi-tenant issuer's one tenant roll trusts (its assertions' `tenant` claim).
        #[arg(long)]
        tenant: Option<String>,
        /// The SSO connection that is this same provider (`sso_…`, on the account page's single sign-on): it vouches
        /// for the domains a DNS record proved for that connection, instead of `--domain`.
        #[arg(long, conflicts_with = "domains")]
        sso: Option<String>,
    },
    /// Stop trusting an identity provider: no new sign-ins from it.
    Untrust { issuer: String },
    /// The apps an identity provider may sign people in to.
    #[command(subcommand)]
    App(EnterpriseAppCmd),
}

#[derive(Subcommand)]
pub enum EnterpriseAppCmd {
    /// Register an app (its client id is what the provider puts in an assertion): with
    /// --public-key it signs its client assertions; without, roll makes a secret, shown once.
    /// With --claude (or --metadata) it's a client that names itself by its Client ID Metadata
    /// Documents and signs with their keys (Claude's auto-connect): roll holds no credential of it.
    Create {
        name: String,
        #[command(flatten)]
        rules: RuleArgs,
        /// Its public key: a PEM file (Ed25519 or P-256) or a JWK.
        #[arg(long, conflicts_with_all = ["metadata", "claude"])]
        public_key: Option<std::path::PathBuf>,
        /// A Client ID Metadata Document URL it presents as its client id (repeatable).
        #[arg(long)]
        metadata: Vec<String>,
        /// Claude's: its public client and its `/confidential_client`.
        #[arg(long)]
        claude: bool,
        /// A trusted provider (its issuer) that may vouch for such an app besides Claude's own
        /// issuer: an identity provider running Claude's auto-connect (repeatable).
        #[arg(long = "issuer")]
        issuers: Vec<String>,
    },
    /// Change an app's name or rules: its people's connections take the new rules at once.
    Update {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        rules: RuleArgs,
    },
    /// A new credential for an app, keeping its client id and its people's connections: with
    /// --public-key a key, without a new secret (shown once). The old secret stops now with the
    /// tokens it got, unless --keep-old keeps it working while the app moves over. A leaked app
    /// signs in again from here.
    Rotate {
        id: String,
        /// Its new public key: a PEM file (Ed25519 or P-256) or a JWK.
        #[arg(long)]
        public_key: Option<std::path::PathBuf>,
        /// The old secret keeps working this long (1h, 2d; at most 7d).
        #[arg(long)]
        keep_old: Option<String>,
    },
    /// Remove an app: every person's connection to it is revoked.
    Remove { id: String },
}

/// CI's own identity as a machine client's credential (`create` and `rotate`): GitHub Actions,
/// GitLab CI, or any issuer.
#[derive(Args)]
pub struct IdentityArgs {
    /// Trust this repository's GitHub Actions instead: its jobs sign in with their own OIDC token
    /// (`permissions: id-token: write`), so nothing is stored in GitHub (owner/repo).
    #[arg(long, conflicts_with_all = ["gitlab", "issuer"])]
    github: Option<String>,
    /// Trust this GitLab.com project's CI jobs instead (`id_tokens`), so nothing is stored in
    /// GitLab (group/project, subgroups too).
    #[arg(long, conflicts_with = "issuer")]
    gitlab: Option<String>,
    /// Trust any CI system's OIDC tokens instead (Buildkite, CircleCI, Terraform Cloud, a
    /// cluster's own): its issuer URL, the token's `iss`. With --subject.
    #[arg(long, requires = "subject")]
    issuer: Option<String>,
    /// With --issuer: the token's `sub`, or a pattern of it with `*` (a shared issuer's must name
    /// one tenant: Buildkite's `organization:acme:…`).
    #[arg(long, requires = "issuer")]
    subject: Option<String>,
    /// With --issuer: another claim the token must carry, `name=value` (`*` patterns too);
    /// repeatable.
    #[arg(long = "claim", requires = "issuer")]
    claims: Vec<String>,
    /// With --issuer: the audience its tokens are minted for (default roll's API URL).
    #[arg(long, requires = "issuer")]
    audience: Option<String>,
    /// With --issuer: the issuer's keys, pinned, for one roll can't reach (a JWKS file:
    /// `kubectl get --raw /openid/v1/jwks`).
    #[arg(long, requires = "issuer")]
    jwks: Option<std::path::PathBuf>,
    /// With --github or --gitlab: only jobs on this ref (GitHub: refs/heads/main; GitLab: the
    /// branch, main).
    #[arg(long, conflicts_with = "environment")]
    r#ref: Option<String>,
    /// With --github or --gitlab: only jobs in this environment (production).
    #[arg(long)]
    environment: Option<String>,
}

impl IdentityArgs {
    /// The identity these flags describe, if any.
    fn identity(&self) -> anyhow::Result<Option<Value>> {
        if (self.r#ref.is_some() || self.environment.is_some()) && self.github.is_none() && self.gitlab.is_none() {
            bail!("--ref and --environment narrow --github or --gitlab");
        }
        Ok(match (&self.github, &self.gitlab, &self.issuer) {
            (Some(repo), ..) => Some(github_identity(repo, self.r#ref.as_deref(), self.environment.as_deref())?),
            (None, Some(project), _) => Some(gitlab_identity(project, self.r#ref.as_deref(), self.environment.as_deref())?),
            (None, None, Some(issuer)) => {
                let mut claims = serde_json::Map::new();
                for kv in &self.claims {
                    let (k, v) = kv.split_once('=').filter(|(k, v)| !k.is_empty() && !v.is_empty()).with_context(|| format!("--claim {kv}: name=value"))?;
                    claims.insert(k.to_string(), json!(v));
                }
                let jwks = match &self.jwks {
                    Some(path) => Some(std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?),
                    None => None,
                };
                Some(json!({ "issuer": issuer, "subject": self.subject, "claims": claims, "audience": self.audience, "jwks": jwks }))
            }
            _ => None,
        })
    }
}

#[derive(Args)]
pub struct ClientRotate {
    id: String,
    /// Its new public key: a PEM file (Ed25519 or P-256) or a JWK.
    #[arg(long, conflicts_with_all = ["github", "gitlab", "issuer"])]
    public_key: Option<std::path::PathBuf>,
    /// Or trust CI's own identity from now on (nothing stored in CI).
    #[command(flatten)]
    identity: IdentityArgs,
    /// The old credential keeps working this long (1h, 2d; at most 7d).
    #[arg(long)]
    keep_old: Option<String>,
}

#[derive(Args)]
pub struct ClientCreate {
    /// A name you'll recognise it by ("nightly report", "deploy from CI").
    name: String,
    #[command(flatten)]
    rules: RuleArgs,
    /// Lifetime: 30d, 12h, 90m, or never (default 30d).
    #[arg(long, default_value = "30d")]
    expires: String,
    /// Its public key: a PEM file (Ed25519 or P-256) or a JWK (Ed25519, P-256 or RSA).
    #[arg(long, conflicts_with_all = ["github", "gitlab", "issuer"])]
    public_key: Option<std::path::PathBuf>,
    #[command(flatten)]
    identity: IdentityArgs,
    /// Addresses its tokens may be used from (CIDRs), repeatable.
    #[arg(long = "ip", value_delimiter = ',')]
    ip_allow: Vec<String>,
    /// Requests a minute its tokens may make (per node).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=100_000))]
    rate: Option<u32>,
}

/// A public key file as a JWK: a JWK as is, or a PEM `PUBLIC KEY` (SubjectPublicKeyInfo) for
/// Ed25519 or P-256, whose encodings are fixed: a known prefix, then the key's bytes.
fn public_jwk(text: &str) -> anyhow::Result<Value> {
    use base64::Engine;
    let text = text.trim();
    if text.starts_with('{') {
        return serde_json::from_str(text).context("a JWK is a JSON object");
    }
    if text.contains("PRIVATE KEY") {
        bail!("that's a private key: give roll only the public one (openssl pkey -in key.pem -pubout)");
    }
    let body: String = text.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD.decode(body.trim()).context("not a PEM public key")?;
    let url = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    const ED25519: &[u8] = &[0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    const P256: &[u8] = &[0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00, 0x04];
    if let Some(x) = der.strip_prefix(ED25519).filter(|x| x.len() == 32) {
        return Ok(json!({ "kty": "OKP", "crv": "Ed25519", "x": url(x) }));
    }
    if let Some(xy) = der.strip_prefix(P256).filter(|xy| xy.len() == 64) {
        return Ok(json!({ "kty": "EC", "crv": "P-256", "x": url(&xy[..32]), "y": url(&xy[32..]) }));
    }
    bail!("an Ed25519 or P-256 PEM public key (for RSA, give its JWK)")
}

/// GitHub Actions as a trusted identity: the repository's jobs (on a ref, or in an environment).
fn github_identity(repo: &str, git_ref: Option<&str>, environment: Option<&str>) -> anyhow::Result<Value> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    let Some((owner, name)) = repo.split_once('/').filter(|(o, n)| ok(o) && ok(n)) else {
        bail!("--github is owner/repo");
    };
    // GitHub's `sub`: repo:<owner>/<repo>:ref:<ref>, or :environment:<name> for an environment's jobs.
    let subject = match (git_ref, environment) {
        (_, Some(env)) => format!("repo:{owner}/{name}:environment:{env}"),
        (Some(r), None) => format!("repo:{owner}/{name}:ref:{r}"),
        (None, None) => format!("repo:{owner}/{name}:*"),
    };
    Ok(json!({ "issuer": "https://token.actions.githubusercontent.com", "subject": subject }))
}

/// GitLab.com's CI as a trusted identity: a project's jobs (on a branch, or in an environment).
fn gitlab_identity(project: &str, branch: Option<&str>, environment: Option<&str>) -> anyhow::Result<Value> {
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !project.contains('/') || !project.split('/').all(ok) {
        bail!("--gitlab is group/project (subgroups too)");
    }
    // GitLab's `sub`: project_path:<group>/<project>:ref_type:branch:ref:<branch>; an environment
    // is its own claim.
    let subject = match branch {
        Some(b) => format!("project_path:{project}:ref_type:branch:ref:{b}"),
        None => format!("project_path:{project}:*"),
    };
    let mut identity = json!({ "issuer": "https://gitlab.com", "subject": subject });
    if let Some(env) = environment {
        identity["claims"] = json!({ "environment": env });
    }
    Ok(identity)
}

/// The `.gitlab-ci.yml` job lines that trade the job's ID token for a roll token.
fn gitlab_step(client_id: &str, endpoint: &str, audience: &str) -> String {
    format!(
        "  id_tokens:\n\
         \x20   ROLL_OIDC:\n\
         \x20     aud: {audience}\n\
         \x20 before_script:\n\
         \x20   - export ROLL_TOKEN=$(curl -sSf {endpoint} -d grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer -d client_id={client_id} --data-urlencode \"assertion=$ROLL_OIDC\" | jq -r .access_token)"
    )
}

/// The workflow step that trades a job's OIDC token for a roll token, masked, as `ROLL_TOKEN`.
fn github_step(client_id: &str, endpoint: &str, audience: &str) -> String {
    format!(
        "      - name: Sign in to roll\n\
         \x20       run: |\n\
         \x20         oidc=$(curl -sSf -H \"Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN\" \"$ACTIONS_ID_TOKEN_REQUEST_URL&audience={audience}\" | jq -r .value)\n\
         \x20         token=$(curl -sSf {endpoint} -d grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer -d client_id={client_id} --data-urlencode \"assertion=$oidc\" | jq -r .access_token)\n\
         \x20         echo \"::add-mask::$token\"\n\
         \x20         echo \"ROLL_TOKEN=$token\" >> \"$GITHUB_ENV\""
    )
}

async fn machine(api: &Api, json_out: bool, cmd: MachineCmd) -> anyhow::Result<()> {
    match cmd {
        MachineCmd::Create(c) => {
            let jwk = match &c.public_key {
                Some(path) => Some(public_jwk(&std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?)?),
                None => None,
            };
            let oidc = c.identity.identity()?;
            let body = json!({ "name": c.name, "rules": rules(api, &c.rules).await?, "expires_at": expiry(&c.expires)?, "ip_allow": c.ip_allow, "rate_per_minute": c.rate, "public_jwk": jwk, "oidc": oidc });
            let made = api.post("/v1/access/clients", body).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&made)?);
                return Ok(());
            }
            print_grant(&made["grant"]);
            println!("client_id:      {}\ntoken endpoint: {}", s(&made["client_id"]), s(&made["token_endpoint"]));
            let endpoint = s(&made["token_endpoint"]);
            let audience = endpoint.trim_end_matches("/v1/access/oauth/token");
            if c.identity.github.is_some() {
                eprintln!("Nothing to store in GitHub. In the workflow, give the job `permissions: id-token: write`, then:\n");
                println!("{}", github_step(&s(&made["client_id"]), &endpoint, audience));
            } else if c.identity.gitlab.is_some() {
                eprintln!("Nothing to store in GitLab. In .gitlab-ci.yml, add to the job:\n");
                println!("{}", gitlab_step(&s(&made["client_id"]), &endpoint, audience));
            } else if c.identity.issuer.is_some() {
                println!("client_id:      {}\ntoken endpoint: {}", s(&made["client_id"]), endpoint);
                eprintln!(
                    "Nothing to store in CI. Get the job's OIDC token for audience {}, then trade it:\n  curl -sSf {endpoint} -d grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer -d client_id={} --data-urlencode \"assertion=$OIDC_TOKEN\"",
                    c.identity.audience.as_deref().unwrap_or(audience),
                    s(&made["client_id"])
                );
            } else if let Some(secret) = made["client_secret"].as_str() {
                println!("\n{secret}\n");
                eprintln!("Copy the secret now: it isn't shown again. Trade it for a token with grant_type=client_credentials (client_secret_basic or client_secret_post).");
            } else {
                eprintln!("Sign a JWT with its private key (iss and sub the client_id, aud the token endpoint, a new jti, at most 5 minutes to live) and send it as client_assertion with grant_type=client_credentials.");
            }
        }
        MachineCmd::List => {
            let list = api.get("/v1/access/clients").await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("no machine clients yet: roll token client create <name> --preset read-only --public-key key.pub.pem");
            }
            for c in &list {
                let how = match &c["trusts"] {
                    t if t.is_object() => format!("trusts {}: {}", s(&t["issuer"]).trim_start_matches("https://"), s(&t["subject"])),
                    _ if c["signs_with_key"] == true => "signs with a key".to_string(),
                    _ => "signs with a secret".to_string(),
                };
                let last = c["last_sign_in"].as_i64().map(|t| format!("last sign-in {}", ago(t / 1000))).unwrap_or_else(|| "never signed in".into());
                println!("{}  {how}  ({last})", s(&c["client_id"]));
                print_grant(&c["grant"]);
            }
        }
        MachineCmd::Rotate(r) => {
            let ClientRotate { id, public_key, identity, keep_old } = *r;
            let oidc = identity.identity()?;
            let jwk = match &public_key {
                Some(path) => Some(public_jwk(&std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?)?),
                None => None,
            };
            let keep = keep_old.as_deref().map(|k| span(k, "--keep-old")).transpose()?.flatten().map(|ms| ms / 1000);
            let made = api.post(&format!("/v1/access/clients/{}/rotate", urlencoding::encode(&id)), json!({ "public_jwk": jwk, "oidc": oidc, "keep_old_for_s": keep })).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&made)?);
                return Ok(());
            }
            let old = if keep.is_some_and(|s| s > 0) { "The old one keeps working for now." } else { "The old one stopped working, with the tokens it got." };
            match made["client_secret"].as_str() {
                Some(secret) => {
                    println!("{secret}");
                    eprintln!("{old} Copy the new secret now: it isn't shown again.");
                }
                None if oidc.is_some() => eprintln!("{id} trusts CI's own identity now: nothing to store in CI. {old}"),
                None => eprintln!("{id} signs with the new key now. {old}"),
            }
        }
        MachineCmd::Revoke { id } => {
            let r = api.call(reqwest::Method::DELETE, &format!("/v1/access/clients/{}", urlencoding::encode(&id)), None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&r)?);
            } else {
                println!("revoked {id}: its tokens stopped working");
            }
        }
    }
    Ok(())
}

/// What a token may do, as flags (`create` and `edit`).
#[derive(Args)]
pub struct RuleArgs {
    /// Start from a preset: read-only, agent, project, development, previews, full.
    #[arg(long)]
    preset: Option<String>,
    /// Products a rule of your own covers (default: every product).
    #[arg(long, value_delimiter = ',')]
    product: Vec<String>,
    /// Workspace projects it covers (with --preset project/development, the project it's for).
    #[arg(long, value_delimiter = ',')]
    project: Vec<String>,
    /// Resources it covers, by their product's id.
    #[arg(long, value_delimiter = ',')]
    resource: Vec<String>,
    /// Only resources in these environments.
    #[arg(long = "env", value_delimiter = ',')]
    environments: Vec<String>,
    /// Secrets rules only: only these keys (repeatable), never the folder as a whole.
    #[arg(long = "key", value_delimiter = ',')]
    keys: Vec<String>,
    /// Actions allowed: read, write, delete, reveal, deploy, admin.
    #[arg(long, value_delimiter = ',')]
    allow: Vec<String>,
    /// Actions that wait for your approval each time.
    #[arg(long, value_delimiter = ',')]
    ask: Vec<String>,
}

impl RuleArgs {
    fn given(&self) -> bool {
        self.preset.is_some() || !self.allow.is_empty() || !self.ask.is_empty()
    }
}

#[derive(Args)]
pub struct Edit {
    id: String,
    /// A new name.
    #[arg(long)]
    name: Option<String>,
    /// New rules, built as `create` builds them (replaces every rule).
    #[command(flatten)]
    rules: RuleArgs,
    /// A new lifetime from now: 30d, 12h, 90m, or never.
    #[arg(long)]
    expires: Option<String>,
    /// New addresses it may be used from (replaces the list; `--ip none` clears it).
    #[arg(long = "ip", value_delimiter = ',')]
    ip_allow: Option<Vec<String>>,
    /// Requests a minute it may make (`none` takes the limit off).
    #[arg(long)]
    rate: Option<String>,
    /// Whether what the rules don't allow asks you instead of being refused.
    #[arg(long)]
    ask_otherwise: Option<bool>,
}

#[derive(Subcommand)]
pub enum SinkCmd {
    /// Stream new audit rows to an https URL (signed batches; the secret is shown once), or with
    /// --otlp to an OpenTelemetry collector's OTLP/HTTP logs endpoint.
    Add {
        #[arg(required_unless_present = "otlp", conflicts_with = "otlp")]
        url: Option<String>,
        /// An OTLP/HTTP logs endpoint (`https://collector.example/v1/logs`): a log record a row.
        #[arg(long, value_name = "URL")]
        otlp: Option<String>,
        /// A header the collector needs (its key), sealed in roll and never shown again: `NAME`
        /// reads the value from stdin (one line per header, kept out of the shell's history),
        /// `NAME=VALUE` takes it as given.
        #[arg(long = "header", value_name = "NAME[=VALUE]", requires = "otlp")]
        headers: Vec<String>,
        /// Send every row the log still has, not just new ones.
        #[arg(long)]
        from_start: bool,
    },
    /// Send a failed sink's batch now rather than after its wait.
    Retry { id: String },
    /// Move a failed sink past the batch it holds: its receiver never gets those rows (audited).
    Skip { id: String },
    /// Stop streaming to a sink.
    Rm { id: String },
}

/// `--header` values: `NAME=VALUE` as given, a bare `NAME`'s value the next line of stdin.
fn collector_headers(given: &[String]) -> anyhow::Result<serde_json::Map<String, Value>> {
    let mut out = serde_json::Map::new();
    let mut stdin = None::<std::io::Lines<std::io::StdinLock<'static>>>;
    for h in given {
        let (name, value) = match h.split_once('=') {
            Some((n, v)) => (n.trim().to_string(), v.to_string()),
            None => {
                if std::io::IsTerminal::is_terminal(&std::io::stdin()) {
                    eprint!("{h}'s value, then Enter: ");
                }
                let lines = stdin.get_or_insert_with(|| std::io::BufRead::lines(std::io::stdin().lock()));
                let line = lines.next().transpose()?.ok_or_else(|| anyhow::anyhow!("no value for header {h} on stdin"))?;
                (h.trim().to_string(), line)
            }
        };
        out.insert(name, json!(value.trim()));
    }
    Ok(out)
}

#[derive(Subcommand)]
pub enum Mcp {
    /// The config that connects an MCP client to roll's server (OAuth by default).
    Config {
        #[arg(value_enum, default_value = "claude-code")]
        client: Client,
        /// Use this scoped token instead of OAuth.
        #[arg(long)]
        with_token: Option<String>,
        /// Only these products' tools (comma separated, e.g. postgres,code), or an area of one
        /// (apps.observe, secrets.security: `GET /v1/mcp/toolsets` lists them).
        #[arg(long, value_delimiter = ',')]
        toolsets: Vec<String>,
        /// Only tools that read are listed and run, whatever the token allows.
        #[arg(long)]
        readonly: bool,
        /// What people who can't push to a repo wrote never reaches the agent.
        #[arg(long)]
        lockdown: bool,
        /// A search tool and two run tools instead of every tool (the default for every client).
        #[arg(long, conflicts_with = "all_tools")]
        search: bool,
        /// Every tool instead of search mode (a client with a tool limit is warned).
        #[arg(long)]
        all_tools: bool,
    },
    /// Write roll as an Agent Plugin (agent-plugins.org 1.0): plugin.json, mcp.json (roll's server
    /// over OAuth; no token is written) and the skills this connection is offered, read from the
    /// server. Hosts that load plugins (Codex, Cursor, Copilot, Claude Code) take the folder.
    Plugin {
        /// Where to write it (a new or empty folder).
        #[arg(long, default_value = "roll-plugin")]
        out: std::path::PathBuf,
        /// Only these products' tools, or an area of one (as for `roll mcp config`).
        #[arg(long, value_delimiter = ',')]
        toolsets: Vec<String>,
        /// Only tools that read are listed and run.
        #[arg(long)]
        readonly: bool,
        /// What people who can't push to a repo wrote never reaches the agent.
        #[arg(long)]
        lockdown: bool,
        /// Every tool instead of search mode, the default for every host.
        #[arg(long)]
        all_tools: bool,
    },
    /// Add roll's server to the agents installed here (Claude Code, Cursor, VS Code, Codex), each
    /// with OAuth (it asks you to sign in; no token is written). Merges, never replaces: a server
    /// already named roll is left alone.
    Install {
        /// Only these clients (default: every one found here).
        #[arg(long = "client", value_enum)]
        clients: Vec<Client>,
        /// Say what would change without changing it.
        #[arg(long)]
        dry_run: bool,
        /// Only these products' tools, or an area of one (as for `roll mcp config`).
        #[arg(long, value_delimiter = ',')]
        toolsets: Vec<String>,
        /// Only tools that read are listed and run.
        #[arg(long)]
        readonly: bool,
        /// What people who can't push to a repo wrote never reaches the agent.
        #[arg(long)]
        lockdown: bool,
        /// Every tool instead of search mode, the default for every client.
        #[arg(long)]
        all_tools: bool,
    },
    /// Adopt the agents' other MCP servers here (Claude Code, Cursor, VS Code, Codex, Claude
    /// Desktop) as roll's gateway upstreams, then put roll's server in their place. Lists what it
    /// would register first; a credential found in a file moves only when you confirm it.
    Adopt {
        /// Only these clients (default: every one with a file here).
        #[arg(long = "client", value_enum)]
        clients: Vec<Client>,
        /// Say what would be registered without registering or changing anything (the default
        /// without a terminal, unless --yes).
        #[arg(long)]
        dry_run: bool,
        /// Register every adoptable server and rewrite the files, without asking (a credential
        /// still moves only with --move-credential).
        #[arg(long)]
        yes: bool,
        /// Register them in this workspace project (prj_…); a stdio package runs on roll apps there.
        #[arg(long)]
        project: Option<String>,
        /// Move this server's credential (its name in the file; repeat it) to roll, sealed, as its
        /// upstream's. Read from the file, never the command line.
        #[arg(long = "move-credential", value_name = "SERVER")]
        move_credentials: Vec<String>,
        /// Every tool instead of search mode, the default for every client.
        #[arg(long)]
        all_tools: bool,
    },
    /// Managed settings that hold an MCP client to roll's server alone.
    Policy {
        #[command(subcommand)]
        cmd: PolicyCmd,
    },
    /// Requests waiting for your approval (--all: decided ones too).
    Approvals {
        #[arg(long)]
        all: bool,
    },
    /// Approve a request: it runs. Prints the whole request first, then asks.
    Approve {
        id: String,
        /// Don't ask: print the request, then approve it.
        #[arg(long)]
        yes: bool,
        /// Also allow the same action on the same resource without asking: 1h, 8h, 1d, 7d, 30d or
        /// always.
        #[arg(long, value_parser = ["1h", "8h", "1d", "7d", "30d", "always"])]
        remember: Option<String>,
    },
    /// Deny a request.
    Deny {
        id: String,
        /// Told to the agent.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Where approvals are also posted: a Slack or Discord channel through roll code's chat ops
    /// (`--install chi_… --channel C… --approver U…`), `--off`, or nothing to show it.
    Notify {
        #[arg(long, requires_all = ["channel", "approver"])]
        install: Option<String>,
        #[arg(long, requires = "install")]
        channel: Option<String>,
        /// A chat user id (Slack `U…`, a Discord user id) who may decide there; repeat it for more.
        /// `U…=usr_…` links them to their roll account: they decide as that person (they count
        /// toward the policy's approval rules, never for their own token's request).
        #[arg(long, requires = "install")]
        approver: Vec<String>,
        #[arg(long, conflicts_with_all = ["install", "channel"])]
        off: bool,
    },
    /// The MCP gateway's upstream MCP servers: register and review them, see who is connected.
    Upstream {
        #[command(subcommand)]
        cmd: crate::mcp_upstream::Upstream,
    },
    /// The MCP gateway as a file (docs/mcp.md, "As code"): its upstreams, pins, curation, argument
    /// constraints, hooks and recording, as JSON on stdout. It holds no secret (no credential, no
    /// URL's path, no hook's secret) and no recorded call.
    Export {
        /// Only this upstream (its id or name; repeat it).
        #[arg(long = "upstream", value_name = "ID")]
        upstreams: Vec<String>,
    },
    /// What `roll mcp apply FILE` would change, and what it would refuse (a pin whose hash isn't
    /// what the upstream lists now, findings the file doesn't acknowledge).
    Plan {
        /// The gateway file (JSON, or TOML when it ends .toml).
        file: std::path::PathBuf,
    },
    /// Make roll's gateway what the file says, through the same routes, one change at a time,
    /// stopping at the first refusal. Applying it twice changes nothing. A credential is read only
    /// from the environment variable or stdin the file names, when an upstream is registered.
    Apply {
        file: std::path::PathBuf,
        /// Remove the upstreams the file marks `"removed": true` (nothing else removes one).
        #[arg(long)]
        yes: bool,
    },
    /// The old name of `roll access sinks`.
    #[command(hide = true)]
    Sinks(Sinks),
    /// The old name of `roll access audit`.
    #[command(hide = true)]
    Audit(Box<Audit>),
}

/// Where the audit log streams to (a SIEM): list them, or add, retry or remove one.
#[derive(Args)]
pub struct Sinks {
    #[command(subcommand)]
    what: Option<SinkCmd>,
}

/// Every request made with a token and every MCP tool call, newest first (--connection: one
/// agent session's); `verify` checks the log's hash chain and signed digests.
#[derive(Args)]
pub struct Audit {
    #[command(subcommand)]
    what: Option<AuditCmd>,
    #[command(flatten)]
    filters: AuditFilters,
}

// `roll access audit`'s filters (a `///` here would be the command's about).
#[derive(clap::Args)]
pub struct AuditFilters {
    /// csv or jsonl: the matching events as that, for a spreadsheet or a log tool.
    #[arg(long)]
    format: Option<String>,
    /// Only this token (tok_…).
    #[arg(long)]
    token: Option<String>,
    /// Only this MCP connection (conn_…): one agent session's calls.
    #[arg(long)]
    connection: Option<String>,
    /// Only what this person did (usr_…).
    #[arg(long)]
    user: Option<String>,
    /// mcp, api, session, product, access, accounts or gateway.
    #[arg(long)]
    source: Option<String>,
    #[arg(long)]
    product: Option<String>,
    /// allow, deny or ask.
    #[arg(long)]
    decision: Option<String>,
    /// Who touched this resource (or anything under it: a cluster's indices).
    #[arg(long)]
    resource: Option<String>,
    /// read, write, delete, reveal, deploy or admin.
    #[arg(long)]
    action: Option<String>,
    /// Only from this time on (RFC 3339, or a date: from its start, UTC).
    #[arg(long)]
    since: Option<String>,
    /// Only before this time (RFC 3339, or a date: before its start, UTC).
    #[arg(long)]
    before: Option<String>,
    #[arg(long, default_value_t = 50)]
    limit: usize,
}

#[derive(Subcommand)]
pub enum PolicyCmd {
    /// Write the managed settings that allow roll's server alone, in the client's documented
    /// format, to stdout (or a new file): an admin deploys them (docs/mcp.md says where).
    Export {
        #[arg(long = "for", value_enum)]
        client: crate::mcp_adopt::PolicyClient,
        /// A new file to write instead of stdout (never a system path).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
}

/// The audit log's chain (docs/permissions.md, "Tamper evidence").
#[derive(Subcommand)]
pub enum AuditCmd {
    /// Walk the audit log's hash chain and check roll's signed digests here: where it breaks, if it
    /// does (an edited row, a gap, rows cut from either end).
    Verify {
        /// Only from the last digest before this time (RFC 3339 or a date).
        #[arg(long, conflicts_with = "file")]
        since: Option<String>,
        /// Check an export (`--save`, or `GET /v1/access/audit?format=jsonl&after=0`) on this machine
        /// instead, with nothing but roll's public keys.
        #[arg(long, requires = "jwks")]
        file: Option<std::path::PathBuf>,
        /// roll's digest keys, as saved earlier (`roll --json access audit digests`) and kept apart from
        /// roll: keys fetched from the server being checked vouch for themselves. Without it the
        /// server's own are used, and the answer says so.
        #[arg(long)]
        jwks: Option<std::path::PathBuf>,
        /// Also write the rows checked to this file: an export `--file` checks later.
        #[arg(long, conflicts_with = "file")]
        save: Option<std::path::PathBuf>,
        /// With `--file`: exit 0 even when the last rows aren't signed by a digest yet. They're
        /// still reported as unsigned: the file alone can't vouch for them (compare a sink's copy).
        #[arg(long, requires = "file")]
        allow_unsigned_tail: bool,
    },
    /// The chain's head, roll's digest keys and the newest digests. Save it (`--json`) to check an
    /// export with later (`verify --jwks`).
    Digests {
        #[arg(long, default_value_t = 20)]
        limit: i64,
    },
}

/// Rows an export page holds.
const AUDIT_PAGE: usize = 10_000;

/// The digest keys in a saved file: the digests' answer (`jwks` in it) or a JWKS.
fn audit_keys(doc: &Value) -> roll_secrets_chain::Keys {
    let jwks = if doc.get("jwks").is_some() { &doc["jwks"] } else { doc };
    roll_secrets_chain::Keys::from_jwks(std::slice::from_ref(jwks))
}

/// `roll access audit verify`: an export (or the server's rows, page by page) walked here.
async fn verify_audit(api: &Api, json_out: bool, since: Option<String>, file: Option<std::path::PathBuf>, jwks: Option<std::path::PathBuf>, save: Option<std::path::PathBuf>, allow_unsigned_tail: bool) -> anyhow::Result<()> {
    use roll_secrets_chain::access::{CHAIN, ExportRow, check_head};
    let saved = match &jwks {
        Some(f) => Some(serde_json::from_str::<Value>(&std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?).with_context(|| format!("{} isn't JSON", f.display()))?),
        None => None,
    };
    let mut lines: Vec<String> = Vec::new();
    let mut head = Value::Null;
    let keys = match &file {
        Some(f) => {
            lines = std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
            audit_keys(saved.as_ref().context("--file needs --jwks")?)
        }
        None => {
            // The head first: rows written while reading come after it.
            let d = api.get("/v1/access/audit/digests?limit=1").await?;
            if d["chained"] != true {
                bail!("the audit log isn't chained on this server (it needs ROLL_SECRET_KEY)");
            }
            head = d["head"].clone();
            let mut after = 0;
            let from = since.as_deref().map(crate::secrets::parse_time).transpose()?;
            loop {
                let mut q = format!("/v1/access/audit?format=jsonl&after={after}&limit={AUDIT_PAGE}");
                // From the digest before `since`: digests are hourly, so two hours back holds one.
                if let Some(t) = from {
                    q.push_str(&format!("&since={}", t - 2 * roll_secrets_chain::DIGEST_EVERY_MS));
                }
                let page: Vec<String> = api.get_text(&q).await?.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
                let n = page.len();
                for l in page {
                    let seq = serde_json::from_str::<Value>(&l).ok().and_then(|v| v["seq"].as_i64()).unwrap_or(after);
                    after = after.max(seq);
                    lines.push(l);
                }
                if n < AUDIT_PAGE {
                    break;
                }
            }
            match &saved {
                Some(doc) => audit_keys(doc),
                None => {
                    if !json_out {
                        println!("checked against the server's own digest keys: save them (roll --json access audit digests) and pass --jwks to check against keys kept apart from roll");
                    }
                    audit_keys(&d)
                }
            }
        }
    };
    if let Some(path) = &save {
        std::fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).with_context(|| format!("writing {}", path.display()))?;
    }
    let mut rows = Vec::with_capacity(lines.len());
    for (n, line) in lines.iter().enumerate() {
        rows.push(ExportRow::from_export(line).map_err(|e| anyhow::anyhow!("line {}: {e}", n + 1))?);
    }
    rows.retain(|r| r.seq().is_some());
    rows.sort_by_key(ExportRow::seq);
    let upto = head["seq"].as_i64();
    if let Some(upto) = upto {
        rows.retain(|r| r.seq().is_some_and(|s| s <= upto));
    }
    if file.is_some() && !rows.iter().filter_map(ExportRow::digest).any(|jws| !matches!(keys.check(jws), roll_secrets_chain::Signed::Bad)) {
        bail!("no digest in the file is signed by the keys given: there's nothing to start from");
    }
    // The whole log from the server; an export, or a walk from a time, from its first digest.
    let mut walk = roll_secrets_chain::Walk::new(CHAIN, file.is_none() && since.is_none());
    for r in &rows {
        if !r.push(&mut walk, &keys) {
            break;
        }
    }
    if let (Some(seq), Some(hash)) = (upto, head["hash"].as_str()) {
        if head["intact"] != true {
            walk.broken(Some(seq), "head", "the chain's head isn't one roll wrote: rows were cut from the end or rewritten, and the head moved to match".into());
        }
        check_head(&mut walk, seq, hash);
    }
    let skipped = walk.skipped;
    let v = walk.finish();
    // An export's rows after its last signed digest are chained but unsigned: whoever holds the
    // file could rewrite them and their hashes (or add some), so the file alone can't vouch for
    // them. As `roll secrets audit verify --file` (#1855). The server's own log is checked
    // against its head instead.
    let unsigned = match (file.is_some(), v.through, v.head) {
        (true, Some(through), Some(head)) if head > through => Some((through + 1, head)),
        (true, None, Some(head)) => Some((v.from.unwrap_or(1), head)),
        _ => None,
    };
    let mut out = serde_json::to_value(&v)?;
    if let Some((first, last)) = unsigned {
        out["unsigned"] = serde_json::json!({ "from": first, "to": last });
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if skipped > 0 {
        println!("{skipped} rows before the first digest weren't checked");
    }
    crate::secrets::report_verification(&out, json_out)?;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Client {
    ClaudeCode,
    Cursor,
    Vscode,
    ClaudeDesktop,
    Codex,
    Json,
}

/// "30d" → milliseconds from now; "never" → none.
fn expiry(s: &str) -> anyhow::Result<Option<i64>> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
    Ok(span(s, "--expires")?.map(|ms| now + ms))
}

/// `--starts` and `--expires` as times: the expiry counts from the start.
fn window(starts: Option<&str>, expires: &str) -> anyhow::Result<(Option<i64>, Option<i64>)> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis() as i64;
    let from = match starts {
        Some(s) => Some(now + span(s, "--starts")?.with_context(|| format!("--starts {s}: a number and d, h or m (2h)"))?),
        None => None,
    };
    Ok((from, span(expires, "--expires")?.map(|ms| from.unwrap_or(now) + ms)))
}

/// "30d" → its milliseconds; "never" → none.
fn span(s: &str, flag: &str) -> anyhow::Result<Option<i64>> {
    let s = s.trim();
    if s.eq_ignore_ascii_case("never") {
        return Ok(None);
    }
    let (n, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = n.parse().with_context(|| format!("{flag} {s}: a number and d, h or m (30d), or never"))?;
    Ok(Some(match unit {
        "d" => n * 86_400_000,
        "h" => n * 3_600_000,
        "m" => n * 60_000,
        _ => bail!("{flag} {s}: a number and d, h or m (30d), or never"),
    }))
}

/// The rules a `create` asks for: the preset's (its "project" filled in), then a rule of its own.
async fn enterprise(api: &Api, json_out: bool, cmd: Option<EnterpriseCmd>) -> anyhow::Result<()> {
    let current = api.get("/v1/access/enterprise").await?;
    let idps = |v: &Value| v["idps"].as_array().cloned().unwrap_or_default();
    let other = |list: Vec<Value>, issuer: &str| -> Vec<Value> { list.into_iter().filter(|i| i["issuer"].as_str().map(|s| s.trim_end_matches('/')) != Some(issuer.trim_end_matches('/'))).collect() };
    let out = match cmd {
        None => current,
        Some(EnterpriseCmd::Trust { issuer, name, jwks, matching, domains, admins, tenant, sso }) => {
            // Again for the same issuer and tenant changes it; another tenant is another entry.
            let mut list: Vec<Value> = idps(&current)
                .into_iter()
                .filter(|i| i["issuer"].as_str().map(|s| s.trim_end_matches('/')) != Some(issuer.trim_end_matches('/')) || i["tenant"].as_str() != tenant.as_deref())
                .collect();
            let mut idp = json!({ "issuer": issuer, "matching": matching, "domains": domains, "admins": admins });
            if let Some(t) = tenant {
                idp["tenant"] = json!(t);
            }
            if let Some(s) = sso {
                idp["sso"] = json!(s);
            }
            if let Some(n) = name {
                idp["name"] = json!(n);
            }
            if let Some(path) = jwks {
                idp["jwks"] = json!(std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?);
            }
            list.push(idp);
            api.call(reqwest::Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": list }))).await?;
            api.get("/v1/access/enterprise").await?
        }
        Some(EnterpriseCmd::Untrust { issuer }) => {
            let list = other(idps(&current), &issuer);
            if list.len() == idps(&current).len() {
                anyhow::bail!("roll doesn't trust {issuer}");
            }
            api.call(reqwest::Method::PUT, "/v1/access/enterprise/idps", Some(json!({ "idps": list }))).await?;
            api.get("/v1/access/enterprise").await?
        }
        Some(EnterpriseCmd::App(EnterpriseAppCmd::Create { name, rules: r, public_key, mut metadata, claude, issuers })) => {
            let jwk = match &public_key {
                Some(path) => Some(public_jwk(&std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?)?),
                None => None,
            };
            if claude {
                const CLAUDE: &str = "https://claude.ai/oauth/mcp-oauth-client-metadata";
                metadata.splice(0..0, [CLAUDE.to_string(), format!("{CLAUDE}/confidential_client")]);
            }
            let made = api.post("/v1/access/enterprise/apps", json!({ "name": name, "rules": rules(api, &r).await?, "public_jwk": jwk, "metadata": metadata, "issuers": issuers })).await?;
            if !json_out {
                println!("client_id: {}", s(&made["client_id"]));
                if let Some(secret) = made["client_secret"].as_str() {
                    println!("client_secret (shown once; it's the app's, never the identity provider's): {secret}");
                }
                if made["metadata"].as_array().is_some_and(|m| !m.is_empty()) {
                    println!("Next: trust its organization's issuer (Claude's auto-connect setup shows it) with the email domains its people use:");
                    println!("  roll token enterprise trust https://identity.anthropic.com/issuers/<id> --domain <domain>");
                } else {
                    println!("Give the identity provider this client id for the app: it puts it in each person's assertion.");
                }
                return Ok(());
            }
            made
        }
        Some(EnterpriseCmd::App(EnterpriseAppCmd::Update { id, name, rules: r })) => {
            if name.is_none() && !r.given() {
                bail!("nothing to change: --name, or the app's new rules (--preset, --product, --allow…)");
            }
            let mut body = json!({});
            if let Some(n) = name {
                body["name"] = json!(n);
            }
            if r.given() {
                body["rules"] = rules(api, &r).await?;
            }
            let app = api.call(reqwest::Method::PATCH, &format!("/v1/access/enterprise/apps/{}", urlencoding::encode(&id)), Some(body)).await?;
            if !json_out {
                println!("{} changed: its people's connections have its rules now", s(&app["name"]));
                return Ok(());
            }
            app
        }
        Some(EnterpriseCmd::App(EnterpriseAppCmd::Rotate { id, public_key, keep_old })) => {
            let jwk = match &public_key {
                Some(path) => Some(public_jwk(&std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?)?),
                None => None,
            };
            let keep = keep_old.as_deref().map(|k| span(k, "--keep-old")).transpose()?.flatten().map(|ms| ms / 1000);
            let app = api.post(&format!("/v1/access/enterprise/apps/{}/rotate", urlencoding::encode(&id)), json!({ "public_jwk": jwk, "keep_old_for_s": keep })).await?;
            if !json_out {
                // The secret alone on stdout (for a script to hand to the provider); words on stderr.
                let old = if app["old_until"].is_i64() { "The old secret keeps working a while (old_until in --json)." } else { "The old secret and the tokens it got stopped." };
                match app["client_secret"].as_str() {
                    Some(secret) => {
                        println!("{secret}");
                        eprintln!("{old} Copy the new secret now: it isn't shown again.");
                    }
                    None => eprintln!("{} signs with its new key now. {old}", s(&app["name"])),
                }
                return Ok(());
            }
            app
        }
        Some(EnterpriseCmd::App(EnterpriseAppCmd::Remove { id })) => api.call(reqwest::Method::DELETE, &format!("/v1/access/enterprise/apps/{}", urlencoding::encode(&id)), None).await?,
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if out.get("revoked").is_some() {
        println!("removed; {} people's connections revoked", out["revoked"]);
    } else {
        for i in idps(&out) {
            let domains: Vec<&str> = i["domains"].as_array().into_iter().flatten().filter_map(|d| d.as_str()).collect();
            println!("trusts {} ({}; people by {}{}{})", s(&i["issuer"]), i["name"].as_str().unwrap_or("-"), s(&i["matching"]), if domains.is_empty() { String::new() } else { format!(" at {}", domains.join(", ")) }, if i["admins"] == true { "; admins too" } else { "" });
        }
        for app in out["apps"].as_array().into_iter().flatten() {
            let leaked = app["leaked"].as_str().map(|w| format!("  its secret leaked ({w}): rotate it")).unwrap_or_default();
            println!("app {}  {}  {}{leaked}", s(&app["client_id"]), s(&app["name"]), if app["signs_with_key"] == true { "signs with a key" } else { "a secret" });
        }
        if idps(&out).is_empty() && out["apps"].as_array().is_none_or(|a| a.is_empty()) {
            println!("no identity provider is trusted, and no app registered");
        }
    }
    Ok(())
}

async fn rules(api: &Api, c: &RuleArgs) -> anyhow::Result<Value> {
    let mut rules = Vec::new();
    let selectors = || {
        let mut sel: Vec<Value> = c.project.iter().map(|p| json!({ "project": p })).collect();
        sel.extend(c.resource.iter().map(|r| json!({ "id": r })));
        if sel.is_empty() { json!("*") } else { Value::Array(sel) }
    };
    if let Some(name) = &c.preset {
        let catalog = api.get("/v1/access/catalog").await?;
        let preset = catalog["presets"].as_array().and_then(|p| p.iter().find(|p| p["id"] == name.as_str())).cloned();
        let Some(preset) = preset else {
            let names: Vec<_> = catalog["presets"].as_array().into_iter().flatten().filter_map(|p| p["id"].as_str()).collect();
            bail!("no preset {name}: one of {}", names.join(", "));
        };
        for mut r in preset["rules"].as_array().cloned().unwrap_or_default() {
            if r["resources"] == "project" {
                r["resources"] = selectors();
            }
            if !c.environments.is_empty() {
                r["environments"] = json!(c.environments);
            }
            rules.push(r);
        }
    }
    if !c.allow.is_empty() || !c.ask.is_empty() {
        let mut actions = serde_json::Map::new();
        for a in &c.allow {
            actions.insert(a.trim().to_string(), json!("allow"));
        }
        for a in &c.ask {
            actions.insert(a.trim().to_string(), json!("ask"));
        }
        let products = if c.product.is_empty() { vec!["*".to_string()] } else { c.product.clone() };
        for p in products {
            let mut r = json!({ "product": p, "resources": selectors(), "actions": actions });
            if !c.environments.is_empty() {
                r["environments"] = json!(c.environments);
            }
            rules.push(r);
        }
    }
    if rules.is_empty() {
        bail!("say what the token may do: --preset read-only (or agent, project, …), or --allow read,write");
    }
    if !c.keys.is_empty() {
        let mut named = false;
        for r in rules.iter_mut().filter(|r| r["product"] == "secrets") {
            r["keys"] = json!(c.keys);
            named = true;
        }
        anyhow::ensure!(named, "--key narrows a secrets rule: add --product secrets");
    }
    Ok(Value::Array(rules))
}

fn describe_rule(r: &Value) -> String {
    let resources = match &r["resources"] {
        Value::String(s) if s == "*" => "every resource".to_string(),
        Value::Array(a) => a
            .iter()
            .map(|x| match (x.get("project"), x.get("id"), x.get("index")) {
                (Some(p), ..) => format!("project {}", s(p)),
                (None, Some(id), Some(ix)) => format!("{} indices {}", s(id), s(ix)),
                (None, id, _) => id.map(s).unwrap_or_default(),
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => s(other),
    };
    let actions: Vec<String> = r["actions"].as_object().into_iter().flatten().map(|(a, e)| if e == "ask" { format!("{a} (ask)") } else { a.clone() }).collect();
    let mut env = r["environments"].as_array().map(|e| format!(" in {}", e.iter().map(s).collect::<Vec<_>>().join(", "))).unwrap_or_default();
    if let Some(k) = r["keys"].as_array() {
        env.push_str(&format!(", keys {}", k.iter().map(s).collect::<Vec<_>>().join(", ")));
    }
    if let Some(set) = r["within"].as_str() {
        env.push_str(&format!(", only within constraint set {set}"));
    }
    let product = if r["product"] == "*" { "every product".to_string() } else { s(&r["product"]) };
    format!("{product}: {} on {resources}{env}", actions.join(", "))
}

fn when(ms: &Value) -> String {
    match ms.as_i64() {
        Some(t) => ago(t / 1000),
        None => "never".into(),
    }
}

/// `GET /v1/access/tokens` with `query`: the page after `after`, or with `all` every page. The
/// tokens and the cursor of what's left (none once `all` read everything).
async fn token_pages(api: &Api, query: &[(&str, String)], mut after: Option<String>, all: bool) -> anyhow::Result<(Vec<Value>, Option<String>)> {
    let mut out = Vec::new();
    loop {
        let mut q: Vec<String> = query.iter().map(|(k, v)| format!("{k}={}", urlencoding::encode(v))).collect();
        if let Some(a) = &after {
            q.push(format!("after={}", urlencoding::encode(a)));
        }
        let path = if q.is_empty() { "/v1/access/tokens".to_string() } else { format!("/v1/access/tokens?{}", q.join("&")) };
        let page = api.get(&path).await?;
        out.extend(page["tokens"].as_array().cloned().unwrap_or_default());
        after = page["next"].as_str().map(str::to_string);
        if !all || after.is_none() {
            return Ok((out, after));
        }
    }
}

fn print_grant(g: &Value) {
    let state = if !g["revoked_at"].is_null() {
        "revoked"
    } else if g["pending"] == true {
        "waits for an admin"
    } else if g["suspended"].is_object() {
        "suspended"
    } else {
        "active"
    };
    let hint = g["hint"].as_str().map(|h| format!("  {h}")).unwrap_or_default();
    println!("{}{hint}  {}  ({}, {state})", s(&g["id"]), s(&g["name"]), s(&g["kind"]));
    if let Some(c) = g["client"].as_object() {
        println!("  client: {}", s(&c["name"]).as_str());
    }
    if let Some(sp) = g["suspended"].as_object() {
        let note = sp.get("note").and_then(|n| n.as_str()).map(|n| format!(": {n}")).unwrap_or_default();
        println!("  suspended {} by {} ({}){note}", crate::access::date(sp.get("at").and_then(|a| a.as_i64()).unwrap_or(0)), sp.get("by").map(s).unwrap_or_default(), sp.get("why").map(s).unwrap_or_default());
    }
    // A grant no person owns names who answers for it (docs/permissions.md, "Sponsors").
    match g["sponsor"].as_str() {
        Some(sp) => println!("  sponsor: {sp}"),
        None if g["user"].is_null() && g["kind"] != "workload" && g["decoy"] != true => println!("  no sponsor"),
        None => {}
    }
    for r in g["rules"].as_array().into_iter().flatten() {
        println!("  {}", describe_rule(r));
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    for t in g["temporary"].as_array().into_iter().flatten().filter(|t| t["until"].as_i64().is_some_and(|u| u > now)) {
        let by = t["approval"].as_str().map(|a| format!(", approved in {a}")).unwrap_or_default();
        println!("  for a while: {} until {}{by}", describe_rule(&t["rule"]), crate::access::date(t["until"].as_i64().unwrap_or(0)));
    }
    let expires = match g["expires_at"].as_i64() {
        Some(t) => format!("expires {}", crate::access::date(t)),
        None => "never expires".into(),
    };
    let ip = g["ip_allow"].as_array().filter(|a| !a.is_empty()).map(|a| format!(", from {}", a.iter().map(s).collect::<Vec<_>>().join(", "))).unwrap_or_default();
    let rate = g["rate_per_minute"].as_u64().map(|r| format!(", {r} requests a minute")).unwrap_or_default();
    println!("  {expires}{ip}{rate}; last used {}", when(&g["last_used_at"]));
}

/// A unix-ms time as a UTC date.
pub fn date(ms: i64) -> String {
    let secs = ms / 1000;
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// An admin's decision on a person's pending token.
/// A suspend, resume, sponsor or confirm's answer: the grant, or a line saying what happened.
fn lifecycle(json_out: bool, g: &Value, what: &str) -> anyhow::Result<()> {
    if json_out {
        println!("{}", serde_json::to_string_pretty(g)?);
    } else {
        println!("{} ({}): {what}", s(&g["id"]), s(&g["name"]));
    }
    Ok(())
}

async fn decide(api: &Api, json_out: bool, id: &str, approve: bool) -> anyhow::Result<()> {
    let verb = if approve { "approve" } else { "deny" };
    let g = api.post(&format!("/v1/access/tokens/{id}/{verb}"), json!({})).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&g)?);
    } else {
        println!("{} {}: {}", s(&g["id"]), s(&g["name"]), if approve { "approved, it works now" } else { "denied and revoked" });
    }
    Ok(())
}

/// Which credential a run uses, and the ones set that lose to it (`gh auth status`'s answer).
pub struct Credential {
    /// What it is and where it came from: `ROLL_TOKEN`, `roll login (~/.config/roll/logins.json)`, …
    pub source: Option<String>,
    /// Credentials also set, which this run doesn't use.
    pub unused: Vec<String>,
}

/// `roll token narrow`: the caller's own token exchanged for a child at the token endpoint. Its
/// secret is printed to stdout only, so a script can take it, and is never logged.
async fn narrow(api: &Api, json_out: bool, rules: &str, minutes: Option<u32>, name: Option<&str>) -> anyhow::Result<()> {
    let text = if rules.trim_start().starts_with(['[', '{']) { rules.to_string() } else { std::fs::read_to_string(rules).with_context(|| format!("reading --rules {rules}"))? };
    let mut parsed: Value = serde_json::from_str(&text).context("--rules is a list of rules as JSON, or a file of them")?;
    // A token's whole JSON (`roll token show --json`) is its `rules`.
    if parsed.get("rules").is_some() {
        parsed = parsed["rules"].take();
    }
    let Some(subject) = api.bearer().await?.filter(|t| t.starts_with("rlt_") || t.starts_with("rlo_")) else {
        bail!("roll token narrow narrows the token you use (ROLL_TOKEN, or `roll login`); the operator's token isn't one: make a token with `roll token create`");
    };
    let mut form = vec![
        ("grant_type", "urn:ietf:params:oauth:grant-type:token-exchange".to_string()),
        ("subject_token", subject),
        ("subject_token_type", "urn:ietf:params:oauth:token-type:access_token".to_string()),
        ("rules", parsed.to_string()),
    ];
    if let Some(m) = minutes {
        form.push(("expires_in", (u64::from(m) * 60).to_string()));
    }
    if let Some(n) = name {
        form.push(("name", n.to_string()));
    }
    let pairs: Vec<(&str, &str)> = form.iter().map(|(k, v)| (*k, v.as_str())).collect();
    let res = crate::login::form(api.http.post(format!("{}/v1/access/oauth/token", api.base)), &pairs).send().await.with_context(|| crate::unreachable(&api.base))?;
    // The child grant's beat (read-your-writes across regions): a following `roll run` with it
    // reads in any region.
    crate::secrets::seen::saw(&api.base, "/v1/access/oauth/token", res.headers());
    let status = res.status();
    let body = res.text().await?;
    let out: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    if !status.is_success() {
        bail!("{}", out["error_description"].as_str().or(out["error"].as_str()).map_or_else(|| status.to_string(), str::to_string));
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    println!("{}", s(&out["access_token"]));
    eprintln!("{} ends in {} minutes (or when yours is revoked). It isn't shown again.", s(&out["grant_id"]), (out["expires_in"].as_i64().unwrap_or(0) + 59) / 60);
    Ok(())
}

pub async fn token(api: &Api, json_out: bool, cmd: Token, credential: &Credential) -> anyhow::Result<()> {
    match cmd {
        Token::Create(c) => {
            let (not_before, expires_at) = window(c.starts.as_deref(), &c.expires)?;
            let body = json!({ "name": c.name, "rules": rules(api, &c.rules).await?, "not_before": not_before, "expires_at": expires_at, "ip_allow": c.ip_allow, "rate_per_minute": c.rate, "ask_otherwise": c.ask_otherwise });
            let made = api.post("/v1/access/tokens", body).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&made)?);
                return Ok(());
            }
            print_grant(&made["grant"]);
            println!("\n{}\n", s(&made["token"]));
            eprintln!("Copy it now: it isn't shown again. Use it as ROLL_TOKEN, or as Authorization: Bearer for the API and MCP.");
        }
        Token::Approve { id } => decide(api, json_out, &id, true).await?,
        Token::Suspend { id, note } => {
            let g = api.post(&format!("/v1/access/tokens/{id}/suspend"), json!({ "note": note })).await?;
            lifecycle(json_out, &g, "suspended: it's refused until it's resumed (roll token resume)")?;
        }
        Token::Resume { id } => {
            let g = api.post(&format!("/v1/access/tokens/{id}/resume"), json!({})).await?;
            lifecycle(json_out, &g, "resumed: it works again")?;
        }
        Token::Sponsor { id, sponsor } => {
            let g = api.call(reqwest::Method::PUT, &format!("/v1/access/tokens/{id}/sponsor"), Some(json!({ "sponsor": sponsor }))).await?;
            lifecycle(json_out, &g, &format!("sponsored by {}", s(&g["sponsor"])))?;
        }
        Token::Confirm { id } => {
            let g = api.post(&format!("/v1/access/tokens/{id}/confirm"), json!({})).await?;
            lifecycle(json_out, &g, "confirmed: its review's clock starts again")?;
        }
        Token::Deny { id } => decide(api, json_out, &id, false).await?,
        Token::List { product, resource, workloads, pending, search, user, status, hint, limit, all, after } => {
            // A pending token is live; finding them all means every page.
            let (status, all) = if pending { (status.or(Some("live".into())), true) } else { (status, all) };
            let mut query: Vec<(&str, String)> = Vec::new();
            if workloads {
                query.push(("kind", "workload".into()));
            }
            for (k, v) in [("product", product), ("resource", resource), ("q", search), ("user", user), ("status", status), ("hint", hint)] {
                if let Some(v) = v {
                    query.push((k, v));
                }
            }
            if let Some(n) = limit {
                query.push(("limit", n.to_string()));
            }
            let filtered = !query.is_empty() || pending;
            let (list, next) = token_pages(api, &query, after, all).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&json!({ "tokens": list, "next": next }))?);
                return Ok(());
            }
            let list: Vec<&Value> = list.iter().filter(|g| !pending || g["pending"] == true).collect();
            if list.is_empty() {
                if filtered {
                    println!("none");
                } else {
                    println!("no tokens yet: roll token create <name> --preset read-only");
                }
            }
            for g in &list {
                print_grant(g);
            }
            if let Some(n) = next {
                eprintln!("more: the same command with --after {n}, or --all");
            }
        }
        Token::Show { id } => {
            let g = api.get(&format!("/v1/access/tokens/{id}")).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&g)?);
            } else {
                print_grant(&g);
            }
        }
        Token::Revoke { id } => {
            let g = api.call(reqwest::Method::DELETE, &format!("/v1/access/tokens/{id}"), None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&g)?);
            } else {
                println!("revoked {} ({})", s(&g["id"]), s(&g["name"]));
            }
        }
        Token::Request { product, allow, resource, environment, for_, reason, wait } => {
            let mut asked = api.post("/v1/access/requests", json!({ "product": product, "action": allow, "resource": resource, "environment": environment, "for": for_, "reason": reason })).await?;
            let id = s(&asked["id"]).to_string();
            if wait {
                eprintln!("waiting for a person to decide {id} (on roll's approvals page, in chat, or `roll mcp approve {id}`)…");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(600);
                while asked["state"] == "pending" && std::time::Instant::now() < deadline {
                    asked = api.get(&format!("/v1/access/approvals/{}?wait=55", urlencoding::encode(&id))).await?;
                }
            }
            if json_out {
                println!("{}", serde_json::to_string_pretty(&asked)?);
            } else {
                match asked["state"].as_str() {
                    Some("approved") => println!("{id} approved: this token may {allow} on {product} for {for_}"),
                    Some("denied") => anyhow::bail!("{id} denied{}", asked["reason"].as_str().map(|r| format!(": {r}")).unwrap_or_default()),
                    Some("pending") => println!("{id} waits for a person: {}", s(&asked["summary"])),
                    other => anyhow::bail!("{id} is {}", other.unwrap_or("unknown")),
                }
            }
        }
        Token::Tools { id } => {
            let seen = api.get(&format!("/v1/access/tokens/{}/tools", urlencoding::encode(&id))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&seen)?);
                return Ok(());
            }
            let tools = seen["tools"].as_array().cloned().unwrap_or_default();
            let changes = tools.iter().filter(|t| t["read_only"] != true).count();
            println!("{} tools ({changes} that change things), ~{} tokens of an agent's context", tools.len(), seen["context_tokens"].as_u64().unwrap_or(0));
            for t in &tools {
                let mark = if t["destructive"] == true { "!" } else if t["read_only"] == true { " " } else { "*" };
                println!("  {mark} {}", s(&t["name"]));
            }
            let prompts: Vec<String> = seen["prompts"].as_array().into_iter().flatten().map(|p| s(&p["name"])).collect();
            if !prompts.is_empty() {
                println!("prompts: {}", prompts.join(", "));
            }
        }
        Token::Tighten { id, days, apply } => {
            let t = api.get(&format!("/v1/access/tokens/{id}/tighten?days={days}")).await?;
            let days = t["days"].as_i64().unwrap_or(i64::from(days));
            if apply {
                // Applied over the rules it was made from; the grant as it is after.
                let g = api.post(&format!("/v1/access/tokens/{id}/tighten"), json!({ "from": t["from"], "days": days })).await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&g)?);
                } else if t["narrower"] == true {
                    print_grant(&g);
                } else {
                    println!("nothing to narrow: its rules are as they were");
                }
                return Ok(());
            }
            if json_out {
                println!("{}", serde_json::to_string_pretty(&t)?);
                return Ok(());
            }
            let n: i64 = t["used"].as_array().into_iter().flatten().filter_map(|u| u["count"].as_i64()).sum();
            if t["narrower"] != true {
                println!("{}", if n == 0 { "it made no requests in that time: revoke it if nothing needs it" } else { "it used everything its rules allow: nothing to narrow" });
                return Ok(());
            }
            println!("from {n} requests over {days} days, it would only be able to:");
            for r in t["rules"].as_array().into_iter().flatten() {
                println!("  {}", describe_rule(r));
            }
            eprintln!("roll token tighten {id} --apply to keep only that");
        }
        Token::Test { file } => crate::token_test::run(api, json_out, &file).await?,
        Token::WhoCan(args) => who_can(api, json_out, args).await?,
        Token::Policy(args) => policy(api, json_out, *args).await?,
        Token::Checkup => {
            let answer = api.get("/v1/access/checkup").await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&answer)?);
                return Ok(());
            }
            let list = answer["tokens"].as_array().cloned().unwrap_or_default();
            let policy = answer["policy"].as_array().cloned().unwrap_or_default();
            if list.is_empty() && policy.is_empty() {
                println!("nothing needs attention");
            }
            for e in &policy {
                println!("policy {}[{}] doesn't do what it says: {}: change it in the policy (roll access policy)", s(&e["list"]), e["index"], s(&e["why"]));
            }
            // Narrower rules are the hourly scan's, so they say when it ran.
            let scanned = when(&answer["computed_at"]);
            for c in &list {
                println!("{}  {}", s(&c["grant"]["id"]), s(&c["grant"]["name"]));
                for f in c["findings"].as_array().into_iter().flatten() {
                    let fix = match f["fix"].as_str().unwrap_or("") {
                        "revoke" => format!("roll token revoke {}", s(&c["grant"]["id"])),
                        "tighten" => format!("roll token tighten {} --apply", s(&c["grant"]["id"])),
                        "expire" => format!("roll token edit {} --expires 30d", s(&c["grant"]["id"])),
                        "limit_addresses" => format!("roll token edit {} --ip <cidr>", s(&c["grant"]["id"])),
                        "limit_rate" => format!("roll token edit {} --rate <n>", s(&c["grant"]["id"])),
                        // The whole rule set is replaced, so it's named as it stands.
                        "edit" => format!("roll token show {}, then roll token edit {} with the rules it should have", s(&c["grant"]["id"]), s(&c["grant"]["id"])),
                        "rotate_client" => "roll token client list, then roll token client rotate <mcl_…> --github owner/repo (or --public-key key.pub.pem)".to_string(),
                        // Its issuer is shared: the new identity names one project or repository.
                        "rotate_identity" => "roll token client list, then roll token client rotate <mcl_…> --issuer <its issuer> --subject <one project's or repository's subject> (e.g. --issuer https://oidc.circleci.com/org/<org id> --subject 'org/<org id>/project/<project id>/user/*')".to_string(),
                        other => other.to_string(),
                    };
                    let why = if f["kind"] == "narrower" { format!("{} (as of {scanned})", s(&f["why"])) } else { s(&f["why"]) };
                    println!("  {why}: {fix}");
                }
            }
        }
        Token::TakeBack { id, approval } => {
            let g = api.call(reqwest::Method::DELETE, &format!("/v1/access/tokens/{id}/temporary/{approval}"), None).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&g)?);
            } else {
                print_grant(&g);
            }
        }
        Token::Rotate { id, keep_old } => {
            let keep = keep_old.as_deref().map(|k| span(k, "--keep-old")).transpose()?.flatten().map(|ms| ms / 1000);
            let made = api.post(&format!("/v1/access/tokens/{id}/rotate"), json!({ "keep_old_for_s": keep })).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&made)?);
                return Ok(());
            }
            println!("{}", s(&made["token"]));
            eprintln!("The old secret stopped working. Copy this one now: it isn't shown again.");
        }
        Token::Edit(e) => {
            let mut patch = serde_json::Map::new();
            if let Some(n) = &e.name {
                patch.insert("name".into(), json!(n));
            }
            if e.rules.given() {
                patch.insert("rules".into(), rules(api, &e.rules).await?);
            }
            if let Some(x) = &e.expires {
                patch.insert("expires_at".into(), json!(expiry(x)?));
            }
            if let Some(ips) = &e.ip_allow {
                let ips: Vec<&String> = ips.iter().filter(|i| i.as_str() != "none").collect();
                patch.insert("ip_allow".into(), json!(ips));
            }
            if let Some(r) = &e.rate {
                let rate = match r.as_str() {
                    "none" => Value::Null,
                    n => json!(n.parse::<u32>().map_err(|_| anyhow::anyhow!("--rate is a number of requests a minute, or none"))?),
                };
                patch.insert("rate_per_minute".into(), rate);
            }
            if let Some(a) = e.ask_otherwise {
                patch.insert("ask_otherwise".into(), json!(a));
            }
            if patch.is_empty() {
                bail!("nothing to change: --name, --expires, --ip, --rate, --ask-otherwise, or new rules (--preset, --allow, --ask)");
            }
            let g = api.call(reqwest::Method::PATCH, &format!("/v1/access/tokens/{}", e.id), Some(Value::Object(patch))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&g)?);
            } else {
                print_grant(&g);
            }
        }
        Token::Narrow { rules, minutes, name } => narrow(api, json_out, &rules, minutes, name.as_deref()).await?,
        Token::Whoami => {
            let Some(source) = &credential.source else {
                bail!("no credential for {}: run `roll login`, or set ROLL_TOKEN", api.base);
            };
            let mut me = api.get("/v1/access").await?;
            if json_out {
                me["credential"] = json!({ "source": source, "unused": credential.unused });
                println!("{}", serde_json::to_string_pretty(&me)?);
                return Ok(());
            }
            println!("Using {source} for {}.", api.base);
            if me["kind"] == "operator" {
                println!("the operator: everything");
            } else {
                print_grant(&me["grant"]);
            }
            for u in &credential.unused {
                println!("note: {u} is set too, and isn't used: {source} wins.");
            }
        }
        Token::Client(cmd) => machine(api, json_out, cmd).await?,
        Token::Enterprise { what } => enterprise(api, json_out, what).await?,
        Token::Presets => {
            let c = api.get("/v1/access/catalog").await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&c["presets"])?);
                return Ok(());
            }
            for p in c["presets"].as_array().into_iter().flatten() {
                println!("{:<12} {}\n             {}", s(&p["id"]), s(&p["name"]), s(&p["description"]));
            }
            println!("\nproducts: {}", c["products"].as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(", "));
            println!("actions:  {}", c["actions"].as_array().into_iter().flatten().map(s).collect::<Vec<_>>().join(", "));
        }
    }
    Ok(())
}

/// The MCP server's URL for an API base.
pub(crate) fn server(api: &str) -> String {
    format!("{}/v1/mcp", api.trim_end_matches('/'))
}

/// How many tools a client takes in one request, if it's known to cap them: VS Code refuses a
/// request with more than 128 (its own included); Cursor is reported to drop tools past about 40.
/// With every product on, roll lists about 300, so these clients get search mode by default.
pub fn tool_limit(client: Client) -> Option<(&'static str, u32)> {
    match client {
        Client::Vscode => Some(("VS Code refuses more than 128 tools a request", 128)),
        Client::Cursor => Some(("Cursor is reported to drop tools past about 40", 40)),
        _ => None,
    }
}

/// How a connection narrows what the server offers it (docs/mcp.md): the URL's query, in the
/// dashboard's order (`toolsets`, `readonly`, `tools`, `lockdown`).
/// A toolset's product must be one roll has (`postgress` is caught here, not when a client first
/// connects and the server answers 400); an area's own name (`apps.observe`) is the server's to know.
pub fn check_toolsets(toolsets: &[String]) -> anyhow::Result<()> {
    for t in toolsets.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()) {
        let product = t.split_once('.').map_or(t.as_str(), |(p, _)| p);
        if !roll_auth::scope::PRODUCTS.contains(&product) {
            anyhow::bail!("no toolset {t:?}: one of {} (or an area, apps.observe)", roll_auth::scope::PRODUCTS.join(", "));
        }
    }
    Ok(())
}

pub fn with_mode(url: &str, toolsets: &[String], readonly: bool, search: bool, lockdown: bool) -> String {
    let mut q = Vec::new();
    let mut sets: Vec<String> = toolsets.iter().map(|t| t.trim().to_ascii_lowercase()).filter(|t| !t.is_empty()).collect();
    sets.sort();
    sets.dedup();
    if !sets.is_empty() {
        q.push(format!("toolsets={}", sets.join(",")));
    }
    if readonly {
        q.push("readonly=1".into());
    }
    if search {
        q.push("tools=search".into());
    }
    if lockdown {
        q.push("lockdown=1".into());
    }
    if q.is_empty() { url.to_string() } else { format!("{url}?{}", q.join("&")) }
}

/// The config for one client: OAuth by default, a bearer token header with one.
pub fn config(client: Client, url: &str, token: Option<&str>) -> String {
    let header = token.map(|t| format!("Bearer {t}"));
    match client {
        Client::ClaudeCode => {
            // One shell word: a mode's `&` would end the command and run it in the background.
            let url = if url.chars().all(|c| c.is_ascii_alphanumeric() || "_./:@%+=,-".contains(c)) { url.to_string() } else { format!("'{url}'") };
            match &header {
                Some(h) => format!("claude mcp add --transport http roll {url} --header \"Authorization: {h}\""),
                None => format!("claude mcp add --transport http roll {url}"),
            }
        }
        Client::Codex => match &header {
            Some(_) => format!("# ~/.codex/config.toml\n[mcp_servers.roll]\nurl = \"{url}\"\nbearer_token_env_var = \"ROLL_TOKEN\""),
            None => format!("# ~/.codex/config.toml (then: codex mcp login roll)\n[mcp_servers.roll]\nurl = \"{url}\""),
        },
        Client::Vscode => {
            let mut s = json!({ "type": "http", "url": url });
            if let Some(h) = &header {
                s["headers"] = json!({ "Authorization": h });
            }
            // VS Code 1.146's own files (its .vscode/mcp.json goes in February 2027): the user's, so a
            // token never lands in a repository's file.
            let file = if header.is_some() { "// ~/.copilot/mcp-config.json" } else { "// ~/.copilot/mcp-config.json, or .mcp.json at a workspace's root" };
            format!("{file}\n{}", serde_json::to_string_pretty(&json!({ "mcpServers": { "roll": s } })).unwrap_or_default())
        }
        Client::Cursor | Client::ClaudeDesktop | Client::Json => {
            let mut s = json!({ "url": url });
            if let Some(h) = &header {
                s["headers"] = json!({ "Authorization": h });
            }
            let file = match client {
                Client::Cursor => "// ~/.cursor/mcp.json\n",
                Client::ClaudeDesktop => "// Claude Desktop: Settings → Connectors → Add custom connector, or claude_desktop_config.json\n",
                _ => "",
            };
            format!("{file}{}", serde_json::to_string_pretty(&json!({ "mcpServers": { "roll": s } })).unwrap_or_default())
        }
    }
}

/// A request as whoever decides it reads it, each on a line of its own: what it does, the call with
/// its query, all that one yes covers, why it asked, and what it sends. Whoever asks picks most of
/// it, so nothing in it can break a line or hide.
fn approval_text(a: &Value) -> String {
    format!("{}\n  {}", about_text(a), sends_text(&a["args"]))
}

/// [`approval_text`] without what it sends.
fn about_text(a: &Value) -> String {
    let text = |k: &str| a[k].as_str().filter(|v| !v.is_empty()).map(line);
    let tool = text("tool").map(|t| format!(" via {t}")).unwrap_or_default();
    let query = text("query").map(|q| format!("?{q}")).unwrap_or_default();
    let mut out = vec![
        format!("{}  {}  {}{tool}  ({}, {})", s(&a["id"]), s(&a["state"]), line(&s(&a["summary"])), line(&s(&a["grant_name"])), when(&a["created_at"])),
        format!("{} {}{query}", line(&s(&a["method"])), line(&s(&a["path"]))),
    ];
    // The headers that change what it does: those roll has words for stand in the summary already.
    for c in a["carries"].as_array().into_iter().flatten() {
        let says = s(&c["says"]);
        match c["value"].as_str() {
            Some(v) => out.push(format!("{}: {}", line(&says), spaced(&line(v)))),
            None if s(&a["summary"]).contains(&says) => {}
            None => out.push(line(&says)),
        }
    }
    let within = [("environment", "environment"), ("scope_path", "folder"), ("scope_index", "index"), ("scope_key", "key")];
    let within: Vec<_> = within.iter().filter_map(|(k, word)| Some(format!("{word} {}", text(k)?))).collect();
    if !within.is_empty() {
        out.push(format!("in {}", within.join(", ")));
    }
    // What it needs besides, as the exact rules a yes gives for it.
    for rule in [&a["also"]].into_iter().chain(a["also_more"].as_array().into_iter().flatten()).filter(|r| !r.is_null()) {
        out.push(format!("one yes also covers {}", rule_text(rule)));
    }
    out.extend(text("flow").map(|w| format!("flow guard: {w}. Approving lets this destination through for an hour.")));
    out.extend(text("unusual").map(|w| format!("unusual: {w}. Approving lets it through for the rest of the day.")));
    out.extend(asked_because(&a["asked_because"]).map(|why| format!("asked because {why}")));
    out.join("\n  ")
}

/// What a request sends, whole.
fn sends_text(args: &Value) -> String {
    if args.is_null() {
        return "it sends nothing".into();
    }
    format!("it sends {}", spaced(&crate::mcp_upstream::json_text(args).replace('\n', "\n  ")))
}

/// Text with a long run of spaces, which would push what follows it out of sight, said:
/// `[5000 spaces]`.
fn spaced(text: &str) -> String {
    const GAP: usize = 80;
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(|c: char| c != '\n' && c.is_whitespace()) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = rest.find(|c: char| c == '\n' || !c.is_whitespace()).unwrap_or(rest.len());
        let n = rest[..end].chars().count();
        if n < GAP { out.push_str(&rest[..end]) } else { out.push_str(&format!("[{n} spaces]")) }
        rest = &rest[end..];
    }
    out + rest
}

/// A rule in a line: "reveal secrets prj_x (environments [\"production\"])", with every limit it has.
fn rule_text(r: &Value) -> String {
    let actions = r["actions"].as_object().map(|a| a.keys().cloned().collect::<Vec<_>>().join(" and ")).unwrap_or_default();
    let which = match r["resources"].as_array() {
        Some(l) => l.iter().map(|x| x["id"].as_str().filter(|_| x.as_object().is_some_and(|o| o.len() == 1)).map_or_else(|| x.to_string(), str::to_string)).collect::<Vec<_>>().join(", "),
        None => "(all of it)".into(),
    };
    let limits: Vec<String> = r.as_object().into_iter().flatten().filter(|(k, v)| !matches!(k.as_str(), "product" | "actions" | "resources") && !v.is_null()).map(|(k, v)| format!("{k} {v}")).collect();
    let limits = if limits.is_empty() { String::new() } else { format!(" ({})", limits.join(", ")) };
    line(&format!("{actions} {} {which}{limits}", s(&r["product"])))
}

/// Why a request can't be shown whole: roll keeps the start of a long text or list, and only the
/// size of a body that isn't JSON (`roll_access::redact`). A secret isn't that: it's `[redacted]`
/// where it stands, for everyone who decides.
fn unshown(args: &Value) -> Option<String> {
    let size = args.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("bytes")?.as_u64());
    match size {
        Some(n) => Some(format!("roll kept only the size of what it sends ({n} bytes)")),
        None => lost(args).then(|| "roll kept only a part of what it sends (cut where it says …)".into()),
    }
}

fn lost(v: &Value) -> bool {
    // As many as roll keeps: an older roll didn't say that there were more.
    const KEPT: usize = 100;
    match v {
        Value::String(x) => x == "…" || x.contains("… (") && x.ends_with(" bytes)") || x.starts_with("… (") && x.ends_with(" more)"),
        Value::Array(l) => l.len() >= KEPT || l.iter().any(lost),
        Value::Object(o) => o.len() >= KEPT || o.iter().any(|(k, x)| k == "…" || lost(x)),
        _ => false,
    }
}

/// `roll mcp approve`: nobody says yes to what they weren't shown. The request is printed whole and
/// asked about; one that can't be is decided on the dashboard. Without a terminal there's nobody
/// to ask, and it's printed all the same.
async fn approve(api: &Api, json_out: bool, id: &str, remember: Option<String>, yes: bool) -> anyhow::Result<()> {
    let at = format!("/v1/access/approvals/{}", urlencoding::encode(id));
    let a = api.get(&at).await?;
    let mut shown = approval_text(&a);
    // A long one leaves only its end on the screen: what it does is said again under it.
    if shown.len() > 1500 || shown.lines().count() > 20 {
        shown = format!("{shown}\n\n{}", about_text(&a));
    }
    // `--json` keeps stdout for the answer.
    if json_out { eprintln!("{shown}") } else { println!("{shown}") }
    if a["state"] != "pending" {
        bail!("{id} is {}: there's nothing to approve", s(&a["state"]));
    }
    if let Some(why) = unshown(&a["args"]) {
        bail!("not approved: {why}, so decide it in the dashboard: {}/approvals?id={}", crate::mcp_upstream::dashboard(api), urlencoding::encode(id));
    }
    if !yes && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        let same = if a["also"].is_null() { "the same action on the same resource" } else { "the same action on the same resource and all that one yes covers" };
        let after = match remember.as_deref() {
            Some("always") => format!(", and {same} from now on without asking"),
            Some(r) => format!(", and {same} without asking for a while ({r})"),
            None => String::new(),
        };
        if !crate::mcp_adopt::ask(&format!("Approve \"{}\" for {}{after}?", line(&s(&a["summary"])), line(&s(&a["grant_name"]))))? {
            bail!("not approved: it still waits");
        }
    }
    let body = remember.map_or_else(|| json!({}), |r| json!({ "remember": r }));
    let a = api.post(&format!("{at}/approve"), body).await?;
    // Where roll's policy wants more than one person's.
    let done = if a["state"] == "pending" { "your yes is in, and it waits for another person's" } else { "approved" };
    if json_out { println!("{}", serde_json::to_string_pretty(&a)?) } else { println!("{done}: {}", line(&s(&a["summary"]))) }
    Ok(())
}

/// An approval's `asked_because` in words (docs/permissions.md, "Why it asked"), naming the
/// token's rule by its number (from 1, as the dashboard does) when one of its rules asked.
fn asked_because(b: &Value) -> Option<String> {
    // roll's mail's words (`roll_access::decided::AskKind::words`): roll-access isn't the CLI's.
    let words = match b["kind"].as_str()? {
        "rule" => "one of the token's rules asks a person for this",
        "ask_otherwise" => "the token's rules don't allow it, and the token asks a person for anything else",
        "agents_ask" => "roll's policy asks a person first when an agent does this",
        "over_quota" => "the token used its daily quota for this",
        "flow_guard" => "roll's flow guard holds an agent's call that sends data out after it read outside text and private data",
        "unusual" => "this is unusual for the token, and roll's policy asks a person first then",
        "access_request" => "the token asks for one more rule for a while",
        "client_changed" => "the connection's client changed since it was consented to",
        "elevation" => "a person asks for a role for a while",
        _ => return None,
    };
    // The rule that asked, past any wrapping (a quota spent, constraints missed).
    let mut rule = &b["rule"];
    while matches!(rule["kind"].as_str(), Some("over_quota" | "unmet")) && !rule["rule"].is_null() {
        rule = &rule["rule"];
    }
    // The policy's agents_ask and a spent quota ask about what one of its rules allowed.
    let allowed = matches!(b["kind"].as_str(), Some("agents_ask" | "over_quota"));
    Some(match (rule["kind"].as_str(), rule["index"].as_u64()) {
        (Some("rule"), Some(i)) if allowed => format!("{words} (its rule {} allowed it)", i + 1),
        (Some("rule"), Some(i)) => format!("{words} (its rule {})", i + 1),
        _ => words.to_string(),
    })
}

pub async fn mcp(api: &Api, json_out: bool, cmd: Mcp) -> anyhow::Result<()> {
    match cmd {
        Mcp::Config { client, with_token, toolsets, readonly, lockdown, search, all_tools } => {
            // Search mode for every client: the whole list costs an agent tens of thousands of
            // tokens of its context before it does anything (docs/mcp.md, "Toolsets").
            let search = search || !all_tools;
            if let (Some((why, _)), false, false) = (tool_limit(client), search, json_out) {
                eprintln!("every tool: {why}, and roll lists more than that (leave out --all-tools for search mode)");
            }
            check_toolsets(&toolsets)?;
            println!("{}", config(client, &with_mode(&server(&api.base), &toolsets, readonly, search, lockdown), with_token.as_deref()));
            // Claude Code's permissions go by tool name: this one keeps its destructive runs asking
            // (`roll mcp install` writes it).
            if client == Client::ClaudeCode && search && !json_out {
                eprintln!("then add \"{}\" to permissions.ask in ~/.claude/settings.json, so Claude Code asks before roll deletes or deploys anything", crate::mcp_install::CLAUDE_ASK);
            }
        }
        Mcp::Plugin { out, toolsets, readonly, lockdown, all_tools } => {
            check_toolsets(&toolsets)?;
            if out.exists() && std::fs::read_dir(&out).map(|mut d| d.next().is_some()).unwrap_or(true) {
                anyhow::bail!("{} isn't empty: write the plugin to a new folder", out.display());
            }
            let url = with_mode(&server(&api.base), &toolsets, readonly, !all_tools, lockdown);
            // The skills this connection is offered, as a host would read them over MCP.
            let path = url.strip_prefix(api.base.trim_end_matches('/')).unwrap_or("/v1/mcp").to_string();
            let rpc = |method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            let listed = api.post(&path, rpc("skills/list", json!({}))).await?;
            let mut skills = Vec::new();
            for s in listed["result"]["skills"].as_array().into_iter().flatten() {
                let (Some(name), Some(uri)) = (s["frontmatter"]["name"].as_str(), s["uri"].as_str()) else { continue };
                let read = api.post(&path, rpc("resources/read", json!({ "uri": uri }))).await?;
                if let Some(text) = read["result"]["contents"][0]["text"].as_str() {
                    skills.push((name.to_string(), text.to_string()));
                }
            }
            let n = crate::mcp_install::write_plugin(&out, &url, env!("CARGO_PKG_VERSION"), &skills)?;
            println!("wrote roll's plugin to {} ({n} skills): add the folder in your agent's plugins (it asks you to sign in to roll)", out.display());
        }
        Mcp::Install { clients, dry_run, toolsets, readonly, lockdown, all_tools } => {
            check_toolsets(&toolsets)?;
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from).ok_or_else(|| anyhow::anyhow!("no home directory (HOME)"))?;
            let claude = |args: &[&str]| std::process::Command::new("claude").args(args).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success());
            let here = crate::mcp_install::Here { home, on_path: &crate::mcp_install::on_path, claude: &claude };
            let clients = if clients.is_empty() { crate::mcp_install::found(&here) } else { clients };
            if clients.is_empty() {
                println!("no MCP client found here (Claude Code, Cursor, VS Code, Codex): roll mcp config <client> prints a config to add by hand");
            }
            for client in clients {
                let search = !all_tools;
                let url = with_mode(&server(&api.base), &toolsets, readonly, search, lockdown);
                match crate::mcp_install::install(&here, client, &url, dry_run) {
                    Ok(o) => println!("{}{o}", if dry_run { "would be " } else { "" }),
                    Err(e) => eprintln!("{client:?}: {e}"),
                }
            }
        }
        Mcp::Adopt { clients, dry_run, yes, project, move_credentials, all_tools } => {
            let url = |_: Client| with_mode(&server(&api.base), &[], false, !all_tools, false);
            let a = crate::mcp_adopt::Adopt { clients, dry_run, yes, project, move_credentials };
            return crate::mcp_adopt::adopt(api, json_out, a, url).await;
        }
        Mcp::Policy { cmd: PolicyCmd::Export { client, out } } => return crate::mcp_adopt::export(client, &server(&api.base), out),
        Mcp::Approvals { all } => {
            let path = if all { "/v1/access/approvals" } else { "/v1/access/approvals?state=pending" };
            let list = api.get(path).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&list)?);
                return Ok(());
            }
            let list = list.as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("nothing waits for you");
            }
            for a in &list {
                println!("{}", approval_text(a));
            }
        }
        Mcp::Approve { id, yes, remember } => approve(api, json_out, &id, remember, yes).await?,
        Mcp::Deny { id, reason } => {
            let a = api.post(&format!("/v1/access/approvals/{id}/deny"), json!({ "reason": reason })).await?;
            if json_out { println!("{}", serde_json::to_string_pretty(&a)?) } else { println!("denied: {}", s(&a["summary"])) }
        }
        Mcp::Upstream { cmd } => return crate::mcp_upstream::upstream(api, json_out, cmd).await,
        Mcp::Export { upstreams } => return crate::mcp_code::export(api, &upstreams).await,
        Mcp::Plan { file } => return crate::mcp_code::plan(api, json_out, &file).await,
        Mcp::Apply { file, yes } => return crate::mcp_code::apply(api, json_out, &file, yes).await,
        Mcp::Sinks(args) => return sinks(api, json_out, args).await,
        Mcp::Audit(args) => return audit(api, json_out, *args).await,
        Mcp::Notify { install, channel, approver, off } => {
            let v = match (install, channel, off) {
                (Some(i), Some(c), _) => {
                    let (ids, people) = chat_approvers(&approver);
                    let mut chat = json!({ "install": i, "channel": c.trim_start_matches('#'), "approvers": ids });
                    if !people.is_empty() {
                        chat["people"] = json!(people);
                    }
                    api.call(reqwest::Method::PUT, "/v1/access/notify", Some(json!({ "chat": chat }))).await?
                }
                (_, _, true) => api.call(reqwest::Method::PUT, "/v1/access/notify", Some(json!({ "chat": null }))).await?,
                _ => api.get("/v1/access/notify").await?,
            };
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
            } else if v["chat"].is_null() {
                println!("approvals go only to the dashboard and `roll mcp approvals`");
            } else {
                let people = &v["chat"]["people"];
                let who: Vec<String> = v["chat"]["approvers"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).map(|u| people[u].as_str().map_or(u.to_string(), |p| format!("{u} ({p})"))).collect()).unwrap_or_default();
                println!("approvals are also posted to {} in {}; decided there by {}", s(&v["chat"]["channel"]), s(&v["chat"]["install"]), who.join(", "));
            }
        }
    }
    Ok(())
}

/// `roll access who-can` (and its old name, `roll token who-can`).
pub async fn who_can(api: &Api, json_out: bool, args: WhoCan) -> anyhow::Result<()> {
    let WhoCan { product, resource, action, index, environment } = args;
    let mut query = vec![format!("product={}", urlencoding::encode(&product)), format!("resource={}", urlencoding::encode(&resource)), format!("action={}", urlencoding::encode(&action))];
    for (k, v) in [("index", &index), ("environment", &environment)] {
        if let Some(v) = v {
            query.push(format!("{k}={}", urlencoding::encode(v)));
        }
    }
    // Every page, by the last line's id.
    let mut lines: Vec<Value> = Vec::new();
    let mut page = api.get(&format!("/v1/access/reach?{}&limit=500", query.join("&"))).await?;
    loop {
        lines.extend(page["lines"].as_array().cloned().unwrap_or_default());
        let Some(next) = page["next"].as_str().map(str::to_string) else { break };
        page = api.get(&format!("/v1/access/reach?{}&limit=500&after={}", query.join("&"), urlencoding::encode(&next))).await?;
    }
    if json_out {
        page["lines"] = json!(lines);
        page["next"] = Value::Null;
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(());
    }
    if lines.is_empty() {
        println!("nobody you may see can {action} it");
    }
    for l in &lines {
        let who = match (l["handle"].as_str(), l["kind"].as_str()) {
            (Some(h), Some("person" | "admin")) => h.to_string(),
            (Some(h), _) => format!("{} (as {h})", s(&l["name"])),
            _ => s(&l["name"]),
        };
        let why = match (&l["role"], &l["rule"]) {
            (Value::Object(r), _) if r.contains_key("role") => format!("{} in {}", s(&r["role"]), s(&r["project"])),
            (Value::Object(_), _) => "their own".to_string(),
            (_, r) if r.is_object() => describe_rule(r),
            _ if l["ask_otherwise"] == true => "asks for anything else".to_string(),
            _ => "everything".to_string(),
        };
        println!("{:<5}  {:<14}  {:<26}  {who}: {why}", s(&l["outcome"]), s(&l["kind"]), s(&l["id"]));
    }
    if let Some(p) = page["people"].as_str() {
        eprintln!("{p}");
    }

    Ok(())
}

/// `roll access policy` (and its old name, `roll token policy`).
pub async fn policy(api: &Api, json_out: bool, args: AccessPolicy) -> anyhow::Result<()> {
    let AccessPolicy { max_days, require_expiry, no_limit, max_idle_days, max_rate_per_minute, max_tokens_per_person, approval_rules, no_approval_rules, unusual } = args;
    let mut p = api.get("/v1/access/policy").await?;
    for (key, v) in [("max_idle_days", max_idle_days), ("max_rate_per_minute", max_rate_per_minute), ("max_tokens_per_person", max_tokens_per_person)] {
        if let Some(n) = v {
            p[key] = if n == 0 { Value::Null } else { json!(n) };
        }
    }
    let rules_changed = no_approval_rules || !approval_rules.is_empty();
    if no_approval_rules {
        p["approval_rules"] = json!([]);
    }
    if !approval_rules.is_empty() {
        let mut all = p["approval_rules"].as_array().cloned().unwrap_or_default();
        all.extend(approval_rules);
        p["approval_rules"] = json!(all);
    }
    if let Some(u) = &unusual {
        p["unusual"] = json!(u);
    }
    if max_days.is_some() || require_expiry.is_some() || no_limit || max_idle_days.is_some() || max_rate_per_minute.is_some() || max_tokens_per_person.is_some() || rules_changed || unusual.is_some() {
        if let Some(d) = max_days {
            p["max_days"] = json!(d);
        }
        if no_limit {
            p["max_days"] = Value::Null;
        }
        if let Some(r) = require_expiry {
            p["require_expiry"] = json!(r);
        }
        p = api.call(reqwest::Method::PUT, "/v1/access/policy", Some(p)).await?;
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&p)?);
    } else {
        let days = p["max_days"].as_u64().map_or_else(|| "no limit".to_string(), |d| format!("at most {d} days"));
        let must = if p["require_expiry"].as_bool() == Some(true) { ", and must expire" } else { "" };
        let idle = p["max_idle_days"].as_u64().map(|d| format!("; unused for {d} days, they stop")).unwrap_or_default();
        println!("tokens live {days}{must}{idle}");
        let rate = p["max_rate_per_minute"].as_u64().map_or_else(|| "no cap".to_string(), |r| format!("at most {r}"));
        let each = p["max_tokens_per_person"].as_u64().unwrap_or(100);
        println!("a person holds at most {each} tokens and connections; requests a minute per token: {rate}");
        let asks = if p["unusual"] == "ask" { "alerts and asks a person" } else { "alerts" };
        println!("a token's unusual request {asks}");
        for r in p["approval_rules"].as_array().into_iter().flatten() {
            let names = |k: &str, none: &str| r[k].as_array().map_or_else(|| none.to_string(), |l| l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "));
            println!(
                "{} {} in {}: {} approvals from {}",
                r["product"].as_str().unwrap_or("?"),
                names("actions", "anything"),
                names("environments", "every environment"),
                r["approvals"],
                names("approvers", "anyone who decides (never the token's own person)")
            );
        }
    }

    Ok(())
}

/// `roll access sinks` (and its old name, `roll mcp sinks`).
pub async fn sinks(api: &Api, json_out: bool, args: Sinks) -> anyhow::Result<()> {
    let Sinks { what } = args;
    let out = match what {
        Some(SinkCmd::Add { otlp: Some(otlp), headers, from_start, .. }) => {
            let headers = collector_headers(&headers)?;
            api.post("/v1/access/audit/sinks", json!({ "kind": "otlp", "url": otlp, "headers": headers, "from_start": from_start })).await?
        }
        Some(SinkCmd::Add { url, from_start, .. }) => api.post("/v1/access/audit/sinks", json!({ "url": url, "from_start": from_start })).await?,
        Some(SinkCmd::Retry { id }) => api.post(&format!("/v1/access/audit/sinks/{id}/retry"), json!({})).await?,
        Some(SinkCmd::Skip { id }) => api.post(&format!("/v1/access/audit/sinks/{id}/skip"), json!({})).await?,
        Some(SinkCmd::Rm { id }) => api.call(reqwest::Method::DELETE, &format!("/v1/access/audit/sinks/{id}"), None).await?,
        None => api.get("/v1/access/audit/sinks").await?,
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else if let Some(secret) = out["secret"].as_str() {
        println!("streaming the audit log to {} as {}", s(&out["sink"]["url"]), s(&out["sink"]["id"]));
        println!("signing secret (shown once): {secret}");
    } else if out["sink"]["kind"] == "otlp" {
        println!("streaming the audit log over OTLP to {} as {}", s(&out["sink"]["url"]), s(&out["sink"]["id"]));
    } else if let Some(list) = out.as_array() {
        if list.is_empty() {
            println!("the audit log isn't streamed anywhere (roll access sinks add https://…)");
        }
        for k in list {
            let err = k["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default();
            let kind = if k["kind"] == "otlp" { "otlp " } else { "" };
            println!("{}  {:<6} {kind}{}  sent {}{err}", s(&k["id"]), s(&k["status"]), s(&k["url"]), when(&k["delivered_at"]));
            if k["status"] != "partial" && k["last_partial_at"].is_i64() {
                println!("  last taken in part {}: {} records rejected", when(&k["last_partial_at"]), k["last_partial_rejected"]);
            }
        }
    } else if let Some(n) = out["skipped"].as_i64() {
        println!("skipped {n} rows: the sink goes on from the next");
    } else {
        println!("done");
    }

    Ok(())
}

/// `roll access audit` (and its old name, `roll mcp audit`).
pub async fn audit(api: &Api, json_out: bool, args: Audit) -> anyhow::Result<()> {
    let Audit { what, filters } = args;
    match what {
        Some(AuditCmd::Verify { since, file, jwks, save, allow_unsigned_tail }) => return verify_audit(api, json_out, since, file, jwks, save, allow_unsigned_tail).await,
        Some(AuditCmd::Digests { limit }) => {
            let d = api.get(&format!("/v1/access/audit/digests?limit={limit}")).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&d)?);
                return Ok(());
            }
            if d["chained"] != true {
                println!("the audit log isn't chained on this server (it needs ROLL_SECRET_KEY)");
                return Ok(());
            }
            let h = &d["head"];
            println!("head #{} ({}), the log starts at #{}{}", s(&h["seq"]), when(&h["at"]), s(&h["start"]), if h["intact"] == true { "" } else { "; the head isn't one roll wrote" });
            for k in d["jwks"]["keys"].as_array().into_iter().flatten() {
                println!("key {}{}", s(&k["kid"]), if k["retired_at"].is_null() { " (signs now)" } else { " (retired)" });
            }
            for g in d["digests"].as_array().into_iter().flatten() {
                println!("digest #{}  {}", s(&g["seq"]), when(&g["at"]));
            }
        }
        None => {
            let AuditFilters { format, token, connection, user, source, product, decision, resource, action, since, before, limit } = filters;
            let mut q = url::form_urlencoded::Serializer::new(String::new());
            q.append_pair("limit", &limit.to_string());
            for (k, t) in [("since", since), ("before", before)] {
                if let Some(t) = t {
                    q.append_pair(k, &crate::secrets::parse_time(&t)?.to_string());
                }
            }
            for (k, v) in [("grant", token), ("connection", connection), ("user", user), ("source", source), ("product", product), ("decision", decision), ("resource", resource), ("action", action), ("format", format.clone())] {
                if let Some(v) = v {
                    q.append_pair(k, &v);
                }
            }
            if format.is_some() {
                print!("{}", api.get_text(&format!("/v1/access/audit?{}", q.finish())).await?);
                return Ok(());
            }
            let log = api.get(&format!("/v1/access/audit?{}", q.finish())).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&log)?);
                return Ok(());
            }
            for e in log.as_array().into_iter().flatten() {
                let who = e["grant_name"].as_str().unwrap_or("operator");
                let what = e["tool"].as_str().map(str::to_string).unwrap_or_else(|| format!("{} {}", s(&e["method"]), s(&e["route"])));
                let res = e["resource"].as_str().map(|r| format!(" {r}")).unwrap_or_default();
                let conn = e["connection"].as_str().map(|c| format!(" {c}")).unwrap_or_default();
                println!("{:<8} {:<5} {}  {who}: {what}{res}  ({}){conn}", when(&e["at"]), s(&e["decision"]), s(&e["status"]), s(&e["action"]));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_approvers_can_name_their_account() {
        let (ids, people) = chat_approvers(&["U1=usr_ana".into(), "@U2".into()]);
        assert_eq!((ids, people.get("U1").map(String::as_str), people.len()), (vec!["U1".to_string(), "U2".to_string()], Some("usr_ana"), 1));
    }

    #[test]
    fn approval_rules_read_as_the_policy_takes_them() {
        assert_eq!(approval_rule("secrets:reveal@production=2").unwrap(), json!({ "product": "secrets", "actions": ["reveal"], "environments": ["production"], "approvals": 2 }));
        assert_eq!(approval_rule("postgres=1/usr_a, usr_b").unwrap(), json!({ "product": "postgres", "approvals": 1, "approvers": ["usr_a", "usr_b"] }));
        assert!(approval_rule("secrets:reveal").is_err() && approval_rule("=2").is_err() && approval_rule("apps=two").is_err());
    }

    #[test]
    fn expiry_and_dates() {
        assert!(expiry("never").unwrap().is_none());
        assert!(expiry("30d").unwrap().unwrap() > 0 && expiry("1y").is_err());
        assert_eq!(date(0), "1970-01-01");
        assert_eq!(date(1_794_509_022_828), "2026-11-12");
        assert!(config(Client::ClaudeCode, "https://api.roll.sh/v1/mcp", Some("rlt_x")).contains("Authorization: Bearer rlt_x"));
        // A connection's mode is its URL's query, in the dashboard's order.
        let url = "https://api.roll.sh/v1/mcp";
        assert_eq!(with_mode(url, &[], false, false, false), url);
        assert_eq!(with_mode(url, &["redis".into(), "Postgres".into()], true, true, true), format!("{url}?toolsets=postgres,redis&readonly=1&tools=search&lockdown=1"));
        assert!(tool_limit(Client::Vscode).is_some() && tool_limit(Client::ClaudeCode).is_none());
        // An area goes through; a product roll doesn't have is refused before a config is written.
        assert_eq!(with_mode(url, &["apps.observe".into()], false, false, false), format!("{url}?toolsets=apps.observe"));
        assert!(check_toolsets(&["apps.observe".into(), "postgres".into()]).is_ok() && check_toolsets(&["postgress".into()]).is_err());
        assert_eq!(config(Client::ClaudeCode, &format!("{url}?tools=search&lockdown=1"), None), format!("claude mcp add --transport http roll '{url}?tools=search&lockdown=1'"));
    }
}
