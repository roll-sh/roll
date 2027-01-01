//! roll apps from the command line (docs/apps/README.md): `roll up`, `roll deploy`, `roll logs`,
//! `roll domains` and `roll apps …`, all on `/v1/apps` (docs/apps/http-api.md).
//!
//! A directory remembers its service in `.roll/app.json` (roll's local state directory, never
//! committed), so `roll up`, `roll logs` and the rest need no flags after the first `roll up` or
//! `roll apps use` (a service made elsewhere: the dashboard, a repo). Commands other than
//! `roll up` find it in a parent directory too, as git finds its repo.

use crate::login::RollAuth as _;
use crate::{Api, ApiStatus, s};
use anyhow::{Context, bail};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Which service and environment a command acts on.
#[derive(Args, Clone, Debug, Default)]
pub struct Target {
    /// The service: an id (`svc_…`) or a name (default: the one this directory is linked to).
    #[arg(long, short = 's')]
    pub service: Option<String>,
    /// The workspace project, to tell services of the same name apart (and for new services).
    #[arg(long, short = 'p')]
    pub project: Option<String>,
    /// The environment.
    #[arg(long, short = 'e', default_value = "production")]
    pub env: String,
}

#[derive(Args)]
pub struct Up {
    /// The directory to deploy (default: this one).
    pub dir: Option<PathBuf>,
    #[command(flatten)]
    pub target: Target,
    /// Don't follow the build: print the deployment and return.
    #[arg(long, short = 'd')]
    pub detach: bool,
    /// What the deployment is (shown in the dashboard).
    #[arg(long, short = 'm')]
    pub message: Option<String>,
    /// Build from scratch: no cached layer, base images pulled again, and the service's
    /// dependency caches empty from here on.
    #[arg(long)]
    pub no_cache: bool,
    /// Deploy during the environment's deploy freeze (said in the deployment and the audit log).
    #[arg(long = "override")]
    pub override_freeze: bool,
    /// Build and health-check it without putting it live (Vercel's preview, Netlify's draft):
    /// it answers on its own URL, and `roll apps rollback <id>` puts it live.
    #[arg(long)]
    pub no_traffic: bool,
    /// Every service and database the directory's roll.toml declares (`[apps.<name>]`,
    /// `[databases.<name>]`): made where missing, linked, and deployed. The plan is printed
    /// first.
    #[arg(long)]
    pub all: bool,
    /// With `--all`: print the plan, change nothing.
    #[arg(long, requires = "all")]
    pub dry_run: bool,
}

#[derive(Args)]
pub struct Deploy {
    #[command(flatten)]
    pub target: Target,
    /// What to deploy once: a commit, or a branch or tag by name (default: its branch's head;
    /// the environment keeps following its branch).
    #[arg(long)]
    pub revision: Option<String>,
    /// Deploy this public image instead of the service's source.
    #[arg(long)]
    pub image: Option<String>,
    /// Deploy an image built on this machine (Fly's `--local-only`): `docker save` runs here and
    /// its layers go to the service's package in roll's registry, only the ones it lacks (where
    /// the node has roll packages; else the archive is uploaded).
    #[arg(long, conflicts_with_all = ["image", "revision", "image_file"])]
    pub local_image: Option<String>,
    /// Or an archive `docker save` wrote (`.tar`, gzipped or not; a gzipped one is uploaded).
    #[arg(long, conflicts_with_all = ["image", "revision"])]
    pub image_file: Option<PathBuf>,
    /// With `--local-image` or `--image-file`: upload the whole archive, not through roll's
    /// registry.
    #[arg(long, conflicts_with_all = ["image", "revision"])]
    pub tar: bool,
    /// Build and health-check it without putting it live: it answers on its own URL
    /// (`<id>--<host>`), and `roll apps rollback <id>` puts it live.
    #[arg(long)]
    pub no_traffic: bool,
    /// Build from scratch: no cached layer, base images pulled again, and the service's
    /// dependency caches empty from here on (for a build a stale cache keeps breaking).
    #[arg(long)]
    pub no_cache: bool,
    /// Deploy during the environment's deploy freeze (said in the deployment and the audit log).
    #[arg(long = "override")]
    pub override_freeze: bool,
    #[arg(long, short = 'd')]
    pub detach: bool,
}

#[derive(Args)]
pub struct Logs {
    #[command(flatten)]
    pub target: Target,
    /// Keep following.
    #[arg(long, short = 'f')]
    pub follow: bool,
    /// Lines from the end.
    #[arg(long, short = 'n', default_value_t = 200)]
    pub tail: usize,
    /// A deployment's build log instead of the runtime log (`latest` for the newest).
    #[arg(long, short = 'b')]
    pub build: Option<String>,
    /// Every service of the project (`--project`, else this directory's link's), each line
    /// named by its service (Railway's Log Explorer): merged by time, or followed together.
    #[arg(long, conflicts_with_all = ["build", "instance", "deployment", "service"])]
    pub all_services: bool,
    /// Only lines that contain this (any case), searched back through the stored logs.
    #[arg(long, short = 'g')]
    pub grep: Option<String>,
    /// Only lines from this long ago on: `30m`, `2h`, `7d`.
    #[arg(long)]
    pub since: Option<String>,
    /// Only lines from before this long ago (`2h`: what happened until two hours ago), read
    /// back through the stored logs.
    #[arg(long, conflicts_with = "follow")]
    pub before: Option<String>,
    /// Only this instance's lines (its name, or the number it ends with).
    #[arg(long)]
    pub instance: Option<String>,
    /// Only this deployment's instances' lines.
    #[arg(long)]
    pub deployment: Option<String>,
    /// Only this stream: `stdout`, `stderr` or `system`.
    #[arg(long)]
    pub stream: Option<String>,
    /// Only lines whose app says this level or a worse one (`warn`: warnings, errors and fatal),
    /// from JSON's `level`/`severity`, logfmt's `level=` or a leading `ERROR`.
    #[arg(long, value_parser = ["trace", "debug", "info", "warn", "error", "fatal"], conflicts_with_all = ["http", "build"])]
    pub level: Option<String>,
    /// Only lines whose fields say so, JSON's or logfmt's (`level:error user_id:42`; `key:*`
    /// there, `-key:value` not that, `req.method:POST` nested; Railway's `@attr:value`).
    #[arg(long = "where", value_name = "FIELDS", conflicts_with = "build")]
    pub fields: Option<String>,
    /// The requests instead (the proxy's access log): method, path, status, time.
    #[arg(long, conflicts_with = "build")]
    pub http: bool,
    /// With `--http`: only these statuses (`500`, `5xx`, `400-499`).
    #[arg(long, requires = "http")]
    pub status: Option<String>,
    /// With `--http`: only requests that took at least this many milliseconds.
    #[arg(long, requires = "http")]
    pub min_ms: Option<u64>,
    /// With `--http`: only answers roll gave itself, for this reason (`firewall`, `rate_limit`,
    /// `wake`…; `any`: all of them).
    #[arg(long, requires = "http")]
    pub by: Option<String>,
}

/// Where `roll domains verify` writes a domain's records first (`…/domains/{host}/configure`).
#[derive(clap::Args)]
pub struct DnsAt {
    /// The domain's DNS provider. Left out, it's the one the other flags are for.
    #[arg(long, value_parser = ["cloudflare", "route53", "clouddns", "digitalocean"])]
    provider: Option<String>,
    /// Cloudflare: a roll secret holding an API token (Zone:DNS:Edit on the domain's zone).
    #[arg(long, value_name = "ROLL_REF")]
    cloudflare_token: Option<String>,
    /// DigitalOcean: a roll secret holding an API token (the domain scope).
    #[arg(long, value_name = "ROLL_REF")]
    digitalocean_token: Option<String>,
    /// Route 53: the role roll assumes with its issuer's token (arn:aws:iam::…:role/…).
    #[arg(long, value_name = "ARN")]
    role_arn: Option<String>,
    /// Route 53: the domain's hosted zone (Z…).
    #[arg(long, value_name = "ID")]
    hosted_zone_id: Option<String>,
    /// Cloud DNS: the workload identity pool's provider that trusts roll's issuer
    /// (projects/<number>/locations/global/workloadIdentityPools/<pool>/providers/<provider>).
    #[arg(long, value_name = "NAME")]
    workload_identity_provider: Option<String>,
    /// Cloud DNS: the Google Cloud project the zone is in.
    #[arg(long, value_name = "PROJECT")]
    gcp_project: Option<String>,
    /// Cloud DNS: the zone's name.
    #[arg(long, value_name = "ZONE")]
    managed_zone: Option<String>,
    /// Cloud DNS: a service account to act as (left out, the environment's own principal in the
    /// pool writes).
    #[arg(long, value_name = "EMAIL")]
    service_account: Option<String>,
    /// Delete the name's A and AAAA records (its old host) for roll's CNAME.
    #[arg(long)]
    replace: bool,
}

impl DnsAt {
    /// `…/configure`'s body; none when no provider is named, so the domain is only checked.
    fn body(self) -> anyhow::Result<Option<Value>> {
        let fields = [("cloudflare_token", self.cloudflare_token), ("digitalocean_token", self.digitalocean_token), ("role_arn", self.role_arn), ("hosted_zone_id", self.hosted_zone_id), ("workload_identity_provider", self.workload_identity_provider), ("project", self.gcp_project), ("managed_zone", self.managed_zone), ("service_account", self.service_account)];
        let provider = self.provider.or_else(|| {
            let of = |f: &str| fields.iter().any(|(k, v)| *k == f && v.is_some());
            [("cloudflare", "cloudflare_token"), ("digitalocean", "digitalocean_token"), ("route53", "role_arn"), ("clouddns", "workload_identity_provider")].into_iter().find(|(_, f)| of(f)).map(|(p, _)| p.to_string())
        });
        let Some(provider) = provider else {
            anyhow::ensure!(!self.replace && fields.iter().all(|(_, v)| v.is_none()), "name where the domain's DNS is: --provider cloudflare, route53, clouddns or digitalocean");
            return Ok(None);
        };
        let mut body = json!({ "provider": provider });
        for (k, v) in fields {
            if let Some(v) = v {
                body[k] = json!(v);
            }
        }
        if self.replace {
            body["replace"] = json!(true);
        }
        Ok(Some(body))
    }
}

#[derive(Subcommand)]
pub enum Domains {
    /// The service's hostnames: its own and its custom domains.
    #[command(alias = "ls")]
    List {
        #[command(flatten)]
        target: Target,
    },
    /// Add a custom domain and print the DNS record it needs.
    Add {
        hostname: String,
        /// Its www pair too (`www.example.com` for `example.com`, or the other way round),
        /// redirecting to it, as Vercel and Render add both.
        #[arg(long)]
        www: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Take a hostname another environment holds by proving it's yours: the first run prints the
    /// TXT record to add, the next (once DNS has it) moves the domain here.
    Claim {
        hostname: String,
        #[command(flatten)]
        target: Target,
    },
    /// Check a custom domain's DNS now. Where its DNS is at Cloudflare, Route 53, Cloud DNS or
    /// DigitalOcean, its records are written there first: `--cloudflare-token roll://…` (a roll
    /// secret holding an API token, Zone:DNS:Edit on its zone), `--provider route53 --role-arn …
    /// --hosted-zone-id …` and `--provider clouddns --workload-identity-provider … --gcp-project …
    /// --managed-zone …` (no key: the role or the pool trusts roll's issuer), or
    /// `--digitalocean-token roll://…`.
    Verify {
        hostname: String,
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        at: DnsAt,
    },
    /// Remove a custom domain.
    #[command(alias = "rm")]
    Remove {
        hostname: String,
        #[command(flatten)]
        target: Target,
    },
    /// Change the environment's name on the roll domain (`<name>.<domain>`); the old one stops
    /// answering at once.
    Rename {
        name: String,
        #[command(flatten)]
        target: Target,
    },
    /// Make a custom domain redirect to another of the environment's hostnames (308), or serve
    /// again with `--to none`.
    Redirect {
        hostname: String,
        #[arg(long)]
        to: String,
        #[command(flatten)]
        target: Target,
    },
    /// Send a custom domain to another of the app's ports (an admin UI on 9000), published from
    /// the next deploy; `none`: the service's own port.
    Port {
        hostname: String,
        port: String,
        #[command(flatten)]
        target: Target,
    },
}

#[derive(Subcommand)]
// Parsed once per run: `set`'s many flags make it big, and boxing them would only obscure clap.
#[allow(clippy::large_enum_variant)]
pub enum AppsCmd {
    /// Services, with each environment's state and URL.
    #[command(alias = "ls")]
    List {
        #[arg(long, short = 'p')]
        project: Option<String>,
    },
    /// A service: settings, environments, instances.
    Show {
        #[command(flatten)]
        target: Target,
    },
    /// Make a service from a repo (`--repo owner/name`), a Git URL (`--git
    /// https://github.com/owner/name`; a private one with `--git-username` and its token on stdin),
    /// an image (`--image`) or a template (`--template mysql`: MySQL 8.4 on a volume, private,
    /// its passwords generated and sealed, linked for `DATABASE_URL`; `--template mongodb`:
    /// MongoDB 8 the same way, linked for `MONGODB_URL`; `--template rabbitmq`: RabbitMQ 4 the
    /// same way, linked for `AMQP_URL`).
    Create {
        name: String,
        #[arg(long, short = 'p')]
        project: String,
        /// A database or broker roll runs as a service: `mysql`, `mongodb` or `rabbitmq`.
        #[arg(long, conflicts_with_all = ["repo", "git", "image", "kind", "schedule", "timezone"])]
        template: Option<String>,
        #[arg(long, conflicts_with_all = ["image", "git"])]
        repo: Option<String>,
        /// A Git repository's URL: each new commit on its branch deploys.
        #[arg(long, conflicts_with = "image")]
        git: Option<String>,
        /// A private Git repository's login: this username, its token on stdin.
        #[arg(long, requires = "git")]
        git_username: Option<String>,
        /// The branch production follows (the repo's default when not given).
        #[arg(long)]
        branch: Option<String>,
        /// A subdirectory of the repo to build.
        #[arg(long)]
        root: Option<String>,
        #[arg(long)]
        image: Option<String>,
        /// web (default), worker or cron.
        #[arg(long = "type")]
        kind: Option<String>,
        /// The port the app listens on.
        #[arg(long)]
        port: Option<u16>,
        /// A cron service's schedule (five fields, in `--timezone`, else UTC).
        #[arg(long)]
        schedule: Option<String>,
        /// The zone a cron schedule's fields are in (IANA: `Europe/Budapest`); `UTC` for UTC.
        #[arg(long)]
        timezone: Option<String>,
    },
    /// Change a service's settings: `roll apps set --min 1 --max 5 --cpu 1 --memory 1024`. A text
    /// setting given as `none` goes back to its default.
    Set {
        #[command(flatten)]
        target: Target,
        /// A new name (part of its URLs).
        #[arg(long)]
        name: Option<String>,
        /// Build from this roll code repo (`owner/name`) from now on: the whole source is
        /// replaced, so a subdirectory goes with `--root` (none: the repo's root).
        #[arg(long, conflicts_with_all = ["image", "upload"])]
        repo: Option<String>,
        /// With `--repo`: the subdirectory to build.
        #[arg(long, requires = "repo")]
        root: Option<String>,
        /// Run this image from now on (its digest is pinned per deploy).
        #[arg(long, conflicts_with = "upload")]
        image: Option<String>,
        /// Deploy what `roll up` uploads from now on.
        #[arg(long)]
        upload: bool,
        /// `auto` (detect; a Dockerfile wins), `dockerfile`, or `buildpacks` (Cloud Native
        /// Buildpacks: the builder image's buildpacks detect and build it).
        #[arg(long, value_parser = ["auto", "dockerfile", "buildpacks"])]
        builder: Option<String>,
        /// The Dockerfile's path in the tree.
        #[arg(long)]
        dockerfile: Option<String>,
        /// `--builder buildpacks`' builder image (`none`: Heroku's heroku/builder:24, pinned).
        #[arg(long)]
        builder_image: Option<String>,
        /// The image a buildpacks build runs on (`none`: the builder's run image, or another
        /// builder's own image).
        #[arg(long)]
        run_image: Option<String>,
        /// A multi-stage Dockerfile's stage to build (`--target`); `none`: its last.
        #[arg(long)]
        stage: Option<String>,
        /// The install command, over the detected one.
        #[arg(long)]
        install: Option<String>,
        /// The build command, over the detected one.
        #[arg(long)]
        build_command: Option<String>,
        /// Where a static build's files are (`dist`, `out`, `public`): served as a static site;
        /// `none` goes back to detecting it.
        #[arg(long, value_name = "DIR")]
        output: Option<String>,
        /// The start command baked into the image at the build (`--start` runs over it, no
        /// rebuild).
        #[arg(long)]
        build_start: Option<String>,
        #[arg(long)]
        min: Option<u32>,
        #[arg(long)]
        max: Option<u32>,
        #[arg(long)]
        cpu: Option<f64>,
        #[arg(long)]
        memory: Option<u32>,
        #[arg(long)]
        port: Option<u16>,
        #[arg(long)]
        start: Option<String>,
        /// Run once per deploy before the switch (a migration); a failure stops the deploy.
        #[arg(long)]
        pre_deploy: Option<String>,
        /// A preview environment's teardown command, run once before it's deleted (`none` clears it).
        #[arg(long)]
        teardown: Option<String>,
        /// A preview environment's seed, run once after its first deploy goes live (`none` clears it).
        #[arg(long)]
        preview_seed: Option<String>,
        /// Another service of the project this one goes live after: a push's deploy waits for
        /// the leader's release of the same push (`none` clears it).
        #[arg(long)]
        release_after: Option<String>,
        /// How long such a deploy waits for its leader, in seconds (60–21600; `0` the default, 1800).
        #[arg(long)]
        release_wait: Option<u32>,
        /// The path checked at each deploy and every 10 s while running; `none`: the port
        /// accepting.
        #[arg(long)]
        health: Option<String>,
        /// How long a new instance has to pass its health check at a deploy.
        #[arg(long, value_name = "SECONDS")]
        health_timeout: Option<u32>,
        /// Seconds between two health checks while running (2–300; 0: the default, 10).
        #[arg(long, value_name = "SECONDS")]
        health_every: Option<u32>,
        /// Failed health checks in a row that replace an instance (1–10; 0: the default, 3).
        #[arg(long, value_name = "N")]
        health_failures: Option<u32>,
        /// A worker's health check: a shell command in its instance, healthy on exit 0; `none`
        /// removes it.
        #[arg(long, value_name = "COMMAND")]
        health_command: Option<String>,
        /// Alert when an instance's memory stays at this share of its limit for five minutes (0
        /// off).
        #[arg(long, value_name = "PERCENT")]
        alert_memory: Option<u8>,
        /// Alert when 5xx answers reach this share of five minutes' requests (0 off).
        #[arg(long, value_name = "PERCENT")]
        alert_errors: Option<u8>,
        /// Alert when p95 latency is at least this in three of five minutes (0 off).
        #[arg(long, value_name = "MS")]
        alert_p95: Option<u32>,
        /// Alert when its output holds this text (any case) `--alert-log-count` times in five
        /// minutes; `none` turns it off.
        #[arg(long, value_name = "TEXT")]
        alert_log: Option<String>,
        /// With `--alert-log`: how many times (default 10).
        #[arg(long)]
        alert_log_count: Option<u32>,
        /// Alert when each instance's CPU stays at this share of its vCPU for five minutes (0 off).
        #[arg(long, value_name = "PERCENT")]
        alert_cpu: Option<u8>,
        /// An alert on one of its own gauges, `name>100` or `name<1`, with ` for 5m` (1–5, default
        /// 3) and ` sum` after it; repeat for more, `none` clears them.
        #[arg(long, value_name = "RULE")]
        alert_metric: Vec<String>,
        /// `on`: alert when traffic drops or errors or p95 rise against the same hour over the
        /// last four weeks; `off`.
        #[arg(long, value_name = "on|off")]
        alert_anomaly: Option<String>,
        #[arg(long)]
        schedule: Option<String>,
        /// The zone a cron schedule's fields are in (IANA: `Europe/Budapest`).
        #[arg(long)]
        timezone: Option<String>,
        /// `web`, `worker` or `cron`.
        #[arg(long = "type", value_name = "TYPE")]
        kind: Option<String>,
        /// Requests one instance takes at once before another starts.
        #[arg(long)]
        concurrency: Option<u32>,
        /// Idle seconds before an instance is suspended (0: never).
        #[arg(long, value_name = "SECONDS")]
        suspend_after: Option<u32>,
        /// Idle seconds before it's stopped.
        #[arg(long, value_name = "SECONDS")]
        sleep_after: Option<u32>,
        /// A cron run's limit (default 3600); a web service's request limit to its answer's head (default 300; unanswered by then is a 504).
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u32>,
        /// A cron service's failed run is tried again this many times (0–5), after a backoff.
        #[arg(long)]
        retries: Option<u8>,
        /// A volume, `<mount>:<size in GB>` (`/data:5`), `:shared` after it for every instance to
        /// mount (many instances, overlapping deploys); `none` removes it.
        #[arg(long)]
        volume: Option<String>,
        /// Deploy a push only when it touches these paths (comma-separated, gitignore-style);
        /// `none`: every push.
        #[arg(long)]
        watch: Option<String>,
        /// System packages the generated Dockerfile installs (comma-separated: `ffmpeg,chromium`;
        /// apt, or apk on Alpine); `none`: no more.
        #[arg(long)]
        packages: Option<String>,
        /// The longest its build may take, in seconds (60–21600, held to the node's own limit);
        /// `none`: the node's.
        #[arg(long, value_name = "SECONDS")]
        build_timeout: Option<String>,
        /// Its builder: `small` (2 vCPU, 4 GiB; the default), `medium` (4, 8 GiB) or `large`
        /// (8, 16 GiB), its minutes metered by size on the fleet's builders.
        #[arg(long, value_name = "SIZE", value_parser = ["small", "medium", "large"])]
        build_size: Option<String>,
        /// Submodules fetched into the tree (`true`), or left out (`false`): a Git URL service's,
        /// or a roll code repo's.
        #[arg(long)]
        submodules: Option<bool>,
        /// The private roll code repos a roll code repo's submodules may come from (`acme/lib,acme/ui`;
        /// `none` clears it).
        #[arg(long, value_name = "REPOS")]
        submodule_repos: Option<String>,
        /// A Git URL service's Git LFS objects fetched in place of their pointers (`true`).
        #[arg(long)]
        lfs: Option<bool>,
        /// The language's OpenTelemetry agent in its image (Node, Python), started while its
        /// traces are on (`true`), or none (`false`).
        #[arg(long)]
        otel: Option<bool>,
        /// A gradual rollout: the shares of requests a new deployment takes in turn (`10,50`);
        /// `none` switches at once.
        #[arg(long, value_name = "PERCENTS")]
        rollout: Option<String>,
        /// How long each rollout step lasts.
        #[arg(long, value_name = "SECONDS")]
        rollout_step: Option<u32>,
        /// A step whose 5xx share reaches this (and beats the old deployment's) rolls back.
        #[arg(long, value_name = "PERCENT")]
        rollout_errors: Option<u8>,
        /// Each rollout step waits for a person once it passes (`true`), or advances by itself;
        /// `roll apps rollout advance|all|abort` decides.
        #[arg(long)]
        rollout_manual: Option<bool>,
        /// The environment's browser checks run against a new deployment's own URL before it
        /// takes any requests, and one that fails rolls it back (`true`), or not.
        #[arg(long)]
        rollout_checks: Option<bool>,
        /// A push nothing tested goes to a tenth of production's requests first, and is undone if
        /// it errors (`true`, the default), or switches at once (`false`).
        #[arg(long)]
        rollout_untested: Option<bool>,
        /// `false`: the old instances stop before the new ones start, so two never run at once
        /// (a bot, a scheduler); `true` (the default): the new ones start beside them.
        #[arg(long, value_name = "BOOL")]
        overlap: Option<bool>,
        /// The app speaks HTTP/2 without TLS (a gRPC server): `true` or `false`.
        #[arg(long)]
        h2c: Option<bool>,
        /// With `--h2c true`: its health is grpc.health.v1's check for this service (`.` for the
        /// whole server), in place of `--health`; `none` turns it off.
        #[arg(long, value_name = "SERVICE")]
        health_grpc: Option<String>,
        /// A worker follows a stream group's lag: `<stream>:<group>[:<per instance>]`, or `none`.
        #[arg(long, value_name = "STREAM:GROUP[:PER]")]
        scale: Option<String>,
        /// A worker follows a roll queue's depth: `<vhost>:<queue>[:<per instance>]` (the vhost a
        /// queue on the service's project), or `none`.
        #[arg(long, value_name = "VHOST:QUEUE[:PER]", conflicts_with = "scale")]
        scale_queue: Option<String>,
        /// A worker follows a queue in a roll Redis (the Redis on the service's project):
        /// `<redis>:<list|sidekiq|bullmq|celery>:<key or queue>[:<per instance>]`, or `none`.
        #[arg(long, value_name = "REDIS:KIND:NAME[:PER]", conflicts_with_all = ["scale", "scale_queue"])]
        scale_redis: Option<String>,
        /// With `--scale-redis` and sidekiq: its scheduled and retried jobs whose time has come
        /// count too.
        #[arg(long, requires = "scale_redis")]
        scale_due: bool,
        /// Public URLs (`true`), or only the project's private network (`false`).
        #[arg(long)]
        public: Option<bool>,
        /// A replaced instance's time to finish (its requests, then SIGTERM), 1–300 seconds;
        /// `0` goes back to 30.
        #[arg(long, value_name = "SECONDS")]
        drain: Option<u32>,
        /// A web service also scales on CPU: another instance while they average over this
        /// percent for a minute (10–100); `0` turns it off.
        #[arg(long, value_name = "PERCENT")]
        cpu_target: Option<u32>,
        /// An instance over this percent of its CPU counts as busy: it isn't put to sleep or
        /// scaled in (1–100); `0` turns it off.
        #[arg(long, value_name = "PERCENT")]
        busy_cpu: Option<u32>,
        /// And on memory: another instance while they average over this percent of their
        /// memory for a minute (10–100); `0` turns it off.
        #[arg(long, value_name = "PERCENT")]
        memory_target: Option<u32>,
        /// And on its answers' p95: another instance while a window's p95 is over this many ms
        /// (50–60000); `0` turns it off.
        #[arg(long, value_name = "MS")]
        latency_target: Option<u32>,
        /// An audience its instances may ask roll's OIDC issuer for, at `$ROLL_OIDC_URL` (repeat
        /// for more, at most five; replaces them all; the first is the default); `none` removes
        /// them.
        #[arg(long, value_name = "AUDIENCE")]
        oidc_audience: Vec<String>,
        /// A roll stream's records POSTed to a path as they arrive (repeat for more, at most
        /// four; replaces them all): `<stream>/<topic>/<group>:<path>[,dead_letter=<topic>]
        /// [,max_attempts=N][,max_in_flight=N][,environment=<env>][,auth=oidc]`; `none` removes
        /// them. `auth=oidc` signs each POST with roll's OIDC token instead of `CRON_SECRET`.
        #[arg(long, value_name = "RULE")]
        push: Vec<String>,
        /// A worker that stops: `always` started again, `on_failure`, or `never`.
        #[arg(long, value_parser = ["always", "on_failure", "never"])]
        restart: Option<String>,
        /// With `--restart on_failure`: failures in a row before it's left stopped (default 10).
        #[arg(long)]
        restart_tries: Option<u32>,
        /// Replace each instance once it's this many hours old (6–168), staggered and one at a
        /// time (a slow leak never builds to a crash); `0` turns it off.
        #[arg(long, value_name = "HOURS")]
        restart_every: Option<u32>,
        /// A web service keeps each visitor on one instance while it's up (`true`), or not.
        #[arg(long)]
        affinity: Option<bool>,
        /// Its port speaks TCP, not HTTP (`true`): a port of its own per environment.
        #[arg(long)]
        tcp: Option<bool>,
        /// Its port speaks UDP (`true`): a UDP port of its own per environment (one node).
        #[arg(long)]
        udp: Option<bool>,
        /// A deployment that crash-loops within ten minutes of going live is replaced by the one
        /// before it (`true`), or stays (`false`).
        #[arg(long)]
        rollback_on_crash: Option<bool>,
        /// Build the same revision again, without the cache, when one of its base images moves
        /// in its registry (`true`), or only say so (`false`).
        #[arg(long)]
        rebuild_on_base: Option<bool>,
        /// Fail a deploy whose image has a known vulnerability this severe or worse, before it
        /// goes live (`critical`, `high`, `medium`, `low`); `none`: never.
        #[arg(long, value_parser = ["critical", "high", "medium", "low", "none"])]
        block_on: Option<String>,
        /// At max instances, a request that finds every instance at its concurrency waits up to
        /// this many seconds (1–60) for one, then gets a 429; 0: it goes to the least busy.
        #[arg(long, value_name = "SECONDS")]
        queue: Option<u32>,
        /// Alert when this share of five minutes' requests found every instance busy at max
        /// instances (0 off; default 10).
        #[arg(long, value_name = "PERCENT")]
        alert_capacity: Option<u8>,
        /// An alert on one route, `[METHOD] /route 5xx>=N% p95>=Nms` (a route as `roll apps
        /// routes` names it, or `/api/*`); again for more, `none` for none.
        #[arg(long, value_name = "RULE")]
        alert_route: Vec<String>,
        /// A page loaded before a deploy keeps its deployment for a day (`true`), or talks to
        /// what's live (`false`).
        #[arg(long)]
        skew_protection: Option<bool>,
        /// With an objective: a rollout step fails past this burn rate (default 14.4); 0: the default.
        #[arg(long, value_name = "RATE")]
        rollout_slo_burn: Option<f64>,
        /// A rollout step fails when the new deployment's p95 is this many percent above the old
        /// one's; 0 off.
        #[arg(long, value_name = "PERCENT")]
        rollout_p95: Option<u32>,
        /// A floor by the clock, `FROM..TO=N` (`--floor 'mon 08:00..fri 18:00=3'`): at least N
        /// instances in that weekly window; again for more, `none` for none.
        #[arg(long, value_name = "FROM..TO=N")]
        floor: Vec<String>,
        /// With `--floor`: the time zone its windows are in (`Europe/Berlin`; default UTC).
        #[arg(long, value_name = "ZONE", requires = "floor")]
        floor_timezone: Option<String>,
        /// Any other run setting, as JSON (docs/apps/http-api.md's `Run`): `--set
        /// 'sidecars=[{"name":"redis","image":"redis:7"}]'`, `--set queue_s=null`.
        #[arg(long = "set", value_name = "FIELD=JSON")]
        set: Vec<String>,
    },
    /// A copy of the service in its project (Railway's Duplicate): its source, build and run
    /// settings, links and production's own variables. Sealed variables are never shown, so
    /// they're named for the copy to set; other environments, domains and a registry login stay.
    Duplicate {
        /// The copy's name.
        name: String,
        #[command(flatten)]
        target: Target,
    },
    /// Link this directory to a service that exists (Railway's `railway link`): `roll logs`,
    /// `roll apps …` and `roll deploy` here, and in directories under it, need no `--service`.
    /// `--clear` forgets it.
    Use {
        /// The service: an id or a name (with `--project` when two projects have one).
        #[arg(required_unless_present = "clear")]
        service: Option<String>,
        #[arg(long, short = 'p')]
        project: Option<String>,
        #[arg(long, conflicts_with = "service")]
        clear: bool,
    },
    /// Delete a service: it stops, and can be restored for 48 hours (`roll apps restore`); then
    /// its environments, deployments and images are deleted for good. A deleted service's delete
    /// deletes it for good now. Asks first; `--yes` doesn't.
    Delete {
        #[command(flatten)]
        target: Target,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Move a service to another project of the same owner (`--to`, its name or id): refused,
    /// naming what ties it here (links, routes, roll:// references, a private network, sandboxes);
    /// its live environments redeploy there.
    Move {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "PROJECT")]
        to: String,
    },
    /// Move a service to another owner's project, with their consent (Heroku's `apps:transfer`):
    /// `offer` it, the other side's admin `accept`s within 7 days, either side `cancel`s.
    Transfer {
        #[command(subcommand)]
        cmd: TransferCmd,
    },
    /// Restore a deleted service as it was (within 48 hours of its delete); `--list`: the
    /// deleted services, and when each goes for good.
    Restore {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        list: bool,
    },
    /// Deployments, newest first; `--commits DEP`: what a repo deployment brings over the one
    /// live before it, newest first; `--vulnerabilities DEP`: its image's known vulnerabilities,
    /// most severe first (`--severity high`: high or worse); `--explain DEP`: why a failed
    /// deployment failed, read by the model of the repo's owner (kept; `--again` asks anew).
    /// `--source DEP`: a folder upload's files as deployed, and `--build-output DEP`: a static
    /// build's files as served; each lists them, or with `--path FILE` reads one (`--out` writes
    /// it to a file).
    Deploys {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with = "vulnerabilities")]
        commits: Option<String>,
        #[arg(long, value_name = "DEPLOYMENT")]
        vulnerabilities: Option<String>,
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities"])]
        explain: Option<String>,
        #[arg(long, requires = "explain")]
        again: bool,
        #[arg(long, requires = "vulnerabilities", value_parser = ["critical", "high", "medium", "low", "unknown"])]
        severity: Option<String>,
        /// A deployment's SBOM (CycloneDX JSON, from its image scan): printed, or written with `-o`.
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities", "explain"])]
        sbom: Option<String>,
        /// The files a folder upload deployed (kept until the deployment is pruned).
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities", "explain", "sbom", "build_output"])]
        source: Option<String>,
        /// The files a static build serves.
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities", "explain", "sbom"])]
        build_output: Option<String>,
        /// With `--source` or `--build-output`: this file, not the list.
        #[arg(long, value_name = "FILE")]
        path: Option<String>,
        /// Where `--sbom`, or a file read with `--path`, is written.
        #[arg(long, short = 'o', visible_alias = "out", value_name = "FILE")]
        output: Option<PathBuf>,
        /// Keep a deployment from pruning, so rolling back to it stays instant.
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities", "explain", "sbom", "unpin"])]
        pin: Option<String>,
        /// Let a pinned deployment be pruned again.
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with_all = ["commits", "vulnerabilities", "explain", "sbom"])]
        unpin: Option<String>,
        /// Only deploys in this state (`failed`, `active`, `ready`…).
        #[arg(long)]
        status: Option<String>,
        /// Only deploys this person, token or commit author made.
        #[arg(long)]
        actor: Option<String>,
        /// Only deploys whose message holds this, or whose commit starts with it.
        #[arg(long, value_name = "TEXT")]
        search: Option<String>,
        /// Every environment's deploys of the service, not one environment's.
        #[arg(long)]
        every_env: bool,
    },
    /// Its objective (`run.slo`) against its window: what met it, the error budget left, and
    /// whether it's burning fast.
    Slo {
        #[command(flatten)]
        target: Target,
    },
    /// A static site's forms and what was sent: its forms, a form's submissions (`--form`), or
    /// `--delete` one.
    Forms {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        form: Option<String>,
        /// With `--form`: at most this many, the newest first (1–200).
        #[arg(long, requires = "form")]
        limit: Option<u32>,
        /// With `--form`: delete this submission.
        #[arg(long, value_name = "SUBMISSION", requires = "form")]
        delete: Option<String>,
    },
    /// The service's project's own preview domain (a wildcard its previews answer under): shown,
    /// `--set '*.preview.acme.dev'`, `--verify` once its DNS is in, or `--remove`.
    PreviewDomain {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "WILDCARD", conflicts_with_all = ["verify", "remove"])]
        set: Option<String>,
        #[arg(long, conflicts_with = "remove")]
        verify: bool,
        #[arg(long)]
        remove: bool,
    },
    /// Its streams pushed to it (`run.push`) as they stand: how far each group is behind, what was
    /// delivered and dead-lettered, and whether one is failing or off.
    Push {
        #[command(flatten)]
        target: Target,
    },
    /// What the next deploy changes (Railway's staged changes): variables added, removed or
    /// changed (names, never values), run settings the live deployment doesn't run with, and the
    /// project's secrets.
    Pending {
        #[command(flatten)]
        target: Target,
    },
    /// Copy files to or from an instance (Fly's `sftp`): `roll apps cp ./seed.db :/data/` puts a
    /// file (or a directory) under a directory there, `roll apps cp :/app/report.csv .` brings one
    /// here. `:` marks the instance's side; the instance is the one a shell would get, or
    /// `--instance`. Up to 100 MiB at a time.
    Cp {
        #[command(flatten)]
        target: Target,
        src: String,
        dst: String,
        #[arg(long)]
        instance: Option<String>,
    },
    /// The environment's private network into your own (Cloud Run's VPC egress, Fly's
    /// WireGuard): `--secret roll://production/WG --route db.acme.corp=10.0.3.4:5432` sets it
    /// (the WireGuard config is the secret, read as you; each route a name the app connects to
    /// and a host:port in your network), `--remove` takes it away; alone, it shows it. Admin.
    PrivateNetwork {
        #[command(flatten)]
        target: Target,
        #[arg(long, requires = "route", conflicts_with = "remove")]
        secret: Option<String>,
        /// The secret is a Tailscale auth key (the node joins your tailnet) instead of a
        /// WireGuard config.
        #[arg(long, requires = "secret")]
        tailscale: bool,
        /// With --tailscale: the control server when it isn't Tailscale's (Headscale's URL).
        #[arg(long, requires = "tailscale")]
        login_server: Option<String>,
        /// NAME=HOST:PORT, repeated (each port its own).
        #[arg(long, value_name = "NAME=HOST:PORT", requires = "secret")]
        route: Vec<String>,
        #[arg(long)]
        remove: bool,
    },
    /// A database's data when moving in (Heroku's `pg:copy`, Fly's `fly pg import`):
    /// `roll apps data copy` copies a Postgres database into the one the service is linked to.
    Data {
        #[command(subcommand)]
        cmd: DataCmd,
    },
    /// Short-lived containers to run commands in (Vercel Sandbox, Fly Machines): the live image
    /// or a public one, without the environment's variables or network unless asked; removed at
    /// their end (`--ttl`, default 10 minutes). Admin.
    Sandbox {
        #[command(subcommand)]
        cmd: SandboxCmd,
    },
    /// Open the environment's address in a browser (and print it); `--print` only prints it.
    Open {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        print: bool,
    },
    /// A cron service's runs, newest first; `--now` starts one, `--logs RUN` prints one's output
    /// (`--follow` until it ends), `--cancel RUN` stops one.
    Runs {
        #[command(flatten)]
        target: Target,
        #[arg(long, conflicts_with_all = ["logs", "cancel"])]
        now: bool,
        #[arg(long, value_name = "RUN", conflicts_with = "cancel")]
        logs: Option<String>,
        #[arg(long, requires = "logs")]
        follow: bool,
        #[arg(long, value_name = "RUN")]
        cancel: Option<String>,
    },
    /// Reach the service's port from this machine, a private one too (Fly's `fly proxy`):
    /// connections to `127.0.0.1:<local port>` go to it through roll, a tunnel each, waking it
    /// and keeping it up while they're open. Ctrl-C ends it.
    Proxy {
        #[command(flatten)]
        target: Target,
        /// The port here (default: the service's own, or `--port`).
        #[arg(long)]
        local_port: Option<u16>,
        /// Another port of the app than its own, reached inside its instance (a debugger's 9229,
        /// JMX, pprof), as Fly's `fly proxy` and Heroku's `ps:forward`.
        #[arg(long)]
        port: Option<u16>,
    },
    /// A shell in a running instance (a web service asleep is woken and kept up while it's
    /// open); leave with `exit` or Ctrl-D.
    Ssh {
        #[command(flatten)]
        target: Target,
        /// The instance (default: one that's running, or a woken one).
        #[arg(long)]
        instance: Option<String>,
        /// Print the plain `ssh` command for it instead (roll's SSH listener, signed in with an
        /// SSH key on your roll account): scp, sftp and `rsync -e ssh` take the same address.
        #[arg(long)]
        native: bool,
    },
    /// The SSH listener's host key as a `known_hosts` line, to pin before the first `ssh`:
    /// `roll apps ssh-keyscan >> ~/.ssh/known_hosts`.
    SshKeyscan,
    /// Where services may run here (`roll apps env <env> --region <id>` picks one).
    Regions,
    /// The addresses services' outbound connections leave from, for a partner's or a database's
    /// allowlist (`--json` for a script).
    EgressIps,
    /// After a deployment key's rotation: whether everything roll apps keeps sealed opens with the
    /// current key (`resealed: all`), so `ROLL_SECRET_KEY_PREVIOUS` can go.
    Health,
    /// Sign the nonce your account page shows when you add an SSH key (the proof the key is
    /// yours): runs `ssh-keygen -Y sign` with the key and prints the signature to paste back
    /// there. Without a key file here it prints the command to run where the key is.
    SshKeySign {
        /// The challenge's nonce.
        nonce: String,
        /// The key's private half (default: ~/.ssh/id_ed25519, id_ecdsa, id_rsa, id_ed25519_sk
        /// or id_ecdsa_sk, the first that exists).
        #[arg(short = 'i', long)]
        key: Option<PathBuf>,
    },
    /// Run a one-off command in a fresh container of the live deployment, with its variables
    /// and on its network (no port, no volume): `roll apps run -- npx prisma db seed`. Its output
    /// streams here; the CLI exits with the command's exit code. `-i` makes it a console
    /// instead (Heroku's `heroku run bash`): a terminal to the command (a login shell when none
    /// is given), its container gone when you leave.
    Run {
        #[command(flatten)]
        target: Target,
        /// A terminal to it: `roll apps run -i -- rails console`.
        #[arg(short = 'i', long, conflicts_with_all = ["timeout", "tasks", "retries", "parallelism"])]
        interactive: bool,
        /// A console's or a job's CPUs (0.25–8; default the environment's size), Heroku's
        /// `run --size`.
        #[arg(long)]
        cpu: Option<f64>,
        /// A console's or a job's memory in MB (256–16384; default the environment's size).
        #[arg(long)]
        memory: Option<u32>,
        /// The job's limit, in seconds (default 3600).
        #[arg(long)]
        timeout: Option<u64>,
        /// Run it in this many containers, each with `ROLL_TASK_INDEX` (0…) and
        /// `ROLL_TASK_COUNT`; done when all are (1–100, ten at a time).
        #[arg(long)]
        tasks: Option<u32>,
        /// Try a failed or timed-out task again this many times (0–5), each try with
        /// `ROLL_TASK_ATTEMPT`, as a cron run's retries wait.
        #[arg(long)]
        retries: Option<u32>,
        /// Tasks running at once (1–10; default ten, or fewer tasks).
        #[arg(long)]
        parallelism: Option<u32>,
        /// With `-i`: a console in another kept deployment's image (one that won't come up, to see
        /// why), as Fly's `fly console --image`.
        #[arg(long, requires = "interactive")]
        deployment: Option<String>,
        #[arg(trailing_var_arg = true, required_unless_present = "interactive", allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// One-off jobs (`roll apps run`), newest first; `--logs JOB` prints one's output (`--follow`
    /// until it ends), `--cancel JOB` stops one.
    Jobs {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "JOB", conflicts_with = "cancel")]
        logs: Option<String>,
        #[arg(long, requires = "logs")]
        follow: bool,
        #[arg(long, value_name = "JOB")]
        cancel: Option<String>,
        /// Run a command on a schedule (Heroku Scheduler): `--schedule NAME --at "0 3 * * *"
        /// --command "node cleanup.js"` adds or replaces it; each due time is a job.
        #[arg(long, value_name = "NAME", requires = "at", conflicts_with_all = ["logs", "cancel", "unschedule"])]
        schedule: Option<String>,
        /// With `--schedule`: five cron fields, or `@hourly`, `@daily` …
        #[arg(long, requires = "schedule")]
        at: Option<String>,
        /// With `--schedule`: the command.
        #[arg(long, requires = "schedule", required_unless_present_any = ["path", "logs", "cancel", "unschedule"])]
        command: Option<String>,
        /// With `--schedule`: a path of a web service to GET instead (Vercel's crons), with
        /// `Authorization: Bearer $CRON_SECRET` when it has one.
        #[arg(long, requires = "schedule", conflicts_with = "command")]
        path: Option<String>,
        /// With `--path`: the call carries roll's OIDC token for the service instead of
        /// `CRON_SECRET` (Cloud Scheduler's), for the app to check.
        #[arg(long, requires = "path")]
        oidc: bool,
        /// With `--schedule`: its time zone (IANA; default UTC).
        #[arg(long, requires = "schedule")]
        tz: Option<String>,
        /// Remove a schedule by its name.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["logs", "cancel"])]
        unschedule: Option<String>,
    },
    /// What a build would detect (no build): the provider, its commands, the port and why. A
    /// directory here is read on this machine (`roll up`'s tree, before it's uploaded); `--repo`
    /// or a repo service asks roll for its tree in roll code. Default: the service's repo, else
    /// this directory. Its roll.toml `[app]` is checked and applied, as `--env`'s deploy would.
    Plan {
        /// A directory to read here.
        #[arg(conflicts_with_all = ["repo", "revision"])]
        dir: Option<PathBuf>,
        #[command(flatten)]
        target: Target,
        /// `owner/name` in roll code.
        #[arg(long)]
        repo: Option<String>,
        /// A subdirectory to build.
        #[arg(long)]
        root: Option<String>,
        /// A commit (default: the default branch's head).
        #[arg(long)]
        revision: Option<String>,
        /// Print the Dockerfile it would build with.
        #[arg(long)]
        dockerfile: bool,
    },
    /// Run a command here, on this machine, with an environment's variables (`railway run`,
    /// `vercel dev`, `heroku local`): `roll apps dev web -e staging -- npm run dev`. The values
    /// (a reveal, audited) go only into the command's environment, with `ROLL_DEV=1` and `PORT`
    /// (the service's, unless this shell sets one); stderr names what's set, never a value. The
    /// platform's `ROLL_*`, sealed variables (never shown again) and names that steer this
    /// machine's programs (`PATH`, `NODE_OPTIONS`, `npm_config_*`, `GIT_*`, `*_OPTS`, …, in any
    /// case; `--allow NAME` lets one through) are left out and named, and so is roll's own token
    /// (`ROLL_API_KEY` and the like). A linked service's `*.internal` URL points at a local
    /// tunnel to it while the command runs (`--no-tunnels`: left as it is). Ctrl-C goes to the
    /// command; roll exits with its exit code.
    #[command(alias = "exec")]
    Dev {
        /// The service (or `--service`; default: the one this directory is linked to).
        #[arg(value_name = "SERVICE", conflicts_with = "service")]
        name: Option<String>,
        #[command(flatten)]
        target: Target,
        /// Leave linked services' private URLs as they are: no tunnels.
        #[arg(long)]
        no_tunnels: bool,
        /// Pass roll's own credentials (ROLL_ADMIN_TOKEN, ROLL_TOKEN and the like) on to the
        /// command; by default it gets none unless the service sets that name itself.
        #[arg(long)]
        keep_roll_credentials: bool,
        /// Set this variable even though its name steers this machine's programs (repeatable; any
        /// case): you trust whoever may write the environment's variables with it.
        #[arg(long = "allow", value_name = "NAME")]
        allow: Vec<String>,
        /// The command, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Run the live image again with the current variables and settings (no build, same
    /// revision): how changed variables reach a `roll up` service.
    Redeploy {
        #[command(flatten)]
        target: Target,
        /// During the environment's deploy freeze (said in the deployment and the audit log).
        #[arg(long = "override")]
        override_freeze: bool,
    },
    /// Deploy what another environment runs here (its image: no build), with this
    /// environment's variables: `roll apps promote --from staging` puts staging's image live in
    /// production.
    Promote {
        /// The environment whose live deployment is promoted.
        #[arg(long)]
        from: String,
        /// Only this deployment (the one you tested): refused if `--from` runs another now.
        #[arg(long, value_name = "DEPLOYMENT", conflicts_with = "all_services")]
        expect: Option<String>,
        /// Every service of the project (Heroku Pipelines' promote): each one's deployment live
        /// in `--from` now, listed first, then promoted through its own call with that
        /// deployment as its `expect`; a service with nothing live there is skipped and said.
        #[arg(long)]
        all_services: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Approve a deployment waiting at ready where the environment asks for approvals (GitHub
    /// Environments' required reviewers): yours counts unless you started it, and the last one
    /// needed puts it live.
    Approve {
        deployment: String,
        #[command(flatten)]
        target: Target,
    },
    /// Roll back to an earlier deployment (no build: its image runs again); with no id, the one
    /// that was live before the current one (`heroku rollback`).
    Rollback {
        deployment: Option<String>,
        #[command(flatten)]
        target: Target,
        /// Keep today's variables (by default they come back as they were when it was live).
        #[arg(long)]
        keep_variables: bool,
        /// Put a build live that never was (one held at ready) during a deploy freeze.
        #[arg(long = "override")]
        override_freeze: bool,
        /// Also rewind the linked roll Postgres and Redis to before the deploy that replaced it
        /// (Heroku's `pg:rollback`), with your own rights on each; what they hold now is kept as
        /// a branch or archive. The environment is in maintenance meanwhile.
        #[arg(long)]
        data: bool,
        /// With --data: list each database and the time it would go back to; change nothing.
        #[arg(long, requires = "data")]
        dry_run: bool,
        /// With --data: don't ask first (needed without a terminal).
        #[arg(long, short = 'y', requires = "data")]
        yes: bool,
    },
    /// Variables: list (masked), `--reveal`, or change with `KEY=value` and `-u KEY`.
    Vars {
        #[command(flatten)]
        target: Target,
        /// KEY=value pairs to set.
        set: Vec<String>,
        /// Names to remove.
        #[arg(long, short = 'u')]
        unset: Vec<String>,
        /// Seal these (set here or already set): the app runs with them, and nothing shows them
        /// again, `--reveal` included. A sealed variable can be replaced or removed, never
        /// unsealed.
        #[arg(long, value_name = "NAME")]
        seal: Vec<String>,
        /// Print the values (never a sealed one's).
        #[arg(long)]
        reveal: bool,
        /// Keep these revealable: a new variable whose name reads as a secret (`*_KEY`, `*TOKEN*`,
        /// `*PASSWORD*`, `*SECRET*`) is sealed unless it's named here (Vercel's sensitive by
        /// default).
        #[arg(long, value_name = "NAME")]
        plain: Vec<String>,
        /// Set every `KEY=value` line of a `.env` file (`export`, comments and quotes as in a
        /// shell's; a quoted value may go on over several lines).
        #[arg(long, value_name = "PATH")]
        from_file: Option<PathBuf>,
        /// Keep a variable as a file in its instances instead of their environment,
        /// `NAME=/etc/secrets/key.json` (Render's secret files); repeatable.
        #[arg(long = "as-file", value_name = "NAME=PATH")]
        as_file: Vec<String>,
        /// Put a variable kept as a file back in the environment; repeatable.
        #[arg(long = "not-file", value_name = "NAME")]
        not_file: Vec<String>,
        /// Only for its instances, never a build's steps (a dependency's install script can't
        /// read it; Vercel's and Netlify's runtime scope), from the next deploy; repeatable.
        #[arg(long = "runtime-only", value_name = "NAME")]
        runtime_only: Vec<String>,
        /// Give a runtime-only variable to builds again; repeatable.
        #[arg(long = "build-too", value_name = "NAME")]
        build_too: Vec<String>,
        /// Put them live now: a redeploy of the live image with the new values (Heroku's
        /// `config:set`), followed until it's live.
        #[arg(long, conflicts_with = "reveal")]
        deploy: bool,
        /// Write the values to a `.env` file here (`vercel env pull`; default `.env.local`): 0600,
        /// sealed ones named and left out, said when git doesn't ignore the file.
        #[arg(long, value_name = "FILE", num_args = 0..=1, default_missing_value = ".env.local", conflicts_with_all = ["set", "unset", "seal", "reveal", "from_file", "deploy", "as_file", "not_file", "runtime_only", "build_too"])]
        pull: Option<PathBuf>,
        /// Move the plain ones into the service's own roll secrets folder (`/services/<id>`) as
        /// you: one change of yours there (a change request where approval is needed). A deploy
        /// you start does it too. References, files and runtime-only ones stay.
        #[arg(long = "move", conflicts_with_all = ["set", "unset", "seal", "reveal", "from_file", "deploy", "as_file", "not_file", "runtime_only", "build_too", "pull"])]
        move_in: bool,
    },
    /// Link a roll resource (`postgres <project>`, `redis <db>`, `search <cluster>`): its
    /// connection variables go in (a search cluster's are an API key of the link's own).
    Link {
        kind: String,
        r#ref: String,
        /// Prefix the variables (`ORDERS` → `ORDERS_DATABASE_URL`).
        #[arg(long)]
        prefix: Option<String>,
        /// A search link's key only for these indices (names or patterns, repeated).
        #[arg(long = "index", value_name = "NAME")]
        indices: Vec<String>,
        /// A search link's key: `read`, or `append` (create documents on exact names).
        #[arg(long)]
        access: Option<String>,
        #[command(flatten)]
        target: Target,
    },
    /// Take a link out: its variables leave the next deploy.
    Unlink {
        kind: String,
        r#ref: String,
        #[command(flatten)]
        target: Target,
    },
    /// Give a link a new credential of its own (`search <cluster>`, a bucket's key; Heroku's
    /// `pg:credentials:rotate`): every environment that uses it is redeployed with it, and the
    /// old one is revoked once nothing runs with it. A redeploy that fails keeps the old one.
    RotateLink {
        kind: String,
        r#ref: String,
        /// The service: an id (`svc_…`) or a name (default: the one this directory is linked to).
        #[arg(long, short = 's')]
        service: Option<String>,
        /// The workspace project, to tell services of the same name apart.
        #[arg(long, short = 'p')]
        project: Option<String>,
        /// Only this environment (the others keep the old credential until their next deploy).
        #[arg(long, short = 'e')]
        env: Option<String>,
    },
    /// Give a MySQL, MongoDB or RabbitMQ template service a new password for the user its links
    /// hand out (RDS's in-place rotation): changed in the running server, stored sealed, and the
    /// services that link it in the environment redeployed with it. The old one is revoked once
    /// nothing that linked it before runs.
    RotatePassword {
        #[command(flatten)]
        target: Target,
    },
    /// Stop a queued or running deploy (the live one keeps serving).
    Cancel {
        deployment: String,
        #[command(flatten)]
        target: Target,
    },
    /// An image service's private registry login: `--username` with the password or token on
    /// stdin, or `--remove`. Sealed, sent only to that image's registry, never shown again.
    Registry {
        #[command(flatten)]
        target: Target,
        #[arg(long, conflicts_with = "remove")]
        username: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// A Git URL service's private repository login: `--username` with the token or app password
    /// on stdin (sealed, never shown again), or with `--secret NAME`, the project's roll secret
    /// that holds it (read at each fetch); `--remove`. Sent only to the URL's host.
    GitLogin {
        #[command(flatten)]
        target: Target,
        #[arg(long, conflicts_with = "remove")]
        username: Option<String>,
        #[arg(long, requires = "username")]
        secret: Option<String>,
        #[arg(long)]
        remove: bool,
    },
    /// Connect a Git URL service on GitHub to roll's GitHub App (the operator's: installations
    /// span tenants): fetches with its installation's tokens, deploys as commit statuses.
    /// `--remove` disconnects it.
    Github {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        remove: bool,
    },
    /// Scale to zero now.
    Sleep {
        #[command(flatten)]
        target: Target,
    },
    /// Start an instance now.
    Wake {
        #[command(flatten)]
        target: Target,
    },
    /// Run a preview's seed (`preview_seed`) again after it failed or was cancelled: now, or
    /// after the next deploy goes live (`-e pv-…`).
    Seed {
        #[command(flatten)]
        target: Target,
        /// Print the seed job's output to its end (Heroku's `postdeploy` output), running it again
        /// first only when it failed, was cancelled or skipped; exits as the job did.
        #[arg(long)]
        follow: bool,
    },
    /// Drop roll's cached answers (on-demand revalidation): these paths (`/blog/*` for a prefix)
    /// and those tagged `--tag` (the app's `Cache-Tag` or `Surrogate-Key`), or everything.
    Purge {
        #[command(flatten)]
        target: Target,
        paths: Vec<String>,
        /// A tag the app's answers carry (repeat for more).
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
    },
    /// Visitors and page views from the access log (no script, no cookie): totals, top pages,
    /// referring sites and countries.
    Analytics {
        #[command(flatten)]
        target: Target,
        /// How far back, in minutes (60–10080; default a day).
        #[arg(long, default_value_t = 1440)]
        minutes: i64,
    },
    /// Its errors, grouped from its log (stack traces joined, the same error at another line one
    /// group): how many, when last seen, and (`--sample`) the newest one whole.
    Errors {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 1440)]
        minutes: i64,
        #[arg(long)]
        sample: bool,
    },
    /// The app's own metrics its OpenTelemetry SDK sent (its environment's Traces switch on):
    /// each series' latest point (a gauge's value, a counter's rate a second, a histogram's mean).
    AppMetrics {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 60)]
        minutes: i64,
    },
    /// A function (the dashboard's New → Function): `<file>` (.ts, .mts, .js, .mjs or .cjs) as
    /// its `index`, with the package.json and package-lock.json beside it if there are, deployed
    /// to the function named `--name` (made if it's new; a new version if it's there) and followed.
    Function {
        /// The function's file.
        file: PathBuf,
        /// Its service's name (default: the file's name, or its directory's for an index file).
        #[arg(long)]
        name: Option<String>,
        /// The workspace project (default: one named as the function, made if it's new).
        #[arg(long, short = 'p')]
        project: Option<String>,
        #[arg(long, short = 'e', default_value = "production")]
        env: String,
        /// Don't follow the build: print the deployment and return.
        #[arg(long, short = 'd')]
        detach: bool,
    },
    /// Run a static site's functions (`netlify/functions/`, `api/`): a service of them from the
    /// same source (the `functions` builder), and the site's environment routing their paths to it.
    Functions {
        #[command(flatten)]
        target: Target,
    },
    /// A manual rollout waiting after its step: `advance` to the next step, `all` to every
    /// request, or `abort` back to what was live.
    Rollout {
        #[command(flatten)]
        target: Target,
        #[arg(value_parser = ["advance", "all", "abort"])]
        action: String,
    },
    /// How fast its pages are for real visitors (its environment's Web Vitals on, `roll apps env
    /// --vitals true`): each metric's p75 and rating, and the busiest routes'.
    Vitals {
        #[command(flatten)]
        target: Target,
        /// How far back, in minutes (60–10080; default a day).
        #[arg(long, default_value_t = 1440)]
        minutes: i64,
    },
    /// What browsers reported its pages' Content-Security-Policy blocked (its environment's CSP
    /// reports on, `roll apps env --csp-reports true`), grouped, the most frequent first.
    CspReports {
        #[command(flatten)]
        target: Target,
        /// How far back, in minutes (60–10080; default a day).
        #[arg(long, default_value_t = 1440)]
        minutes: i64,
    },
    /// Recent traces the app's OpenTelemetry SDK sent once its environment's Traces switch is on
    /// (newest first; `--min-ms` keeps the slow ones); `--trace ID` prints one's spans.
    Traces {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        #[arg(long)]
        min_ms: Option<u64>,
        #[arg(long)]
        trace: Option<String>,
    },
    /// Where its CPU or memory goes (`run.profiling` on): the merged profile's hottest frames,
    /// each one's own share and its callees' (CPU time added up, heap in use averaged over its
    /// snapshots); `--pprof FILE` writes the merged pprof for `go tool pprof`.
    Profiles {
        #[command(flatten)]
        target: Target,
        /// cpu (CPU time) or heap (memory in use).
        #[arg(long = "type", default_value = "cpu", value_parser = ["cpu", "heap"])]
        kind: String,
        /// How far back, in minutes (5–10080).
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        /// Only this deployment's profiles.
        #[arg(long)]
        deployment: Option<String>,
        /// Write the merged pprof (gzip'd) here instead.
        #[arg(long)]
        pprof: Option<std::path::PathBuf>,
    },
    /// Replace the instances with fresh ones (the same deployment).
    Restart {
        #[command(flatten)]
        target: Target,
        /// Just this instance (its name, or the number it ends with): a fresh one answers before
        /// it leaves, the others stay.
        #[arg(long)]
        instance: Option<String>,
    },
    /// Requests, latency, CPU, memory and cold starts over the last hour.
    Metrics {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        /// The last `1h`, `24h` or `7d` instead of `--minutes`.
        #[arg(long)]
        range: Option<String>,
    },
    /// Errors and latency by route over the last minutes (5–60): the access log grouped by method
    /// and route, ids folded (`/users/:id`).
    Routes {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 60)]
        minutes: i64,
        /// `requests`, `errors` (5xx) or `p95`.
        #[arg(long, default_value = "requests")]
        sort: String,
    },
    /// The service's events, newest first (Render's Events, the dashboard's Events tab): deploys,
    /// failures, crash loops, alerts, scaling, domains, and who changed what (`--changes` for
    /// only that: settings, variables by name, domains, links). With `--project` and no
    /// `--service`, the project's audit log (Project settings → Audit log): its own changes
    /// (drains, limits, notifications, signing) and every service's.
    #[command(alias = "activity")]
    Events {
        #[command(flatten)]
        target: Target,
        /// Only who changed what (the Settings tab's Audit log).
        #[arg(long)]
        changes: bool,
        /// Events before this one (its `seq`): the page after the last one shown.
        #[arg(long, value_name = "SEQ")]
        before: Option<i64>,
        /// The project's audit log: only this person's or token's changes, as entries name them.
        #[arg(long)]
        actor: Option<String>,
        /// The project's audit log: only this kind of change (`settings`, `variables`; `drain`
        /// takes `drain.added` too).
        #[arg(long)]
        action: Option<String>,
    },
    /// The project as roll.toml (Fly's `fly config save`): its services, the settings that differ
    /// from a new one's, and the databases they link; variables by name only. Printed, or
    /// written with `-o` (`roll up --all` makes what's missing from it).
    Export {
        /// The project (default: this directory's link's).
        #[arg(long, short = 'p')]
        project: Option<String>,
        /// Write it here (refused if it exists, unless `--force`).
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,
        #[arg(long, requires = "output")]
        force: bool,
    },
    /// Another platform's file as roll.toml's `[apps]` and `[databases]`: a Compose file,
    /// render.yaml, fly.toml, railway.json or railway.toml, Heroku's app.json (with the Procfile
    /// beside it), or a Procfile alone (a service per process), each known by its name; printed
    /// with what isn't carried over, or appended to ./roll.toml with `--write`; `roll up --all`
    /// applies it. `--from heroku --app NAME` reads a running Heroku app instead of a file,
    /// through Heroku's API from this machine with your Heroku token (`HEROKU_API_KEY`, or the
    /// Heroku CLI's login): its process types, dyno sizes, add-ons and domains. `--from render
    /// --service NAME_OR_ID` (or `--project NAME --environment NAME`, for every service of a
    /// Render environment) reads running Render services the same way, with `RENDER_API_KEY`:
    /// their instance types, instances, disks, databases and domains. `--from railway --project
    /// NAME_OR_ID` reads a running Railway project's environment (`--environment`, production
    /// when none is named) through Railway's API, with `RAILWAY_API_TOKEN` (an account's or a
    /// workspace's token) or `RAILWAY_TOKEN` (a project token): its services, volumes,
    /// databases, domains and the variables' references. `--from vercel --project NAME_OR_ID`
    /// reads a Vercel project with `VERCEL_TOKEN`, and `--from netlify --site NAME_OR_ID` a
    /// Netlify site with `NETLIFY_AUTH_TOKEN`: the build settings, crons, domains and variables
    /// from the platform, and vercel.json, netlify.toml, `_redirects` and the functions from the
    /// checkout it runs in. `--from cloudrun --service NAME --region R [--project P]` reads a
    /// running Cloud Run service through its Admin API, with `GOOGLE_OAUTH_ACCESS_TOKEN` or what
    /// `gcloud auth print-access-token` prints: its container, limits, scaling, probes, access
    /// and domain mappings, and its Secret Manager variables by name only.
    #[command(alias = "import-compose")]
    Import {
        /// The file (default: the one of those here).
        file: Option<PathBuf>,
        /// What it is, when its name doesn't say.
        #[arg(long, value_parser = ["compose", "render", "fly", "railway", "heroku", "procfile", "vercel", "netlify", "cloudrun"])]
        from: Option<String>,
        #[arg(long)]
        write: bool,
        /// With `--from heroku` or `--from fly`: the running Heroku or Fly app to read, by its name.
        #[arg(long, value_name = "NAME", conflicts_with = "file")]
        app: Option<String>,
        /// With `--from render`: the running Render service to read, by its name or its id
        /// (`srv-…`). With `--from cloudrun`: the Cloud Run service, by its name.
        #[arg(long, value_name = "NAME_OR_ID", conflicts_with_all = ["file", "app"])]
        service: Option<String>,
        /// With `--from cloudrun`: the service's region (`us-central1`).
        #[arg(long, value_name = "REGION", requires = "service")]
        region: Option<String>,
        /// With `--from render` or `--from railway`: the project whose environment
        /// (`--environment`) is read, every service of it, by its name or its id. With `--from
        /// vercel`: the Vercel project, by its name or its id (`prj_…`). With `--from cloudrun`:
        /// the Google Cloud project (`gcloud config get-value project` when it isn't given).
        #[arg(long, value_name = "NAME_OR_ID", conflicts_with_all = ["file", "app"])]
        project: Option<String>,
        /// With `--from vercel`: the team that owns the project, by its id (`team_…`) or its slug.
        #[arg(long, value_name = "ID", requires = "project")]
        team: Option<String>,
        /// With `--from netlify`: the running Netlify site to read, by its name or its id.
        #[arg(long, value_name = "NAME_OR_ID", conflicts_with_all = ["file", "app", "service", "project"])]
        site: Option<String>,
        /// With `--from vercel` or `--from netlify`: whose variables `--vars-out` writes
        /// (`production` when none is named).
        #[arg(long, value_parser = ["production", "preview", "development"])]
        target: Option<String>,
        /// With `--project`: the environment to read (`production`). Render needs it said;
        /// Railway reads production without it, or a project token's own environment.
        #[arg(long, value_name = "NAME", requires = "project")]
        environment: Option<String>,
        /// With `--app`, `--site`, `--from render`, `--from railway`, `--from vercel` or `--from
        /// cloudrun`: write the variables (Heroku's config vars; a Fly process group's machine
        /// variables, never its secrets, which Fly doesn't answer; a Cloud Run service's plain
        /// ones, never its Secret Manager ones; a Render service's own and its env groups'; a
        /// Railway service's own and the shared ones it references; a Vercel project's or a
        /// Netlify site's for `--target`) to this `.env` file, which only you can read (0600),
        /// for `roll apps vars --from-file`. Several services get a file each, the service's
        /// name before the extension (`old.env`: `old.api.env`). The values are never printed
        /// and never in roll.toml; a database's and the platform's own are left out.
        #[arg(long, value_name = "FILE")]
        vars_out: Option<PathBuf>,
        /// Replace `--vars-out`'s file if it exists.
        #[arg(long, requires = "vars_out")]
        force: bool,
    },
    /// The environment's deploy hook: a new secret URL that deploys it (printed once; the old
    /// one stops working), or `--remove`.
    Hook {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        remove: bool,
    },
    /// The environment's volume backups (daily and the newest seven kept, unless
    /// `run.volume.backups` says otherwise): list them, `--now` to back up now, or `--restore
    /// <id>` (or `latest`) to put the volume back as it was then; `--from <env>`: list or restore
    /// another environment's backups here (seeding staging, or a preview's database, from
    /// production). Asks first; `--yes` doesn't.
    Backups {
        #[command(flatten)]
        target: Target,
        #[arg(long, conflicts_with = "restore")]
        now: bool,
        #[arg(long, value_name = "ID")]
        restore: Option<String>,
        #[arg(long, value_name = "ENV", conflicts_with = "now")]
        from: Option<String>,
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// The project's log drains: list them, `--add <https url>` (prints its signing secret
    /// once; `--format otlp` for a collector's `/v1/logs`, `--format syslog` for
    /// `syslog+tls://host:port`, `--format s3` for `https://<endpoint>/<bucket>[/<prefix>]` with
    /// `--header aws-access-key-id=… --header aws-secret-access-key=…`), `--search <cluster>` (logs
    /// and each minute's metrics into a roll search cluster), `--edit <id>`, `--test <id>`, or
    /// `--remove <id>`.
    Drains {
        #[command(flatten)]
        target: Target,
        #[arg(long, conflicts_with_all = ["remove", "edit", "test"])]
        add: Option<String>,
        /// Add a drain into a roll storage bucket on the project (an `s3` drain with a key minted
        /// for it, revoked with it: nothing to paste in).
        #[arg(long, value_name = "BUCKET", conflicts_with_all = ["add", "remove", "edit", "test"])]
        bucket: Option<String>,
        /// With `--bucket`: where in it, `logs/web` (letters, digits, - _ . /).
        #[arg(long, requires = "bucket")]
        prefix: Option<String>,
        /// Add a drain into a roll search cluster on the project: its own data stream
        /// (`logs-roll.apps-<namespace>`), ECS documents, an append-only key minted for it.
        #[arg(long, value_name = "CLUSTER", conflicts_with_all = ["add", "bucket", "remove", "edit", "test"])]
        search: Option<String>,
        /// With `--search`: the data stream's namespace (a-z, 0-9, _).
        #[arg(long, requires = "search")]
        namespace: Option<String>,
        /// With `--search`: how long the stream keeps them (1–3650 days, default 30).
        #[arg(long, requires = "search")]
        retention_days: Option<u32>,
        /// With `--search` or `--edit`: each environment's minutes (requests, latency, CPU, memory,
        /// instances) into the cluster's metrics data stream too. On for a new search drain;
        /// `--metrics false` leaves them out.
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        metrics: Option<bool>,
        /// With `--add`: how its lines go: `ndjson` (the default, signed), `otlp` (OpenTelemetry
        /// logs over OTLP/HTTP JSON) or `syslog` (RFC 5424 over TLS).
        #[arg(long, requires = "add", value_parser = ["ndjson", "otlp", "syslog", "s3"])]
        format: Option<String>,
        /// With `--add` or `--edit`: what it's sent, comma-separated: `runtime` (the default),
        /// `http` (a request a line), `build`, `audit` (each change people make).
        #[arg(long, value_name = "SOURCES")]
        source: Option<String>,
        /// With `--add` or `--edit`: only this environment's (repeat it for more).
        #[arg(long = "only-env")]
        only_env: Vec<String>,
        /// With `--add` or `--edit`: only this service's (a name or id; repeat it for more).
        #[arg(long = "only-service")]
        only_service: Vec<String>,
        /// With `--add` or `--edit`: preview environments' too (left out by default).
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        previews: Option<bool>,
        /// With `--edit`: every environment's again (its `--only-env` list cleared).
        #[arg(long, requires = "edit", conflicts_with = "only_env")]
        every_env: bool,
        /// With `--edit`: every service's again (its `--only-service` list cleared).
        #[arg(long, requires = "edit", conflicts_with = "only_service")]
        every_service: bool,
        /// With `--add` or `--edit`: a header it's sent with, `Name: value` (a vendor's API key;
        /// sealed, never shown again). Repeatable; with `--edit` they replace its headers.
        #[arg(long, value_name = "NAME: VALUE")]
        header: Vec<String>,
        /// Change a drain in place (its URL and secret stay).
        #[arg(long, value_name = "ID", conflicts_with_all = ["remove", "test"])]
        edit: Option<String>,
        /// Send one a test line now (not retried) and print how it answered.
        #[arg(long, value_name = "ID", conflicts_with = "remove")]
        test: Option<String>,
        #[arg(long)]
        remove: Option<String>,
    },
    /// The project's notification targets: list them, `--add <url>` (`--kind slack|discord|teams|googlechat|webhook`,
    /// a webhook's secret printed once), `--chat <install> --channel <id>` (cards with buttons in
    /// Slack or Discord, answered as the person who presses), or `--remove <id>`. `me`: your own
    /// email from the project (with your own token): `--events`, `--only-env`, `--none` or
    /// `--everything` set it (given ones replace the rest).
    Notifications {
        /// `me`: what you asked of the project's email, and which of its email targets reach you.
        #[arg(value_name = "me", value_parser = ["me"], conflicts_with_all = ["add", "remove", "edit", "test", "deliveries", "email", "chat"])]
        me: Option<String>,
        /// With `me`: none of the project's email.
        #[arg(long, requires = "me", conflicts_with_all = ["events", "only_env", "everything"])]
        none: bool,
        /// With `me`: everything its email targets send you again.
        #[arg(long, requires = "me", conflicts_with_all = ["events", "only_env"])]
        everything: bool,
        #[command(flatten)]
        target: Target,
        /// One of roll code's chat installs (`chi_…`, the agents settings' Integrations) to post
        /// the project's events through, as cards with Approve, Put live, Next step and Roll back
        /// where a person can act. Yours to connect only as a person who administers the install
        /// (the operator's token, or signed in): never a scoped token.
        #[arg(long, value_name = "INSTALL", requires = "channel", conflicts_with_all = ["add", "remove", "edit", "email"])]
        chat: Option<String>,
        /// With `--chat`: the channel's id there (Slack: `C…`; Discord: its number).
        #[arg(long, value_name = "ID", requires = "chat")]
        channel: Option<String>,
        /// A webhook's, Slack's or Discord's URL; PagerDuty's integration key or Opsgenie's API key
        /// for those kinds (read from stdin when it's `-`, so it stays out of the shell's history).
        #[arg(long, conflicts_with = "remove")]
        add: Option<String>,
        /// `webhook`, `slack`, `discord`, `pagerduty` or `opsgenie`.
        #[arg(long, default_value = "webhook")]
        kind: String,
        /// With `--kind pagerduty` or `opsgenie`: its region, `us` (the default) or `eu`.
        #[arg(long, requires = "add")]
        region: Option<String>,
        /// With `--add` or `--edit`: what it's sent, comma-separated (`deploy.failed,deploy.active`;
        /// default for a new one: what needs someone). A resolved alert goes to whoever gets the alert.
        #[arg(long, value_name = "EVENTS")]
        events: Option<String>,
        /// With `--add` or `--edit`: only this environment's events (repeat it for more).
        #[arg(long = "only-env")]
        only_env: Vec<String>,
        /// With `--add` or `--edit`: only this service's events (a name or id; repeat it for more).
        #[arg(long = "only-service")]
        only_service: Vec<String>,
        /// With `--add` or `--edit`: preview environments' events too (left out by default).
        #[arg(long, num_args = 0..=1, default_missing_value = "true", value_name = "BOOL")]
        previews: Option<bool>,
        /// With `--edit`: every environment's again (its `--only-env` list cleared).
        #[arg(long, requires = "edit", conflicts_with = "only_env")]
        every_env: bool,
        /// With `--edit`: every service's again (its `--only-service` list cleared).
        #[arg(long, requires = "edit", conflicts_with = "only_service")]
        every_service: bool,
        /// Change a target in place (its events and filters; given ones replace, the rest stay):
        /// its URL and secret stay.
        #[arg(long, value_name = "ID", conflicts_with_all = ["add", "remove"])]
        edit: Option<String>,
        #[arg(long)]
        remove: Option<String>,
        /// Send one a test event now (not retried) and print how it answered.
        #[arg(long, value_name = "ID", conflicts_with_all = ["add", "remove", "edit"])]
        test: Option<String>,
        /// A target's latest deliveries, newest first: what was sent, how it answered, the tries.
        #[arg(long, value_name = "ID", conflicts_with_all = ["add", "remove", "edit", "test"])]
        deliveries: Option<String>,
        /// With `--deliveries ID`: send that delivery's event again, from its first try (a
        /// delivered or failed one; not an on-call page resolved since).
        #[arg(long, value_name = "DELIVERY", requires = "deliveries")]
        redeliver: Option<String>,
        /// Email the project's people (each at their own account's address): its owner by
        /// default (a project's first service adds that once, so it's for one removed before), or
        /// whoever `--to` names.
        #[arg(long, conflicts_with_all = ["add", "remove", "edit", "test", "deliveries"])]
        email: bool,
        /// With `--email` or `--edit` (an email target's): who of the project it mails, looked up
        /// at each send: `owner`, `admins` (and owners), `members` (everyone with a role) or
        /// `author` (who started the deploy, when roll knows their account).
        #[arg(long, value_name = "WHO", value_parser = ["owner", "admins", "members", "author"])]
        to: Option<String>,
        /// With `--add`, `--email` or `--edit`: an alert it was sent that's still open and not
        /// acknowledged this many minutes on (5–1440) goes to `--escalate-to`, once.
        #[arg(long, value_name = "MIN", requires = "escalate_to")]
        escalate_after: Option<u32>,
        /// With `--escalate-after`: the project's target it escalates to (its id).
        #[arg(long, value_name = "ID", requires = "escalate_after")]
        escalate_to: Option<String>,
        /// With `--edit`: escalate nowhere any more.
        #[arg(long, requires = "edit", conflicts_with = "escalate_after")]
        no_escalate: bool,
    },
    /// The project's open alerts, newest first (who acknowledged each); `--ack ID` acknowledges
    /// one, so it isn't escalated (it stays open until it clears). `--closed`: its history, the
    /// alerts that closed (kept 30 days), with how long each lasted; `--all`: both.
    Alerts {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "ID")]
        ack: Option<String>,
        /// The alerts that closed, newest first, instead of the open ones.
        #[arg(long, conflicts_with_all = ["ack", "all"])]
        closed: bool,
        /// Open and closed ones together.
        #[arg(long, conflicts_with = "ack")]
        all: bool,
        /// The next page: alerts older than this one (the `seq` the page before ended at).
        #[arg(long, value_name = "SEQ", conflicts_with = "ack")]
        before: Option<i64>,
        /// At most this many (1–100).
        #[arg(long, conflicts_with = "ack")]
        limit: Option<u32>,
    },
    /// The environment's uptime and browser checks as they stand. `--screenshot NAME`: a browser
    /// check's last failure as the page looked (a PNG); `--trace NAME`: its Playwright trace (a
    /// zip for `npx playwright show-trace`). Both are binary: written to `--out`, or piped.
    Checks {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "CHECK", conflicts_with = "trace")]
        screenshot: Option<String>,
        #[arg(long, value_name = "CHECK")]
        trace: Option<String>,
        #[arg(long, short = 'o', value_name = "FILE")]
        out: Option<PathBuf>,
    },
    /// The project's status page: shown (its address and incidents); made or changed (`--title`,
    /// `--item SERVICE/ENV/check:NAME` or `…/heartbeat:NAME`: every check and heartbeat without
    /// one); taken down (`--delete`). An incident posted (`--incident TITLE --text …`; a
    /// maintenance with `--starts` and `--ends`, RFC 3339) or updated (`--update ID --state
    /// resolved --text …`).
    StatusPage {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        title: Option<String>,
        #[arg(long = "item", value_name = "SERVICE/ENV/check:NAME")]
        item: Vec<String>,
        #[arg(long, conflicts_with_all = ["title", "item", "incident", "update"])]
        delete: bool,
        #[arg(long, value_name = "TITLE", conflicts_with_all = ["update", "title", "item"])]
        incident: Option<String>,
        #[arg(long, value_name = "ID", conflicts_with_all = ["title", "item"])]
        update: Option<String>,
        #[arg(long, value_parser = ["investigating", "identified", "monitoring", "maintenance", "resolved"])]
        state: Option<String>,
        /// What it says (public: the page and its feed show it).
        #[arg(long)]
        text: Option<String>,
        /// A scheduled maintenance's start (RFC 3339, `2026-12-01T02:00:00Z`): shown ahead, and
        /// roll begins and ends it.
        #[arg(long, requires_all = ["incident", "ends"])]
        starts: Option<String>,
        #[arg(long, requires = "starts")]
        ends: Option<String>,
        /// Put the page on a domain of its own (status.acme.dev): prints the DNS record to add.
        #[arg(long, value_name = "HOST", conflicts_with_all = ["delete", "incident", "update", "title", "item", "verify_domain", "remove_domain"])]
        domain: Option<String>,
        /// Check its own domain's DNS now.
        #[arg(long, conflicts_with_all = ["delete", "incident", "update", "title", "item", "remove_domain"])]
        verify_domain: bool,
        #[arg(long, conflicts_with_all = ["delete", "incident", "update", "title", "item"])]
        remove_domain: bool,
    },
    /// A deployment's image on this machine (`fly auth docker`'s): `roll apps image dep_… |
    /// docker load`, or `-o image.tar`. Its layers can hold what the build had: reveal.
    Image {
        deployment: String,
        #[command(flatten)]
        target: Target,
        #[arg(long, short = 'o', value_name = "FILE")]
        output: Option<PathBuf>,
    },
    /// Quiet an environment's alerts for a while (Cloud Monitoring's snooze): `--for 2h --reason
    /// "db migration"`, `--alert check.down` (repeated) for some kinds only; alone, the open ones;
    /// `--end sil_…` ends one early. Events are still kept, and resolves still go out. A
    /// repeating one: `--every "sat 02:00-sat 04:00"` (repeated; `--timezone Europe/Berlin`),
    /// quiet only inside its weekly windows, for a year unless `--for` says.
    Silence {
        #[command(flatten)]
        target: Target,
        /// How long (`30m`, `2h`, `1d`; at most 30 days, a repeating one's a year).
        #[arg(long = "for", value_name = "DURATION", requires = "reason", conflicts_with = "end")]
        duration: Option<String>,
        #[arg(long)]
        reason: Option<String>,
        #[arg(long = "alert", value_name = "KIND", requires = "reason")]
        alerts: Vec<String>,
        /// A weekly window it's quiet in: `"sat 02:00-sat 04:00"` (repeat it for more).
        #[arg(long, value_name = "WINDOW", requires = "reason", conflicts_with = "end")]
        every: Vec<String>,
        /// The windows' time zone (IANA; default UTC).
        #[arg(long, requires = "every")]
        timezone: Option<String>,
        #[arg(long, value_name = "ID")]
        end: Option<String>,
    },
    /// The project's spend limits this month: show them, or set `--alert` and `--hard` (dollars;
    /// `0` removes one). At the hard limit its services stop until it's raised.
    Limits {
        #[command(flatten)]
        target: Target,
        #[arg(long)]
        alert: Option<f64>,
        #[arg(long)]
        hard: Option<f64>,
    },
    /// The project's image signing rule (Binary Authorization): `--key cosign.pub` (repeated)
    /// requires its image services' images to carry a cosign signature by one of them,
    /// `--not-required` keeps the keys without enforcing, `--remove` drops the rule; alone, it
    /// shows it. Admin.
    Signing {
        #[command(flatten)]
        target: Target,
        /// A public key file in PEM (cosign generate-key-pair's cosign.pub).
        #[arg(long = "key", value_name = "FILE", conflicts_with = "remove")]
        keys: Vec<PathBuf>,
        #[arg(long, requires = "keys")]
        not_required: bool,
        #[arg(long)]
        remove: bool,
    },
    /// What the environment's last week says to change (right-sizing, the dashboard's Usage
    /// advice): memory near its limit, CPU at its ceiling, requests turned away, idle floors.
    Advice {
        #[command(flatten)]
        target: Target,
    },
    /// What a service run so would cost at most, before it's made (`POST /v1/apps/quote`).
    Quote {
        /// vCPU (0.25–8).
        #[arg(long)]
        cpu: Option<f64>,
        /// Memory in MB (256–16384).
        #[arg(long)]
        memory: Option<u32>,
        /// Instances always running (0 sleeps when idle).
        #[arg(long)]
        min: Option<u32>,
        #[arg(long)]
        max: Option<u32>,
    },
    /// A deployment's signed SLSA provenance (what built its image, from what): the statement,
    /// or with `--json` the DSSE envelope to check with `cosign verify-blob-attestation`.
    Provenance {
        deployment: String,
        #[command(flatten)]
        target: Target,
    },
    /// This month's use and what it costs.
    Usage {
        #[command(flatten)]
        target: Target,
        #[arg(long, default_value_t = 30)]
        days: i64,
        /// The service's whole project this month (or `--month YYYY-MM`), by service and
        /// environment, most costly first, with this month's projection.
        #[arg(long, conflicts_with = "days")]
        by_service: bool,
        #[arg(long, value_name = "YYYY-MM", requires = "by_service")]
        month: Option<String>,
    },
    /// Make or change an environment (`--branch` deploys on pushes to it; `--variables-from`
    /// starts a new one with another's variables).
    Env {
        #[command(flatten)]
        target: Target,
        /// Every service of the project gets it (each through its own call, each answered):
        /// one environment for the whole project, as Railway's are.
        #[arg(long, conflicts_with = "private")]
        all_services: bool,
        #[arg(long)]
        branch: Option<String>,
        /// Stop deploying on pushes.
        #[arg(long, conflicts_with = "branch")]
        no_branch: bool,
        #[arg(long)]
        variables_from: Option<String>,
        /// Data of its own (`branch`, a new environment's default): a branch of each database it
        /// links, in place of the databases themselves; `none` shares production's (the branches
        /// are deleted), which needs reveal on production and a fresh sign-in.
        #[arg(long, value_name = "MODE", value_parser = ["branch", "none"])]
        data: Option<String>,
        /// Deploy a push only once its commit's checks pass (`true`), or at once (`false`).
        #[arg(long)]
        wait_for_ci: Option<bool>,
        /// This environment's own size or scale over the service's, `field=value` (`min_instances`,
        /// `max_instances`, `cpu`, `memory_mb`, `concurrency`, `suspend_after_s`,
        /// `sleep_after_s`); `field=` goes back to the service's. Repeatable.
        #[arg(long = "run", value_name = "FIELD=VALUE")]
        run: Vec<String>,
        /// Where it runs, one of `roll apps regions` (`--region ""` goes back to the service's).
        #[arg(long)]
        region: Option<String>,
        /// An image service: deploy when its tag points at a new image (`true`), or not.
        #[arg(long)]
        follow_tag: Option<bool>,
        /// A Git URL service: deploy the repository's new tags that match (`v*`) from its hook,
        /// each once (`none` stops it).
        #[arg(long, value_name = "PATTERN")]
        deploy_tags: Option<String>,
        /// Redeploy (the same image, the new values) when the project's secrets change (`true`),
        /// or not.
        #[arg(long)]
        redeploy_on_secrets: Option<bool>,
        /// Measure its pages' Web Vitals in visitors' browsers (`true`: roll adds a small script
        /// to its HTML pages), or not.
        #[arg(long)]
        vitals: Option<bool>,
        /// Collect its pages' Content-Security-Policy reports (`true`: its answers name roll's
        /// `/__roll/csp`, and a policy that reports nowhere reports there), or not.
        #[arg(long)]
        csp_reports: Option<bool>,
        /// Its Strict-Transport-Security over HTTPS: `off`, `default` (two years), or a max-age in
        /// seconds with `,subdomains` and `,preload` (`31536000,subdomains,preload`).
        #[arg(long, value_name = "HSTS")]
        hsts: Option<String>,
        /// What its code may reach, from its next deploy: `roll` (roll's products, the
        /// project's services and the `--egress-host`s, nothing else) or `open`.
        #[arg(long, value_parser = ["roll", "open"])]
        egress: Option<String>,
        /// With `--egress roll`: a host outside roll it may still reach on 443 and 80
        /// (`api.stripe.com`, or `*.sentry.io` for its subdomains). Repeatable; the list replaces
        /// the one it has.
        #[arg(long = "egress-host", value_name = "HOST", requires = "egress")]
        egress_host: Vec<String>,
        /// Only visitors with its link get in (a new link, printed once; the old one stops).
        #[arg(long, conflicts_with = "open")]
        private: bool,
        /// Anyone with its URL gets in again.
        #[arg(long)]
        open: bool,
        /// Only people signed in to roll who can open its project get in (sent to roll to sign
        /// in, then back); its link, if it has one, stops.
        #[arg(long, conflicts_with_all = ["open", "private"])]
        signed_in: bool,
        /// Only people GitHub or Google vouches for get in, whether roll's or not:
        /// `github:@acme.com,org:acme` or `google:@acme.com,ada@x.com` (a domain, an email, a
        /// GitHub organisation).
        #[arg(long, value_name = "PROVIDER:ALLOW", conflicts_with_all = ["open", "private", "signed_in"])]
        sso: Option<String>,
        /// Maintenance: its public names answer roll's page (with this note, if given) and
        /// nothing wakes.
        #[arg(long, value_name = "NOTE", num_args = 0..=1, default_missing_value = "", conflicts_with = "serve")]
        maintenance: Option<String>,
        /// End maintenance.
        #[arg(long)]
        serve: bool,
        /// Pause it (Render's Suspend): its instances stop and nothing runs, wakes, deploys or is
        /// scheduled (a worker or cron service too) until `--resume`.
        #[arg(long, conflicts_with = "resume")]
        pause: bool,
        #[arg(long)]
        resume: bool,
        /// Resume deploys held by a person or after a rollback (pushes, hooks and tag moves put
        /// live again).
        #[arg(long, conflicts_with = "hold")]
        resume_deploys: bool,
        /// Hold deploys: pushes, hooks and tag moves build to `ready` (a web service) and wait
        /// for a person to put one live (`roll apps rollback <deployment> --keep-variables`).
        #[arg(long)]
        hold: bool,
        /// Only this network gets in through its public URLs (`a.b.c.d/n`, an IPv6 `/n`, an
        /// address). Repeatable; the list replaces the one it has.
        #[arg(long = "allow-ip", value_name = "CIDR", conflicts_with = "allow_any")]
        allow_ip: Vec<String>,
        /// Anyone gets in again.
        #[arg(long)]
        allow_any: bool,
        /// Each client's requests a minute through its public URLs, `N` or `N:BURST`.
        #[arg(long, value_name = "N[:BURST]", conflicts_with = "no_rate_limit")]
        rate_limit: Option<String>,
        /// No limit per client.
        #[arg(long)]
        no_rate_limit: bool,
        /// A firewall rule, in order (the first match decides): `deny /admin/*`,
        /// `deny method=DELETE,PUT`, `allow /admin/health`, `deny ip=203.0.113.0/24`,
        /// `deny header=X-Bot`, `deny cookie=beta:1`, `deny query=debug`, `deny bots=ai,spoofed`
        /// (roll's lists: ai, search, preview, tools, verified, spoofed), `log attacks=sqli,xss`
        /// (roll's patterns: scanners, traversal, sqli, xss, rce), `deny ua=BadBot` (ua= last). Repeatable; the rules replace the ones it has.
        #[arg(long = "firewall", value_name = "RULE", conflicts_with = "no_firewall")]
        firewall: Vec<String>,
        /// No firewall rules.
        #[arg(long)]
        no_firewall: bool,
        /// A header its answers carry, `[!][/path] Name: value` (`!`: over the app's own; no
        /// path: every answer), repeatable; the list replaces the environment's.
        #[arg(long = "header", value_name = "[!][/PATH] NAME: VALUE", conflicts_with = "no_headers")]
        header: Vec<String>,
        /// Its answers carry no headers of the environment's own again.
        #[arg(long)]
        no_headers: bool,
        /// A path another service of the project answers, `/api/*=api` (a prefix ends in `*`;
        /// that service's environment of the same name), repeatable; the list replaces the
        /// environment's.
        #[arg(long = "route", value_name = "PATH=SERVICE", conflicts_with = "no_routes")]
        route: Vec<String>,
        /// No routes to other services.
        #[arg(long)]
        no_routes: bool,
        /// Its own redirects, from a file of `_redirects` lines (`/old /new 308`, `/blog/* /posts/:splat`),
        /// on any kind of service; the file replaces the environment's.
        #[arg(long, value_name = "FILE", conflicts_with = "no_redirects")]
        redirects: Option<std::path::PathBuf>,
        /// No redirects of its own.
        #[arg(long)]
        no_redirects: bool,
        /// Its own page (an HTML file, at most 64 KiB) for the 502, 503 and 504 visitors get
        /// while the app can't answer or wake (Heroku's error page).
        #[arg(long, value_name = "HTML_FILE")]
        error_page: Option<PathBuf>,
        /// Its own page for while it's in maintenance.
        #[arg(long, value_name = "HTML_FILE")]
        maintenance_page: Option<PathBuf>,
        /// Back to roll's pages.
        #[arg(long, conflicts_with_all = ["error_page", "maintenance_page"])]
        roll_pages: bool,
        /// A deploy freeze, on until lifted (a reason optional): pushes and hooks build without
        /// going live; a person's deploy needs `--override`. `--set 'freeze={…}'` for windows.
        #[arg(long, value_name = "REASON", num_args = 0..=1, default_missing_value = "", conflicts_with = "unfreeze")]
        freeze: Option<String>,
        /// Lift its deploy freeze.
        #[arg(long)]
        unfreeze: bool,
        /// A new `ROLL_CONFIG_URL` token (a leaked address): the old one reads until a deploy
        /// made after it is live.
        #[arg(long)]
        rotate_config: bool,
        /// Any setting the environment takes, as JSON (docs/apps/http-api.md): `--set
        /// 'mirror={"environment":"staging","percent":5}'`, `--set
        /// 'pause_schedule={"windows":[{"from":"fri 19:00","to":"mon 07:00"}]}'`, `--set
        /// 'heartbeats=[{"name":"backup","every_s":86400}]'`, `--set checks=null`.
        #[arg(long = "set", value_name = "FIELD=JSON")]
        set: Vec<String>,
    },
    /// How this environment differs from another (Railway's environment sync): variables
    /// missing, extra or with another value (never a value), and settings; `--sync` makes it the
    /// other's (every variable that can be copied, every setting).
    EnvDiff {
        /// The environment to compare with.
        #[arg(long)]
        from: String,
        #[arg(long)]
        sync: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Tear an environment down (asks first; `--yes` doesn't).
    EnvDelete {
        #[command(flatten)]
        target: Target,
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

const LINK: &str = ".roll/app.json";

pub(crate) fn enc(s: &str) -> String {
    urlencoding::encode(s).into_owned()
}

fn read_link(dir: &Path) -> Option<Value> {
    std::fs::read(dir.join(LINK)).ok().and_then(|b| serde_json::from_slice(&b).ok())
}

/// The nearest link from `dir` up (a monorepo's app directory, or its root): every command but
/// `roll up`, which uploads its own directory and so reads only that one's.
fn find_link(dir: &Path) -> Option<Value> {
    dir.ancestors().find_map(read_link)
}

/// This directory's link when it's this computer's own. One that came with the repo was written by
/// somebody else, and doesn't say where a command that names no project goes. Inside a repo it's only
/// this computer's when git says it doesn't track one.
fn own_link() -> Option<Value> {
    let here = std::env::current_dir().ok()?;
    let (dir, link) = here.ancestors().find_map(|d| Some((d, read_link(d)?)))?;
    let at = |p: &str| std::fs::symlink_metadata(dir.join(p));
    // A symlink, or a folder that's a repo of its own (a submodule), isn't in git under the file's name.
    if !at(".roll").is_ok_and(|m| m.is_dir()) || !at(LINK).is_ok_and(|m| m.is_file()) || at(".roll/.git").is_ok() {
        return None;
    }
    if !dir.ancestors().any(|d| std::fs::symlink_metadata(d.join(".git")).is_ok()) {
        return Some(link);
    }
    // In any case: a disk that ignores it reads `.Roll/app.json` as this file.
    let tracked = std::process::Command::new("git").arg("-C").arg(dir).args(["ls-files", "--", &format!(":(icase){LINK}")]).output().ok()?;
    let committed = !tracked.status.success() || !tracked.stdout.is_empty();
    (!committed).then_some(link)
}

fn write_link(dir: &Path, v: &Value) -> anyhow::Result<()> {
    let path = dir.join(LINK);
    std::fs::create_dir_all(path.parent().expect("a parent"))?;
    std::fs::write(&path, serde_json::to_vec_pretty(v)?)?;
    // `.roll/` is local state: keep it out of git without touching the repo's .gitignore.
    let ignore = dir.join(".roll").join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(ignore, "*\n");
    }
    Ok(())
}

/// What `roll` adds to a refusal, by its code (docs/apps/http-api.md, "Error codes"): where the
/// API's words name a header, a field or a route, the flag or the command that is it here.
fn hint(code: &str) -> Option<&'static str> {
    Some(match code {
        "frozen" => "an admin deploys through the freeze with `--override`; `roll apps rollback` is never frozen",
        "needs_approval" => "`roll apps approve <deployment>` approves it (someone who didn't start it), or an admin's `--override`",
        "paused" => "`roll apps env --resume` resumes it",
        "spend_limit" => "`roll apps limits --hard <usd>` raises the limit",
        "dns_conflict" => "`--replace` swaps those records for roll's CNAME",
        _ => return None,
    })
}

/// A command's result, a refusal with a code `roll` has a hint for said with it.
pub(crate) fn hinted<T>(r: anyhow::Result<T>) -> anyhow::Result<T> {
    r.map_err(|e| match ApiStatus::code_of(&e).and_then(hint) {
        Some(h) => anyhow::anyhow!("{e:#}\n{h}"),
        None => e,
    })
}

/// The project id `p` names (an id, or a project's name).
/// `api`, with `X-Roll-Override: 1` when `over`: a deploy past the environment's freeze, which
/// needs admin (a deploy token can't).
fn overriding(api: &Api, over: bool) -> Api {
    api.with_header(over.then_some(("x-roll-override", "1")))
}

/// `--hsts`: `off`, `default`, or `MAX_AGE[,subdomains][,preload]`.
fn hsts_body(h: &str) -> anyhow::Result<Value> {
    Ok(match h {
        "off" => json!(false),
        "default" => Value::Null,
        _ => {
            let mut parts = h.split(',').map(str::trim);
            let max_age: u64 = parts.next().and_then(|n| n.parse().ok()).ok_or_else(|| anyhow::anyhow!("--hsts is off, default or MAX_AGE[,subdomains][,preload]"))?;
            let mut v = json!({ "max_age": max_age });
            for p in parts {
                match p {
                    "subdomains" => v["include_subdomains"] = json!(true),
                    "preload" => v["preload"] = json!(true),
                    _ => bail!("--hsts takes ,subdomains and ,preload after the max-age"),
                }
            }
            v
        }
    })
}

async fn project_id(api: &Api, p: &str) -> anyhow::Result<String> {
    if p.starts_with("prj_") {
        return Ok(p.to_string());
    }
    find_project(api, p).await?.ok_or_else(|| anyhow::anyhow!("no project named {p} (roll apps puts services in workspace projects)"))
}

/// The project named `name`, if there's one; an error only when the projects can't be read (a
/// 401, roll unreachable), never taken for "none".
async fn find_project(api: &Api, name: &str) -> anyhow::Result<Option<String>> {
    let all = api.get("/v1/workspace/projects").await?;
    Ok(all.as_array().into_iter().flatten().find(|x| x["name"] == name).map(|x| s(&x["id"])))
}

/// A new service in `project`, on the project's own route: `POST /v1/apps/services` is about every
/// project, which only roll's admins' roles are (docs/members.md). Every command that makes one
/// makes it here.
async fn make_service(api: &Api, project: &str, body: Value) -> anyhow::Result<Value> {
    api.post(&format!("/v1/apps/projects/{}/services", enc(project)), body).await
}

/// A new database (`route`, a `kind` of the canvas) in `project` (an id or a name): what a person's
/// role there allows, at home there and on its canvas. None: in no project.
pub(crate) async fn create_in(api: &Api, project: Option<&str>, route: &str, kind: &str, body: Value) -> anyhow::Result<Value> {
    let Some(project) = project else {
        // A person's role is a project's: without one only roll's admin makes a database.
        return api.post(route, body).await.map_err(|e| match ApiStatus::code_of(&e) {
            Some("forbidden") => anyhow::anyhow!("{e:#}\nto make it in a project, where your role decides, add --project <name or id>"),
            _ => e,
        });
    };
    let project = project_id(api, project).await?;
    let made = crate::preview::in_project(api, &project).post(route, body).await?;
    put_in(api, &project, kind, &s(&made["id"]), None).await;
    Ok(made)
}

/// Puts `r`, just made in `project`, where the project's people find it: at home there, without
/// which they'd see a card and not reach what's in it, and on the canvas, at `at` when a command
/// lays out several. Whatever a command makes in a project goes through here. roll does it itself
/// for what a person makes; the operator's token isn't decided by a project, so it's done here.
/// `r` is made either way: a failure is said, with what's left to do, and the command goes on.
async fn put_in(api: &Api, project: &str, kind: &str, r: &str, at: Option<(i64, i64)>) {
    const ADD: &str = "add it there (Add, then type its name)";
    const LET_IN: &str = "add it there (Add, then type its name), then pick \"Let the members in\" in its card's menu";
    let on = format!("/v1/workspace/projects/{}", enc(project));
    // A bucket goes by its name, which can be made again, so it has no home.
    let homed = kind != "bucket";
    let put = async {
        // The menu has that only for the products members can open (docs/members.md).
        let left = if matches!(kind, "postgres" | "redis" | "sqlite" | "mysql" | "search") { LET_IN } else { ADD };
        let there = match api.get(&on).await {
            Ok(p) => p["resources"].as_array().into_iter().flatten().any(|x| x["kind"] == kind && x["ref"] == r),
            // Not theirs to read, so it isn't the operator's token: roll put it there.
            Err(e) if matches!(ApiStatus::status_of(&e), Some(reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::NOT_FOUND)) => true,
            Err(e) => return Err((e, left)),
        };
        // Its home first, so nobody finds a card they can't open.
        if !there && homed {
            api.call(reqwest::Method::PUT, &format!("{on}/homes/{kind}/{}", enc(r)), None).await.map_err(|e| (e, left))?;
        }
        if there && at.is_none() {
            return Ok(());
        }
        // At 0, 0 the canvas finds it a free place.
        let (x, y) = at.unwrap_or_default();
        match api.call(reqwest::Method::PUT, &format!("{on}/resources/{kind}/{}", enc(r)), Some(json!({ "x": x, "y": y }))).await {
            // It's in the project: only its place in the row, which is worth no word.
            Err(e) if !there => Err((e, ADD)),
            _ => Ok(()),
        }
    };
    if let Err((e, left)) = put.await {
        eprintln!("made {r}, but it couldn't be put in the project: {e:#}\nDon't make it again. Open {}/dashboard/projects/{} and {left}.", crate::members::web(api), enc(project));
    }
}

/// Where a new database goes without `--project`: the project of the service this directory is
/// linked to, as roll has it now (a service can move), said on stderr. None without one, or with
/// one that came with the repo ([`own_link`]).
pub(crate) async fn project_here(api: &Api) -> Option<String> {
    let link = own_link()?;
    let svc = api.get(&format!("/v1/apps/services/{}", enc(link["service"].as_str()?))).await.ok()?;
    let project = svc["project"].as_str().filter(|p| !p.is_empty())?.to_string();
    eprintln!("in {project}, the project of {} (`--project` names another)", s(&svc["name"]));
    Some(project)
}

/// The service a target names: `--service` (id or name), else this directory's link.
/// Events as lines, newest first: when, who, what (with its service when `names` says whose, and
/// its environment), then a setting's before → after, or the rest of what the entry says.
fn print_events(v: &Value, names: Option<&std::collections::HashMap<String, String>>) {
    for e in v.as_array().into_iter().flatten() {
        let t = e["at"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
        // roll's own events have no actor.
        let who = e["data"]["actor"].as_str().unwrap_or(if s(&e["kind"]).starts_with("audit.") { "someone" } else { "roll" });
        let what = s(&e["kind"]).trim_start_matches("audit.").to_string();
        let whose = names.and_then(|n| e["service"].as_str().filter(|x| !x.is_empty()).map(|x| n.get(x).cloned().unwrap_or_else(|| x.to_string()))).map(|x| format!(" {x}")).unwrap_or_default();
        let env = e["environment"].as_str().filter(|x| !x.is_empty()).map(|x| format!(" ({x})")).unwrap_or_default();
        let mut detail = e["data"].clone();
        let changes = detail.get("changes").and_then(Value::as_array).cloned().unwrap_or_default();
        if let Some(o) = detail.as_object_mut() {
            for k in ["actor", "project", "changed", "changes"] {
                o.remove(k);
            }
        }
        let rest = if detail.as_object().is_some_and(|o| o.is_empty()) { String::new() } else { format!("  {detail}") };
        println!("{t}  {who:<16} {what}{whose}{env}{rest}");
        for c in &changes {
            match c.get("before") {
                Some(b) => println!("{:<36}{}: {b} → {}", "", s(&c["key"]), c["after"]),
                None => println!("{:<36}{} (changed)", "", s(&c["key"])),
            }
        }
    }
}

async fn service(api: &Api, t: &Target) -> anyhow::Result<Value> {
    let key = match &t.service {
        Some(k) => k.clone(),
        None => match find_link(&std::env::current_dir()?) {
            Some(l) => s(&l["service"]),
            None => bail!("which service? pass --service; `roll apps use <service>` links this directory to one that exists, `roll up` makes one from it"),
        },
    };
    if key.starts_with("svc_") {
        return api.get(&format!("/v1/apps/services/{}", enc(&key))).await;
    }
    let path = match &t.project {
        Some(p) => format!("/v1/apps/services?project={}", enc(&project_id(api, p).await?)),
        None => "/v1/apps/services".into(),
    };
    let all = all_services(api, &path).await?;
    let found: Vec<&Value> = all.as_array().into_iter().flatten().filter(|x| x["name"] == key.as_str()).collect();
    match found.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("no service named {key}"),
        _ => bail!("{} services are named {key}: pass --project", found.len()),
    }
}

/// Every service `path` lists (`/v1/apps/services`, with its own query if any), read a page at
/// a time so no one answer holds them all.
async fn all_services(api: &Api, path: &str) -> anyhow::Result<Value> {
    const PAGE: usize = 200;
    let sep = if path.contains('?') { '&' } else { '?' };
    let (mut all, mut after): (Vec<Value>, Option<String>) = (Vec::new(), None);
    loop {
        let cursor = after.as_deref().map(|a| format!("&after={}", enc(a))).unwrap_or_default();
        let (page, next) = api.get_page(&format!("{path}{sep}limit={PAGE}{cursor}")).await?;
        let page = page.as_array().cloned().unwrap_or_default();
        let last = page.last().map(|l| s(&l["id"]));
        // A roll from before pages answers them all each time: once is the list.
        if after.is_some() && next.is_none() && last == after {
            break;
        }
        let n = page.len();
        all.extend(page);
        // The next page starts where roll says, never where this one's rows end: a token that
        // reaches only some services gets a short page (the rest dropped after the cut), or an
        // empty one, with its own services still to come. A roll from before it said so ends
        // on a short page.
        after = match next {
            Some(next) => Some(next),
            None if n == PAGE => last,
            None => break,
        };
    }
    Ok(Value::Array(all))
}

/// A file a route answers as it is (an image, a zip): written to `out`, or to a pipe, never to a
/// terminal. `what` names it in the refusal and the note.
async fn save_binary(api: &Api, path: &str, out: Option<&Path>, what: &str) -> anyhow::Result<()> {
    use std::io::{IsTerminal, Write};
    if out.is_none() && std::io::stdout().is_terminal() {
        bail!("{what} is binary: write it with --out FILE, or pipe it");
    }
    let bytes = api.open_stream(path).await?.bytes().await?;
    match out {
        Some(p) => {
            std::fs::write(p, &bytes).with_context(|| format!("can't write {}", p.display()))?;
            eprintln!("wrote {} ({} bytes)", p.display(), bytes.len());
        }
        None => std::io::stdout().lock().write_all(&bytes)?,
    }
    Ok(())
}

/// The deleted service a target names (by id or name, among the deleted ones).
async fn deleted_service(api: &Api, t: &Target) -> anyhow::Result<Option<Value>> {
    let Some(key) = t.service.clone().or_else(|| std::env::current_dir().ok().and_then(|d| find_link(&d)).map(|l| s(&l["service"]))) else {
        bail!("which service? pass --service (`roll apps restore --list` lists the deleted ones)");
    };
    let path = match &t.project {
        Some(p) => format!("/v1/apps/services?deleted=true&project={}", enc(&project_id(api, p).await?)),
        None => "/v1/apps/services?deleted=true".into(),
    };
    let all = api.get(&path).await?;
    let found: Vec<&Value> = all.as_array().into_iter().flatten().filter(|x| x["id"] == key.as_str() || x["name"] == key.as_str()).collect();
    match found.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some((*one).clone())),
        _ => bail!("{} deleted services are named {key}: pass its id (`roll apps restore --list`)", found.len()),
    }
}

/// The other half of `example.com` / `www.example.com` (an apex as the server tells one).
fn www_pair(h: &str) -> Option<String> {
    let apex = |h: &str| {
        let labels: Vec<&str> = h.split('.').collect();
        labels.len() == 2 || (labels.len() == 3 && ["co", "com", "org", "net", "ac", "gov", "edu"].contains(&labels[1]))
    };
    match h.strip_prefix("www.") {
        Some(rest) if apex(rest) => Some(rest.to_string()),
        _ if !h.starts_with("*.") && apex(h) => Some(format!("www.{h}")),
        _ => None,
    }
}

fn env_path(svc: &Value, env: &str) -> String {
    format!("/v1/apps/services/{}/environments/{}", enc(&s(&svc["id"])), enc(env))
}

/// Pack a directory as a `roll-bundle-1` (what the server unpacks). Left out: what `.gitignore`
/// (also a parent's, as in a monorepo), `.dockerignore` and `.rollignore` leave out, build output
/// that never belongs in a build, and every `.env` file but a template: an upload is kept with its
/// deployment, so a developer's local secrets must never be in it.
fn pack(dir: &Path) -> anyhow::Result<Vec<u8>> {
    let staging = tempfile::tempdir()?;
    let mut files = 0;
    let mut skipped_env = Vec::new();
    for entry in walk(dir) {
        let entry = entry?;
        let rel = entry.path().strip_prefix(dir)?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if secret_env_file(&name) {
            skipped_env.push(rel.display().to_string());
            continue;
        }
        let ty = entry.file_type().context("a walked entry has a type")?;
        let dest = staging.path().join(rel);
        if ty.is_dir() {
            std::fs::create_dir(&dest)?;
        } else if ty.is_file() {
            std::fs::copy(entry.path(), &dest)?;
            files += 1;
        } else if ty.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(entry.path())?, &dest)?;
        }
    }
    if !skipped_env.is_empty() {
        eprintln!("not uploaded: {} (set variables with `roll apps vars --from-file .env` instead)", skipped_env.join(", "));
    }
    if files == 0 {
        bail!("{} has nothing to deploy", dir.display());
    }
    let mut out = Vec::new();
    roll_fetch::pack(&mut out, &Default::default(), Some(staging.path()), roll_fetch::Limits::default())?;
    Ok(out)
}

/// `roll apps function`: the file as a function's `index`, made or deployed as the dashboard's
/// editor does (docs/apps/README.md, "Functions from the dashboard").
async fn function(api: &Api, json_out: bool, file: &Path, name: Option<String>, project: Option<String>, env: &str, detach: bool) -> anyhow::Result<()> {
    let ext = file.extension().and_then(|e| e.to_str()).filter(|e| ["ts", "mts", "js", "mjs", "cjs"].contains(e)).ok_or_else(|| anyhow::anyhow!("{}: a function is a .ts, .mts, .js, .mjs or .cjs file", file.display()))?;
    let file = std::fs::canonicalize(file).with_context(|| format!("{}", file.display()))?;
    let dir = file.parent().context("a file has a directory")?.to_path_buf();
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("function");
    let named = if stem == "index" { dir.file_name().and_then(|n| n.to_str()).unwrap_or("function") } else { stem };
    let name = name.unwrap_or_else(|| {
        let n: String = named.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(32).collect();
        if n.is_empty() { "function".into() } else { n }
    });
    // Its service: the one of that name (a function, or it's refused), else a new one.
    let target = Target { service: Some(name.clone()), project: project.clone(), env: env.to_string() };
    let svc = match service(api, &target).await {
        Ok(svc) if svc["source"]["kind"] == "upload" && svc["source"]["function"] == true => svc,
        Ok(svc) => bail!("{} isn't a function (its source is {}): pass --name to make one", s(&svc["name"]), s(&svc["source"]["kind"])),
        Err(e) if !e.to_string().starts_with("no service named") => return Err(e),
        Err(_) => {
            let project = match &project {
                Some(p) => project_id(api, p).await?,
                None => match find_project(api, &name).await? {
                    Some(p) => p,
                    None => s(&api.post("/v1/workspace/projects", json!({ "name": name })).await?["id"]),
                },
            };
            let svc = make_service(api, &project, json!({ "name": name, "source": { "kind": "upload", "function": true }, "build": { "builder": "functions" }, "run": { "port": 8080 } })).await?;
            eprintln!("made the function {name} in project {project}");
            svc
        }
    };
    let staging = tempfile::tempdir()?;
    std::fs::copy(&file, staging.path().join(format!("index.{ext}")))?;
    for beside in ["package.json", "package-lock.json"] {
        if dir.join(beside).is_file() {
            std::fs::copy(dir.join(beside), staging.path().join(beside))?;
        }
    }
    let mut bundle = Vec::new();
    roll_fetch::pack(&mut bundle, &Default::default(), Some(staging.path()), roll_fetch::Limits::default())?;
    let message = format!("{} with roll apps function", file.file_name().and_then(|n| n.to_str()).unwrap_or("index"));
    let mut req = api.http.post(format!("{}{}/deploys", api.base, env_path(&svc, env))).header("content-type", "application/gzip").header("x-roll-message", urlencoding::encode(&message).into_owned()).body(bytes::Bytes::from(bundle));
    if let Some(k) = &api.key {
        req = req.roll_auth(k);
    }
    let res = send_upload(req).await.with_context(|| format!("can't reach {}", api.base))?;
    let status = res.status();
    let dep: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(anyhow::Error::new(ApiStatus { status, message: dep["error"].as_str().unwrap_or(status.as_str()).to_string(), code: dep["code"].as_str().map(str::to_string) }));
    }
    if json_out || detach {
        println!("{}", serde_json::to_string_pretty(&dep)?);
        return Ok(());
    }
    watch(api, &svc, env, &dep).await
}

/// The tree `roll up` sends, parents before children, symlinks not followed.
pub(crate) fn walk(dir: &Path) -> ignore::Walk {
    const SKIP: &[&str] = &[".git", ".roll", "node_modules", "target", ".venv", "__pycache__", ".next", ".turbo", ".DS_Store"];
    ignore::WalkBuilder::new(dir)
        .hidden(false)
        .require_git(false)
        .git_global(false)
        .add_custom_ignore_filename(".dockerignore")
        .add_custom_ignore_filename(".rollignore")
        .filter_entry(|e| !SKIP.iter().any(|s| e.file_name() == *s))
        .sort_by_file_name(|a, b| a.cmp(b))
        .build()
}

/// `.env`, `.env.local`, `.env.production`…, but not `.env.example`, `.env.sample` or
/// `.env.template`, which hold names, not values.
pub(crate) fn secret_env_file(name: &str) -> bool {
    match name.strip_prefix(".env") {
        Some("") => true,
        Some(rest) => rest.starts_with('.') && ![".example", ".sample", ".template"].contains(&rest),
        None => false,
    }
}

/// `…/tunnel` for each connection to `127.0.0.1:local`: its bytes copied both ways.
async fn proxy(api: &Api, env: &str, what: &str, port: u16, local: u16, other: bool) -> anyhow::Result<()> {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", local)).await.map_err(|e| anyhow::anyhow!("127.0.0.1:{local} is taken ({e}): pick another with --local-port"))?;
    eprintln!("127.0.0.1:{local} → {what}:{port} (Ctrl-C ends it)");
    let (mut url, headers) = tunnel_to(api, env);
    if other {
        url.push_str(&format!("?port={port}"));
    }
    tokio::select! {
        r = tunnels(url, headers, l) => r,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

/// Environment `env`'s tunnel URL and the headers that open it.
fn tunnel_to(api: &Api, env: &str) -> (String, Vec<(String, String)>) {
    let base = api.base.strip_prefix("http").map(|rest| format!("ws{rest}")).unwrap_or_else(|| api.base.clone());
    let mut headers: Vec<(String, String)> = api.headers.clone();
    if let Some(k) = &api.key {
        headers.push(("authorization".into(), format!("Bearer {k}")));
    }
    (format!("{base}{env}/tunnel"), headers)
}

/// Every connection to `l` carried through a tunnel of its own (`tunnel_to`).
pub(crate) async fn tunnels(url: String, headers: Vec<(String, String)>, l: tokio::net::TcpListener) -> anyhow::Result<()> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    loop {
        let (conn, _) = l.accept().await?;
        let mut req = url.as_str().into_client_request()?;
        // A proof per connection: each opens its own tunnel.
        for (k, v) in &crate::login::with_proof("GET", &url, &headers) {
            req.headers_mut().insert(reqwest::header::HeaderName::from_bytes(k.as_bytes())?, v.parse()?);
        }
        tokio::spawn(async move {
            if let Err(e) = carry(req, conn).await {
                eprintln!("a connection ended: {e:#}");
            }
        });
    }
}

/// One local connection over one tunnel, until either side closes.
pub(crate) async fn carry(req: tokio_tungstenite::tungstenite::handshake::client::Request, conn: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin) -> anyhow::Result<()> {
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::{Error as WsError, Message};
    let (ws, _) = tokio_tungstenite::connect_async(req).await.map_err(|e| match e {
        WsError::Http(r) => anyhow::anyhow!("{}: {}", r.status(), String::from_utf8_lossy(r.body().as_deref().unwrap_or_default())),
        e => anyhow::anyhow!("{e}"),
    })?;
    let (mut tx, mut rx) = ws.split();
    let (mut rd, mut wr) = tokio::io::split(conn);
    let mut buf = vec![0u8; 64 << 10];
    // An empty message ends a direction (a half-close); the tunnel ends when both have.
    let (mut from_local, mut from_service) = (true, true);
    while from_local || from_service {
        tokio::select! {
            n = rd.read(&mut buf), if from_local => match n? {
                0 => {
                    tx.send(Message::Binary(Vec::new().into())).await?;
                    from_local = false;
                }
                n => tx.send(Message::Binary(buf[..n].to_vec().into())).await?,
            },
            m = rx.next(), if from_service => match m {
                Some(Ok(Message::Binary(b))) if b.is_empty() => {
                    wr.shutdown().await?;
                    from_service = false;
                }
                Some(Ok(Message::Binary(b))) => wr.write_all(&b).await?,
                // It says why where there's something to say.
                Some(Ok(Message::Close(Some(end)))) if !end.reason.is_empty() => bail!("{}", end.reason),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = tx.send(Message::Close(None)).await;
    Ok(())
}

/// A shell over `…/shell`: the terminal raw, keystrokes and the screen copied both ways, the
/// window's size sent when it changes.
/// `roll apps ssh-key-sign` (docs/accounts.md, "SSH keys"): an SSH key's challenge signed by
/// `ssh-keygen -Y sign` in roll's namespace, its armored signature printed.
fn ssh_key_sign(nonce: &str, key: Option<PathBuf>) -> anyhow::Result<()> {
    use std::io::Write as _;
    // roll's nonces are base64url: anything else isn't one, and never reaches a shell line.
    if nonce.is_empty() || nonce.len() > 128 || !nonce.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        bail!("that isn't the nonce of an SSH key challenge (your account page shows it when you add a key)");
    }
    let command = |key: &str| format!("printf '%s' '{nonce}' | ssh-keygen -Y sign -n roll-ssh-key -f {key}");
    let key = key.or_else(|| {
        let ssh = crate::sys::home()?.join(".ssh");
        ["id_ed25519", "id_ecdsa", "id_rsa", "id_ed25519_sk", "id_ecdsa_sk"].into_iter().map(|f| ssh.join(f)).find(|p| p.is_file())
    });
    let Some(key) = key else {
        println!("{}", command("~/.ssh/id_ed25519"));
        eprintln!("No SSH key here: run that where the key's private half is (-f names it), and paste what it prints on your account page.");
        return Ok(());
    };
    let child = std::process::Command::new("ssh-keygen")
        .args(["-Y", "sign", "-n", "roll-ssh-key", "-f"])
        .arg(&key)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn();
    let Ok(mut child) = child else {
        println!("{}", command(&key.display().to_string()));
        eprintln!("ssh-keygen isn't here: run that where OpenSSH is, and paste what it prints on your account page.");
        return Ok(());
    };
    // Dropped once written: ssh-keygen signs what it read up to the end.
    child.stdin.take().context("ssh-keygen's stdin")?.write_all(nonce.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("ssh-keygen couldn't sign with {} (its message is above)", key.display());
    }
    print!("{}", String::from_utf8_lossy(&out.stdout));
    eprintln!("Paste that on your account page to add the key.");
    Ok(())
}

async fn ssh(api: &Api, env: &str, query: &str) -> anyhow::Result<()> {
    use futures::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::{Error as WsError, Message, client::IntoClientRequest};
    let (cols, rows) = term::size().unwrap_or((80, 24));
    let path = format!("{env}/shell?cols={cols}&rows={rows}{query}");
    let base = api.base.strip_prefix("http").map(|rest| format!("ws{rest}")).unwrap_or_else(|| api.base.clone());
    let mut req = format!("{base}{path}").into_client_request()?;
    if let Some(k) = &api.key {
        for (name, v) in crate::login::authorization("GET", &format!("{base}{path}"), k) {
            req.headers_mut().insert(reqwest::header::HeaderName::from_bytes(name.as_bytes())?, v.parse()?);
        }
    }
    for (k, v) in &api.headers {
        req.headers_mut().insert(reqwest::header::HeaderName::from_bytes(k.as_bytes())?, v.parse()?);
    }
    let (ws, _) = tokio_tungstenite::connect_async(req).await.map_err(|e| match e {
        WsError::Http(r) => anyhow::anyhow!("{}: {}", r.status(), String::from_utf8_lossy(r.body().as_deref().unwrap_or_default())),
        e => anyhow::anyhow!("can't reach {}: {e}", api.base),
    })?;
    let (mut tx, mut rx) = ws.split();
    // Keystrokes on a task of their own: a read cancelled by the select below would lose them.
    let (keys_tx, mut keys) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    tokio::spawn(async move {
        let mut stdin = tokio::io::stdin();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdin.read(&mut buf).await {
            if n == 0 || keys_tx.send(buf[..n].to_vec()).await.is_err() {
                break;
            }
        }
    });
    // A SIGTERM or SIGHUP (the terminal closed) ends it with the terminal put back first: raw
    // mode outlives a process that dies in it.
    let mut signals = crate::mask::Signals::new()?;
    let raw = term::Raw::enter();
    let mut winch = term::Resizes::new()?;
    let mut stdout = tokio::io::stdout();
    let mut ended = None;
    loop {
        tokio::select! {
            sig = signals.ending() => {
                ended = Some(sig);
                break;
            }
            k = keys.recv() => match k {
                Some(b) => tx.send(Message::Binary(b.into())).await?,
                None => break,
            },
            m = rx.next() => match m {
                Some(Ok(Message::Binary(b))) => {
                    stdout.write_all(&b).await?;
                    stdout.flush().await?;
                }
                Some(Ok(Message::Text(t))) => {
                    stdout.write_all(t.as_bytes()).await?;
                    stdout.flush().await?;
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
            _ = winch.next() => {
                if let Some((c, r)) = term::size() {
                    tx.send(Message::Text(format!("{{\"resize\":[{c},{r}]}}").into())).await?;
                }
            }
        }
    }
    let _ = tx.close().await;
    drop(raw);
    if let Some(sig) = ended {
        crate::mask::die_by(sig);
    }
    Ok(())
}

/// A tar read from a service (`roll apps cp`, `roll preview cp`) written at `dst`: one file to a
/// path that isn't a directory is written there, as `cp` does; anything else is unpacked inside it
/// (`unpack` keeps every entry inside: no `..`, no absolute paths). Where it went.
pub(crate) fn untar_to(bytes: &[u8], dst: &str) -> anyhow::Result<PathBuf> {
    let here = PathBuf::from(dst);
    let files = tar::Archive::new(std::io::Cursor::new(bytes)).entries()?.filter_map(Result::ok).filter(|e| e.header().entry_type().is_file()).count();
    if files == 1 && !here.is_dir() && !dst.ends_with('/') {
        let mut a = tar::Archive::new(std::io::Cursor::new(bytes));
        let mut e = a.entries()?.filter_map(Result::ok).find(|e| e.header().entry_type().is_file()).context("no file in it")?;
        let mut out = std::fs::File::create(&here).with_context(|| here.display().to_string())?;
        std::io::copy(&mut e, &mut out)?;
    } else {
        std::fs::create_dir_all(&here)?;
        tar::Archive::new(std::io::Cursor::new(bytes)).unpack(&here).with_context(|| format!("unpacking into {}", here.display()))?;
    }
    Ok(here)
}

/// `src` (a file, or a directory with what's in it; links kept as links) as a tar of at most
/// 100 MiB, named by its last part.
pub(crate) fn tar_of(src: &str) -> anyhow::Result<Vec<u8>> {
    let local = PathBuf::from(src);
    let meta = std::fs::symlink_metadata(&local).with_context(|| local.display().to_string())?;
    let name = local.file_name().map(|n| n.to_owned()).ok_or_else(|| anyhow::anyhow!("{src}: name a file or a directory"))?;
    let mut b = tar::Builder::new(Vec::new());
    b.follow_symlinks(false);
    if meta.is_dir() {
        b.append_dir_all(&name, &local)?;
    } else {
        b.append_path_with_name(&local, &name)?;
    }
    let body = b.into_inner()?;
    anyhow::ensure!(body.len() <= 100 << 20, "{src} is more than 100 MiB as a tar");
    Ok(body)
}

/// The local terminal on Windows: the console's ([`crate::sys::console`]).
#[cfg(windows)]
pub(crate) mod term {
    pub use crate::sys::console::{Raw, size};

    /// The console's size changes: Windows sends a console no signal for them, so its size is
    /// read four times a second.
    pub struct Resizes(Option<(u16, u16)>);

    impl Resizes {
        pub fn new() -> std::io::Result<Resizes> {
            Ok(Resizes(size()))
        }

        /// Returns when the size has changed.
        pub async fn next(&mut self) {
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let now = size();
                if now != self.0 {
                    self.0 = now;
                    return;
                }
            }
        }
    }
}

/// The local terminal: its size, and raw mode for as long as a guard lives (`roll preview shell`
/// uses it too).
#[cfg(unix)]
pub(crate) mod term {
    /// The terminal's size changes (SIGWINCH).
    pub struct Resizes(tokio::signal::unix::Signal);

    impl Resizes {
        pub fn new() -> std::io::Result<Resizes> {
            Ok(Resizes(tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?))
        }

        /// Returns when the size has changed.
        pub async fn next(&mut self) {
            let _ = self.0.recv().await;
        }
    }

    /// Columns and rows of the terminal on stdout.
    pub fn size() -> Option<(u16, u16)> {
        let mut ws = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: TIOCGWINSZ writes one winsize into the struct we pass.
        let ok = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) } == 0;
        (ok && ws.ws_col > 0).then_some((ws.ws_col, ws.ws_row))
    }

    /// Raw mode on stdin (keys go through as typed, Ctrl-C included) until dropped; nothing when
    /// stdin isn't a terminal.
    pub struct Raw(Option<libc::termios>);

    impl Raw {
        pub fn enter() -> Raw {
            // SAFETY: isatty reads a descriptor; tcgetattr fills the termios we own;
            // cfmakeraw and tcsetattr take it by pointer.
            unsafe {
                if libc::isatty(libc::STDIN_FILENO) != 1 {
                    return Raw(None);
                }
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(libc::STDIN_FILENO, &mut t) != 0 {
                    return Raw(None);
                }
                let was = t;
                libc::cfmakeraw(&mut t);
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &t);
                Raw(Some(was))
            }
        }
    }

    impl Drop for Raw {
        fn drop(&mut self) {
            if let Some(t) = &self.0 {
                // SAFETY: restores the termios read in `enter` on the same descriptor.
                unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, t) };
            }
        }
    }
}

/// `30s`, `15m`, `2h`, `7d` in milliseconds.
fn ago_ms(d: &str) -> anyhow::Result<i64> {
    let (n, unit) = d.trim().split_at(d.trim().len().saturating_sub(1));
    let n: i64 = n.parse().map_err(|_| anyhow::anyhow!("--since is like 30m, 2h or 7d"))?;
    Ok(n * match unit {
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => bail!("--since is like 30m, 2h or 7d"),
    })
}

/// The git commit a directory is checked out at.
struct GitHead {
    sha: String,
    subject: String,
    /// None on a detached HEAD.
    branch: Option<String>,
    /// The tree has local changes (an untracked file counts).
    dirty: bool,
}

/// The git commit `dir` is checked out at. None outside a git checkout (or without git). Never
/// its remote: a URL can carry a credential.
fn git_head(dir: &Path) -> Option<GitHead> {
    let git = |args: &[&str]| std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok().filter(|o| o.status.success()).map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let head = git(&["log", "-1", "--format=%H%x00%s"])?;
    let (sha, subject) = head.split_once('\0')?;
    let branch = git(&["symbolic-ref", "-q", "--short", "HEAD"]).filter(|b| !b.is_empty());
    let dirty = git(&["status", "--porcelain"]).is_some_and(|s| !s.is_empty());
    Some(GitHead { sha: sha.to_string(), subject: subject.chars().take(500).collect(), branch, dirty })
}

/// An upload's message (the one given, else the checkout's last commit, said to have local
/// changes when the tree isn't clean) and its commit, branch and local changes: the instances'
/// `ROLL_GIT_*`, as a Git source's. Text is percent-encoded: a subject or a branch needn't be ASCII.
fn with_git(mut req: reqwest::RequestBuilder, message: Option<&String>, git: Option<&GitHead>) -> reqwest::RequestBuilder {
    let message = message.cloned().or_else(|| git.map(|g| if g.dirty { format!("{} (with local changes)", g.subject) } else { g.subject.clone() }));
    if let Some(m) = &message {
        req = req.header("x-roll-message", urlencoding::encode(m).into_owned());
    }
    if let Some(g) = git {
        req = req.header("x-roll-revision", &g.sha);
        if let Some(b) = &g.branch {
            req = req.header("x-roll-branch", urlencoding::encode(b).into_owned());
        }
        if g.dirty {
            req = req.header("x-roll-dirty", "1");
        }
    }
    req
}

/// Arguments as one `sh -c` command, each quoted when the shell would split or expand it.
fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:@%+,".contains(&b)) {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', "'\\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Ask before deleting `name` (typed back), unless `--yes`. Without a terminal there's nobody to
/// ask: `--yes` is required.
pub(crate) fn confirm(yes: bool, name: &str, what: &str) -> anyhow::Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    if yes {
        return Ok(());
    }
    if !std::io::stdin().is_terminal() {
        bail!("this deletes {what}: pass --yes to go ahead");
    }
    eprint!("This deletes {what}. Type {name} to go ahead: ");
    std::io::stderr().flush()?;
    let mut typed = String::new();
    std::io::stdin().lock().read_line(&mut typed)?;
    if typed.trim() != name {
        bail!("not deleted");
    }
    Ok(())
}

/// `.env` text as variables, as every `.env` roll writes is read back
/// (`roll_secrets_ref::parse_dotenv`; the dashboard's `parseEnv` follows it), and the 1-based lines
/// it can't read: one that isn't `KEY=value`, or the line a quote opens on when nothing closes it.
/// The lines after such a quote are still read.
fn parse_env(text: &str) -> (Vec<(String, String)>, Vec<usize>) {
    let (mut vars, mut bad) = (Vec::new(), Vec::new());
    for read in roll_secrets_ref::parse_dotenv(text) {
        match read {
            Ok(e) => vars.push((e.key, e.value)),
            Err(e) => bad.push(e.line),
        }
    }
    (vars, bad)
}

/// The files `roll apps import` knows by name, and what each is.
const IMPORTABLE: [(&str, &str); 10] = [
    ("compose.yaml", "compose"),
    ("compose.yml", "compose"),
    ("docker-compose.yml", "compose"),
    ("docker-compose.yaml", "compose"),
    ("render.yaml", "render"),
    ("fly.toml", "fly"),
    ("railway.json", "railway"),
    ("railway.toml", "railway"),
    ("app.json", "heroku"),
    // Last: read alone only when none of the others is here (app.json reads it beside itself).
    ("Procfile", "procfile"),
];

/// An import's `[apps]` and `[databases]` appended to ./roll.toml (`roll apps import --write`).
fn write_imported(toml_text: &str) -> anyhow::Result<()> {
    let existing = std::fs::read_to_string("roll.toml").unwrap_or_default();
    anyhow::ensure!(!existing.contains("[apps.") && !existing.contains("[databases."), "roll.toml declares [apps] or [databases] already: merge by hand (print without --write)");
    let joined = if existing.trim().is_empty() { toml_text.to_string() } else { format!("{}\n\n{toml_text}", existing.trim_end()) };
    // Written only if it reads back as a project.
    parse_project(&joined).context("the joined roll.toml wouldn't parse; print without --write and merge by hand")?;
    std::fs::write("roll.toml", joined)?;
    eprintln!("wrote roll.toml: `roll up --all --dry-run` shows what it would do");
    Ok(())
}

/// What a file is, by its name.
fn import_kind(path: &Path) -> Option<&'static str> {
    let name = path.file_name()?.to_str()?;
    IMPORTABLE.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)
}

/// An imported app's variables as the `.env` file `--vars-out` names (`header` its first comment
/// line), saying what was written, what was left out, and the command that sets them on each of
/// `services`. The file is made new, for this user only: never written through a link someone
/// left there, and one that's there is only replaced with `force` (the caller refused it already
/// without).
fn write_vars_out(file: &Path, force: bool, header: &str, vars: &[(String, String)], left_out: &[String], services: &[String]) -> anyhow::Result<()> {
    if force && file.symlink_metadata().is_ok() {
        std::fs::remove_file(file).with_context(|| format!("replacing {}", file.display()))?;
    }
    crate::secrets::write_private(file, &dotenv(header, vars, &[]))?;
    eprintln!("wrote {} {} to {} (only you can read it){}", vars.len(), if vars.len() == 1 { "variable" } else { "variables" }, file.display(), if left_out.is_empty() { String::new() } else { format!("; left out: {}", left_out.join(", ")) });
    for svc in services {
        eprintln!("  roll apps vars --from-file {} -s {svc}", file.display());
    }
    if !git_ignores(file) {
        eprintln!("warning: git doesn't ignore {}: add it to .gitignore before a commit takes it", file.display());
    }
    Ok(())
}

/// What `roll apps import` does with running services read from `platform` (Fly, Render, Railway, Vercel, Netlify):
/// the notes, roll.toml written or printed, and each service's variables in a file of its own
/// (`--vars-out`'s when there's one service), whose header says what was `left_out`. `None` when
/// it's all been printed; else the JSON to print.
fn imported_services(platform: &str, left_out: &str, live: crate::render::Live, vars_out: Option<&Path>, force: bool, write: bool, json_out: bool) -> anyhow::Result<Option<Value>> {
    let taken = |f: &Path| !force && f.symlink_metadata().is_ok();
    // One service's variables go in the file named; several services get a file each.
    let files: Vec<Option<PathBuf>> = live.services.iter().map(|s| vars_out.filter(|_| !s.vars.is_empty()).map(|f| if live.services.len() == 1 { f.to_path_buf() } else { vars_file_of(f, &s.name) })).collect();
    if let Some(f) = files.iter().flatten().find(|f| taken(f)) {
        bail!("{} is there already: name another file, or replace it with --force", f.display());
    }
    let mut notes = live.notes;
    if vars_out.is_none() {
        notes.push("the variables weren't written: `--vars-out FILE` writes them to a file only you can read".into());
    }
    for n in &notes {
        eprintln!("# {n}");
    }
    if write {
        write_imported(&live.toml)?;
    }
    // Last, so a refusal above leaves no file of values behind.
    for (s, file) in live.services.iter().zip(&files) {
        let Some(file) = file else {
            if vars_out.is_some() {
                eprintln!("{} has no variables to write", s.name);
            }
            continue;
        };
        let mut header = format!("{} on {platform} (roll apps import --from {}): set them with `roll apps vars --from-file {} -s {}`, then delete this file", s.name, platform.to_ascii_lowercase().replace(' ', ""), file.display(), s.name);
        if !s.left_out.is_empty() {
            header.push_str(&format!("\n# left out ({left_out}): {}", s.left_out.join(", ")));
        }
        write_vars_out(file, force, &header, &s.vars, &s.left_out, std::slice::from_ref(&s.name))?;
    }
    if !json_out {
        if !write {
            print!("{}", live.toml);
        }
        return Ok(None);
    }
    let services: Vec<Value> = live.services.iter().zip(&files).map(|(s, file)| json!({ "name": s.name, "vars_file": file, "written": if file.is_some() { s.vars.iter().map(|(k, _)| k.as_str()).collect::<Vec<&str>>() } else { Vec::new() }, "left_out": s.left_out })).collect();
    Ok(Some(json!({ "toml": live.toml, "notes": notes, "services": services })))
}

/// The `.env` file of one of several imported services: `file` with the service's name before
/// its extension (`old.env`: `old.api.env`; `.env`: `.env.api`), which `*.env` and `.env*` in a
/// .gitignore both still match.
fn vars_file_of(file: &Path, service: &str) -> PathBuf {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let named = match name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) {
        Some((stem, ext)) => format!("{stem}.{service}.{ext}"),
        None => format!("{name}.{service}"),
    };
    file.with_file_name(named)
}

/// One `KEY=value` line of a `.env` file, its value quoted as every `.env` roll writes is
/// (`roll_secrets_ref::dotenv_value`; docs/secrets.md, "Quoting"): a shell sourcing the file gets
/// the value back and runs nothing in it, and [`parse_env`] reads it back as it is. A value with a
/// line break takes more than one line.
fn env_line(k: &str, v: &str) -> String {
    format!("{k}={}", roll_secrets_ref::dotenv_value(v))
}

/// `--push` rules as `run.push` takes them: none given, nothing changes; `none`, none at all.
fn push_rules(given: &[String]) -> anyhow::Result<Option<Value>> {
    if given.is_empty() {
        return Ok(None);
    }
    if given.iter().any(|g| g == "none") {
        return Ok(Some(Value::Null));
    }
    let shape = "--push is <stream>/<topic>/<group>:<path>[,dead_letter=<topic>][,max_attempts=N][,max_in_flight=N][,environment=<env>][,auth=oidc]";
    let mut out = Vec::new();
    for g in given {
        let mut parts = g.split(',');
        let head = parts.next().unwrap_or("");
        let (src, path) = head.split_once(':').ok_or_else(|| anyhow::anyhow!("{shape}"))?;
        let mut ids = src.splitn(3, '/');
        let (Some(stream), Some(topic), Some(group)) = (ids.next(), ids.next(), ids.next()) else { anyhow::bail!("{shape}") };
        let mut rule = json!({ "stream": stream, "topic": topic, "group": group, "path": path });
        for opt in parts {
            let (k, v) = opt.split_once('=').ok_or_else(|| anyhow::anyhow!("{shape}"))?;
            rule[k] = match k {
                "dead_letter" | "environment" => json!(v),
                "auth" if v == "oidc" => json!(v),
                "max_attempts" | "max_in_flight" => json!(v.parse::<u32>().map_err(|_| anyhow::anyhow!("--push's {k} is a number"))?),
                _ => anyhow::bail!("{shape}"),
            };
        }
        out.push(rule);
    }
    Ok(Some(Value::Array(out)))
}

/// `roll apps seed --follow`: a preview's seed run again when it failed, was cancelled or skipped,
/// then its job's log to its end once it has one (it waits while the seed is due); exits as the job
/// did.
async fn follow_seed(api: &Api, env: &str) -> anyhow::Result<()> {
    let seed = |e: &Value| e["preview_seed"].clone();
    let mut now = seed(&api.get(env).await?);
    if now.is_null() {
        bail!("{} has no preview seed: only a preview (pv-…) whose service has a preview_seed has one", env.rsplit('/').next().unwrap_or(env));
    }
    if matches!(now["status"].as_str(), Some("failed" | "cancelled" | "skipped")) {
        let r = api.post(&format!("{env}/preview-seed"), json!({})).await?;
        eprintln!("{}", if r["now"] == true { "preview seed due again: it runs now" } else { "preview seed due again: it runs after the next deploy goes live" });
        now = json!({ "status": "due" });
    }
    let mut said = false;
    let job = loop {
        match (now["status"].as_str(), now["job"].as_str()) {
            // The job of a run before, until the one asked for starts.
            (Some("running" | "succeeded" | "failed" | "cancelled"), Some(job)) => break job.to_string(),
            (Some("skipped"), _) => bail!("the preview seed was skipped: {}", s(&now["error"])),
            _ => {}
        }
        if !said {
            eprintln!("waiting for the preview seed to start…");
            said = true;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        now = seed(&api.get(env).await?);
    };
    follow(api, &format!("{env}/jobs/{}/logs?follow=1&tail=2000", enc(&job))).await?;
    let done = api.get(&format!("{env}/jobs/{}", enc(&job))).await?;
    match done["exit_code"].as_i64() {
        Some(0) => Ok(()),
        Some(code) => std::process::exit(code.clamp(1, 255) as i32),
        None => bail!("the preview seed {}", s(&done["status"])),
    }
}

/// Print a log's lines (SSE `data:` JSON) until the stream ends.
async fn follow(api: &Api, path: &str) -> anyhow::Result<()> {
    follow_matching(api, path, None).await
}

/// [`follow`], printing only lines containing `grep` (case-insensitive, as `?q=` searches).
async fn follow_matching(api: &Api, path: &str, grep: Option<&str>) -> anyhow::Result<()> {
    follow_as(api, path, grep, None).await
}

/// [`follow_matching`], each line named by `service` (a project's logs together).
async fn follow_as(api: &Api, path: &str, grep: Option<&str>, service: Option<&str>) -> anyhow::Result<()> {
    let grep = grep.map(str::to_lowercase);
    let mut req = api.http.get(format!("{}{path}", api.base));
    if let Some(k) = &api.key {
        req = req.roll_auth(k);
    }
    let mut res = req.send().await.with_context(|| format!("can't reach {}", api.base))?;
    if !res.status().is_success() {
        bail!("{}: {}", res.status(), res.text().await.unwrap_or_default());
    }
    let mut buf = Vec::new();
    // Roll's own last word that `grep` leaves out: why it ended, when it does with it.
    let mut left_out = None;
    while let Some(chunk) = res.chunk().await? {
        buf.extend_from_slice(&chunk);
        while let Some(i) = buf.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = buf.drain(..=i).collect();
            let line = String::from_utf8_lossy(&line);
            if let Some(data) = line.trim_end().strip_prefix("data:")
                && let Ok(v) = serde_json::from_str::<Value>(data.trim())
            {
                left_out = None;
                if grep.as_ref().is_some_and(|g| !s(&v["text"]).to_lowercase().contains(g)) {
                    left_out = (v["stream"] == "system").then(|| s(&v["text"]));
                    continue;
                }
                match service {
                    Some(name) => print_line_of(&v, name),
                    None => print_line(&v),
                }
            }
        }
    }
    if let Some(why) = left_out {
        eprintln!("{why}");
    }
    Ok(())
}

/// A line of a project's logs: its service's name first.
fn print_line_of(l: &Value, service: &str) {
    print!("{service:>12} ");
    print_line(l);
}

/// Every service of the project's logs (the same filters on each): the newest `tail` of them
/// merged by time, or each followed, its lines named by its service.
async fn project_logs(api: &Api, json_out: bool, l: &Logs) -> anyhow::Result<()> {
    let project = match &l.target.project {
        Some(p) => project_id(api, p).await?,
        None => match find_link(&std::env::current_dir()?) {
            Some(link) => s(&link["project"]),
            None => bail!("which project? pass --project, or run it in a directory linked to one of its services"),
        },
    };
    let services: Vec<Value> = api.get(&format!("/v1/apps/services?project={}", enc(&project))).await?.as_array().cloned().unwrap_or_default();
    if services.is_empty() {
        bail!("the project has no services");
    }
    let mut q = String::new();
    if let Some(d) = &l.since {
        q.push_str(&format!("&since={}", chrono::Utc::now().timestamp_millis() - ago_ms(d)?));
    }
    if let Some(d) = &l.before {
        q.push_str(&format!("&before={}", chrono::Utc::now().timestamp_millis() - ago_ms(d)?));
    }
    for (k, v) in [("stream", &l.stream), ("level", &l.level), ("status", &l.status), ("by", &l.by), ("where", &l.fields)] {
        if let Some(v) = v {
            q.push_str(&format!("&{k}={}", enc(v)));
        }
    }
    if let Some(ms) = l.min_ms {
        q.push_str(&format!("&min_ms={ms}"));
    }
    if l.http {
        q.push_str("&http=1");
    }
    // An environment a service doesn't have is skipped, not an error: a project's staging needn't be every service's.
    let have: Vec<&Value> = services.iter().filter(|svc| svc["environments"].as_array().into_iter().flatten().any(|e| e["name"] == l.target.env.as_str())).collect();
    if l.follow {
        let all = have.iter().map(|svc| {
            let (path, name, grep) = (format!("{}/logs?follow=1&tail={}{q}", env_path(svc, &l.target.env), l.tail), s(&svc["name"]), l.grep.clone());
            async move { follow_as(api, &path, grep.as_deref(), Some(&name)).await }
        });
        for r in futures::future::join_all(all).await {
            r?;
        }
        return Ok(());
    }
    let grep = l.grep.as_deref().map(|g| format!("&q={}", enc(g))).unwrap_or_default();
    let reads = have.iter().map(|svc| {
        let path = format!("{}/logs?tail={}{q}{grep}", env_path(svc, &l.target.env), l.tail);
        let name = s(&svc["name"]);
        async move { api.get(&path).await.map(|v| (name, v)) }
    });
    let mut lines: Vec<Value> = Vec::new();
    for r in futures::future::join_all(reads).await {
        let (name, v) = r?;
        for mut line in v.as_array().cloned().unwrap_or_default() {
            line["service_name"] = json!(name);
            lines.push(line);
        }
    }
    lines.sort_by_key(|l| l["t"].as_i64().unwrap_or(0));
    let lines: Vec<Value> = lines.split_off(lines.len().saturating_sub(l.tail));
    if json_out {
        println!("{}", serde_json::to_string_pretty(&lines)?);
        return Ok(());
    }
    for line in &lines {
        print_line_of(line, &s(&line["service_name"]));
    }
    Ok(())
}

fn print_line(l: &Value) {
    let t = l["t"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%H:%M:%S").to_string()).unwrap_or_default();
    // An access line: `GET /path 200 12ms`, the cold start's wait when there was one.
    if l["stream"] == "http"
        && let Ok(r) = serde_json::from_str::<Value>(&s(&l["text"]))
    {
        let cold = if r["cold"] == true { format!("  cold +{}ms", r["waited_ms"]) } else { String::new() };
        let inst = r["instance"].as_str().map(|i| i.rsplit('-').next().unwrap_or(i).to_string()).or_else(|| r["by"].as_str().map(|_| "roll".to_string())).unwrap_or_default();
        let by = r["by"].as_str().map(|b| format!("  ({b})")).unwrap_or_default();
        let ip = r["ip"].as_str().map(|i| format!("  {i}")).unwrap_or_default();
        println!("{t} {inst:>5} │ {} {} {} {}ms{cold}{by}{ip}", s(&r["method"]), s(&r["path"]), r["status"], r["ms"]);
        return;
    }
    let who = match l["stream"].as_str() {
        Some("build") => "build".to_string(),
        Some("system") => "roll".to_string(),
        _ => l["instance"].as_str().map(|i| i.rsplit('-').next().unwrap_or(i).to_string()).unwrap_or_default(),
    };
    // A stack trace's lines past its first: under it, with no time of their own.
    if l["trace"] == "more" {
        println!("{:8} {who:>5} ┆   {}", "", s(&l["text"]));
        return;
    }
    println!("{t} {who:>5} │ {}", s(&l["text"]));
}

/// A read log's lines with each stack trace's lines together, at its first line (another
/// instance's lines that fell between come after it).
/// A flamegraph's frames by their own value, summed over where they appear (with the most a
/// subtree of theirs holds), the hottest `n`.
fn hottest_frames(tree: &Value, n: usize) -> Vec<(String, i64, i64)> {
    let mut by: Vec<(String, i64, i64)> = Vec::new();
    let mut stack: Vec<&Value> = tree["children"].as_array().into_iter().flatten().collect();
    while let Some(f) = stack.pop() {
        let name = f["name"].as_str().unwrap_or("").to_string();
        let (own, total) = (f["self"].as_i64().unwrap_or(0), f["total"].as_i64().unwrap_or(0));
        match by.iter_mut().find(|(n, ..)| *n == name) {
            Some(e) => {
                e.1 += own;
                e.2 = e.2.max(total);
            }
            None => by.push((name, own, total)),
        }
        stack.extend(f["children"].as_array().into_iter().flatten());
    }
    by.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    by.truncate(n);
    by
}

fn traces_together(lines: &[Value]) -> Vec<&Value> {
    let mut out: Vec<Vec<&Value>> = Vec::new();
    let mut open: std::collections::HashMap<(String, String), usize> = std::collections::HashMap::new();
    for l in lines {
        let k = (s(&l["instance"]), s(&l["stream"]));
        if l["trace"] == "more"
            && let Some(&i) = open.get(&k)
        {
            out[i].push(l);
            continue;
        }
        if l["trace"] == "start" {
            open.insert(k, out.len());
        } else {
            open.remove(&k);
        }
        out.push(vec![l]);
    }
    out.into_iter().flatten().collect()
}

/// Follow a deployment's build and rollout, then say how it ended.
/// One database of a rollback with its data, as a line: `postgres main (branch br_…) back to
/// <time>, LSN 0/16B3748`.
fn rewind_line(d: &Value) -> String {
    let branch = d["branch"].as_str().map(|b| format!(" (branch {b})")).unwrap_or_default();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let at = d["at"].as_i64().and_then(|at| chrono::DateTime::from_timestamp(at, 0).map(|t| (at, t))).map_or_else(String::new, |(at, t)| format!(" back to {} ({})", t.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M:%S"), ago(now - at * 1000)));
    let lsn = d["lsn"].as_str().map(|l| format!(", LSN {l}")).unwrap_or_default();
    format!("{} {}{branch}{at}{lsn}", s(&d["kind"]), s(&d["ref"]))
}

/// `roll apps rollback --data`: what would rewind (the dry run), asked on a terminal unless
/// `--yes`, then the rollback followed to its end.
#[allow(clippy::too_many_arguments)]
async fn rollback_with_data(api: &Api, svc: &Value, env: &str, path: &str, keep_variables: bool, dry_run: bool, yes: bool, json_out: bool) -> anyhow::Result<()> {
    use std::io::{BufRead, IsTerminal, Write};
    let plan = api.post(path, json!({ "keep_variables": keep_variables, "data": true, "dry_run": true })).await?;
    if dry_run && json_out {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    eprintln!("rolling back to {} rewinds (to before {}):", s(&plan["to"]), s(&plan["points_of"]));
    for d in plan["databases"].as_array().into_iter().flatten() {
        let why = match (d["unrewindable"].as_str(), d["allowed"].as_bool()) {
            (Some(why), _) => format!(": can't ({why})"),
            (None, Some(false)) => ": you may not rewind it".to_string(),
            _ => String::new(),
        };
        eprintln!("  {}{why}", rewind_line(d));
    }
    if dry_run {
        return Ok(());
    }
    if plan["ready"] != true {
        bail!("not rolled back: not every database can be rewound by you (above); roll back without --data, or ask someone who may");
    }
    if !yes {
        if !std::io::stdin().is_terminal() {
            bail!("this rewinds the databases above and drops what they got since (kept as a branch or archive): pass --yes to go ahead");
        }
        eprint!("The environment goes into maintenance, these are rewound and what they got since is kept aside. Go ahead? [y/N] ");
        std::io::stderr().flush()?;
        let mut typed = String::new();
        std::io::stdin().lock().read_line(&mut typed)?;
        if !matches!(typed.trim(), "y" | "Y" | "yes") {
            bail!("not rolled back");
        }
    }
    let started = api.post(path, json!({ "keep_variables": keep_variables, "data": true })).await?;
    let status = format!("{}/data-rollback", env_path(svc, env));
    let mut seen = String::new();
    let d = loop {
        let d = api.get(&status).await?;
        if d["id"] != started["id"] {
            bail!("another rollback with its data took its place: roll apps rollback is shown by GET {status}");
        }
        let state = s(&d["state"]);
        if !json_out && state != seen {
            eprintln!("{state}");
            seen = state.clone();
        }
        if state == "done" || state == "failed" {
            break d;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&d)?);
    } else {
        for x in d["databases"].as_array().into_iter().flatten() {
            eprintln!("  {}: {}{}", rewind_line(x), s(&x["state"]), x["kept"].as_str().map(|k| format!(", what it held is kept as {k}")).unwrap_or_default());
        }
    }
    if d["state"] == "failed" {
        bail!("the rollback with its data failed: {}", s(&d["error"]));
    }
    if !json_out {
        println!("rolled back to {} with its data ({})", s(&d["to"]), s(&d["deployment"]));
    }
    Ok(())
}

/// What moving an environment's variables into roll secrets did (`POST …/variables/move`'s answer,
/// a deploy's `variables_move`): one line, names only.
fn say_move(v: &Value) {
    let names = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
    match v["state"].as_str() {
        Some("moved") if v["moved"].as_array().is_some_and(|a| !a.is_empty()) => eprintln!("variables: {} moved into roll secrets' {} as you", names("moved"), s(&v["folder"])),
        Some("moved" | "folder") => eprintln!("variables: they live in roll secrets' {}", s(&v["folder"])),
        Some(_) if v["message"].is_string() => eprintln!("variables: {}", s(&v["message"])),
        _ => {}
    }
}

async fn watch(api: &Api, svc: &Value, env: &str, dep: &Value) -> anyhow::Result<()> {
    if !dep["variables_move"].is_null() {
        say_move(&dep["variables_move"]);
    }
    let base = format!("{}/deploys/{}", env_path(svc, env), enc(&s(&dep["id"])));
    follow(api, &format!("{base}/logs?follow=1&tail=1000")).await?;
    let d = api.get(&base).await?;
    match d["status"].as_str() {
        Some("active") => {
            let e = api.get(&env_path(svc, env)).await?;
            println!("\n✓ {} is live: {}", s(&svc["name"]), s(&e["url"]));
            if let Some(p) = e["port"].as_u64() {
                println!("  locally also on port {p}");
            }
            Ok(())
        }
        // Built, waiting for its leader's release of the same push: it goes live after.
        Some("ready") if d["release"]["state"] == "waiting" => {
            println!("\n✓ {} is built, waiting for {}'s release ({}): it goes live once that has", s(&svc["name"]), s(&d["release"]["leader_name"]), s(&d["release"]["leader"]));
            Ok(())
        }
        // Built and checked, not live (`--no-traffic`): its own URL, and how it goes live.
        Some("ready") => {
            println!("\n✓ {} is ready, not live: {}", s(&svc["name"]), s(&d["url"]));
            println!("  `roll apps rollback {} -s {}{}` puts it live", s(&d["id"]), s(&svc["name"]), if env == "production" { String::new() } else { format!(" -e {env}") });
            Ok(())
        }
        Some(st) => match d["fix"].as_str() {
            Some(f) => bail!("the deploy is {st}: {}\n  fix: {f}", d["error"].as_str().unwrap_or("see the log above")),
            None => bail!("the deploy is {st}: {}", d["error"].as_str().unwrap_or("see the log above")),
        },
        None => bail!("the deploy has no status"),
    }
}

pub async fn up(api: &Api, json_out: bool, u: Up) -> anyhow::Result<()> {
    let dir = match u.dir.clone() {
        Some(d) => d,
        None => std::env::current_dir()?,
    };
    let dir = std::fs::canonicalize(&dir).with_context(|| format!("{}", dir.display()))?;
    // A roll.toml the build would refuse is refused here, before anything is made or uploaded.
    if !u.all
        && let Some(app) = apps_build::app::read(&dir).map_err(|e| anyhow::anyhow!("{e}"))?
    {
        app.check_all().map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if u.all {
        return up_all(api, json_out, &dir, &u).await;
    }
    let link = read_link(&dir);
    let git = git_head(&dir);
    let svc = match (&u.target.service, &link) {
        (Some(_), _) => service(api, &u.target).await?,
        (None, Some(l)) => api.get(&format!("/v1/apps/services/{}", enc(&s(&l["service"])))).await.map_err(|e| match ApiStatus::status_of(&e) {
            // Linked to a service that's gone: say what brings it back or links another.
            Some(reqwest::StatusCode::NOT_FOUND) => anyhow::anyhow!("{e:#}\nthis directory is linked (.roll/app.json) to {}, which isn't there: `roll apps restore -s {}` if it was deleted in the last 48 hours, or `roll apps use <name>` to link another", s(&l["service"]), s(&l["service"])),
            _ => e,
        })?,
        (None, None) => {
            // Read here first: a tree nothing builds makes no service (a roll.toml `[app]` can
            // name its builder, so with one it's only said).
            let wanted = match local_plan(&dir, &u.target.env) {
                Ok(p) => {
                    eprintln!("detected {}{}", serde_json::to_value(&p)?["provider"].as_str().unwrap_or("?"), p.framework.as_deref().map(|f| format!(" ({f})")).unwrap_or_default());
                    p.variables
                }
                Err(e) if dir.join("roll.toml").exists() => {
                    eprintln!("{e} (its roll.toml may say how)");
                    Vec::new()
                }
                Err(e) => bail!("{e}"),
            };
            // On a terminal the first run asks what New service asks (`fly launch`'s questions);
            // without one it does what it always did.
            let tty = std::io::IsTerminal::is_terminal(&std::io::stdin()) && std::io::IsTerminal::is_terminal(&std::io::stderr());
            // First time here: a project and an upload service named after the directory.
            let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("app").to_ascii_lowercase();
            let name: String = name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().trim_matches('-').chars().take(32).collect();
            let name = if name.is_empty() { "app".to_string() } else { name };
            let chosen = match (&u.target.project, tty) {
                (None, true) => {
                    let names: Vec<String> = api.get("/v1/workspace/projects").await.ok().and_then(|v| v.as_array().map(|a| a.iter().filter_map(|p| p["name"].as_str().map(str::to_string)).collect())).unwrap_or_default();
                    if !names.is_empty() {
                        eprintln!("your projects: {}", names.join(", "));
                    }
                    let answer = prompt(&format!("its project (enter: {name}, made if it's new): "))?;
                    (!answer.is_empty()).then_some(answer)
                }
                (p, _) => p.clone(),
            };
            let project = match &chosen {
                Some(p) => match project_id(api, p).await {
                    Ok(id) => id,
                    // A new project by a name; an id that isn't there is a typo, not a name.
                    Err(_) if tty && !p.starts_with("prj_") => {
                        let id = s(&api.post("/v1/workspace/projects", json!({ "name": p })).await?["id"]);
                        eprintln!("made the project {p} ({id})");
                        id
                    }
                    Err(e) => return Err(e),
                },
                None => match find_project(api, &name).await? {
                    Some(p) => {
                        eprintln!("using the project {name} ({p}), named as this directory is (-p puts it in another)");
                        p
                    }
                    None => s(&api.post("/v1/workspace/projects", json!({ "name": name })).await?["id"]),
                },
            };
            let svc = make_service(api, &project, json!({ "name": name, "source": { "kind": "upload" } })).await.map_err(|e| match ApiStatus::code_of(&e) {
                // Another machine already made it: link to it rather than make a second.
                Some("name_taken") => anyhow::anyhow!("{e:#}\nif that's this directory's service made from another machine, `roll apps use {name} -p {project}` links it here"),
                _ => e,
            })?;
            eprintln!("made service {} in project {}", s(&svc["name"]), project);
            // What the code talks to, said once: roll apps links the database's variables in.
            let tree = apps_build::DirTree::new(&dir);
            let mut provided: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (i, (store, why)) in apps_build::uses(&tree).into_iter().enumerate() {
                let postgres = store == apps_build::Datastore::Postgres;
                let (kind, db) = if postgres { ("postgres", format!("{name}-db")) } else { ("redis", format!("{name}-cache")) };
                if tty && ask(&format!("the code uses {} ({why}): make {db} and link it? [Y/n] ", store.label()), true)? {
                    // Made in the project: what a person's role there allows, and at home there.
                    let made = crate::preview::in_project(api, &project).post(if postgres { "/v1/projects" } else { "/v1/redis/databases" }, json!({ "name": db })).await?;
                    let r = s(&made["id"]);
                    put_in(api, &project, kind, &r, Some((48 + 320 * i as i64, 340))).await;
                    api.call(reqwest::Method::PUT, &format!("/v1/apps/services/{}/links/{kind}/{}", enc(&s(&svc["id"])), enc(&r)), Some(json!({}))).await?;
                    eprintln!("made {} {db} and linked it: its URL is in the first deploy", store.label());
                    provided.extend(if postgres { &["DATABASE_URL", "PGHOST", "PGPORT", "PGUSER", "PGPASSWORD", "PGDATABASE"][..] } else { &["REDIS_URL"][..] });
                    continue;
                }
                let make = format!("roll {} create {db} --project {project}", if postgres { "db" } else { "redis" });
                eprintln!("the code uses {} ({why}): `{make}`, then `roll apps link {kind} <its id>` puts its URL in", store.label());
            }
            if tty {
                // Its variables before the first deploy: the local .env (never uploaded) if
                // asked, then what .env.example names that's still missing.
                let mut set = serde_json::Map::new();
                if let Ok(text) = std::fs::read_to_string(dir.join(".env")) {
                    let (vars, _) = parse_env(&text);
                    // What a link set or roll sets stays theirs: a local DATABASE_URL would point the
                    // first deploy at this machine, a PORT away from where roll routes.
                    let (kept, theirs): (Vec<_>, Vec<_>) = vars.into_iter().partition(|(k, _)| !provided.contains(k.as_str()) && k != "PORT");
                    if !kept.is_empty() && ask(&format!("set .env's {} variables on the service (secrets sealed)? [y/N] ", kept.len()), false)? {
                        set.extend(kept.into_iter().map(|(k, v)| (k, Value::String(v))));
                        if !theirs.is_empty() {
                            eprintln!("left out: {} (the link or roll sets {})", theirs.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>().join(", "), if theirs.len() == 1 { "it" } else { "them" });
                        }
                    }
                }
                let missing: Vec<String> = wanted.iter().filter(|k| !set.contains_key(k.as_str()) && !provided.contains(k.as_str()) && k.as_str() != "PORT").cloned().collect();
                for k in &missing {
                    let v = prompt(&format!("{k} (its .env.example names it; enter leaves it unset): "))?;
                    if !v.is_empty() {
                        set.insert(k.clone(), Value::String(v));
                    }
                }
                if !set.is_empty() {
                    // A secret by its name, or a URL carrying a password (`mongodb://u:pw@…`).
                    let seal: Vec<String> = set.iter().filter(|(k, v)| looks_secret(k) || v.as_str().is_some_and(url_with_password)).map(|(k, _)| k.clone()).collect();
                    api.call(reqwest::Method::PATCH, &format!("{}/variables", env_path(&svc, &u.target.env)), Some(json!({ "set": set, "seal": seal }))).await?;
                    eprintln!("set {} variables{}", set.len(), if seal.is_empty() { String::new() } else { format!(" ({} sealed)", seal.len()) });
                }
            }
            svc
        }
    };
    // A repo or an image service isn't uploaded to: its own source deploys.
    if let Some(kind) = svc["source"]["kind"].as_str().filter(|k| *k != "upload") {
        bail!("{} deploys its {kind}, not an upload: `roll deploy -s {}` deploys it", s(&svc["name"]), s(&svc["name"]));
    }
    write_link(&dir, &json!({ "service": svc["id"], "project": svc["project"], "name": svc["name"] }))?;
    let bundle = tokio::task::spawn_blocking(move || pack(&dir)).await??;
    eprintln!("uploading {} KiB", bundle.len() / 1024);
    let mut req = api.http.post(format!("{}{}/deploys", api.base, env_path(&svc, &u.target.env))).header("content-type", "application/gzip").body(bytes::Bytes::from(bundle));
    if let Some(k) = &api.key {
        req = req.roll_auth(k);
    }
    if u.no_cache {
        req = req.header("x-roll-no-cache", "1");
    }
    if u.no_traffic {
        req = req.header("x-roll-no-traffic", "1");
    }
    if u.override_freeze {
        req = req.header("x-roll-override", "1");
    }
    let res = send_upload(with_git(req, u.message.as_ref(), git.as_ref())).await.with_context(|| format!("can't reach {}", api.base))?;
    let status = res.status();
    let dep: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        // A refusal as `Api::call`'s is: its code too (a freeze's `--override`).
        return Err(anyhow::Error::new(ApiStatus { status, message: dep["error"].as_str().unwrap_or(status.as_str()).to_string(), code: dep["code"].as_str().map(str::to_string) }));
    }
    if json_out || u.detach {
        println!("{}", serde_json::to_string_pretty(&dep)?);
        return Ok(());
    }
    watch(api, &svc, &u.target.env, &dep).await
}

// ── a project in one file: `roll up --all` ──

use apps_build::project::{compose_to_toml, entry_kind, entry_run, entry_source, parse_project, ProjectFile};

/// What `--all` will do, as lines: `+` made, `=` already there, `~` linked, `↑` deployed.
fn plan_lines(f: &ProjectFile, services: &std::collections::BTreeMap<String, Value>, dbs: &std::collections::BTreeMap<(String, String), String>, links: &std::collections::BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut out = Vec::new();
    for (n, d) in &f.databases {
        let have = dbs.contains_key(&(d.kind.clone(), n.clone()));
        out.push(format!("{} {} database {n}", if have { "=" } else { "+" }, d.kind));
    }
    for (n, a) in &f.apps {
        let from = match (a.repo.as_ref().or(a.git.as_ref()), &a.image, &a.root) {
            (Some(r), _, root) => format!("{} {r}{}", entry_kind(a), root.as_ref().map(|d| format!(" at {d}")).unwrap_or_default()),
            (None, Some(i), _) => format!("image {i}"),
            (None, None, _) if a.template.is_some() => format!("template {}", a.template.as_deref().unwrap_or_default()),
            (None, None, r) => format!("from {}", r.as_deref().unwrap_or(".")),
        };
        let have = services.get(n);
        out.push(format!("{} service {n} ({from})", if have.is_some() { "=" } else { "+" }));
        for l in &a.links {
            // A database by its name, or another app of the project (its service's id).
            let target = match apps_build::project::link_kind(f, l) {
                "service" => services.get(l).map(|s| s["id"].as_str().unwrap_or("").to_string()),
                kind => dbs.get(&(kind.to_string(), l.clone())).cloned(),
            };
            let linked = target.is_some_and(|r| links.get(n).is_some_and(|ls| ls.contains(&r)));
            if !linked {
                out.push(format!("~ link {n} to {l}"));
            }
        }
        // An existing service's settings that the file names differently.
        if let Some(s) = have {
            let run = entry_run(a);
            let differs: Vec<&String> = run.iter().filter(|(k, v)| s["run"].get(k.as_str()) != Some(*v)).map(|(k, _)| k).collect();
            if !differs.is_empty() {
                out.push(format!("~ settings {n} ({})", differs.iter().map(|k| k.as_str()).collect::<Vec<_>>().join(", ")));
            }
        }
        for e in a.environments.keys() {
            let there = have.is_some_and(|s| s["environments"].as_array().is_some_and(|l| l.iter().any(|x| x["name"] == e.as_str())));
            out.push(format!("{} environment {e} of {n}", if there { "~" } else { "+" }));
        }
        let image_moved = a.image.as_ref().is_some_and(|i| have.is_some_and(|s| s["source"]["image"].as_str() != Some(i.as_str())));
        if entry_kind(a) == "upload" || image_moved {
            out.push(format!("↑ deploy {n}"));
        }
    }
    out
}

/// What a build would make of `dir`, read here, as a new web service's would (a Procfile's
/// `web:`); a roll.toml `[app]` isn't applied.
/// What a build of `dir` would detect in `env`: its roll.toml `[app]` checked (an error before
/// anything is pushed) and applied, its lines first in the notes.
/// A new service's variables from its project file: values as they are, `generate = "secret"` as
/// 32 random bytes in hex (made here, once), and `ask` asked on this terminal (its default on
/// Enter); without a terminal an asked one is an error naming it.
fn fill_vars(app: &str, vars: &std::collections::BTreeMap<String, apps_build::project::VarSpec>) -> anyhow::Result<serde_json::Map<String, Value>> {
    use apps_build::project::VarSpec;
    use std::io::{BufRead, IsTerminal, Write};
    let mut out = serde_json::Map::new();
    for (k, spec) in vars {
        let value = match spec {
            VarSpec::Value(v) => v.clone(),
            VarSpec::Generate(_) => {
                let mut b = [0u8; 32];
                roll_crypto::random(&mut b);
                b.iter().map(|x| format!("{x:02x}")).collect()
            }
            VarSpec::Ask(q) => {
                anyhow::ensure!(std::io::stdin().is_terminal(), "{app}'s {k} is asked ({}): run this on a terminal", q.ask);
                let hint = q.default.as_deref().map(|d| format!(" [{d}]")).unwrap_or_default();
                eprint!("{app} {k}: {}{hint}: ", q.ask);
                std::io::stderr().flush()?;
                let mut line = String::new();
                std::io::stdin().lock().read_line(&mut line)?;
                let line = line.trim_end_matches(['\r', '\n']).to_string();
                match (line.is_empty(), &q.default) {
                    (true, Some(d)) => d.clone(),
                    (true, None) => bail!("{app}'s {k} needs a value"),
                    _ => line,
                }
            }
        };
        out.insert(k.clone(), json!(value));
    }
    Ok(out)
}

/// Whether a value is a URL with a password in it (`scheme://user:password@host`).
fn url_with_password(v: &str) -> bool {
    v.split_once("://").and_then(|(_, rest)| rest.split(['/', '?', '#']).next()).and_then(|auth| auth.rsplit_once('@')).is_some_and(|(user, _)| user.split_once(':').is_some_and(|(_, pw)| !pw.is_empty()))
}

/// A line read from the terminal, trimmed.
fn prompt(q: &str) -> anyhow::Result<String> {
    use std::io::{BufRead, Write};
    eprint!("{q}");
    std::io::stderr().flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// A yes or no from the terminal (`yes` when it's left empty and that's the default).
fn ask(q: &str, yes: bool) -> anyhow::Result<bool> {
    let a = prompt(q)?.to_ascii_lowercase();
    Ok(if a.is_empty() { yes } else { a.starts_with('y') })
}

/// Whether a variable's name reads as a secret, as the dashboard's `looksSecret` does.
fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    let words = ["SECRET", "TOKEN", "PASSWORD", "PASSWD", "PASS", "PRIVATE_KEY", "API_KEY", "ACCESS_KEY", "KEY", "CREDENTIAL", "CREDENTIALS", "DSN"];
    let parts: Vec<&str> = n.split('_').collect();
    // A whole word of the name (`DB_PASS`, `API_KEY`), or anywhere for the plain ones.
    words.iter().any(|w| {
        let wp: Vec<&str> = w.split('_').collect();
        parts.windows(wp.len()).any(|win| win == wp.as_slice())
    }) || ["SECRET", "PASSWORD", "TOKEN"].iter().any(|w| n.contains(w))
}

/// How long ago, as a person reads it (`12s ago`, `3m ago`, `5h ago`, `2d ago`).
/// How long something lasted: `45s`, `12m`, `3h 5m`, `2d 4h`.
fn lasted(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d {}h", s / 86400, s % 86400 / 3600),
    }
}

fn ago(ms: i64) -> String {
    let s = ms.max(0) / 1000;
    match s {
        0..60 => format!("{s}s ago"),
        60..3600 => format!("{}m ago", s / 60),
        3600..86400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

fn local_plan(dir: &Path, env: &str) -> anyhow::Result<apps_build::Plan> {
    anyhow::ensure!(dir.is_dir(), "{} isn't a directory", dir.display());
    let base = apps_build::Overrides { process: Some("web".into()), ..Default::default() };
    let (o, said) = match apps_build::app::read(dir).map_err(|e| anyhow::anyhow!("{e}"))? {
        Some(app) => {
            app.check_all().map_err(|e| anyhow::anyhow!("{e}"))?;
            app.overrides(&base, Some(apps_build::app::EnvScope { name: env, ephemeral: false }))
        }
        None => (base, Vec::new()),
    };
    let mut p = apps_build::plan(&apps_build::DirTree::new(dir), &o).map_err(|e| anyhow::anyhow!("{e}"))?;
    p.notes.splice(0..0, said);
    Ok(p)
}

async fn up_all(api: &Api, json_out: bool, dir: &Path, u: &Up) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(dir.join("roll.toml")).with_context(|| format!("no roll.toml in {}", dir.display()))?;
    let f = parse_project(&text)?;
    let pname = match &u.target.project {
        Some(p) => p.clone(),
        None => dir.file_name().and_then(|n| n.to_str()).unwrap_or("app").to_ascii_lowercase(),
    };
    // Looked up, not guessed from an error: a failed request must never make a second project.
    let found = api.get("/v1/workspace/projects").await?.as_array().into_iter().flatten().find(|x| x["name"] == pname.as_str() || x["id"] == pname.as_str()).cloned();
    let project = found.as_ref().map(|x| s(&x["id"]));
    // Its databases are the ones on its canvas: another project's `db` is never this one's.
    let placed: std::collections::HashSet<(String, String)> =
        found.iter().flat_map(|x| x["resources"].as_array().into_iter().flatten()).map(|r| (s(&r["kind"]), s(&r["ref"]))).collect();
    // What's there: the project's services, databases by name, links by service.
    let mut services = std::collections::BTreeMap::new();
    let mut links: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
    if let Some(p) = &project {
        for svc in api.get(&format!("/v1/apps/services?project={}", enc(p))).await?.as_array().into_iter().flatten() {
            let ls = api.get(&format!("/v1/apps/services/{}/links", enc(&s(&svc["id"])))).await.unwrap_or(Value::Null);
            links.insert(s(&svc["name"]), ls.as_array().into_iter().flatten().map(|l| s(&l["ref"])).collect());
            services.insert(s(&svc["name"]), svc.clone());
        }
    }
    let mut dbs = std::collections::BTreeMap::new();
    let wants = |k: &str| f.databases.values().any(|d| d.kind == k);
    if wants("postgres") {
        for p in api.get("/v1/projects").await?.as_array().into_iter().flatten().filter(|p| placed.contains(&("postgres".to_string(), s(&p["id"])))) {
            dbs.insert(("postgres".to_string(), s(&p["name"])), s(&p["id"]));
        }
    }
    if wants("redis") {
        for d in api.get("/v1/redis/databases").await?.as_array().into_iter().flatten().filter(|d| placed.contains(&("redis".to_string(), s(&d["id"])))) {
            dbs.insert(("redis".to_string(), s(&d["name"])), s(&d["id"]));
        }
    }
    // Buckets go by their name; streams, NoSQL databases and search clusters by their id.
    for (kind, path, id) in [("bucket", "/v1/storage/buckets", "name"), ("stream", "/v1/streams", "id"), ("nosql", "/v1/nosql/databases", "id"), ("search", "/v1/search/clusters", "id")] {
        if wants(kind) {
            for d in api.get(path).await?.as_array().into_iter().flatten().filter(|d| placed.contains(&(kind.to_string(), s(&d[id])))) {
                dbs.insert((kind.to_string(), s(&d["name"])), s(&d[id]));
            }
        }
    }
    // A service the file names with another source is a mistake to stop at, not to convert.
    for (n, a) in &f.apps {
        if let Some(svc) = services.get(n) {
            let kind = s(&svc["source"]["kind"]);
            let want = entry_kind(a);
            let an = |k: &str| if k == "image" || k == "upload" { format!("an {k}") } else { format!("a {k}") };
            anyhow::ensure!(kind == want, "service {n} exists with {} source; the file makes it {} one: rename one of them", an(&kind), an(want));
        }
    }
    let plan = plan_lines(&f, &services, &dbs, &links);
    if !json_out {
        println!("project {pname}{}", if project.is_none() { " (new)" } else { "" });
        for l in &plan {
            println!("  {l}");
        }
    }
    if u.dry_run {
        if json_out {
            println!("{}", serde_json::to_string_pretty(&json!({ "project": pname, "plan": plan }))?);
        }
        return Ok(());
    }
    let project = match project {
        Some(p) => p,
        None => s(&api.post("/v1/workspace/projects", json!({ "name": pname })).await?["id"]),
    };
    // Databases first (their variables are in the services' first deploys), made in the project
    // (what a person's role there allows, and at home there), placed on its canvas in a row.
    let in_it = crate::preview::in_project(api, &project);
    for (i, (n, d)) in f.databases.iter().enumerate() {
        if dbs.contains_key(&(d.kind.clone(), n.clone())) {
            continue;
        }
        let route = match d.kind.as_str() {
            "postgres" => "/v1/projects",
            "redis" => "/v1/redis/databases",
            "bucket" => "/v1/storage/buckets",
            "stream" => "/v1/streams",
            "search" => "/v1/search/clusters",
            _ => "/v1/nosql/databases",
        };
        let made = in_it.post(route, json!({ "name": n })).await?;
        let r = if d.kind == "bucket" { s(&made["name"]) } else { s(&made["id"]) };
        put_in(api, &project, &d.kind, &r, Some((48 + 320 * i as i64, 340))).await;
        eprintln!("made {} {n}", match d.kind.as_str() {
            "bucket" | "stream" => d.kind.clone(),
            "search" => "search cluster".into(),
            k => format!("{k} database"),
        });
        dbs.insert((d.kind.clone(), n.clone()), r);
    }
    let mut out = Vec::new();
    // Every app's service id, for links between them (made once all are made).
    let mut ids: std::collections::BTreeMap<String, String> = services.iter().map(|(n, svc)| (n.clone(), s(&svc["id"]))).collect();
    let db_links = |a: &apps_build::project::AppEntry| a.links.iter().filter(|l| f.databases.contains_key(*l)).cloned().collect::<Vec<_>>();
    // A leader before what goes live after it (`release_after` names a service made already).
    for (n, a) in apps_build::project::in_release_order(&f) {
        let fresh = !services.contains_key(n);
        let svc = match services.get(n) {
            Some(svc) => svc.clone(),
            None => {
                let source = entry_source(a);
                let made_links: Vec<Value> = db_links(a).iter().map(|l| json!({ "kind": f.databases[l].kind, "ref": dbs[&(f.databases[l].kind.clone(), l.clone())] })).collect();
                let mut body = json!({ "name": n, "source": source, "links": made_links });
                // A template (MySQL, MongoDB, RabbitMQ) fills in its run settings and generated, sealed variables.
                if let Some(t) = &a.template {
                    body["template"] = json!(t);
                }
                // Production follows it from the first deploy (not the default branch's head first).
                if let Some(b) = &a.branch {
                    body["branch"] = json!(b);
                }
                let run = entry_run(a);
                if !run.is_empty() {
                    body["run"] = Value::Object(run);
                }
                if let Some(b) = a.build.as_ref().filter(|b| !b.is_empty()) {
                    body["build"] = serde_json::to_value(b)?;
                }
                if !a.variables.is_empty() {
                    let vars = fill_vars(n, &a.variables)?;
                    // Secrets made for it, and names that read as secrets, sealed from the start
                    // (as the dashboard's import seals them); a reference reads as what it reads.
                    let sealed: Vec<&String> = vars
                        .iter()
                        .filter(|(k, v)| matches!(a.variables.get(*k), Some(apps_build::project::VarSpec::Generate(_))) || (looks_secret(k) && !v.as_str().unwrap_or("").contains("${{")))
                        .map(|(k, _)| k)
                        .collect();
                    if !sealed.is_empty() {
                        body["sealed"] = json!(sealed);
                    }
                    body["variables"] = Value::Object(vars);
                }
                let svc = make_service(api, &project, body).await?;
                eprintln!("made service {n}");
                svc
            }
        };
        let id = s(&svc["id"]);
        if !fresh {
            // The settings the file names, where they differ (the rest stay as they are).
            let run = entry_run(a);
            let differs: serde_json::Map<String, Value> = run.into_iter().filter(|(k, v)| svc["run"].get(k.as_str()) != Some(v)).collect();
            if !differs.is_empty() {
                api.call(reqwest::Method::PATCH, &format!("/v1/apps/services/{}", enc(&id)), Some(json!({ "run": differs }))).await?;
                eprintln!("set {n}'s settings");
            }
            for l in &db_links(a) {
                let kind = &f.databases[l].kind;
                let r = &dbs[&(kind.clone(), l.clone())];
                if !links.get(n).is_some_and(|ls| ls.contains(r)) {
                    api.call(reqwest::Method::PUT, &format!("/v1/apps/services/{}/links/{kind}/{}", enc(&id), enc(r)), Some(json!({}))).await?;
                    eprintln!("linked {n} to {l}");
                }
            }
        }
        let dep = match (&a.root, &a.image) {
            (Some(root), _) if entry_kind(a) == "upload" => {
                let tree = dir.join(root);
                let bundle = tokio::task::spawn_blocking(move || pack(&tree)).await??;
                let mut req = api.http.post(format!("{}{}/deploys", api.base, env_path(&svc, &u.target.env))).header("content-type", "application/gzip").body(bytes::Bytes::from(bundle));
                if let Some(k) = &api.key {
                    req = req.roll_auth(k);
                }
                if u.no_cache {
                    req = req.header("x-roll-no-cache", "1");
                }
                if u.no_traffic {
                    req = req.header("x-roll-no-traffic", "1");
                }
                if u.override_freeze {
                    req = req.header("x-roll-override", "1");
                }
                let git = git_head(&dir.join(root));
                let res = send_upload(with_git(req, u.message.as_ref(), git.as_ref())).await.with_context(|| format!("can't reach {}", api.base))?;
                let (ok, v) = (res.status().is_success(), res.json::<Value>().await.unwrap_or(Value::Null));
                anyhow::ensure!(ok, "{n}: {}", v["error"].as_str().unwrap_or("the upload failed"));
                Some(v)
            }
            (None, Some(image)) if !fresh && svc["source"]["image"].as_str() != Some(image.as_str()) => {
                api.call(reqwest::Method::PATCH, &format!("/v1/apps/services/{}", enc(&id)), Some(json!({ "source": { "kind": "image", "image": image } }))).await?;
                Some(api.post(&format!("{}/deploys", env_path(&svc, &u.target.env)), json!({})).await?)
            }
            // A new image service deploys as it's made.
            _ => svc["environments"][0]["latest"].as_object().map(|_| svc["environments"][0]["latest"].clone()),
        };
        if let Some(d) = &dep {
            if !json_out {
                println!("↑ {n}: {}", s(&d["id"]));
            }
            out.push(json!({ "service": n, "deployment": d["id"] }));
        }
        ids.insert(n.clone(), s(&svc["id"]));
        // Its other environments: each put (made, or its branch and run settings set again),
        // a new one's variables set as they are.
        for (e, env) in &a.environments {
            let there = svc["environments"].as_array().is_some_and(|l| l.iter().any(|x| x["name"] == e.as_str()));
            let mut body = json!({});
            if let Some(b) = &env.branch {
                body["branch"] = json!(b);
            }
            if let Some(r) = &env.run {
                body["run"] = serde_json::to_value(r)?;
            }
            let path = format!("/v1/apps/services/{}/environments/{}", enc(&s(&svc["id"])), enc(e));
            api.call(reqwest::Method::PUT, &path, Some(body)).await?;
            if !there && !env.variables.is_empty() {
                api.call(reqwest::Method::PATCH, &format!("{path}/variables"), Some(json!({ "set": env.variables }))).await?;
            }
            eprintln!("{} {n}'s {e} environment", if there { "set" } else { "made" });
        }
    }
    // Links to other apps of the file: their URLs (each made by now).
    for (n, a) in &f.apps {
        for l in a.links.iter().filter(|l| !f.databases.contains_key(*l)) {
            let (Some(id), Some(target)) = (ids.get(n), ids.get(l)) else { continue };
            if !links.get(n).is_some_and(|ls| ls.contains(target)) {
                api.call(reqwest::Method::PUT, &format!("/v1/apps/services/{}/links/service/{}", enc(id), enc(target)), Some(json!({}))).await?;
                eprintln!("linked {n} to {l}");
            }
        }
    }
    if json_out {
        println!("{}", serde_json::to_string_pretty(&json!({ "project": pname, "deploys": out }))?);
    } else if !out.is_empty() {
        eprintln!("follow one with `roll logs --build latest -s <name>`");
    }
    Ok(())
}

/// Variables as a `.env` file, each line as `--reveal` prints it (what `--from-file` reads back).
pub(crate) fn dotenv(header: &str, vars: &[(String, String)], sealed: &[String]) -> String {
    let mut out = format!("# {header}\n");
    if !sealed.is_empty() {
        out.push_str(&format!("# sealed, not here: {}\n", sealed.join(", ")));
    }
    for (k, v) in vars {
        out.push_str(&env_line(k, v));
        out.push('\n');
    }
    out
}

/// `text` into `path`, readable by this user only (0600), replacing what was there.
fn write_private(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(path).with_context(|| format!("can't write {}", path.display()))?;
    // A file made before with wider rights is narrowed too.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    f.write_all(text.as_bytes())?;
    Ok(())
}

/// Whether git ignores `path` (outside a repository, or with no git here: yes, nothing to warn).
fn git_ignores(path: &std::path::Path) -> bool {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let name = path.file_name().map(std::path::Path::new).unwrap_or(path);
    // Outside a repository git says so on stderr: not this command's to print.
    match std::process::Command::new("git").arg("-C").arg(dir).args(["check-ignore", "-q"]).arg(name).stderr(std::process::Stdio::null()).status() {
        // 0: ignored; 1: not ignored; 128: not a repository.
        Ok(s) => s.code() != Some(1),
        Err(_) => true,
    }
}

pub async fn deploy(api: &Api, json_out: bool, d: Deploy) -> anyhow::Result<()> {
    anyhow::ensure!(!d.tar || d.local_image.is_some() || d.image_file.is_some(), "--tar goes with --local-image or --image-file");
    let svc = service(api, &d.target).await?;
    let dep = if d.local_image.is_some() || d.image_file.is_some() {
        local_image(api, &svc, &d).await?
    } else {
        let body = json!({ "revision": d.revision, "image": d.image, "no_traffic": d.no_traffic.then_some(true), "no_cache": d.no_cache.then_some(true) });
        overriding(api, d.override_freeze).post(&format!("{}/deploys", env_path(&svc, &d.target.env)), body).await?
    };
    if json_out || d.detach {
        println!("{}", serde_json::to_string_pretty(&dep)?);
        return Ok(());
    }
    watch(api, &svc, &d.target.env, &dep).await
}

/// An image from this machine as a deploy: `docker save`'s archive (or the file given), on disk.
/// Through roll's registry where the node has it (only the layers its package lacks, then the
/// digest deployed), else uploaded whole (rolld takes its names out before loading it).
async fn local_image(api: &Api, svc: &Value, d: &Deploy) -> anyhow::Result<Value> {
    let dir = tempfile::tempdir().context("can't make a temporary directory")?;
    let archive = match (&d.local_image, &d.image_file) {
        (Some(image), _) => {
            eprintln!("saving {image}…");
            let path = dir.path().join("image.tar");
            let out = tokio::process::Command::new("docker").arg("save").arg("-o").arg(&path).arg(image).output().await.context("can't run docker here")?;
            anyhow::ensure!(out.status.success(), "docker save {image} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            path
        }
        (None, Some(path)) => path.clone(),
        (None, None) => unreachable!("an image to deploy"),
    };
    let env = env_path(svc, &d.target.env);
    if d.tar {
        return upload_archive(api, &env, d, &archive).await;
    }
    if crate::image_push::gzipped(&archive)? {
        eprintln!("{} is gzipped: uploading it whole (gunzip it first to send only what roll's registry lacks)", archive.display());
        return upload_archive(api, &env, d, &archive).await;
    }
    match crate::image_push::push(api, &env, &archive).await? {
        crate::image_push::Outcome::Pushed(p) => {
            let body = json!({ "image": p.image, "no_traffic": d.no_traffic.then_some(true) });
            let dep = overriding(api, d.override_freeze).post(&format!("{env}/deploys"), body).await?;
            eprintln!("pushed {} of {} layers ({}), deployed {} ({})", p.sent_layers, p.layers, crate::image_push::size(p.sent_bytes), p.digest, s(&dep["id"]));
            return Ok(dep);
        }
        crate::image_push::Outcome::Elsewhere(why) => eprintln!("{why}: uploading the archive instead"),
    }
    upload_archive(api, &env, d, &archive).await
}

/// So often an upload is sent again, and so long one waits for that at most.
const UPLOAD_TRIES: u32 = 8;
/// So often the connection may break: whatever breaks it may do so every time.
const UPLOAD_BREAKS: u32 = 2;
const UPLOAD_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// Send an upload. Where roll has no room for it just now (a 503 that says when to come again), or the connection breaks, it goes
/// again: under one `Idempotency-Key`, so that whatever arrived twice is deployed once.
async fn send_upload(req: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    let mut once = [0u8; 16];
    roll_crypto::random(&mut once);
    let req = req.header("idempotency-key", once.iter().map(|x| format!("{x:02x}")).collect::<String>());
    let mut wait = std::time::Duration::from_secs(1);
    let mut breaks = 0;
    for _ in 1..UPLOAD_TRIES {
        let Some(again) = req.try_clone() else { break };
        let sent = again.send().await;
        let asked = match &sent {
            Ok(r) if r.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE => {
                let after = r.headers().get(reqwest::header::RETRY_AFTER).and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse().ok());
                match after {
                    Some(s) => std::time::Duration::from_secs(s),
                    None => return sent,
                }
            }
            Err(e) if !e.is_connect() && !e.is_builder() && !e.is_timeout() && breaks < UPLOAD_BREAKS => {
                breaks += 1;
                std::time::Duration::ZERO
            }
            _ => return sent,
        };
        let pause = wait.max(asked).min(UPLOAD_WAIT);
        eprintln!("roll didn't take the upload just now: trying again in {} s", pause.as_secs());
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(UPLOAD_WAIT);
    }
    req.send().await
}

/// `docker save`'s archive as it is, in the deploy's body.
async fn upload_archive(api: &Api, env: &str, d: &Deploy, archive: &Path) -> anyhow::Result<Value> {
    const MAX: u64 = 512 << 20;
    let len = std::fs::metadata(archive).with_context(|| format!("can't read {}", archive.display()))?.len();
    anyhow::ensure!(len <= MAX, "the image is {} MiB: at most {} MiB goes up this way (push it to a registry and deploy it with --image)", len >> 20, MAX >> 20);
    let bytes = tokio::fs::read(archive).await.with_context(|| format!("can't read {}", archive.display()))?;
    eprintln!("uploading {} MiB…", bytes.len() >> 20);
    let mut req = api.http.post(format!("{}{env}/deploys", api.base)).header("content-type", "application/x-docker-image").body(bytes::Bytes::from(bytes));
    if d.override_freeze {
        req = req.header("x-roll-override", "1");
    }
    if let Some(k) = &api.key {
        req = req.roll_auth(k);
    }
    let res = send_upload(req).await.with_context(|| format!("can't reach {}", api.base))?;
    let (ok, v) = (res.status().is_success(), res.json::<Value>().await.unwrap_or(Value::Null));
    anyhow::ensure!(ok, "{}", v["error"].as_str().unwrap_or("the upload failed"));
    Ok(v)
}

pub async fn logs(api: &Api, json_out: bool, l: Logs) -> anyhow::Result<()> {
    if l.all_services {
        return project_logs(api, json_out, &l).await;
    }
    let svc = service(api, &l.target).await?;
    let base = env_path(&svc, &l.target.env);
    let path = match &l.build {
        Some(b) => {
            let dep = if b == "latest" {
                let all = api.get(&format!("{base}/deploys")).await?;
                if all.as_array().is_none_or(Vec::is_empty) {
                    bail!("{} has no deployments in {} yet", s(&svc["name"]), l.target.env);
                }
                s(&all[0]["id"])
            } else {
                b.clone()
            };
            format!("{base}/deploys/{}/logs", enc(&dep))
        }
        None => format!("{base}/logs"),
    };
    let mut since = match &l.since {
        Some(d) => format!("&since={}", chrono::Utc::now().timestamp_millis() - ago_ms(d)?),
        None => String::new(),
    };
    if let Some(d) = &l.before {
        since.push_str(&format!("&before={}", chrono::Utc::now().timestamp_millis() - ago_ms(d)?));
    }
    // An instance by the number its name ends with: the environment's own prefix is the API's.
    if let Some(i) = &l.instance {
        let name = match i.parse::<u64>() {
            Ok(n) => {
                let now = api.get(&base).await?;
                now["instances"].as_array().into_iter().flatten().filter_map(|x| x["id"].as_str()).find(|x| x.rsplit('-').next() == Some(&n.to_string())).map(str::to_string).unwrap_or_else(|| i.clone())
            }
            Err(_) => i.clone(),
        };
        since.push_str(&format!("&instance={}", enc(&name)));
    }
    for (k, v) in [("deployment", &l.deployment), ("stream", &l.stream), ("level", &l.level), ("where", &l.fields)] {
        if let Some(v) = v {
            since.push_str(&format!("&{k}={}", enc(v)));
        }
    }
    let mut http = String::new();
    if l.http {
        http.push_str("&http=1");
        if let Some(s) = &l.status {
            http.push_str(&format!("&status={}", enc(s)));
        }
        if let Some(ms) = l.min_ms {
            http.push_str(&format!("&min_ms={ms}"));
        }
        if let Some(b) = &l.by {
            http.push_str(&format!("&by={}", enc(b)));
        }
    }
    if l.follow {
        return follow_matching(api, &format!("{path}?follow=1&tail={}{since}{http}", l.tail), l.grep.as_deref()).await;
    }
    let grep = l.grep.as_deref().map(|g| format!("&q={}", enc(g))).unwrap_or_default();
    let lines = api.get(&format!("{path}?tail={}{since}{grep}{http}", l.tail)).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&lines)?);
        return Ok(());
    }
    for line in traces_together(lines.as_array().map(Vec::as_slice).unwrap_or_default()) {
        print_line(line);
    }
    Ok(())
}

/// The TXT record (name, value) an apex's certificate needs beside roll's own, out of its
/// `tls_error` (`proof_missing` in apps-control's model.rs).
fn provider_record(tls_error: &str) -> Option<(&str, &str)> {
    let (name, rest) = tls_error.strip_prefix("no TXT ")?.split_once(" with ")?;
    Some((name, rest.split_once(" seen yet")?.0))
}

fn print_provider_record(domain: &Value) {
    if let Some((name, value)) = domain["tls_error"].as_str().and_then(provider_record) {
        println!("  TXT    {name}  \"{value}\"  (for its certificate; not needed where its DNS is on Cloudflare)");
    }
}

pub async fn domains(api: &Api, json_out: bool, d: Domains) -> anyhow::Result<()> {
    let out = match d {
        Domains::List { target } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/domains", env_path(&svc, &target.env))).await?;
            if !json_out {
                for d in v.as_array().into_iter().flatten() {
                    let extra = if d["kind"] == "custom" && d["status"] != "active" { format!("  → CNAME {}", s(&d["target"])) } else { String::new() };
                    println!("{:<44} {:<7} {}{extra}", s(&d["hostname"]), s(&d["kind"]), s(&d["status"]));
                }
                return Ok(());
            }
            v
        }
        Domains::Add { hostname, www, target } => {
            let svc = service(api, &target).await?;
            let v = api.post(&format!("{}/domains", env_path(&svc, &target.env)), json!({ "hostname": hostname })).await?;
            let pair = match www {
                true => Some(www_pair(&s(&v["hostname"])).ok_or_else(|| anyhow::anyhow!("--www pairs an apex (example.com) with its www. name: {} is neither", s(&v["hostname"])))?),
                false => None,
            };
            if let Some(p) = &pair {
                let w = api.post(&format!("{}/domains", env_path(&svc, &target.env)), json!({ "hostname": p })).await?;
                api.call(reqwest::Method::PATCH, &format!("{}/domains/{}", env_path(&svc, &target.env), enc(p)), Some(json!({ "redirect_to": s(&v["hostname"]) }))).await?;
                if !json_out {
                    println!("Added {p}, redirecting to {}: point it at roll too:", s(&v["hostname"]));
                    println!("  CNAME  {p}  →  {}", s(&w["target"]));
                    println!("  TXT    _roll-challenge.{p}  \"{}\"", s(&w["token"]));
                    print_provider_record(&w);
                }
            }
            if !json_out {
                println!("Added {}. Point it at roll:", s(&v["hostname"]));
                println!("  CNAME  {}  →  {}", s(&v["hostname"]), s(&v["target"]));
                if v["record"] == "both" {
                    // The CNAME target is every tenant's: the TXT record proves the domain is yours.
                    println!("and prove it's yours:");
                } else {
                    println!("or, for an apex domain, keep its records and add:");
                }
                let h = s(&v["hostname"]);
                println!("  TXT    _roll-challenge.{}  \"{}\"", h.strip_prefix("*.").unwrap_or(&h), s(&v["token"]));
                print_provider_record(&v);
                println!("roll checks every minute; `roll domains verify {}` checks now.", s(&v["hostname"]));
                return Ok(());
            }
            v
        }
        Domains::Claim { hostname, target } => {
            let svc = service(api, &target).await?;
            let v = api.post(&format!("{}/domains/{}/claim", env_path(&svc, &target.env), enc(&hostname)), json!({})).await?;
            if !json_out {
                if v["claimed"] == true {
                    println!("{} is this environment's now ({})", s(&v["domain"]["hostname"]), s(&v["domain"]["status"]));
                } else {
                    println!("{hostname} is another environment's. Prove it's yours with this record (beside any value there):");
                    println!("  TXT    {}  \"{}\"", s(&v["txt"]["name"]), s(&v["txt"]["value"]));
                    println!("then run `roll domains claim {hostname}` again.");
                }
                return Ok(());
            }
            v
        }
        Domains::Verify { hostname, target, at } => {
            let svc = service(api, &target).await?;
            match at.body()? {
                Some(body) => api.post(&format!("{}/domains/{}/configure", env_path(&svc, &target.env), enc(&hostname)), body).await?,
                None => api.post(&format!("{}/domains/{}/verify", env_path(&svc, &target.env), enc(&hostname)), json!({})).await?,
            }
        }
        Domains::Remove { hostname, target } => {
            let svc = service(api, &target).await?;
            api.call(reqwest::Method::DELETE, &format!("{}/domains/{}", env_path(&svc, &target.env), enc(&hostname)), None).await?;
            json!({ "removed": hostname })
        }
        Domains::Rename { name, target } => {
            let svc = service(api, &target).await?;
            let e = api.call(reqwest::Method::PUT, &env_path(&svc, &target.env), Some(json!({ "hostname": name }))).await?;
            if !json_out {
                println!("{}  (redeploy to give the app its new ROLL_PUBLIC_URL)", s(&e["url"]));
                return Ok(());
            }
            e
        }
        Domains::Redirect { hostname, to, target } => {
            let svc = service(api, &target).await?;
            let to = if to == "none" { Value::Null } else { json!(to) };
            api.call(reqwest::Method::PATCH, &format!("{}/domains/{}", env_path(&svc, &target.env), enc(&hostname)), Some(json!({ "redirect_to": to }))).await?
        }
        Domains::Port { hostname, port, target } => {
            let svc = service(api, &target).await?;
            let port = if port == "none" { Value::Null } else { json!(port.parse::<u16>().map_err(|_| anyhow::anyhow!("the port is a number, or none"))?) };
            api.call(reqwest::Method::PATCH, &format!("{}/domains/{}", env_path(&svc, &target.env), enc(&hostname)), Some(json!({ "port": port }))).await?
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        human(&out)?;
    }
    Ok(())
}

/// What a command answered, for a person: by its shape (an environment, a service, a domain, a
/// link, something removed), else as JSON.
fn human(v: &Value) -> anyhow::Result<()> {
    if v.get("needs_deploy").is_some() && v.get("instances").is_some() {
        let n = v["instances"].as_array().map_or(0, Vec::len);
        let private = if v["private"] == true { "  private" } else { "" };
        println!("{:<12} {:<10} {}  ({n} {}){private}", s(&v["name"]), s(&v["state"]), s(&v["url"]), if n == 1 { "instance" } else { "instances" });
        if v["needs_deploy"] == true {
            println!("variables or settings changed since the live deployment: `roll apps redeploy` applies them");
        }
    } else if v.get("source").is_some() && v.get("run").is_some() {
        print_service(v);
    } else if v.get("hostname").is_some() && v.get("status").is_some() {
        match v["error"].as_str() {
            Some(e) if v["status"] != "active" => println!("{}  {}: {e}", s(&v["hostname"]), s(&v["status"])),
            _ => println!("{}  {}", s(&v["hostname"]), s(&v["status"])),
        }
    } else if v.get("vars").is_some() && v.get("kind").is_some() {
        let vars: Vec<&str> = v["vars"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        println!("linked {} {}: {}", s(&v["kind"]), s(&v["ref"]), vars.join(", "));
        println!("its services get them on their next deploy (`roll apps redeploy`)");
    } else if let Some(h) = v["removed"].as_str() {
        println!("removed {h}");
    } else if let Some(e) = v["deleted"].as_str() {
        println!("deleted {e}");
    } else {
        println!("{}", serde_json::to_string_pretty(v)?);
    }
    Ok(())
}

/// An environment's or instance's state in words: a web service that's stopped is asleep (the
/// next request wakes it), a frozen one resumes in milliseconds, `none` was never deployed.
fn state_word(state: &str, kind: &str) -> String {
    match (state, kind) {
        ("stopped", "web") => "asleep".into(),
        ("stopped", "cron") => "idle".into(),
        ("suspended", _) => "frozen".into(),
        ("none", _) => "not deployed".into(),
        (s, _) => s.to_string(),
    }
}

fn print_service(v: &Value) {
    let kind = s(&v["run"]["type"]);
    println!("{:<16} {:<7} {}", s(&v["name"]), kind, s(&v["id"]));
    // A database made from a template: where its project reaches it, and how an app gets its URL.
    if v["template"] == "mysql" {
        let n = s(&v["name"]);
        println!("  MySQL, private: {n}.<env>.internal:3306 (`roll apps link service {n} -s <app>` gives an app DATABASE_URL)");
    }
    if v["template"] == "mongodb" {
        let n = s(&v["name"]);
        println!("  MongoDB, private: {n}.<env>.internal:27017 (`roll apps link service {n} -s <app>` gives an app MONGODB_URL)");
    }
    if v["template"] == "rabbitmq" {
        let n = s(&v["name"]);
        println!("  RabbitMQ, private: {n}.<env>.internal:5672 (`roll apps link service {n} -s <app>` gives an app AMQP_URL; `roll apps proxy -s {n} --port 15672` opens its management UI)");
    }
    for e in v["environments"].as_array().into_iter().flatten() {
        let latest = match e["latest"]["status"].as_str() {
            Some(st) if st != "active" => format!("  (latest deploy {st})"),
            _ => String::new(),
        };
        // Only a web service answers at a URL (a worker's and a cron's would only 404).
        let url = if kind == "web" { s(&e["url"]) } else { String::new() };
        // A static site's live deployment has no instance: `none` with one live is its files.
        let state = if s(&e["state"]) == "none" && !e["active"].is_null() { "serving files".to_string() } else { state_word(&s(&e["state"]), &kind) };
        println!("  {:<12} {:<13} {:<12} {url}{latest}", s(&e["name"]), state, s(&e["region"]));
    }
}

/// Where an environment runs and the addresses it connects out from.
fn print_place(e: &Value) {
    let from = match e["region_from"].as_str() {
        Some("environment") => " (its own)",
        Some("service") => " (the service's)",
        _ => " (the default)",
    };
    let data: Vec<String> = e["databases_in"].as_array().into_iter().flatten().map(|d| format!("{} {} in {}", s(&d["kind"]), s(&d["ref"]), s(&d["region"]))).collect();
    let data = if data.is_empty() { String::new() } else { format!(" · {}", data.join(", ")) };
    println!("region: {}{from}{data}", s(&e["region"]));
    let ips: Vec<&str> = e["egress_ips"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    match (ips.is_empty(), e["egress_source"] == "proxy") {
        (true, _) => println!("outbound IPs: not configured on this server (ROLL_APPS_EGRESS_IPS)"),
        (false, proxy) => println!("outbound IPs: {}{}{}", ips.join(", "), if e["egress_stable"] == true { " (stable)" } else { "" }, if proxy { ", through its egress proxy" } else { "" }),
    }
}

/// An environment whose links reach production's own data, said (its code, a migration too,
/// writes production's database), with how it gets its own when it can.
fn shares_production_data(env: &str, e: &Value) {
    if e["shares_production_data"] != true {
        return;
    }
    match e["cannot_branch"].as_array().filter(|c| !c.is_empty()) {
        Some(kinds) => eprintln!("{env} shares production's data: {} can't have its own yet", kinds.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
        None => eprintln!("{env} shares production's database: what it runs writes production's data (`roll apps env {env} --data branch` gives it its own)"),
    }
}

#[derive(Subcommand)]
pub enum TransferCmd {
    /// Offer the service to another owner's project (`--to`, its id): prints the transfer's id.
    Offer {
        #[command(flatten)]
        target: Target,
        #[arg(long, value_name = "PROJECT")]
        to: String,
    },
    /// Accept a transfer offered to one of your projects: the service moves there stopped (every
    /// environment paused until you resume it, when it gets this project's secrets); what it had
    /// of its old owner's (links, roll:// references, logins, hooks, tokens) is dropped, a Git
    /// repository's branch is no longer followed, and its custom domains wait for their new TXT
    /// records.
    Accept { id: String },
    /// Cancel a transfer you offered, or decline one offered to you.
    Cancel { id: String },
    /// A project's transfers, both ways (`-p`), or a service's (`-s`).
    #[command(alias = "ls")]
    List {
        #[command(flatten)]
        target: Target,
    },
}

async fn transfer(api: &Api, json_out: bool, cmd: TransferCmd) -> anyhow::Result<()> {
    let v = match cmd {
        TransferCmd::Offer { target, to } => {
            let svc = service(api, &target).await?;
            let to = project_id(api, &to).await?;
            let t = api.post(&format!("/v1/apps/services/{}/transfer", enc(&s(&svc["id"]))), json!({ "project": to })).await?;
            if !json_out {
                println!("{}: {} offered to {}; its admin accepts it within 7 days (roll apps transfer accept {})", s(&t["id"]), s(&svc["name"]), s(&t["to_project"]), s(&t["id"]));
                return Ok(());
            }
            t
        }
        TransferCmd::Accept { id } => {
            let v = api.post(&format!("/v1/apps/transfers/{}/accept", enc(&id)), json!({})).await?;
            if !json_out {
                println!("{} is in {} now, stopped", s(&v["id"]), s(&v["project"]));
                for (what, key) in [("dropped", "dropped"), ("left out", "left_out"), ("to prove again (its new TXT record)", "domains")] {
                    for x in v[key].as_array().into_iter().flatten() {
                        println!("  {what}: {}", s(x));
                    }
                }
                let src = &v["source"];
                match src["kind"].as_str() {
                    Some("image") => println!("  it deploys the image {}", s(&src["image"])),
                    Some("git") => println!("  it deploys the Git repository {}, following no branch: nothing pushed there deploys until you give an environment one (roll apps env -e <env> --branch <name>)", s(&src["url"])),
                    _ => println!("  it deploys what you upload (roll up)"),
                }
                let paused: Vec<String> = v["paused"].as_array().into_iter().flatten().map(s).collect();
                if !paused.is_empty() {
                    println!("  paused: {}. Nothing runs until you resume one (roll apps env -e <env> --resume): it starts with this project's secrets", paused.join(", "));
                }
                return Ok(());
            }
            v
        }
        TransferCmd::Cancel { id } => {
            let t = api.post(&format!("/v1/apps/transfers/{}/cancel", enc(&id)), json!({})).await?;
            if !json_out {
                println!("{id} cancelled");
                return Ok(());
            }
            t
        }
        TransferCmd::List { target } => {
            let v = match (&target.service, &target.project) {
                (None, Some(p)) => api.get(&format!("/v1/apps/projects/{}/transfers", enc(&project_id(api, p).await?))).await?,
                _ => {
                    let svc = service(api, &target).await?;
                    api.get(&format!("/v1/apps/services/{}/transfers", enc(&s(&svc["id"])))).await?
                }
            };
            if !json_out {
                for t in v.as_array().into_iter().flatten() {
                    let by = t["by"].as_str().map(|b| format!("  by {b}")).unwrap_or_default();
                    println!("{}  {:<9} {}  {} -> {}{by}", s(&t["id"]), s(&t["state"]), s(&t["service_name"]), s(&t["from_project"]), s(&t["to_project"]));
                }
                return Ok(());
            }
            v
        }
    };
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

#[derive(Subcommand)]
pub enum DataCmd {
    /// Copy a Postgres database into the database the service is linked to: `pg_dump` piped into
    /// `psql` in a container on the environment's network, in one transaction (a copy that fails
    /// leaves the target as it was). The source's URL is a variable of the environment
    /// (`--from-var OLD_DATABASE_URL`), a `roll://` reference (`--from-secret`), or read from
    /// stdin (`--from-url < url.txt`: kept as a sealed variable first, never an argument).
    /// Refused when the target has tables, unless `--into-existing`. Prints each table's rows,
    /// then the totals; exits as the copy did.
    ///
    /// `--follow` keeps the target following the source (logical replication) after the copy,
    /// until `--cutover <copy>` moves the environment onto it with minutes of downtime, or
    /// `--cancel <copy>` stops it; `--status <copy>` says how far behind it is.
    ///
    /// A `redis://` or `rediss://` source is copied into the roll Redis the service is linked to
    /// instead: every key with `DUMP` and `RESTORE`, with what's left of its time to live, and a
    /// line of keys copied every two seconds. Not one transaction: a copy that fails leaves the
    /// keys it copied, and `--into-existing` goes on from there, keeping the keys the target has.
    Copy {
        #[command(flatten)]
        target: Target,
        /// The environment's variable that holds the source's `postgres://` or `redis://` URL. With
        /// `--from-url`: the name the URL from stdin is kept under (default `OLD_DATABASE_URL`).
        #[arg(long, value_name = "NAME", conflicts_with = "from_secret")]
        from_var: Option<String>,
        /// Read the source's URL from stdin and keep it as a sealed variable of the environment
        /// (`--from-var`'s name, or `OLD_DATABASE_URL`), then copy from it. Remove it after with
        /// `roll apps vars -u`.
        #[arg(long, conflicts_with = "from_secret")]
        from_url: bool,
        /// A `roll://` reference to the source's URL in roll secrets
        /// (`roll://production/OLD_DATABASE_URL`), read once as you.
        #[arg(long, value_name = "ROLL_REF")]
        from_secret: Option<String>,
        /// Copy into a database that already has tables (a name the dump also makes fails the
        /// copy, and nothing is changed), or a Redis that has keys (those it has are kept, never
        /// replaced).
        #[arg(long)]
        into_existing: bool,
        /// Which linked Postgres database or Redis, when the service is linked to several.
        #[arg(long, value_name = "DATABASE")]
        link: Option<String>,
        /// Keep following the source after the copy (its `wal_level` must be `logical`): its
        /// changes stream into the target until `--cutover`.
        #[arg(long)]
        follow: bool,
        /// With `--follow`: a publication of the source's own to follow (`CREATE PUBLICATION …
        /// FOR ALL TABLES` there), when the source's role may not make one.
        #[arg(long, value_name = "NAME", requires = "follow")]
        publication: Option<String>,
        /// How a copy that follows its source is doing (its id: the copy's job).
        #[arg(long, value_name = "COPY", conflicts_with_all = ["cutover", "cancel", "follow"])]
        status: Option<String>,
        /// Move the environment onto the database a copy followed into: maintenance on, wait for
        /// the target to catch up, sequences set, the follow ended, redeployed with the linked
        /// database's DATABASE_URL, maintenance off. Prints each step.
        #[arg(long, value_name = "COPY", conflicts_with_all = ["cancel", "follow"])]
        cutover: Option<String>,
        /// With `--cutover`: seconds to wait for the target to catch up (1–600; default 60).
        #[arg(long, value_name = "SECONDS", requires = "cutover")]
        timeout: Option<u32>,
        /// Stop a copy that follows its source: its subscription and the source's slot dropped.
        #[arg(long, value_name = "COPY", conflicts_with = "follow")]
        cancel: Option<String>,
        /// With `--cancel`: a copy left with only the source's slot to drop, its source gone for
        /// good, forgotten without reaching it (so its service can be deleted). Prints what to
        /// drop there should it come back.
        #[arg(long, requires = "cancel")]
        forget: bool,
    },
    /// A MySQL, MongoDB or RabbitMQ template service's tables (collections, queues) and their
    /// sizes, read in its live instance (the dashboard's Data tab): `database.name`, kind and rows.
    /// With `--pg <ref>`, a roll Postgres' the service links (`schema.name`), read as you.
    Tables {
        #[command(flatten)]
        target: Target,
        /// A roll Postgres the service links (its ref, `roll apps links`) instead of its template
        /// database: its tables and views, read through roll Postgres' own query route, as you.
        #[arg(long, value_name = "REF")]
        pg: Option<String>,
    },
    /// One read in a MySQL or MongoDB template service's live instance (the dashboard's Data tab),
    /// read-only: MySQL takes one statement that reads; MongoDB JSON, `{"find": "users",
    /// "filter": {...}}` or `{"aggregate": "users", "pipeline": [...]}`. With `--pg <ref>`, SQL on
    /// a roll Postgres the service links, as a role that can only read. Prints the columns and
    /// rows tab-separated (NULL for a null), and on stderr what was cut.
    Query {
        /// A roll Postgres the service links (its ref, `roll apps links`) instead of its template
        /// database: SQL run read-only through roll Postgres' own query route, as you.
        #[arg(long, value_name = "REF")]
        pg: Option<String>,

        /// The statement, or the MongoDB query as JSON.
        #[arg(required_unless_present = "saved", conflicts_with = "saved")]
        query: Option<String>,
        /// A saved query's id (`roll apps data saved`), run as it was saved.
        #[arg(long)]
        saved: Option<String>,
        #[command(flatten)]
        target: Target,
        /// At most this many rows (1-500, default 100; with --csv 1-50,000, default all of them up
        /// to 50,000).
        #[arg(long)]
        limit: Option<u32>,
        /// The rows as CSV (formula-like fields start with '), written as they come; what was cut
        /// on stderr.
        #[arg(long)]
        csv: bool,
    },
    /// One table of a MySQL or MongoDB template service, or of a roll Postgres it links (`--pg`),
    /// a page at a time (the Data tab's table browser): sorted, filtered, 100 rows a page. roll
    /// builds the read from these (names quoted, values never SQL text); it prints as `query` does.
    Browse {
        /// The table (MongoDB's collection).
        table: String,
        /// A roll Postgres the service links (its ref, `roll apps links`) instead of its template
        /// database, read as you.
        #[arg(long, value_name = "REF")]
        pg: Option<String>,
        /// The table's database (a template's; the app's by default), or with --pg its schema
        /// (public by default).
        #[arg(long, value_name = "NAME")]
        db: Option<String>,
        /// Sort by a column, `col` or `col:desc`; again for a second and third.
        #[arg(long, value_name = "COL[:desc]")]
        sort: Vec<String>,
        /// Keep the rows where `col OP value` (OP one of = != < > contains, `before` or `after` a
        /// date YYYY-MM-DD[THH:MM[:SS]], or `has key` a JSON object's key), `col is null`, `col is
        /// not null`, `col is true` or `col is false`; again for more, every one must match (at
        /// most 10).
        #[arg(long = "where", value_name = "COL OP VALUE")]
        filters: Vec<String>,
        /// The page, 100 rows each.
        #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=10_001))]
        page: u64,
        #[command(flatten)]
        target: Target,
        /// The view as CSV from its first row (up to 50,000 rows), not one page.
        #[arg(long)]
        csv: bool,
    },
    /// A template service's saved queries (the Data tab's), or a linked Postgres' (`--pg`): id,
    /// name, version and text, tab-separated; or one's earlier versions.
    Saved {
        #[command(subcommand)]
        cmd: Option<SavedCmd>,
        /// A roll Postgres the service links (its ref, `roll apps links`) instead of its template
        /// database: SQL run read-only through roll Postgres' own query route, as you.
        #[arg(long, value_name = "REF")]
        pg: Option<String>,

        #[command(flatten)]
        target: Target,
    },
    /// Your own last 50 queries in a template service's environment (the Data tab's Recent, kept
    /// when you run one as yourself: signed in with `roll login`), or on a linked Postgres
    /// (`--pg`): when, rows (or failed), ms and text, tab-separated, newest first. No one else's,
    /// an admin's either.
    History {
        /// A roll Postgres the service links (its ref, `roll apps links`) instead of its template
        /// database: SQL run read-only through roll Postgres' own query route, as you.
        #[arg(long, value_name = "REF")]
        pg: Option<String>,

        /// Delete your history there instead.
        #[arg(long)]
        clear: bool,
        #[command(flatten)]
        target: Target,
    },
    /// A saved query's live links: id, made, by, expires, reads, and how long its last result
    /// answers (seconds), tab-separated.
    Links {
        /// The saved query's id (`roll apps data saved`).
        saved: String,
        #[command(flatten)]
        target: Target,
    },
    /// A link that runs a saved query for whoever holds its URL (shown once), while you may still
    /// make it, until it expires or is revoked. Needs admin on the service.
    Link {
        /// The saved query's id (`roll apps data saved`).
        saved: String,
        /// How long it lasts (1-90 days).
        #[arg(long, default_value_t = 7)]
        days: u32,
        /// How long its last result answers its reads before it runs again (0-86400 seconds; 0
        /// runs it every read, at most once every 2 s). Running the query in the Data tab
        /// refreshes it.
        #[arg(long, default_value_t = 300)]
        max_age: u32,
        #[command(flatten)]
        target: Target,
    },
    /// Revoke a saved query's link: it reads nothing from now.
    Unlink {
        /// The saved query's id.
        saved: String,
        /// The link's id (`roll apps data links`).
        link: String,
        #[command(flatten)]
        target: Target,
    },
}

/// A saved query's earlier versions (each change of its text keeps the one before, 50 at most).
#[derive(Subcommand)]
pub enum SavedCmd {
    /// Its earlier versions, newest first: id, number, when and by whom, tab-separated (never the
    /// text).
    Versions {
        /// The saved query's id (`roll apps data saved`).
        saved: String,
        #[command(flatten)]
        target: Target,
    },
    /// One earlier version's text.
    ShowVersion {
        /// The saved query's id.
        saved: String,
        /// The version's id (`roll apps data saved versions`).
        version: String,
        #[command(flatten)]
        target: Target,
    },
    /// Its text back to an earlier version's (the text it has now is kept as a version).
    Restore {
        /// The saved query's id.
        saved: String,
        /// The version's id (`roll apps data saved versions`).
        version: String,
        #[command(flatten)]
        target: Target,
    },
}

/// A CSV download written to stdout as it comes. How it was cut goes to stderr: its last line when
/// that starts `# roll: ` (a row's first field is always quoted or empty), or, from a node that
/// says it only in a header, its `X-Roll-Cut`.
async fn csv_download(mut res: reqwest::Response) -> anyhow::Result<()> {
    use std::io::Write;
    let cut = res.headers().get("x-roll-cut").and_then(|v| v.to_str().ok()).map(str::to_string);
    // Held back: the last whole line and what follows it, until the end says whether it's a row.
    let mut held: Vec<u8> = Vec::new();
    while let Some(chunk) = res.chunk().await? {
        held.extend_from_slice(&chunk);
        let mut ends = held.iter().enumerate().rev().filter(|(_, b)| **b == b'\n').map(|(i, _)| i);
        if let (Some(_), Some(before)) = (ends.next(), ends.next()) {
            std::io::stdout().write_all(&held[..=before])?;
            held.drain(..=before);
        }
    }
    let said = match std::str::from_utf8(&held).ok().and_then(|t| t.strip_prefix("# roll: ")) {
        Some(why) => {
            eprintln!("({})", why.trim_end());
            true
        }
        None => {
            std::io::stdout().write_all(&held)?;
            false
        }
    };
    std::io::stdout().flush()?;
    match cut.as_deref().filter(|_| !said) {
        Some("rows") => eprintln!("(cut at the limit: there are more)"),
        Some("bytes") => eprintln!("(cut at the output's limit: there are more)"),
        _ => {}
    }
    Ok(())
}

/// `?source=pg:<ref>` for `--pg <ref>`, else nothing (the template database).
fn source_query(pg: &Option<String>) -> String {
    pg.as_deref().map(|r| format!("?source={}", enc(&format!("pg:{r}")))).unwrap_or_default()
}

/// `roll apps data saved versions|show-version|restore`.
async fn saved_versions(api: &Api, cmd: SavedCmd, json_out: bool) -> anyhow::Result<()> {
    let when = |v: &Value| v.as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
    match cmd {
        SavedCmd::Versions { saved, target } => {
            let svc = service(api, &target).await?;
            let l = api.get(&format!("{}/template/queries/{}/versions", env_path(&svc, &target.env), enc(&saved))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&l)?);
                return Ok(());
            }
            for v in l.as_array().into_iter().flatten() {
                println!("{}\tv{}\t{}\t{}", s(&v["id"]), v["number"], when(&v["created_at"]), s(&v["created_by"]));
            }
        }
        SavedCmd::ShowVersion { saved, version, target } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/template/queries/{}/versions/{}", env_path(&svc, &target.env), enc(&saved), enc(&version))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            }
            println!("{}", s(&v["query"]));
            eprintln!("v{}, written {} by {}", v["number"], when(&v["created_at"]), s(&v["created_by"]));
        }
        SavedCmd::Restore { saved, version, target } => {
            let svc = service(api, &target).await?;
            let q = api.post(&format!("{}/template/queries/{}/versions/{}/restore", env_path(&svc, &target.env), enc(&saved), enc(&version)), json!({})).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&q)?);
                return Ok(());
            }
            eprintln!("restored: {} is v{} now; its links run this text from now", s(&q["name"]), q["version"]);
        }
    }
    Ok(())
}

/// A Data tab answer: as JSON, or its columns and rows a line each, tab-separated (NULL for a null),
/// and what was cut on stderr.
fn print_rows(a: &Value, json_out: bool) -> anyhow::Result<()> {
    if json_out {
        println!("{}", serde_json::to_string_pretty(a)?);
        return Ok(());
    }
    // One row a line: a tab, a line break or a backslash in a value escaped, as mysql's batch output does.
    let field = |v: &Value| match v {
        Value::Null => "NULL".to_string(),
        Value::String(x) => x.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n"),
        v => v.to_string(),
    };
    let line = |r: &Value| r.as_array().into_iter().flatten().map(field).collect::<Vec<_>>().join("\t");
    println!("{}", line(&a["columns"]));
    for r in a["rows"].as_array().into_iter().flatten() {
        println!("{}", line(r));
    }
    match a["cut"].as_str() {
        Some("rows") => eprintln!("(the first {}: there are more)", a["limit"]),
        Some("bytes") => eprintln!("(up to 1 MiB of output: there are more)"),
        _ => {}
    }
    Ok(())
}

/// `--sort col` or `col:desc` (`:asc` too) as a browse's sort.
fn sort_arg(s: &str) -> Value {
    match s.rsplit_once(':') {
        Some((c, d)) if d.eq_ignore_ascii_case("desc") => json!({ "column": c, "desc": true }),
        Some((c, a)) if a.eq_ignore_ascii_case("asc") => json!({ "column": c }),
        _ => json!({ "column": s }),
    }
}

/// `--where 'col OP value'` (OP `=`, `!=`, `<>`, `<`, `>`, `contains`, `before`, `after` or `has
/// key`), `col is null`, `col is not null`, `col is true` or `col is false` as a browse's filter:
/// the leftmost operator splits it, the value is the rest after one space.
fn where_arg(w: &str) -> anyhow::Result<Value> {
    let lower = w.to_ascii_lowercase();
    for (end, op) in [(" is not null", "not_null"), (" is null", "is_null"), (" is true", "is_true"), (" is false", "is_false")] {
        if lower.trim_end().ends_with(end) {
            return Ok(json!({ "column": w.trim_end()[..w.trim_end().len() - end.len()].trim(), "op": op }));
        }
    }
    let ops = [("!=", "ne"), ("<>", "ne"), ("=", "eq"), ("<", "lt"), (">", "gt"), (" contains ", "contains"), (" before ", "before"), (" after ", "after"), (" has key ", "has_key")];
    let found = ops.iter().filter_map(|(t, op)| lower.find(t).map(|i| (i, t.len(), *op))).min_by_key(|(i, len, _)| (*i, std::cmp::Reverse(*len)));
    let Some((i, len, op)) = found else { anyhow::bail!("--where {w:?}: write it `col OP value` (OP = != < > contains before after, or has key), `col is null`, `col is not null`, `col is true` or `col is false`") };
    let value = &w[i + len..];
    Ok(json!({ "column": w[..i].trim(), "op": op, "value": value.strip_prefix(' ').unwrap_or(value) }))
}

async fn data(api: &Api, json_out: bool, cmd: DataCmd) -> anyhow::Result<()> {
    let cmd = match cmd {
        DataCmd::Tables { target, pg } => {
            let svc = service(api, &target).await?;
            let t = api.get(&format!("{}/template/tables{}", env_path(&svc, &target.env), source_query(&pg))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&t)?);
                return Ok(());
            }
            for x in t["tables"].as_array().into_iter().flatten() {
                let rows = if x["rows"].is_null() { String::new() } else { x["rows"].to_string() };
                println!("{}.{}\t{}\t{rows}", s(&x["database"]), s(&x["name"]), s(&x["kind"]));
            }
            if t["cut"] == true {
                eprintln!("(the first 1,000)");
            }
            return Ok(());
        }
        DataCmd::Saved { cmd: Some(cmd), .. } => return saved_versions(api, cmd, json_out).await,
        DataCmd::Saved { cmd: None, target, pg } => {
            let svc = service(api, &target).await?;
            let l = api.get(&format!("{}/template/queries{}", env_path(&svc, &target.env), source_query(&pg))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&l)?);
                return Ok(());
            }
            for q in l.as_array().into_iter().flatten() {
                println!("{}\t{}\tv{}\t{}", s(&q["id"]), s(&q["name"]), q["version"], s(&q["query"]).replace('\n', " "));
            }
            return Ok(());
        }
        DataCmd::History { clear, target, pg } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/template/history{}", env_path(&svc, &target.env), source_query(&pg));
            if clear {
                let d = api.call(reqwest::Method::DELETE, &path, None).await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&d)?);
                } else {
                    eprintln!("cleared: {} of your queries deleted", d["deleted"]);
                }
                return Ok(());
            }
            let l = api.get(&path).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&l)?);
                return Ok(());
            }
            let when = |v: &Value| v.as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M:%S UTC").to_string()).unwrap_or_default();
            for r in l.as_array().into_iter().flatten() {
                let rows = if r["failed"] == true { "failed".to_string() } else { r["rows"].to_string() };
                println!("{}\t{rows}\t{}\t{}", when(&r["at"]), r["took_ms"], s(&r["query"]).replace('\n', " "));
            }
            return Ok(());
        }
        DataCmd::Links { saved, target } => {
            let svc = service(api, &target).await?;
            let l = api.get(&format!("{}/template/queries/{}/links", env_path(&svc, &target.env), enc(&saved))).await?;
            if json_out {
                println!("{}", serde_json::to_string_pretty(&l)?);
                return Ok(());
            }
            let when = |v: &Value| v.as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
            for x in l.as_array().into_iter().flatten() {
                println!("{}\t{}\t{}\t{}\t{}\t{}", s(&x["id"]), when(&x["created_at"]), s(&x["created_by"]), when(&x["expires_at"]), x["reads"], x["max_age"]);
            }
            return Ok(());
        }
        DataCmd::Link { saved, days, max_age, target } => {
            let svc = service(api, &target).await?;
            let l = api.post(&format!("{}/template/queries/{}/links", env_path(&svc, &target.env), enc(&saved)), json!({ "days": days, "max_age": max_age })).await?;
            let url = format!("{}{}", api.base, s(&l["path"]));
            if json_out {
                println!("{}", serde_json::to_string_pretty(&json!({ "id": l["id"], "url": url, "expires_at": l["expires_at"] }))?);
                return Ok(());
            }
            println!("{url}");
            eprintln!("shown once: whoever holds it reads the saved query's rows for {days} days (only its hash is kept); `roll apps data unlink {saved} {}` revokes it", s(&l["id"]));
            return Ok(());
        }
        DataCmd::Unlink { saved, link, target } => {
            let svc = service(api, &target).await?;
            api.call(reqwest::Method::DELETE, &format!("{}/template/queries/{}/links/{}", env_path(&svc, &target.env), enc(&saved), enc(&link)), None).await?;
            if json_out {
                println!("{}", json!({ "revoked": link }));
            } else {
                eprintln!("revoked: it reads nothing from now");
            }
            return Ok(());
        }
        DataCmd::Query { query, saved, target, limit, csv, pg } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/template/query", env_path(&svc, &target.env));
            let mut body = match saved {
                Some(id) => json!({ "saved": id }),
                None => json!({ "query": query }),
            };
            if let Some(r) = &pg {
                body["source"] = json!(format!("pg:{r}"));
            }
            if csv {
                body["format"] = json!("csv");
                if let Some(l) = limit {
                    body["limit"] = json!(l);
                }
                return csv_download(api.open_post_stream(&path, &body).await?).await;
            }
            let limit = limit.unwrap_or(100);
            body["limit"] = json!(limit);
            return print_rows(&api.post(&path, body).await?, json_out);
        }
        DataCmd::Browse { table, pg, db, sort, filters, page, target, csv } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/template/query", env_path(&svc, &target.env));
            let mut browse = json!({ "table": table, "sort": sort.iter().map(|s| sort_arg(s)).collect::<Vec<_>>(), "filters": filters.iter().map(|w| where_arg(w)).collect::<anyhow::Result<Vec<_>>>()? });
            if let Some(d) = db {
                browse[if pg.is_some() { "schema" } else { "database" }] = json!(d);
            }
            let mut body = json!({ "browse": browse });
            if let Some(r) = &pg {
                body["source"] = json!(format!("pg:{r}"));
            }
            if csv {
                body["format"] = json!("csv");
                return csv_download(api.open_post_stream(&path, &body).await?).await;
            }
            body["browse"]["offset"] = json!((page - 1) * 100);
            body["limit"] = json!(100);
            let a = api.post(&path, body).await?;
            if !json_out {
                let n = a["rows"].as_array().map_or(0, Vec::len) as u64;
                if n > 0 {
                    eprintln!("(rows {}–{})", (page - 1) * 100 + 1, (page - 1) * 100 + n);
                }
            }
            return print_rows(&a, json_out);
        }
        DataCmd::Copy { target, from_var, from_url, from_secret, into_existing, link, follow, publication, status, cutover, timeout, cancel, forget } => (target, from_var, from_url, from_secret, into_existing, link, follow, publication, status, cutover, timeout, cancel, forget),
    };
    let (target, from_var, from_url, from_secret, into_existing, link, keep_following, publication, status, cutover, timeout, cancel, forget) = cmd;
    let svc = service(api, &target).await?;
    let env = env_path(&svc, &target.env);
    // A copy that follows its source: how it is, its cutover, its cancel.
    let said = |v: &Value| v.as_str().map(str::to_string).unwrap_or_default();
    if let Some(id) = status {
        let f = api.get(&format!("{env}/data/copy/{}", enc(&id))).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&f)?);
            return Ok(());
        }
        println!("{}: {} into postgres {} (subscription {}, publication {})", id, s(&f["state"]).replace('_', " "), s(&f["database"]), s(&f["subscription"]), s(&f["publication"]));
        match f["lag"].as_object() {
            Some(l) if l["worker"] == true => println!("receiving the source's changes: {} bytes behind (received {}, applied {})", l["behind_bytes"].as_i64().unwrap_or(0), s(&l["received_lsn"]), s(&l["applied_lsn"])),
            Some(l) => println!("not receiving the source's changes{}", if l["apply_errors"].as_i64().unwrap_or(0) > 0 { format!(" ({} apply errors)", l["apply_errors"]) } else { String::new() }),
            None => {}
        }
        if let Some(t) = f["ends_at"].as_i64() {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
            let hours = (t - now).max(0) / 3_600_000;
            println!("ended as abandoned in {} unless you cut over (--cutover {id}) or cancel it (--cancel {id})", if hours >= 48 { format!("{} days", hours / 24) } else { format!("{hours} hours") });
        }
        if let Some(w) = f["said"].as_str() {
            println!("{w}");
        }
        return Ok(());
    }
    if let Some(id) = cutover {
        let mut body = json!({});
        if let Some(t) = timeout {
            body["timeout_s"] = json!(t);
        }
        let out = api.post(&format!("{env}/data/copy/{}/cutover", enc(&id)), body).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            for step in out["steps"].as_array().into_iter().flatten() {
                println!("{} {}: {}", if step["ok"] == true { "ok    " } else { "failed" }, s(&step["step"]).replace('_', " "), said(&step["said"]));
            }
        }
        if out["ok"] != true {
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(id) = cancel {
        let out = api.call(reqwest::Method::DELETE, &format!("{env}/data/copy/{}{}", enc(&id), if forget { "?forget=1" } else { "" }), None).await?;
        if json_out {
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else if out["forgotten"] == true {
            println!("{id} is forgotten. {}", out["said"].as_str().unwrap_or_default());
        } else if out["ended"] == true {
            println!("{id} no longer follows its source: subscription dropped, the source's {}", said(&out["source"]));
        } else {
            for k in ["said", "subscription", "source"] {
                if let Some(v) = out[k].as_str().filter(|v| *v != "dropped") {
                    eprintln!("{v}");
                }
            }
        }
        if out["ended"] != true && out["said"].is_null() {
            std::process::exit(1);
        }
        return Ok(());
    }
    let mut body = json!({ "into_existing": into_existing });
    if let Some(l) = link {
        body["link"] = json!(l);
    }
    if keep_following {
        body["follow"] = json!(true);
    }
    if let Some(p) = publication {
        body["publication"] = json!(p);
    }
    match (from_url, from_var, from_secret) {
        (true, name, _) => {
            // From stdin into a sealed variable at once: from here on it's only named.
            let name = name.unwrap_or_else(|| "OLD_DATABASE_URL".to_string());
            let url = secret_from_stdin("the source's URL")?;
            api.call(reqwest::Method::PATCH, &format!("{env}/variables"), Some(json!({ "set": { name.as_str(): url }, "seal": [name] }))).await?;
            if !json_out {
                eprintln!("kept as the sealed variable {name} of {} (the app gets it at its next deploy; remove it once the data is in: roll apps vars -u {name})", target.env);
            }
            body["from_var"] = json!(name);
        }
        (false, Some(name), _) => body["from_var"] = json!(name),
        (false, None, Some(reference)) => body["from_secret_ref"] = json!(reference),
        (false, None, None) => bail!("say where the source's URL is: --from-var NAME (a variable of {}), --from-secret roll://… or --from-url (read from stdin)", target.env),
    }
    let job = api.post(&format!("{env}/data/copy"), body).await?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&job)?);
        return Ok(());
    }
    // It runs as a job: its output is the job's log, to its end.
    let id = s(&job["id"]);
    follow(api, &format!("{env}/jobs/{}/logs?follow=1", enc(&id))).await?;
    let done = api.get(&format!("{env}/jobs/{}", enc(&id))).await?;
    match done["exit_code"].as_i64() {
        Some(0) => Ok(()),
        Some(code) => std::process::exit(code.clamp(1, 255) as i32),
        None => bail!("the copy {}", s(&done["status"])),
    }
}

#[derive(Subcommand)]
pub enum SandboxCmd {
    /// An environment's sandboxes and when each ends.
    Ls {
        #[command(flatten)]
        target: Target,
    },
    /// Start one; prints its id.
    Create {
        #[command(flatten)]
        target: Target,
        /// A public image instead of the live deployment's (`python:3.13-slim`).
        #[arg(long)]
        image: Option<String>,
        /// Seconds it stays up (60–86400; default 600).
        #[arg(long)]
        ttl: Option<u32>,
        /// CPUs (0.25–4; default 0.5).
        #[arg(long)]
        cpu: Option<f64>,
        /// Memory in MB (256–8192; default 512).
        #[arg(long)]
        memory: Option<u32>,
        /// The live deployment's variables and files (default: none of them).
        #[arg(long)]
        variables: bool,
        /// On the environment's private network (default: one of its own, the internet only).
        #[arg(long)]
        private_network: bool,
    },
    /// Run a command in it: its output here, and its exit code as this command's.
    Exec {
        #[command(flatten)]
        target: Target,
        id: String,
        /// Seconds before it's killed (1–600; default 60).
        #[arg(long)]
        timeout: Option<u32>,
        #[arg(trailing_var_arg = true, required = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Copy one file to or from it (at most 1 MiB): `:` marks the sandbox's side
    /// (`roll apps sandbox cp sbx_… ./input.json :/tmp/input.json`).
    Cp {
        #[command(flatten)]
        target: Target,
        id: String,
        src: String,
        dst: String,
    },
    /// Stop and remove it now.
    Rm {
        #[command(flatten)]
        target: Target,
        id: String,
    },
}

async fn sandbox(api: &Api, json_out: bool, cmd: SandboxCmd) -> anyhow::Result<()> {
    let target = match &cmd {
        SandboxCmd::Ls { target } | SandboxCmd::Create { target, .. } | SandboxCmd::Exec { target, .. } | SandboxCmd::Cp { target, .. } | SandboxCmd::Rm { target, .. } => target,
    };
    let svc = service(api, target).await?;
    let base = format!("{}/sandboxes", env_path(&svc, &target.env));
    let v = match cmd {
        SandboxCmd::Ls { .. } => {
            let v = api.get(&base).await?;
            if !json_out {
                let now = chrono::Utc::now().timestamp_millis();
                for b in v.as_array().into_iter().flatten() {
                    let left = ago(b["expires_at"].as_i64().unwrap_or(now) - now);
                    let with = if b["variables"] == true { ", its variables" } else { "" };
                    println!("{}  {:<32} {} vCPU {} MB, network {}{with}, ends in {}", s(&b["id"]), s(&b["image"]), b["cpu"], b["memory_mb"], s(&b["network"]), left.trim_end_matches(" ago"));
                }
                return Ok(());
            }
            v
        }
        SandboxCmd::Create { image, ttl, cpu, memory, variables, private_network, .. } => {
            let mut body = json!({ "variables": variables, "network": if private_network { "environment" } else { "none" } });
            for (k, x) in [("image", image.map(Value::from)), ("ttl_s", ttl.map(Value::from)), ("cpu", cpu.map(Value::from)), ("memory_mb", memory.map(Value::from))] {
                if let Some(x) = x {
                    body[k] = x;
                }
            }
            let v = api.post(&base, body).await?;
            if !json_out {
                println!("{}", s(&v["id"]));
                return Ok(());
            }
            v
        }
        SandboxCmd::Exec { id, timeout, command, .. } => {
            let mut body = json!({ "command": command.join(" ") });
            if let Some(t) = timeout {
                body["timeout_s"] = json!(t);
            }
            let v = api.post(&format!("{base}/{}/exec", enc(&id)), body).await?;
            if !json_out {
                use std::io::Write;
                let _ = std::io::stdout().write_all(s(&v["stdout"]).as_bytes());
                let _ = std::io::stderr().write_all(s(&v["stderr"]).as_bytes());
                if v["truncated"] == true {
                    eprintln!("(more than 1 MiB of output: the rest was dropped)");
                }
                // A timeout is `timeout`'s 124, as a shell would say.
                let code = match v["exit_code"].as_i64() {
                    Some(c) => c as i32,
                    None => {
                        eprintln!("killed at its timeout");
                        124
                    }
                };
                if code != 0 {
                    std::process::exit(code);
                }
                return Ok(());
            }
            v
        }
        SandboxCmd::Cp { id, src, dst, .. } => {
            let url = |path: &str| format!("{}{base}/{}/files?path={}", api.base, enc(&id), enc(path));
            let auth = |req: reqwest::RequestBuilder| match &api.key {
                Some(k) => req.roll_auth(k),
                None => req,
            };
            let check = |res: reqwest::Response| async {
                if !res.status().is_success() {
                    let code = res.status();
                    let body: Value = res.json().await.unwrap_or(Value::Null);
                    bail!("{}", body["error"].as_str().map(str::to_string).unwrap_or_else(|| code.to_string()));
                }
                Ok(res)
            };
            match (src.strip_prefix(':'), dst.strip_prefix(':')) {
                (Some(remote), None) => {
                    let res = check(auth(api.http.get(url(remote))).send().await?).await?;
                    let bytes = res.bytes().await?;
                    std::fs::write(&dst, &bytes).with_context(|| format!("writing {dst}"))?;
                    json!({ "from": remote, "to": dst, "bytes": bytes.len() })
                }
                (None, Some(remote)) => {
                    let data = std::fs::read(&src).with_context(|| format!("reading {src}"))?;
                    anyhow::ensure!(data.len() <= 1 << 20, "{src} is more than 1 MiB");
                    let res = check(auth(api.http.put(url(remote))).header("content-type", "application/octet-stream").body(data).send().await?).await?;
                    res.json().await.unwrap_or(Value::Null)
                }
                _ => bail!("one side is the sandbox's, marked with `:` (roll apps sandbox cp sbx_… ./file :/tmp/file)"),
            }
        }
        SandboxCmd::Rm { id, .. } => {
            api.call(reqwest::Method::DELETE, &format!("{base}/{}", enc(&id)), None).await?;
            if !json_out {
                println!("removed {id}");
                return Ok(());
            }
            json!({ "removed": id })
        }
    };
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

pub async fn run(api: &Api, json_out: bool, cmd: AppsCmd) -> anyhow::Result<()> {
    let out = match cmd {
        AppsCmd::Sandbox { cmd } => return sandbox(api, json_out, cmd).await,
        AppsCmd::Data { cmd } => return data(api, json_out, cmd).await,
        AppsCmd::Transfer { cmd } => return transfer(api, json_out, cmd).await,
        AppsCmd::Function { file, name, project, env, detach } => return function(api, json_out, &file, name, project, &env, detach).await,
        AppsCmd::PrivateNetwork { target, secret, tailscale, login_server, route, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/private-network", env_path(&svc, &target.env));
            let v = if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?;
                json!({ "removed": true })
            } else if let Some(secret) = secret {
                let routes = route
                    .iter()
                    .map(|r| r.split_once('=').map(|(n, t)| json!({ "name": n, "target": t })).ok_or_else(|| anyhow::anyhow!("--route is NAME=HOST:PORT ({r})")))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let mut body = json!({ "secret": secret, "routes": routes, "kind": if tailscale { "tailscale" } else { "wireguard" } });
                if let Some(u) = login_server {
                    body["login_server"] = json!(u);
                }
                api.call(reqwest::Method::PUT, &path, Some(body)).await?
            } else {
                api.get(&path).await?
            };
            if !json_out {
                if v["removed"] == true {
                    println!("its private network is removed");
                } else {
                    println!("{} from {} ({})", if v["kind"] == "tailscale" { "Tailscale" } else { "WireGuard" }, s(&v["secret"]), s(&v["status"]));
                    for r in v["routes"].as_array().into_iter().flatten() {
                        println!("  {} → {}", s(&r["name"]), s(&r["target"]));
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::List { project } => {
            let path = match project {
                Some(p) => format!("/v1/apps/services?project={}", enc(&project_id(api, &p).await?)),
                None => "/v1/apps/services".into(),
            };
            let v = all_services(api, &path).await?;
            if !json_out {
                for svc in v.as_array().into_iter().flatten() {
                    print_service(svc);
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Show { target } => {
            let svc = service(api, &target).await?;
            if !json_out {
                print_service(&svc);
                let e = api.get(&env_path(&svc, &target.env)).await?;
                let kind = s(&svc["run"]["type"]);
                for i in e["instances"].as_array().into_iter().flatten() {
                    println!("    {}  {}  {} in flight", s(&i["id"]), state_word(&s(&i["state"]), &kind), s(&i["in_flight"]));
                }
                return Ok(());
            }
            svc
        }
        AppsCmd::Create { name, project, template, repo, git, git_username, branch, root, image, kind, port, schedule, timezone } => {
            let source = match (repo, git, image) {
                _ if template.is_some() => Value::Null,
                (Some(r), None, None) => json!({ "kind": "repo", "repo": r, "root": root }),
                (None, Some(u), None) => json!({ "kind": "git", "url": u, "root": root }),
                (None, None, Some(i)) => json!({ "kind": "image", "image": i }),
                (None, None, None) => json!({ "kind": "upload" }),
                _ => bail!("one of --repo, --git or --image"),
            };
            let mut run = serde_json::Map::new();
            if let Some(k) = kind {
                run.insert("type".into(), k.into());
            }
            if let Some(p) = port {
                run.insert("port".into(), p.into());
            }
            if let Some(tz) = timezone {
                run.insert("timezone".into(), tz.into());
            }
            if let Some(sch) = schedule {
                run.insert("schedule".into(), sch.into());
            }
            let project = project_id(api, &project).await?;
            let mut body = json!({ "name": name, "source": source, "run": run });
            if let Some(t) = template {
                body["template"] = json!(t);
            }
            if let Some(user) = git_username {
                body["git_login"] = json!({ "username": user, "password": secret_from_stdin("the token")? });
            }
            if let Some(b) = branch {
                body["branch"] = json!(b);
            }
            let v = make_service(api, &project, body).await?;
            if !json_out {
                print_service(&v);
                return Ok(());
            }
            v
        }
        AppsCmd::Set { target, name, repo, root, image, upload, builder, dockerfile, builder_image, run_image, stage, install, build_command, output, build_start, health_timeout, health_every, health_failures, health_command, alert_memory, alert_errors, alert_p95, alert_log, alert_log_count, alert_cpu, alert_metric, alert_anomaly, min, max, cpu, memory, port, start, pre_deploy, teardown, preview_seed, release_after, release_wait, health, schedule, timezone, kind, concurrency, suspend_after, sleep_after, timeout, retries, volume, watch, packages, build_timeout, build_size, submodules, submodule_repos, lfs, otel, rollout, rollout_step, rollout_errors, rollout_manual, rollout_checks, rollout_untested, overlap, h2c, health_grpc, scale, scale_queue, scale_redis, scale_due, public, drain, cpu_target, busy_cpu, memory_target, latency_target, oidc_audience, push, restart, restart_tries, restart_every, affinity, tcp, udp, rollback_on_crash, rebuild_on_base, block_on, queue, alert_capacity, alert_route, skew_protection, rollout_slo_burn, rollout_p95, floor, floor_timezone, set } => {
            let svc = service(api, &target).await?;
            // The service's rollout with what was given replaced (the API takes it whole).
            let rollout = if rollout.is_some() || rollout_step.is_some() || rollout_errors.is_some() || rollout_manual.is_some() || rollout_checks.is_some() || rollout_untested.is_some() || overlap.is_some() || rollout_slo_burn.is_some() || rollout_p95.is_some() {
                let mut r = svc["run"]["rollout"].as_object().cloned().unwrap_or_default();
                match rollout.as_deref() {
                    None => {}
                    Some("none") => {
                        r.insert("steps".into(), json!([]));
                    }
                    Some(v) => {
                        let steps = v.split(',').map(|p| p.trim().trim_end_matches('%').parse::<u8>()).collect::<Result<Vec<_>, _>>().map_err(|_| anyhow::anyhow!("--rollout is percents like 10,50, or none"))?;
                        r.insert("steps".into(), json!(steps));
                    }
                }
                if let Some(n) = rollout_step {
                    r.insert("step_s".into(), json!(n));
                }
                if let Some(n) = rollout_errors {
                    r.insert("error_pct".into(), json!(n));
                }
                if let Some(m) = rollout_manual {
                    r.insert("manual".into(), json!(m));
                }
                if let Some(c) = rollout_checks {
                    r.insert("checks".into(), json!(c));
                }
                if let Some(u) = rollout_untested {
                    r.insert("untested".into(), json!(u));
                }
                if let Some(o) = overlap {
                    r.insert("overlap".into(), json!(o));
                }
                // 0 is the setting's default: left out.
                if let Some(b) = rollout_slo_burn {
                    if b == 0.0 { r.remove("slo_burn") } else { r.insert("slo_burn".into(), json!(b)) };
                }
                if let Some(p) = rollout_p95 {
                    if p == 0 { r.remove("p95_pct") } else { r.insert("p95_pct".into(), json!(p)) };
                }
                Some(Value::Object(r))
            } else {
                None
            };
            let volume = match volume.as_deref() {
                None => None,
                Some("none") => Some(Value::Null),
                Some(v) => {
                    // `:shared` after it: every instance mounts it.
                    let (v, shared) = v.strip_suffix(":shared").map_or((v, false), |v| (v, true));
                    let (mount, size) = v.rsplit_once(':').ok_or_else(|| anyhow::anyhow!("--volume is <mount>:<size in GB>[:shared], like /data:5"))?;
                    let size: u32 = size.parse().map_err(|_| anyhow::anyhow!("--volume's size is a whole number of GB"))?;
                    let mut vol = json!({ "mount": mount, "size_gb": size });
                    if shared {
                        vol["shared"] = json!(true);
                    }
                    Some(vol)
                }
            };
            // `none` is a text setting's default (null in the PATCH).
            let text = |v: Option<String>| v.map(|v| if v == "none" { Value::Null } else { Value::from(v) });
            let mut body = serde_json::Map::new();
            if let Some(n) = name {
                body.insert("name".into(), json!(n));
            }
            if let Some(r) = repo {
                body.insert("source".into(), match root {
                    Some(root) => json!({ "kind": "repo", "repo": r, "root": root }),
                    None => json!({ "kind": "repo", "repo": r }),
                });
            } else if let Some(i) = image {
                body.insert("source".into(), json!({ "kind": "image", "image": i }));
            } else if upload {
                body.insert("source".into(), json!({ "kind": "upload" }));
            }
            let mut build = serde_json::Map::new();
            match watch.as_deref() {
                None => {}
                Some("none") => {
                    build.insert("watch".into(), Value::Null);
                }
                Some(w) => {
                    let paths: Vec<&str> = w.split(',').map(str::trim).filter(|p| !p.is_empty()).collect();
                    build.insert("watch".into(), json!(paths));
                }
            }
            if let Some(z) = &build_size {
                build.insert("size".into(), if z == "small" { Value::Null } else { json!(z) });
            }
            if let Some(on) = submodules {
                build.insert("submodules".into(), if on { json!(true) } else { Value::Null });
            }
            if let Some(r) = &submodule_repos {
                build.insert("submodule_repos".into(), if r == "none" { Value::Null } else { json!(r.split(',').map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>()) });
            }
            if let Some(on) = lfs {
                build.insert("lfs".into(), if on { json!(true) } else { Value::Null });
            }
            if let Some(on) = otel {
                build.insert("otel".into(), if on { json!(true) } else { Value::Null });
            }
            match build_timeout.as_deref() {
                None => {}
                Some("none") => {
                    build.insert("timeout_s".into(), Value::Null);
                }
                Some(t) => {
                    build.insert("timeout_s".into(), json!(t.parse::<u32>().map_err(|_| anyhow::anyhow!("--build-timeout is seconds, or none"))?));
                }
            }
            match packages.as_deref() {
                None => {}
                Some("none") => {
                    build.insert("packages".into(), Value::Null);
                }
                Some(p) => {
                    let names: Vec<&str> = p.split([',', ' ']).map(str::trim).filter(|n| !n.is_empty()).collect();
                    build.insert("packages".into(), json!(names));
                }
            }
            for (k, v) in [("builder", builder.map(Value::from)), ("dockerfile", text(dockerfile)), ("builder_image", text(builder_image)), ("run_image", text(run_image)), ("target", text(stage)), ("install", text(install)), ("build", text(build_command)), ("output", text(output)), ("start", text(build_start))] {
                if let Some(v) = v {
                    build.insert(k.into(), v);
                }
            }
            if !build.is_empty() {
                body.insert("build".into(), Value::Object(build));
            }
            // The service's alerts with what was given replaced (the API takes them whole).
            let alerts = if alert_memory.is_some() || alert_errors.is_some() || alert_p95.is_some() || alert_log.is_some() || alert_log_count.is_some() || alert_cpu.is_some() || !alert_metric.is_empty() || alert_anomaly.is_some() || alert_capacity.is_some() || !alert_route.is_empty() {
                let mut a = svc["run"]["alerts"].as_object().cloned().unwrap_or_default();
                if !alert_route.is_empty() {
                    let rules = alert_route.iter().filter(|r| *r != "none").map(|r| route_alert(r)).collect::<anyhow::Result<Vec<_>>>()?;
                    a.insert("routes".into(), Value::Array(rules));
                }
                if !alert_metric.is_empty() {
                    let rules = alert_metric.iter().filter(|r| *r != "none").map(|r| metric_alert(r)).collect::<anyhow::Result<Vec<_>>>()?;
                    a.insert("metrics".into(), Value::Array(rules));
                }
                for (k, v) in [("memory_pct", alert_memory.map(Value::from)), ("error_pct", alert_errors.map(Value::from)), ("p95_ms", alert_p95.map(Value::from)), ("log_count", alert_log_count.map(Value::from)), ("cpu_pct", alert_cpu.map(Value::from)), ("capacity_pct", alert_capacity.map(Value::from))] {
                    if let Some(v) = v {
                        a.insert(k.into(), v);
                    }
                }
                match alert_anomaly.as_deref() {
                    None => {}
                    Some("on") => {
                        a.insert("anomaly".into(), json!(true));
                    }
                    Some("off") => {
                        a.remove("anomaly");
                    }
                    Some(o) => anyhow::bail!("--alert-anomaly is on or off: {o}"),
                }
                match alert_log.as_deref() {
                    None => {}
                    Some("none") => {
                        a.remove("log_match");
                    }
                    Some(t) => {
                        a.insert("log_match".into(), json!(t));
                    }
                }
                Some(Value::Object(a))
            } else {
                None
            };
            let mut run = serde_json::Map::new();
            for (k, v) in [
                ("min_instances", min.map(Value::from)),
                ("max_instances", max.map(Value::from)),
                ("cpu", cpu.map(Value::from)),
                ("memory_mb", memory.map(Value::from)),
                ("port", port.map(Value::from)),
                ("start", text(start)),
                ("pre_deploy", text(pre_deploy)),
                ("teardown", text(teardown)),
                ("preview_seed", text(preview_seed)),
                ("release_after", text(release_after)),
                ("release_wait_s", release_wait.map(|n| if n == 0 { Value::Null } else { Value::from(n) })),
                ("health_path", text(health)),
                ("health_timeout_s", health_timeout.map(Value::from)),
                ("health_every_s", health_every.map(|n| if n == 0 { Value::Null } else { Value::from(n) })),
                ("health_failures", health_failures.map(|n| if n == 0 { Value::Null } else { Value::from(n) })),
                ("health_command", text(health_command)),
                ("alerts", alerts),
                ("schedule", schedule.map(Value::from)),
                ("timezone", timezone.map(Value::from)),
                ("type", kind.map(Value::from)),
                ("concurrency", concurrency.map(Value::from)),
                ("suspend_after_s", suspend_after.map(Value::from)),
                ("sleep_after_s", sleep_after.map(Value::from)),
                ("timeout_s", timeout.map(Value::from)),
                ("retries", retries.map(Value::from)),
                ("volume", volume),
                ("rollout", rollout),
                ("h2c", h2c.map(Value::from)),
                ("health_grpc", health_grpc.as_deref().map(|g| match g {
                    "none" => Value::Null,
                    "." => json!(""),
                    g => json!(g),
                })),
                ("public", public.map(Value::from)),
                ("drain_s", drain.map(|d| if d == 0 { Value::Null } else { Value::from(d) })),
                ("cpu_target", cpu_target.map(|t| if t == 0 { Value::Null } else { Value::from(t) })),
                ("busy_cpu", busy_cpu.map(|t| if t == 0 { Value::Null } else { Value::from(t) })),
                ("memory_target", memory_target.map(|t| if t == 0 { Value::Null } else { Value::from(t) })),
                ("latency_target_ms", latency_target.map(|t| if t == 0 { Value::Null } else { Value::from(t) })),
                ("oidc_audiences", match oidc_audience.as_slice() {
                    [] => None,
                    a if a.iter().any(|x| x == "none") => Some(Value::Null),
                    a => Some(json!(a)),
                }),
                ("push", push_rules(&push)?),
                ("restart", restart.map(Value::from)),
                ("restart_tries", restart_tries.map(Value::from)),
                ("restart_every_h", restart_every.map(|h| if h == 0 { Value::Null } else { Value::from(h) })),
                ("affinity", affinity.map(Value::from)),
                ("tcp", tcp.map(Value::from)),
                ("udp", udp.map(Value::from)),
                ("rollback_on_crash", rollback_on_crash.map(Value::from)),
                ("rebuild_on_base", rebuild_on_base.map(Value::from)),
                ("block_on", block_on.map(|b| if b == "none" { Value::Null } else { Value::from(b) })),
                ("queue_s", queue.map(|q| if q == 0 { Value::Null } else { Value::from(q) })),
                ("skew_protection", skew_protection.map(Value::from)),
                ("schedule_scale", match floor.as_slice() {
                    [] => None,
                    f if f.iter().any(|x| x == "none") => Some(json!([])),
                    f => Some(Value::Array(f.iter().map(|r| floor_rule(r, floor_timezone.as_deref())).collect::<anyhow::Result<Vec<_>>>()?)),
                }),
                ("scale", match scale.as_deref() {
                    None => None,
                    Some("none") => Some(Value::Null),
                    Some(v) => {
                        let mut parts = v.splitn(3, ':');
                        let (stream, group) = (parts.next().unwrap_or(""), parts.next().ok_or_else(|| anyhow::anyhow!("--scale is <stream>:<group>[:<per instance>]"))?);
                        let mut sc = json!({ "stream": stream, "group": group });
                        if let Some(p) = parts.next() {
                            sc["per_instance"] = json!(p.parse::<u64>().map_err(|_| anyhow::anyhow!("--scale's per instance is a number"))?);
                        }
                        Some(sc)
                    }
                }),
                ("scale", match scale_queue.as_deref() {
                    None => None,
                    Some("none") => Some(Value::Null),
                    Some(v) => Some(queue_scale(v)?),
                }),
                ("scale", match scale_redis.as_deref() {
                    None => None,
                    Some("none") => Some(Value::Null),
                    Some(v) => Some(redis_scale(v, scale_due)?),
                }),
            ] {
                if let Some(v) = v {
                    run.insert(k.into(), v);
                }
            }
            for s in &set {
                let (k, v) = s.split_once('=').ok_or_else(|| anyhow::anyhow!("--set is FIELD=JSON (--set 'sidecars=[{{\"name\":\"redis\",\"image\":\"redis:7\"}}]')"))?;
                let v: Value = serde_json::from_str(v).map_err(|e| anyhow::anyhow!("--set {k}: its value is JSON ({e}); a string is quoted: --set '{k}=\"…\"'"))?;
                run.insert(k.trim().to_string(), v);
            }
            if !run.is_empty() {
                body.insert("run".into(), Value::Object(run));
            }
            if body.is_empty() {
                bail!("nothing to change: see `roll apps set --help`");
            }
            api.call(reqwest::Method::PATCH, &format!("/v1/apps/services/{}", enc(&s(&svc["id"]))), Some(Value::Object(body))).await?
        }
        AppsCmd::Duplicate { name, target } => {
            let svc = service(api, &target).await?;
            let id = enc(&s(&svc["id"]));
            let prod = format!("/v1/apps/services/{id}/environments/production");
            let (vars, values, links) = (api.get(&format!("{prod}/variables")).await?, api.get(&format!("{prod}/variables/values")).await?, api.get(&format!("/v1/apps/services/{id}/links")).await?);
            // Its own variables (a reference's template as written); a sealed one is named, not copied.
            let (mut copied, mut sealed) = (serde_json::Map::new(), Vec::new());
            for v in vars["vars"].as_array().into_iter().flatten() {
                let (n, source) = (s(&v["name"]), s(&v["source"]));
                if source != "service" && source != "reference" {
                    continue;
                }
                if v["sealed"] == true {
                    sealed.push(n);
                } else if let Some(t) = v["reference"].as_str() {
                    copied.insert(n, json!(t));
                } else if let Some(x) = values.get(&n) {
                    copied.insert(n, x.clone());
                }
            }
            let links: Vec<Value> = links.as_array().into_iter().flatten().map(|l| json!({ "kind": l["kind"], "ref": l["ref"], "prefix": l["prefix"] })).collect();
            let mut body = json!({ "name": name, "source": svc["source"], "build": svc["build"], "run": svc["run"] });
            if !copied.is_empty() {
                body["variables"] = Value::Object(copied);
            }
            if !links.is_empty() {
                body["links"] = json!(links);
            }
            let made = make_service(api, &s(&svc["project"]), body).await?;
            if !json_out {
                println!("{}  {}", s(&made["id"]), s(&made["name"]));
                if !sealed.is_empty() {
                    eprintln!("set its sealed {} again: roll apps vars -s {} KEY=value --seal KEY", sealed.join(", "), s(&made["name"]));
                }
                return Ok(());
            }
            json!({ "service": made, "sealed": sealed })
        }
        AppsCmd::Use { service: key, project, clear } => {
            let dir = std::env::current_dir()?;
            if clear {
                // The link in effect: this directory's, or the parent's it was found in.
                match dir.ancestors().find(|d| d.join(LINK).is_file()) {
                    Some(at) => {
                        std::fs::remove_file(at.join(LINK))?;
                        if !json_out {
                            println!("forgot {}'s link", at.display());
                        }
                    }
                    None => eprintln!("nothing here is linked"),
                }
                return Ok(());
            }
            let svc = service(api, &Target { service: key, project, env: "production".into() }).await?;
            write_link(&dir, &json!({ "service": svc["id"], "project": svc["project"], "name": svc["name"] }))?;
            if !json_out {
                println!("linked {} to {} ({})", dir.display(), s(&svc["name"]), s(&svc["id"]));
                // `roll up` uploads: what deploys a repo or an image service is another command.
                match svc["source"]["kind"].as_str() {
                    Some("repo") => eprintln!("it deploys its repo's pushes; `roll deploy` deploys its branch's head now"),
                    Some("image") => eprintln!("it runs an image; `roll deploy --image <ref>` deploys another"),
                    _ => {}
                }
                return Ok(());
            }
            svc
        }
        AppsCmd::Dev { name, mut target, no_tunnels, keep_roll_credentials, allow, command } => {
            target.service = name.or(target.service);
            let svc = service(api, &target).await?;
            return dev(api, &svc, &target.env, no_tunnels, keep_roll_credentials, &allow, &command).await;
        }
        AppsCmd::Export { project, output, force } => {
            let project = match project {
                Some(p) => project_id(api, &p).await?,
                None => match find_link(&std::env::current_dir()?) {
                    Some(l) => s(&l["project"]),
                    None => bail!("which project? pass --project, or run it in a directory linked to one of its services"),
                },
            };
            // The databases' names from their products (roll apps keeps their ids).
            let mut names = serde_json::Map::new();
            for (kind, path) in [("postgres", "/v1/projects"), ("redis", "/v1/redis/databases")] {
                for d in api.get(path).await.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default() {
                    names.insert(format!("{kind}:{}", s(&d["id"])), d["name"].clone());
                }
            }
            let out = api.post(&format!("/v1/apps/projects/{}/export", enc(&project)), json!({ "databases": names })).await?;
            let text = s(&out["roll_toml"]);
            match output {
                Some(path) => {
                    anyhow::ensure!(force || !path.exists(), "{} exists: --force writes over it", path.display());
                    std::fs::write(&path, &text)?;
                    eprintln!("wrote {}", path.display());
                }
                None if json_out => println!("{}", serde_json::to_string_pretty(&out)?),
                None => print!("{text}"),
            }
            return Ok(());
        }
        AppsCmd::Delete { target, yes } => {
            // A name that's only a deleted service's: delete it for good.
            let (svc, gone) = match service(api, &target).await {
                Ok(svc) => (svc, false),
                Err(e) => match deleted_service(api, &target).await {
                    Ok(Some(d)) => (d, true),
                    _ => return Err(e),
                },
            };
            let what = if gone {
                "the deleted service's environments, deployments, images and volume, for good"
            } else {
                "every environment of the service (it stops; `roll apps restore` brings it back within 48 hours)"
            };
            confirm(yes, &s(&svc["name"]), what)?;
            let answer = api.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{}", enc(&s(&svc["id"]))), None).await?;
            // For good: a roll secrets folder the caller may not delete stays, and why.
            for k in answer["secrets"]["kept"].as_array().into_iter().flatten() {
                eprintln!("kept /services/{} in {}: {}", s(&svc["id"]), s(&k["environment"]), s(&k["kept"]));
            }
            json!({ "deleted": svc["id"], "for_good": gone, "secrets": answer["secrets"] })
        }
        AppsCmd::Restore { target, list: true } => {
            let path = match &target.project {
                Some(p) => format!("/v1/apps/services?deleted=true&project={}", enc(&project_id(api, p).await?)),
                None => "/v1/apps/services?deleted=true".into(),
            };
            let all = api.get(&path).await?;
            if !json_out {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
                for d in all.as_array().into_iter().flatten() {
                    let left = (d["purge_at"].as_i64().unwrap_or(0) - now).max(0) / 60_000;
                    println!("{}  {}  gone for good in {}h{:02}m", s(&d["id"]), s(&d["name"]), left / 60, left % 60);
                }
                return Ok(());
            }
            all
        }
        AppsCmd::Move { target, to } => {
            let svc = service(api, &target).await?;
            let project = project_id(api, &to).await?;
            api.post(&format!("/v1/apps/services/{}/move", enc(&s(&svc["id"]))), json!({ "project": project })).await?
        }
        AppsCmd::Restore { target, list: false } => {
            let Some(d) = deleted_service(api, &target).await? else {
                bail!("no deleted service named {} (`roll apps restore --list` lists them)", target.service.as_deref().unwrap_or("that"));
            };
            api.post(&format!("/v1/apps/services/{}/restore", enc(&s(&d["id"]))), json!({})).await?
        }
        AppsCmd::Deploys { target, pin, unpin, .. } if pin.is_some() || unpin.is_some() => {
            let svc = service(api, &target).await?;
            let (dep, on) = match (pin, unpin) {
                (Some(d), _) => (d, true),
                (None, d) => (d.unwrap_or_default(), false),
            };
            let path = format!("{}/deploys/{}/pin", env_path(&svc, &target.env), enc(&dep));
            let d = if on { api.post(&path, json!({})).await? } else { api.call(reqwest::Method::DELETE, &path, None).await? };
            if !json_out {
                println!("{dep} {}", if on { "pinned: never pruned, always one rollback away" } else { "unpinned: pruned as the kept deployments are" });
                return Ok(());
            }
            d
        }
        AppsCmd::Deploys { target, sbom: Some(dep), output, .. } => {
            let svc = service(api, &target).await?;
            let b = api.get(&format!("{}/deploys/{}/sbom", env_path(&svc, &target.env), enc(&dep))).await?;
            let text = serde_json::to_string_pretty(&b)?;
            match output {
                Some(p) => {
                    std::fs::write(&p, text + "\n").with_context(|| format!("{}", p.display()))?;
                    eprintln!("wrote {} ({} components)", p.display(), b["components"].as_array().map_or(0, Vec::len));
                }
                None => println!("{text}"),
            }
            return Ok(());
        }
        AppsCmd::Deploys { target, source, build_output, path: file, output, .. } if source.is_some() || build_output.is_some() => {
            let svc = service(api, &target).await?;
            let (dep, what) = match (source, build_output) {
                (Some(d), _) => (d, "source"),
                (_, Some(d)) => (d, "output"),
                _ => unreachable!("the arm's guard"),
            };
            let base = format!("{}/deploys/{}/{what}", env_path(&svc, &target.env), enc(&dep));
            let Some(file) = file else {
                anyhow::ensure!(output.is_none(), "--out writes one file: name it with --path");
                let v = api.get(&base).await?;
                if !json_out {
                    for f in v["files"].as_array().into_iter().flatten() {
                        let link = f["link"].as_str().map(|l| format!(" -> {l}")).unwrap_or_default();
                        println!("{:>10}  {}{link}", f["bytes"].as_u64().unwrap_or(0), s(&f["path"]));
                    }
                    if v["truncated"] == true {
                        eprintln!("(more files than one answer lists)");
                    }
                    if let Some(n) = v["hidden"].as_u64().filter(|n| *n > 0) {
                        eprintln!("({n} not shown: named as a secret's)");
                    }
                    return Ok(());
                }
                println!("{}", serde_json::to_string_pretty(&v)?);
                return Ok(());
            };
            let v = api.get(&format!("{base}?path={}", enc(&file))).await?;
            // The API reads text back (UTF-8, at most 1 MiB): anything else it only sizes.
            let Some(text) = v["text"].as_str() else {
                bail!("{file} is {} bytes and binary or over 1 MiB: roll reads back text only", v["bytes"].as_u64().unwrap_or(0));
            };
            match output {
                Some(p) => {
                    std::fs::write(&p, text).with_context(|| format!("can't write {}", p.display()))?;
                    eprintln!("wrote {} ({} bytes)", p.display(), text.len());
                }
                None => print!("{text}"),
            }
            return Ok(());
        }
        AppsCmd::Checks { target, screenshot, trace, out } => {
            let svc = service(api, &target).await?;
            let base = env_path(&svc, &target.env);
            if let Some(check) = &screenshot {
                save_binary(api, &format!("{base}/checks/{}/screenshot", enc(check)), out.as_deref(), "a screenshot").await?;
                return Ok(());
            }
            if let Some(check) = &trace {
                save_binary(api, &format!("{base}/checks/{}/trace", enc(check)), out.as_deref(), "a trace").await?;
                return Ok(());
            }
            anyhow::ensure!(out.is_none(), "--out goes with --screenshot or --trace");
            let env = api.get(&base).await?;
            let states = env["check_states"].clone();
            if !json_out {
                for c in states.as_array().into_iter().flatten() {
                    let state = match c["up"].as_bool() {
                        None => "not tried",
                        Some(false) => "down",
                        Some(true) if c["slow"] == true => "slow",
                        Some(true) => "up",
                    };
                    let took = c["ms"].as_u64().map(|ms| format!("{ms} ms")).unwrap_or_default();
                    let error = c["error"].as_str().map(|e| format!("  {e}")).unwrap_or_default();
                    // A browser check's last failure is kept: say how to read it.
                    let kept = if c["failure_at"].is_i64() { "  (a failure is kept: --screenshot, --trace)" } else { "" };
                    println!("{:<24} {state:<10} {took:>8}{error}{kept}", s(&c["name"]));
                }
                return Ok(());
            }
            if states.is_null() { json!([]) } else { states }
        }
        AppsCmd::Slo { target } => {
            let svc = service(api, &target).await?;
            let r = api.get(&format!("{}/slo", env_path(&svc, &target.env))).await?;
            if !json_out {
                if r["slo"].is_null() {
                    println!("no objective: set one with `roll apps set` (run.slo) or roll.toml [app.run.slo]");
                    return Ok(());
                }
                let burning = r["burning"].as_object().map(|b| format!(": its {} budget is burning {}× as fast as it lasts ({})", s(&b["indicator"]), b["burn_rate"], s(&b["window"]))).unwrap_or_default();
                println!("objective {}% over {} days{burning}", r["slo"]["objective"], r["slo"]["window_days"]);
                for k in ["availability", "latency"] {
                    let i = &r[k];
                    if i.is_object() {
                        let pct = |v: &Value| v.as_f64().map(|f| format!("{f:.3}%")).unwrap_or_else(|| "-".into());
                        let left = i["budget_left"].as_f64().map(|f| format!("{:.0}%", f * 100.0)).unwrap_or_else(|| "-".into());
                        println!("{k:<13} {} met ({} of {} failed), budget left {left}", pct(&i["sli"]), i["bad"], i["total"]);
                    }
                }
                return Ok(());
            }
            r
        }
        AppsCmd::Forms { target, form, limit, delete } => {
            let svc = service(api, &target).await?;
            let base = format!("{}/forms", env_path(&svc, &target.env));
            match (form, delete) {
                (Some(f), Some(sub)) => {
                    api.call(reqwest::Method::DELETE, &format!("{base}/{}/submissions/{}", enc(&f), enc(&sub)), None).await?;
                    json!({ "deleted": sub })
                }
                (Some(f), None) => {
                    let q = limit.map(|l| format!("?limit={l}")).unwrap_or_default();
                    let subs = api.get(&format!("{base}/{}/submissions{q}", enc(&f))).await?;
                    if !json_out {
                        for x in subs.as_array().into_iter().flatten() {
                            let fields: Vec<String> = x["fields"].as_array().into_iter().flatten().map(|f| format!("{}={}", s(&f["name"]), s(&f["value"]))).collect();
                            println!("{}  {}  {}", s(&x["id"]), x["created_at"], fields.join("  "));
                        }
                        return Ok(());
                    }
                    subs
                }
                (None, _) => {
                    let forms = api.get(&base).await?;
                    if !json_out {
                        for x in forms.as_array().into_iter().flatten() {
                            println!("{:<24} {:>6} submissions", s(&x["name"]), x["submissions"]);
                        }
                        return Ok(());
                    }
                    forms
                }
            }
        }
        AppsCmd::PreviewDomain { target, set, verify, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/preview-domain", enc(&s(&svc["project"])));
            let d = if let Some(h) = set {
                api.post(&path, json!({ "hostname": h })).await?
            } else if verify {
                api.post(&format!("{path}/verify"), json!({})).await?
            } else if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?;
                json!({ "removed": true })
            } else {
                api.get(&path).await?
            };
            if !json_out && d.get("hostname").is_some() {
                println!("{} {}{}", s(&d["hostname"]), s(&d["status"]), d["target"].as_str().map(|t| format!(" (CNAME to {t})")).unwrap_or_default());
                return Ok(());
            }
            d
        }
        AppsCmd::Deploys { target, explain: Some(dep), again, .. } => {
            let svc = service(api, &target).await?;
            let q = if again { "?again=1" } else { "" };
            let e = api.post(&format!("{}/deploys/{}/explain{q}", env_path(&svc, &target.env), enc(&dep)), json!({})).await?;
            if !json_out {
                println!("{}\n\n{}", s(&e["summary"]), s(&e["cause"]));
                for (i, step) in e["steps"].as_array().into_iter().flatten().enumerate() {
                    println!("{}. {}", i + 1, s(step));
                }
                println!("\n({}, {} confidence)", s(&e["model"]), s(&e["confidence"]));
                return Ok(());
            }
            e
        }
        AppsCmd::Deploys { target, vulnerabilities: Some(dep), severity, .. } => {
            let svc = service(api, &target).await?;
            let q = severity.map(|s| format!("?severity={s}")).unwrap_or_default();
            let v = api.get(&format!("{}/deploys/{}/vulnerabilities{q}", env_path(&svc, &target.env), enc(&dep))).await?;
            if !json_out {
                let sc = &v["scan"];
                if sc.is_null() {
                    println!("not scanned (this node's builder doesn't scan, or the scan hasn't finished)");
                    return Ok(());
                }
                if let Some(e) = sc["error"].as_str() {
                    println!("the scan didn't finish: {e}");
                    return Ok(());
                }
                println!("{} critical, {} high, {} medium, {} low ({} with a fix; {})", sc["critical"], sc["high"], sc["medium"], sc["low"], sc["fixable"], s(&sc["scanner"]));
                for x in v["vulnerabilities"].as_array().into_iter().flatten() {
                    let fix = x["fixed"].as_str().map(|f| format!(" -> {f}")).unwrap_or_else(|| " (no fix yet)".into());
                    println!("{:<9} {:<20} {} {}{fix}  [{}]", s(&x["severity"]), s(&x["id"]), s(&x["package"]), s(&x["installed"]), s(&x["target"]));
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Deploys { target, commits: Some(dep), .. } => {
            let svc = service(api, &target).await?;
            let c = api.get(&format!("{}/deploys/{}/commits", env_path(&svc, &target.env), enc(&dep))).await?;
            if !json_out {
                let Some(list) = c["commits"].as_array() else {
                    println!("nothing to compare it with (not a repo deployment, or the first one live)");
                    return Ok(());
                };
                if let Some(since) = c["since"].as_object() {
                    let rev = since.get("revision").and_then(Value::as_str).unwrap_or("");
                    println!("since {} ({})", since.get("id").and_then(Value::as_str).unwrap_or(""), &rev[..rev.len().min(8)]);
                }
                for x in list {
                    let sha = s(&x["sha"]);
                    println!("{}  {}  ({})", &sha[..sha.len().min(8)], s(&x["summary"]), s(&x["author"]));
                }
                if c["complete"] != true {
                    eprintln!("not every commit: more than {}, or the one before isn't in its history (a rollback, another branch)", list.len());
                }
                return Ok(());
            }
            c
        }
        AppsCmd::Push { target } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/push", env_path(&svc, &target.env))).await?;
            if !json_out {
                let rules = v.as_array().cloned().unwrap_or_default();
                if rules.is_empty() {
                    println!("no stream is pushed to {} (run.push)", target.env);
                }
                for r in rules {
                    let head = format!("{} -> {}", s(&r["topic"]), s(&r["path"]));
                    if let Some(off) = r["off"].as_str() {
                        println!("{head}: off, {off}");
                        continue;
                    }
                    let lag = r["lag"].as_u64().map(|l| format!("{l} behind, ")).unwrap_or_default();
                    println!("{head}: {lag}{} delivered, {} dead-lettered", r["delivered"], r["dead_lettered"]);
                    if let Some(e) = r["last_error"].as_str() {
                        println!("  failing: {e}");
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Pending { target } => {
            let svc = service(api, &target).await?;
            let base = env_path(&svc, &target.env);
            let v = api.get(&format!("{base}/pending")).await?;
            if !json_out {
                let mut any = false;
                match v["variables"].as_object() {
                    Some(vars) => {
                        for (k, sign) in [("added", "+"), ("removed", "-"), ("changed", "~")] {
                            for n in vars.get(k).and_then(Value::as_array).into_iter().flatten() {
                                println!("{sign} {}", n.as_str().unwrap_or(""));
                                any = true;
                            }
                        }
                    }
                    None => println!("variables: nothing kept at the live deployment to compare with"),
                }
                for f in v["run"].as_array().into_iter().flatten() {
                    println!("~ run.{}", f.as_str().unwrap_or(""));
                    any = true;
                }
                if v["secrets"] == true {
                    println!("~ the project's secrets");
                    any = true;
                }
                if !any {
                    // Links move it too, unnamed.
                    let e = api.get(&base).await?;
                    println!("{}", if e["needs_deploy"] == true { "a link changed: the next deploy picks it up" } else { "nothing: the next deploy runs what's live" });
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Cp { target, src, dst, instance } => {
            let svc = service(api, &target).await?;
            let inst = instance.map(|i| format!("&instance={}", enc(&i))).unwrap_or_default();
            let url = |path: &str| format!("{}{}/files?path={}{inst}", api.base, env_path(&svc, &target.env), enc(path));
            let send = |req: reqwest::RequestBuilder| async {
                let req = match &api.key {
                    Some(k) => req.roll_auth(k),
                    None => req,
                };
                let res = req.send().await?;
                if !res.status().is_success() {
                    let code = res.status();
                    let body: Value = res.json().await.unwrap_or(Value::Null);
                    bail!("{}", body["error"].as_str().map(str::to_string).unwrap_or_else(|| code.to_string()));
                }
                Ok(res)
            };
            let (out, there) = match (src.strip_prefix(':'), dst.strip_prefix(':')) {
                (Some(remote), None) => {
                    let mut res = send(api.http.get(url(remote))).await?;
                    let from = res.headers().get("x-roll-instance").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                    // Read as it comes, bounded: a whole filesystem asked for stops at 1 GiB.
                    let mut bytes = Vec::new();
                    while let Some(chunk) = res.chunk().await? {
                        anyhow::ensure!(bytes.len() + chunk.len() <= 1 << 30, "{remote} is more than 1 GiB as a tar: copy something smaller");
                        bytes.extend_from_slice(&chunk);
                    }
                    let here = untar_to(&bytes, &dst)?;
                    (format!("{from}:{remote} → {}", here.display()), json!({ "instance": from, "from": remote, "to": here }))
                }
                (None, Some(remote)) => {
                    let local = PathBuf::from(&src);
                    let body = tar_of(&src)?;
                    let res = send(api.http.put(url(remote)).header("content-type", "application/x-tar").body(body)).await?;
                    let v: Value = res.json().await.unwrap_or(Value::Null);
                    (format!("{} → {}:{remote}", local.display(), s(&v["instance"])), v)
                }
                _ => bail!("one side is the instance's, marked with `:` (roll apps cp ./file :/data/ or roll apps cp :/data/file .)"),
            };
            if !json_out {
                println!("{out}");
                return Ok(());
            }
            there
        }
        AppsCmd::Open { target, print } => {
            let svc = service(api, &target).await?;
            let e = api.get(&env_path(&svc, &target.env)).await?;
            let Some(url) = e["url"].as_str().map(str::to_string) else { bail!("{} has no address in {} (a worker or a cron)", s(&svc["name"]), target.env) };
            // Only a web address goes to the opener (never a file, another scheme or a flag).
            anyhow::ensure!(url.starts_with("https://") || url.starts_with("http://"), "the API answered an address that isn't http(s): {url}");
            if !print {
                let opener = if cfg!(target_os = "macos") { "open" } else if cfg!(windows) { "explorer" } else { "xdg-open" };
                if std::process::Command::new(opener).arg(&url).status().is_err() {
                    eprintln!("couldn't start {opener}: open it yourself");
                }
            }
            if !json_out {
                println!("{url}");
                return Ok(());
            }
            json!({ "url": url })
        }
        AppsCmd::Deploys { target, commits: None, status, actor, search, every_env, path, output, .. } => {
            anyhow::ensure!(path.is_none() && output.is_none(), "--path and --out go with --source or --build-output (--out with --sbom too)");
            let svc = service(api, &target).await?;
            let q: Vec<String> = [("status", status), ("actor", actor), ("q", search)].into_iter().filter_map(|(k, v)| v.map(|v| format!("{k}={}", enc(&v)))).collect();
            let qs = if q.is_empty() { String::new() } else { format!("?{}", q.join("&")) };
            let path = if every_env { format!("/v1/apps/services/{}/deploys{qs}", enc(&s(&svc["id"]))) } else { format!("{}/deploys{qs}", env_path(&svc, &target.env)) };
            let v = api.get(&path).await?;
            if !json_out {
                for d in v.as_array().into_iter().flatten() {
                    let rev = d["revision"].as_str().map(|r| &r[..r.len().min(8)]).unwrap_or("-").to_string();
                    let by = d["actor"].as_str().map(|a| format!("  ({})", a.strip_prefix("git:").unwrap_or(a))).unwrap_or_default();
                    // A pruned one is history only (its image is gone): nothing to roll back to.
                    let status = if d["pruned_at"].is_i64() { "pruned".to_string() } else { s(&d["status"]) };
                    let age = d["created_at"].as_i64().map(|t| ago(chrono::Utc::now().timestamp_millis() - t)).unwrap_or_default();
                    // Its scan's worst, when it has any.
                    let vulns = match (d["vulnerabilities"]["critical"].as_u64(), d["vulnerabilities"]["high"].as_u64()) {
                        (Some(c), Some(h)) if c + h > 0 => format!("  [{c} critical, {h} high]"),
                        _ => String::new(),
                    };
                    println!("{}  {status:<10} {:<8} {rev:<8} {age:>8}  {}{by}{vulns}", s(&d["id"]), s(&d["trigger"]), s(&d["message"]));
                    if let Some(f) = d["fix"].as_str() {
                        println!("    fix: {f}");
                    }
                    if d["release"]["state"] == "waiting" {
                        println!("    waiting for {}'s release ({})", s(&d["release"]["leader_name"]), s(&d["release"]["leader"]));
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Jobs { target, logs, follow, cancel, schedule, at, command, path, oidc, tz, unschedule } => {
            let svc = service(api, &target).await?;
            let base = format!("{}/jobs", env_path(&svc, &target.env));
            let mut schedules: Vec<Value> = svc["run"]["schedules"].as_array().cloned().unwrap_or_default();
            if schedule.is_some() || unschedule.is_some() {
                if let Some(name) = &unschedule {
                    let before = schedules.len();
                    schedules.retain(|x| x["name"] != name.as_str());
                    anyhow::ensure!(schedules.len() < before, "{} has no schedule {name}", s(&svc["name"]));
                }
                if let Some(name) = schedule {
                    schedules.retain(|x| x["name"] != name.as_str());
                    let mut one = match &path {
                        Some(p) => json!({ "name": name, "schedule": at, "path": p }),
                        None => json!({ "name": name, "schedule": at, "command": command }),
                    };
                    if oidc {
                        one["auth"] = json!("oidc");
                    }
                    if let Some(z) = tz {
                        one["timezone"] = json!(z);
                    }
                    schedules.push(one);
                }
                let v = api.call(reqwest::Method::PATCH, &format!("/v1/apps/services/{}", enc(&s(&svc["id"]))), Some(json!({ "run": { "schedules": schedules } }))).await?;
                if !json_out {
                    for x in v["run"]["schedules"].as_array().into_iter().flatten() {
                        let what = x["path"].as_str().map(|p| format!("GET {p}")).unwrap_or_else(|| s(&x["command"]));
                        println!("{:<16} {:<16} {what}", s(&x["name"]), s(&x["schedule"]));
                    }
                    return Ok(());
                }
                v["run"]["schedules"].clone()
            } else if let Some(job) = cancel {
                api.post(&format!("{base}/{}/cancel", enc(&job)), json!({})).await?
            } else if let Some(job) = logs {
                let path = format!("{base}/{}/logs", enc(&job));
                if follow {
                    return follow_matching(api, &format!("{path}?follow=1&tail=2000"), None).await;
                }
                let lines = api.get(&format!("{path}?tail=2000")).await?;
                if !json_out {
                    for l in lines.as_array().into_iter().flatten() {
                        print_line(l);
                    }
                    return Ok(());
                }
                lines
            } else {
                let v = api.get(&base).await?;
                if !json_out {
                    let states = if schedules.is_empty() { Value::Null } else { api.get(&env_path(&svc, &target.env)).await.map(|e| e["schedules"].clone()).unwrap_or(Value::Null) };
                    for x in &schedules {
                        let zone = x["timezone"].as_str().map(|z| format!(" ({z})")).unwrap_or_default();
                        let st = states.as_array().and_then(|a| a.iter().find(|st| st["name"] == x["name"]));
                        let next = st.and_then(|st| st["next_run_at"].as_i64()).map(|t| format!(", next in {}", ago(t - chrono::Utc::now().timestamp_millis()).trim_end_matches(" ago"))).unwrap_or_default();
                        let last = st.and_then(|st| st["last"]["status"].as_str()).map(|l| format!(", last {l}")).unwrap_or_default();
                        println!("on a schedule: {} at {}{zone}{next}{last}: {}", s(&x["name"]), s(&x["schedule"]), s(&x["command"]));
                    }
                    for j in v.as_array().into_iter().flatten() {
                        let at = j["started_at"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
                        let code = j["exit_code"].as_i64().map(|c| format!("exit {c}")).unwrap_or_default();
                        println!("{}  {:<10} {at}  {code:<8} {}", s(&j["id"]), s(&j["status"]), s(&j["command"]));
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Plan { dir, target, repo, root, revision, dockerfile } => {
            // A repo's tree is roll's to read; anything else is this machine's.
            let remote = match (&dir, repo) {
                (Some(_), _) => None,
                (None, Some(r)) => Some((r, root.clone())),
                (None, None) if target.service.is_none() && find_link(&std::env::current_dir()?).is_none() => None,
                (None, None) => {
                    let svc = service(api, &target).await?;
                    match svc["source"]["kind"].as_str() {
                        Some("repo") => Some((s(&svc["source"]["repo"]), root.clone().or_else(|| svc["source"]["root"].as_str().map(str::to_string)))),
                        _ => None,
                    }
                }
            };
            let plan = match remote {
                Some((repo, root)) => {
                    let mut req = json!({ "repo": repo });
                    if let Some(r) = root {
                        req["root"] = json!(r);
                    }
                    if let Some(r) = revision {
                        req["revision"] = json!(r);
                    }
                    api.post("/v1/apps/plan", req).await?
                }
                None => {
                    let mut at = dir.unwrap_or(std::env::current_dir()?);
                    if let Some(r) = root {
                        at = at.join(r);
                    }
                    serde_json::to_value(local_plan(&at, &target.env)?)?
                }
            };
            if !json_out {
                let framework = plan["framework"].as_str().map(|f| format!(" ({f})")).unwrap_or_default();
                println!("{}{framework}{}", s(&plan["provider"]), plan["language_version"].as_str().map(|v| format!("  {v}")).unwrap_or_default());
                for k in ["install", "build", "start", "release"] {
                    if let Some(c) = plan[k].as_str() {
                        println!("  {k:<8} {c}");
                    }
                }
                println!("  port     {}", plan["port"]);
                for n in plan["notes"].as_array().into_iter().flatten() {
                    println!("  · {}", s(n));
                }
                if dockerfile {
                    println!("\n{}", s(&plan["dockerfile"]));
                }
                return Ok(());
            }
            plan
        }
        AppsCmd::Runs { target, now, logs, follow, cancel } => {
            let svc = service(api, &target).await?;
            let base = format!("{}/runs", env_path(&svc, &target.env));
            if now {
                api.post(&base, json!({})).await?
            } else if let Some(run) = cancel {
                api.post(&format!("{base}/{}/cancel", enc(&run)), json!({})).await?
            } else if let Some(run) = logs {
                let path = format!("{base}/{}/logs", enc(&run));
                if follow {
                    return follow_matching(api, &format!("{path}?follow=1&tail=2000"), None).await;
                }
                let lines = api.get(&format!("{path}?tail=2000")).await?;
                if !json_out {
                    for l in lines.as_array().into_iter().flatten() {
                        print_line(l);
                    }
                    return Ok(());
                }
                lines
            } else {
                let v = api.get(&base).await?;
                if !json_out {
                    for r in v.as_array().into_iter().flatten() {
                        let at = r["started_at"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
                        let took = match (r["started_at"].as_i64(), r["finished_at"].as_i64()) {
                            (Some(a), Some(b)) => format!("{} s", ((b - a) / 1000).max(1)),
                            _ => "-".into(),
                        };
                        let code = r["exit_code"].as_i64().map(|c| format!("exit {c}")).unwrap_or_default();
                        let attempt = r["attempt"].as_u64().filter(|a| *a > 1).map(|a| format!("  try {a}")).unwrap_or_default();
                        println!("{}  {:<10} {at}  {took:<6} {code}{attempt}", s(&r["id"]), s(&r["status"]));
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Ssh { target, instance, native: true } => {
            let svc = service(api, &target).await?;
            let info = api.get("/v1/apps/ssh").await?;
            let (Some(host), Some(port)) = (info["host"].as_str(), info["port"].as_u64()) else {
                bail!("this roll has no SSH listener (ROLL_APPS_SSH_LISTEN): `roll apps ssh` opens a shell through the API instead");
            };
            // The service's id and the environment: a name that never changes (a slug does).
            let user = [Some(s(&svc["id"])), Some(target.env.clone()), instance].into_iter().flatten().collect::<Vec<_>>().join(".");
            let port = if port == 22 { String::new() } else { format!("-p {port} ") };
            println!("ssh {port}{user}@{host}");
            eprintln!("Its host key is {} (`roll apps ssh-keyscan >> ~/.ssh/known_hosts` pins it); add your public key on your account page first.", s(&info["fingerprint"]));
            return Ok(());
        }
        AppsCmd::SshKeySign { nonce, key } => return ssh_key_sign(&nonce, key),
        AppsCmd::Health => {
            let h = api.get("/v1/apps/health").await?;
            match h["resealed"].as_str() {
                Some("all") => println!("resealed: all (under key {}): ROLL_SECRET_KEY_PREVIOUS isn't needed by roll apps", s(&h["key"])),
                _ => println!("resealed: {} so far under key {}, {} no key opens: keep ROLL_SECRET_KEY_PREVIOUS", h["resealed"], s(&h["key"]), h["unopened"]),
            }
            return Ok(());
        }
        AppsCmd::Regions => {
            let v = api.get("/v1/apps/regions").await?;
            if json_out {
                v
            } else {
                println!("{:<16} {:<24} {:<8} AVAILABLE", "REGION", "NAME", "DEFAULT");
                for r in v.as_array().into_iter().flatten() {
                    println!("{:<16} {:<24} {:<8} {}", s(&r["id"]), s(&r["name"]), if r["default"] == true { "yes" } else { "" }, if r["available"] == true { "yes" } else { "no" });
                }
                return Ok(());
            }
        }
        AppsCmd::EgressIps => {
            let v = api.get("/v1/apps/egress-ips").await?;
            if json_out {
                v
            } else {
                let ips = v["ips"].as_array().cloned().unwrap_or_default();
                if ips.is_empty() {
                    println!("{}", v["note"].as_str().unwrap_or("no outbound addresses are named here"));
                }
                for ip in &ips {
                    println!("{:<40} {:<5} {}", s(&ip["address"]), s(&ip["family"]), s(&ip["region"]));
                }
                if !ips.is_empty() {
                    eprintln!("{}", if v["stable"] == true { "stable: a change is announced (apps.egress_ips.changed)" } else { "not promised to stay" });
                }
                return Ok(());
            }
        }
        AppsCmd::SshKeyscan => {
            let info = api.get("/v1/apps/ssh").await?;
            let Some(line) = info["known_hosts"].as_str() else { bail!("this roll has no SSH listener (ROLL_APPS_SSH_LISTEN)") };
            println!("{line}");
            return Ok(());
        }
        AppsCmd::Ssh { target, instance, native: false } => {
            let svc = service(api, &target).await?;
            let query = instance.map(|i| format!("&instance={}", enc(&i))).unwrap_or_default();
            return ssh(api, &env_path(&svc, &target.env), &query).await;
        }
        AppsCmd::Proxy { target, local_port, port: other } => {
            let svc = service(api, &target).await?;
            let port = other.unwrap_or(svc["run"]["port"].as_u64().unwrap_or(8080) as u16);
            return proxy(api, &env_path(&svc, &target.env), &format!("{}/{}", s(&svc["name"]), target.env), port, local_port.unwrap_or(port), other.is_some()).await;
        }
        AppsCmd::Run { target, interactive: true, cpu, memory, command, deployment, .. } => {
            let svc = service(api, &target).await?;
            let mut query = "&console=true".to_string();
            if let Some(d) = deployment {
                query.push_str(&format!("&deployment={}", enc(&d)));
            }
            if !command.is_empty() {
                query.push_str(&format!("&command={}", enc(&shell_join(&command))));
            }
            if let Some(c) = cpu {
                query.push_str(&format!("&cpu={c}"));
            }
            if let Some(m) = memory {
                query.push_str(&format!("&memory_mb={m}"));
            }
            return ssh(api, &env_path(&svc, &target.env), &query).await;
        }
        AppsCmd::Run { target, timeout, tasks, retries, parallelism, cpu, memory, command, .. } => {
            let svc = service(api, &target).await?;
            let base = format!("{}/jobs", env_path(&svc, &target.env));
            let job = api.post(&base, json!({ "command": shell_join(&command), "timeout_s": timeout, "tasks": tasks, "retries": retries, "parallelism": parallelism, "cpu": cpu, "memory_mb": memory })).await?;
            if !json_out {
                let id = s(&job["id"]);
                follow(api, &format!("{base}/{}/logs?follow=1", enc(&id))).await?;
                let done = api.get(&format!("{base}/{}", enc(&id))).await?;
                match done["exit_code"].as_i64() {
                    Some(0) => return Ok(()),
                    Some(code) => std::process::exit(code.clamp(1, 255) as i32),
                    None => bail!("the job {}", s(&done["status"])),
                }
            }
            job
        }
        AppsCmd::Redeploy { target, override_freeze } => {
            let svc = service(api, &target).await?;
            let dep = overriding(api, override_freeze).post(&format!("{}/redeploy", env_path(&svc, &target.env)), json!({})).await?;
            if !json_out {
                return watch(api, &svc, &target.env, &dep).await;
            }
            dep
        }
        AppsCmd::Promote { from, expect, all_services: true, target } => {
            let _ = expect;
            let svc = service(api, &target).await?;
            let all = api.get(&format!("/v1/apps/projects/{}/services", enc(&s(&svc["project"])))).await?;
            // What each runs in `from` now, read once: what's promoted is exactly what was listed.
            let mut plan = Vec::new();
            for one in all.as_array().into_iter().flatten() {
                let live = match api.get(&env_path(one, &from)).await {
                    Ok(e) => e["active"]["id"].as_str().map(str::to_string),
                    Err(_) => None,
                };
                if !json_out {
                    match &live {
                        Some(d) => println!("{:<24} {from} {d} → {}", s(&one["name"]), target.env),
                        None => println!("{:<24} nothing live in {from}: skipped", s(&one["name"])),
                    }
                }
                if let Some(d) = live {
                    plan.push((one.clone(), d));
                }
            }
            let (mut out, mut failed) = (Vec::new(), 0);
            for (one, d) in &plan {
                let r = api.post(&format!("{}/promote", env_path(one, &target.env)), json!({ "from": from, "expect": d })).await;
                if !json_out {
                    match &r {
                        Ok(dep) => println!("{:<24} promoted: {}", s(&one["name"]), s(&dep["id"])),
                        Err(err) => println!("{:<24} failed: {err:#}", s(&one["name"])),
                    }
                }
                failed += r.is_err() as usize;
                out.push(match r {
                    Ok(dep) => json!({ "service": one["id"], "deployment": dep }),
                    Err(err) => json!({ "service": one["id"], "error": format!("{err:#}") }),
                });
            }
            if json_out {
                println!("{}", serde_json::to_string_pretty(&out)?);
            }
            if failed > 0 {
                bail!("{failed} of {} services weren't promoted to {}", out.len(), target.env);
            }
            if plan.is_empty() {
                bail!("nothing is live in {from} in this project");
            }
            return Ok(());
        }
        AppsCmd::Promote { from, expect, all_services: false, target } => {
            let svc = service(api, &target).await?;
            let dep = api.post(&format!("{}/promote", env_path(&svc, &target.env)), json!({ "from": from, "expect": expect })).await?;
            if !json_out {
                return watch(api, &svc, &target.env, &dep).await;
            }
            dep
        }
        AppsCmd::Approve { deployment, target } => {
            let svc = service(api, &target).await?;
            let v = api.post(&format!("{}/deploys/{}/approve", env_path(&svc, &target.env), enc(&deployment)), json!({})).await?;
            if !json_out {
                let have = v["approved_by"].as_array().map_or(0, Vec::len);
                match (v["live"].as_str(), v["waiting"].as_str()) {
                    (Some(live), _) => println!("approved ({have} of {}): going live as {live}", v["needed"]),
                    (None, Some(why)) => println!("approved ({have} of {}), but it can't go live yet: {why}", v["needed"]),
                    (None, None) => println!("approved ({have} of {} needed)", v["needed"]),
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Rollback { deployment, target, keep_variables, override_freeze, data, dry_run, yes } => {
            let svc = service(api, &target).await?;
            // No id: the server picks the one before what's live, walking back through rollbacks.
            let path = match &deployment {
                Some(d) => format!("{}/deploys/{}/rollback", env_path(&svc, &target.env), enc(d)),
                None => format!("{}/rollback", env_path(&svc, &target.env)),
            };
            if data {
                return rollback_with_data(api, &svc, &target.env, &path, keep_variables, dry_run, yes, json_out).await;
            }
            let dep = overriding(api, override_freeze).post(&path, json!({ "keep_variables": keep_variables })).await?;
            if deployment.is_none() && !json_out {
                eprintln!("rolling back to {}", s(&dep["rollback_of"]));
            }
            if !json_out {
                return watch(api, &svc, &target.env, &dep).await;
            }
            dep
        }
        AppsCmd::Vars { target, move_in: true, .. } => {
            let svc = service(api, &target).await?;
            let v = api.post(&format!("{}/variables/move", env_path(&svc, &target.env)), json!({})).await?;
            if !json_out {
                say_move(&v);
                for k in v["kept"].as_array().into_iter().flatten() {
                    eprintln!("  kept in roll apps: {} ({})", s(&k["name"]), s(&k["why"]));
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Vars { target, pull: Some(file), .. } => {
            let svc = service(api, &target).await?;
            let base = env_path(&svc, &target.env);
            let (values, listed) = (api.get(&format!("{base}/variables/values")).await?, api.get(&format!("{base}/variables")).await?);
            // roll's own (`WEB_CONCURRENCY`, `OTEL_*`, an agent's `JAVA_TOOL_OPTIONS`) are the
            // instance's, wrong on this machine: left out, as `PORT` and `ROLL_*` are.
            let roll_made: Vec<String> = listed["vars"].as_array().into_iter().flatten().filter(|v| v["source"] == "roll").map(|v| s(&v["name"])).collect();
            let vars: Vec<(String, String)> = values.as_object().into_iter().flatten().filter(|(k, _)| k.as_str() != "PORT" && !k.starts_with("ROLL_") && !roll_made.contains(k)).filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect();
            let sealed: Vec<String> = listed["vars"].as_array().into_iter().flatten().filter(|v| v["sealed"] == true).map(|v| s(&v["name"])).collect();
            let text = dotenv(&format!("{} {} (roll apps vars --pull): for this machine; never read it back with --from-file (links' and secrets' values would stop following their source)", s(&svc["name"]), target.env), &vars, &sealed);
            write_private(&file, &text)?;
            if !json_out {
                eprintln!("wrote {} {} to {}", vars.len(), if vars.len() == 1 { "variable" } else { "variables" }, file.display());
                if !sealed.is_empty() {
                    eprintln!("left out (sealed, never shown again): {}", sealed.join(", "));
                }
                if !git_ignores(&file) {
                    eprintln!("warning: git doesn't ignore {}: add it to .gitignore before a commit takes it", file.display());
                }
                return Ok(());
            }
            json!({ "file": file, "written": vars.iter().map(|(k, _)| k).collect::<Vec<_>>(), "sealed": sealed })
        }
        AppsCmd::Vars { target, set, unset, mut seal, reveal, from_file, deploy, plain, as_file, not_file, runtime_only, build_too, pull: None, move_in: false } => {
            let scopes: serde_json::Map<String, Value> = runtime_only.iter().map(|n| (n.clone(), json!(true))).chain(build_too.iter().map(|n| (n.clone(), json!(false)))).collect();
            let mut files = serde_json::Map::new();
            for f in &as_file {
                let (n, p) = f.split_once('=').ok_or_else(|| anyhow::anyhow!("--as-file is NAME=/path"))?;
                files.insert(n.to_string(), json!(p));
            }
            for n in &not_file {
                files.insert(n.clone(), Value::Null);
            }
            let svc = service(api, &target).await?;
            let base = format!("{}/variables", env_path(&svc, &target.env));
            let mut m = serde_json::Map::new();
            if let Some(path) = &from_file {
                let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
                let (vars, bad) = parse_env(&text);
                if !bad.is_empty() {
                    bail!("{}: lines {} aren't KEY=value, or open a quote that never closes", path.display(), bad.iter().map(usize::to_string).collect::<Vec<_>>().join(", "));
                }
                m.extend(vars.into_iter().map(|(k, v)| (k, Value::String(v))));
            }
            if !set.is_empty() || !unset.is_empty() || !m.is_empty() || !seal.is_empty() || !files.is_empty() || !scopes.is_empty() {
                for kv in set {
                    let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("{kv}: set variables as KEY=value"))?;
                    m.insert(k.to_string(), v.into());
                }
                // New ones whose names read as secrets are sealed unless `--plain` keeps them; one
                // already there keeps what it was.
                let there: std::collections::HashSet<String> = api.get(&base).await.ok().and_then(|v| v["vars"].as_array().map(|a| a.iter().filter_map(|x| x["name"].as_str().map(str::to_string)).collect())).unwrap_or_default();
                let auto: Vec<String> = m.keys().filter(|k| !there.contains(*k) && !plain.contains(*k) && !seal.contains(*k) && looks_secret(k)).cloned().collect();
                if !auto.is_empty() && !json_out {
                    eprintln!("sealed as secrets (--plain NAME keeps one revealable): {}", auto.join(", "));
                }
                seal.extend(auto);
                api.call(reqwest::Method::PATCH, &base, Some(json!({ "set": m, "unset": unset, "seal": seal, "files": files, "runtime_only": scopes }))).await?;
                if deploy {
                    let dep = api.post(&format!("{}/redeploy", env_path(&svc, &target.env)), json!({})).await?;
                    if !json_out {
                        eprintln!("saved; redeploying with them");
                        return watch(api, &svc, &target.env, &dep).await;
                    }
                    println!("{}", serde_json::to_string_pretty(&dep)?);
                    return Ok(());
                }
                if !json_out {
                    eprintln!("saved; `roll apps redeploy` (or --deploy) puts them live (a new deploy or push does too)");
                }
            } else if deploy {
                bail!("--deploy goes with variables to set or unset");
            }
            let v = if reveal { api.get(&format!("{base}/values")).await? } else { api.get(&base).await? };
            if !json_out {
                if reveal {
                    // As a `.env` that `--from-file` (and the dashboard) reads back exactly.
                    for (k, val) in v.as_object().into_iter().flatten() {
                        println!("{}", env_line(k, &s(val)));
                    }
                } else {
                    let store = &v["store"];
                    match store["state"].as_str() {
                        Some("moved" | "folder") => eprintln!("its variables live in roll secrets' {} (the environment's own, `/`, beneath it)", s(&store["folder"])),
                        Some("requested") => eprintln!("moving them into roll secrets' {} waits for change request {}", s(&store["folder"]), s(&store["request"])),
                        _ if store["available"] == true => eprintln!("its variables are roll apps' own: `--move` (or a deploy you start) moves them into roll secrets' {}", s(&store["folder"])),
                        _ => {}
                    }
                    for x in v["vars"].as_array().into_iter().flatten() {
                        let sealed = if x["sealed"] == true { "  sealed" } else { "" };
                        let runtime = if x["runtime_only"] == true { "  runtime only" } else { "" };
                        let from = x["path"].as_str().map(|p| format!("  from {p}")).unwrap_or_default();
                        println!("{:<32} {:<10} {}{sealed}{runtime}{from}", s(&x["name"]), s(&x["source"]), s(&x["masked"]));
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Link { kind, r#ref, prefix, indices, access, target } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/services/{}/links/{}/{}", enc(&s(&svc["id"])), enc(&kind), enc(&r#ref));
            let mut body = json!({ "prefix": prefix });
            if !indices.is_empty() {
                body["indices"] = json!(indices);
            }
            if let Some(a) = access {
                body["access"] = json!(a);
            }
            api.call(reqwest::Method::PUT, &path, Some(body)).await?
        }
        AppsCmd::Unlink { kind, r#ref, target } => {
            let svc = service(api, &target).await?;
            api.call(reqwest::Method::DELETE, &format!("/v1/apps/services/{}/links/{}/{}", enc(&s(&svc["id"])), enc(&kind), enc(&r#ref)), None).await?;
            json!({ "unlinked": format!("{kind}/{ref}") })
        }
        AppsCmd::RotateLink { kind, r#ref, service: name, project, env } => {
            let target = Target { service: name, project, env: env.clone().unwrap_or_else(|| "production".into()) };
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/services/{}/links/{}/{}/rotate", enc(&s(&svc["id"])), enc(&kind), enc(&r#ref));
            api.post(&path, json!({ "environment": env })).await?
        }
        AppsCmd::RotatePassword { target } => {
            let svc = service(api, &target).await?;
            api.post(&format!("{}/template/rotate", env_path(&svc, &target.env)), json!({})).await?
        }
        AppsCmd::Cancel { deployment, target } => {
            let svc = service(api, &target).await?;
            api.post(&format!("{}/deploys/{}/cancel", env_path(&svc, &target.env), enc(&deployment)), json!({})).await?
        }
        AppsCmd::Registry { target, username, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/services/{}/registry", enc(&s(&svc["id"])));
            if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?
            } else {
                let user = username.ok_or_else(|| anyhow::anyhow!("--username, with the password or token on stdin (or --remove)"))?;
                api.call(reqwest::Method::PUT, &path, Some(json!({ "username": user, "password": secret_from_stdin("the password or token")? }))).await?
            }
        }
        AppsCmd::Analytics { target, minutes } => {
            let svc = service(api, &target).await?;
            let a = api.get(&format!("{}/analytics?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                println!("{} visitors, {} page views over {} minutes{}", a["visitors"], a["page_views"], a["minutes"], if a["cut"] == true { " (the newest requests read)" } else { "" });
                for (title, list, key) in [
                    ("pages", &a["pages"], "path"),
                    ("referrers", &a["referrers"], "host"),
                    ("countries", &a["countries"], "country"),
                    ("devices", &a["devices"]["classes"], "class"),
                    ("browsers", &a["devices"]["browsers"], "browser"),
                ] {
                    let rows = list.as_array().cloned().unwrap_or_default();
                    if rows.is_empty() {
                        continue;
                    }
                    println!("\n{title}");
                    for r in rows.iter().take(10) {
                        println!("  {:>7}  {}", r["views"], s(&r[key]));
                    }
                }
                if let Some(rows) = a["campaigns"].as_array().filter(|r| !r.is_empty()) {
                    println!("\ncampaigns (source / medium / campaign)");
                    for r in rows.iter().take(10) {
                        println!("  {:>7}  {} / {} / {}", r["views"], s(&r["source"]), s(&r["medium"]), s(&r["campaign"]));
                    }
                }
                if let Some(rows) = a["events"].as_array().filter(|r| !r.is_empty()) {
                    println!("\nevents");
                    for r in rows.iter().take(10) {
                        let props: Vec<String> = r["props"].as_object().into_iter().flatten().filter_map(|(k, v)| Some(format!("{k}: {}", s(&v.as_array()?.first()?["value"])))).collect();
                        println!("  {:>7}  {}{}", r["count"], s(&r["name"]), if props.is_empty() { String::new() } else { format!("  ({})", props.join(", ")) });
                    }
                }
                return Ok(());
            }
            a
        }
        AppsCmd::Errors { target, minutes, sample } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/errors?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let groups = v["groups"].as_array().cloned().unwrap_or_default();
                if groups.is_empty() {
                    println!("no errors in the last {minutes} minutes ({} lines read)", v["scanned"]);
                }
                for g in &groups {
                    let last = g["last_seen"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
                    println!("{:>6}×  {}  [{}] {}", g["count"], last, s(&g["kind"]), s(&g["title"]));
                    if sample {
                        for l in s(&g["sample"]).lines() {
                            println!("          {l}");
                        }
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::AppMetrics { target, minutes } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/app-metrics?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let series = v["series"].as_array().cloned().unwrap_or_default();
                if series.is_empty() {
                    println!("no metrics from the app in the last {minutes} minutes (traces on, and an OpenTelemetry SDK with a metrics reader)");
                }
                for sr in &series {
                    let attrs: Vec<String> = sr["attrs"].as_array().into_iter().flatten().map(|a| format!("{}={}", s(&a["key"]), s(&a["value"]))).collect();
                    let last = sr["points"].as_array().and_then(|p| p.last()).and_then(|p| p[1].as_f64());
                    let unit = Some(s(&sr["unit"])).filter(|u| !u.is_empty() && u != "1").map(|u| format!(" {u}")).unwrap_or_default();
                    let per = if sr["shows"] == "per_second" { "/s" } else { "" };
                    let shown = last.map(|v| format!("{v:.3}{unit}{per}")).unwrap_or_else(|| "–".into());
                    println!("  {:<40} {:<24} {}", s(&sr["name"]), attrs.join(" "), shown);
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Functions { target } => {
            let svc = service(api, &target).await?;
            let path = env_path(&svc, &target.env);
            let env = api.get(&path).await?;
            let dep = match env["active"]["id"].as_str() {
                Some(d) => api.get(&format!("{path}/deploys/{}", enc(d))).await?,
                None => anyhow::bail!("{} has nothing deployed in {}: deploy it first, so its plan says where its functions are", s(&svc["name"]), target.env),
            };
            let dirs: Vec<String> = dep["plan"]["functions"].as_array().into_iter().flatten().filter_map(|d| d.as_str().map(str::to_string)).collect();
            anyhow::ensure!(!dirs.is_empty(), "its live deployment's plan found no functions (netlify/functions/ or api/ on a static site)");
            let name: String = format!("{}-fn", s(&svc["name"])).chars().take(40).collect();
            let mut build = svc["build"].clone();
            build["builder"] = json!("functions");
            let fns = make_service(api, &s(&svc["project"]), json!({ "name": name, "source": svc["source"], "build": build, "run": { "port": 8080 }, "functions_for": svc["id"] })).await?;
            let wanted: Vec<&str> = dirs.iter().filter_map(|d| match d.as_str() { "netlify/functions" => Some("/.netlify/functions/*"), "api" => Some("/api/*"), _ => None }).collect();
            let mut routes: Vec<Value> = env["routes"].as_array().cloned().unwrap_or_default().into_iter().filter(|r| !wanted.contains(&r["path"].as_str().unwrap_or(""))).collect();
            routes.extend(wanted.iter().map(|p| json!({ "path": p, "service": name })));
            api.call(reqwest::Method::PUT, &path, Some(json!({ "routes": routes }))).await?;
            if !json_out {
                println!("{name} runs its functions; {} go to it once it's deployed", wanted.join(" and "));
                return Ok(());
            }
            fns
        }
        AppsCmd::Rollout { target, action } => {
            let svc = service(api, &target).await?;
            let path = env_path(&svc, &target.env);
            let env = api.get(&path).await?;
            let Some(dep) = env["canary"]["deployment"].as_str().filter(|_| env["canary"]["waiting"] == true) else {
                anyhow::bail!("{} has no rollout waiting for anyone", target.env);
            };
            api.call(reqwest::Method::POST, &format!("{path}/deploys/{}/rollout", enc(dep)), Some(json!({ "action": action }))).await?
        }
        AppsCmd::Vitals { target, minutes } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/vitals?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let show = |m: &Value, name: &str| match m.get(name).filter(|x| !x.is_null()) {
                    Some(x) if name == "cls" => format!("{:.3} ({})", x["p75"].as_f64().unwrap_or(0.0), s(&x["rating"])),
                    Some(x) => format!("{} ms ({})", x["p75"].as_f64().unwrap_or(0.0).round(), s(&x["rating"])),
                    None => "–".into(),
                };
                println!("p75 of {} page loads over {} minutes{}", v["samples"], v["minutes"], if v["cut"] == true { " (the newest read)" } else { "" });
                for (name, label) in [("lcp", "largest paint"), ("inp", "interaction"), ("cls", "layout shift"), ("fcp", "first paint"), ("ttfb", "first byte")] {
                    println!("  {label:<14} {}", show(&v["metrics"], name));
                }
                let routes = v["routes"].as_array().cloned().unwrap_or_default();
                if !routes.is_empty() {
                    println!("\nroutes (LCP, INP, CLS)");
                    for r in routes.iter().take(10) {
                        println!("  {:>6}  {:<40} {}  {}  {}", r["samples"], s(&r["route"]), show(&r["metrics"], "lcp"), show(&r["metrics"], "inp"), show(&r["metrics"], "cls"));
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::CspReports { target, minutes } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/csp-reports?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let groups = v["groups"].as_array().cloned().unwrap_or_default();
                if v["on"] != true {
                    println!("CSP reports are off (roll apps env --csp-reports true)");
                }
                if groups.is_empty() {
                    println!("no reports in the last {} minutes", v["minutes"]);
                }
                for g in &groups {
                    println!("{:>7}  {:<18} {:<36} {:<30} {}", g["count"], s(&g["directive"]), s(&g["blocked"]), s(&g["path"]), if g["disposition"] == "report" { "report-only" } else { "" });
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Traces { target, minutes, min_ms, trace } => {
            let svc = service(api, &target).await?;
            let base = env_path(&svc, &target.env);
            let v = match &trace {
                Some(t) => api.get(&format!("{base}/traces/{}", enc(t))).await?,
                None => api.get(&format!("{base}/traces?minutes={minutes}&min_ms={}", min_ms.unwrap_or(0))).await?,
            };
            if !json_out {
                if trace.is_some() {
                    let spans = v["spans"].as_array().cloned().unwrap_or_default();
                    let start = spans.iter().filter_map(|s| s["start"].as_u64()).min().unwrap_or(0);
                    for sp in &spans {
                        let (a, b) = (sp["start"].as_u64().unwrap_or(0), sp["end"].as_u64().unwrap_or(0));
                        println!("{:>8.1} ms  +{:>8.1} ms  {}{}", (b.saturating_sub(a)) as f64 / 1e6, (a.saturating_sub(start)) as f64 / 1e6, s(&sp["name"]), if sp["error"] == true { "  (error)" } else { "" });
                    }
                } else {
                    for t in v["traces"].as_array().into_iter().flatten() {
                        println!("{:>8} ms  {:>3} spans  {}  {}{}", t["ms"], t["spans"], s(&t["trace"]), s(&t["name"]), if t["error"] == true { "  (error)" } else { "" });
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Profiles { target, kind, minutes, deployment, pprof } => {
            let svc = service(api, &target).await?;
            let mut path = format!("{}/profiles?type={kind}&minutes={minutes}", env_path(&svc, &target.env));
            if let Some(d) = &deployment {
                path.push_str(&format!("&deployment={}", enc(d)));
            }
            if let Some(file) = &pprof {
                let bytes = api.get_bytes(&format!("{path}&format=pprof")).await?;
                std::fs::write(file, &bytes).with_context(|| format!("writing {}", file.display()))?;
                let v = json!({ "to": file.display().to_string(), "bytes": bytes.len() });
                if !json_out {
                    println!("wrote {} ({} bytes): go tool pprof -http=: {}", file.display(), bytes.len(), file.display());
                    return Ok(());
                }
                v
            } else {
                let v = api.get(&path).await?;
                if !json_out {
                    let total = v["flamegraph"]["total"].as_i64().unwrap_or(0);
                    if v["profiles"] == 0 {
                        println!("no {kind} profiles in the last {minutes} minutes (run.profiling on, and a profiler pushing to ROLL_PROFILE_URL)");
                        return Ok(());
                    }
                    let shown = |n: i64| if kind == "cpu" { format!("{:.2} s", n as f64 / 1e9) } else { format!("{:.1} MiB", n as f64 / 1048576.0) };
                    // CPU time is added up over the profiles; heap is their average snapshot.
                    println!("{} profiles, {} {}{}", v["profiles"], shown(total), if kind == "cpu" { "in all" } else { "in use on average" }, if v["cut"] == true { " (the newest 600)" } else { "" });
                    for (name, own, sub) in hottest_frames(&v["flamegraph"], 20) {
                        let pct = |n: i64| if total > 0 { n as f64 * 100.0 / total as f64 } else { 0.0 };
                        println!("{:>6.1}% self {:>6.1}% with callees  {}", pct(own), pct(sub), name);
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Purge { target, paths, tags } => {
            let svc = service(api, &target).await?;
            let mut body = serde_json::json!({});
            if !paths.is_empty() {
                body["paths"] = serde_json::json!(paths);
            }
            if !tags.is_empty() {
                body["tags"] = serde_json::json!(tags);
            }
            api.post(&format!("{}/cache/purge", env_path(&svc, &target.env)), body).await?
        }
        AppsCmd::Github { target, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/services/{}/github", enc(&s(&svc["id"])));
            let method = if remove { reqwest::Method::DELETE } else { reqwest::Method::PUT };
            api.call(method, &path, None).await?
        }
        AppsCmd::GitLogin { target, username, secret, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/services/{}/git-login", enc(&s(&svc["id"])));
            if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?
            } else {
                let user = username.ok_or_else(|| anyhow::anyhow!("--username, with the token on stdin or --secret (or --remove)"))?;
                let body = match secret {
                    Some(name) => json!({ "username": user, "secret": name }),
                    None => json!({ "username": user, "password": secret_from_stdin("the token")? }),
                };
                api.call(reqwest::Method::PUT, &path, Some(body)).await?
            }
        }
        AppsCmd::Sleep { target } => {
            let svc = service(api, &target).await?;
            api.post(&format!("{}/sleep", env_path(&svc, &target.env)), json!({})).await?
        }
        AppsCmd::Wake { target } => {
            let svc = service(api, &target).await?;
            api.post(&format!("{}/wake", env_path(&svc, &target.env)), json!({})).await?
        }
        AppsCmd::Seed { target, follow } => {
            let svc = service(api, &target).await?;
            let env = env_path(&svc, &target.env);
            if follow {
                return follow_seed(api, &env).await;
            }
            api.post(&format!("{env}/preview-seed"), json!({})).await?
        }
        AppsCmd::Restart { target, instance } => {
            let svc = service(api, &target).await?;
            let base = env_path(&svc, &target.env);
            match instance {
                Some(i) => {
                    let name = match i.parse::<u64>() {
                        Ok(n) => {
                            let now = api.get(&base).await?;
                            now["instances"].as_array().into_iter().flatten().filter_map(|x| x["id"].as_str()).find(|x| x.rsplit('-').next() == Some(&n.to_string())).map(str::to_string).ok_or_else(|| anyhow::anyhow!("no instance {n} in {}", target.env))?
                        }
                        Err(_) => i,
                    };
                    api.post(&format!("{base}/instances/{}/restart", enc(&name)), json!({})).await?
                }
                None => api.post(&format!("{base}/restart"), json!({})).await?,
            }
        }
        AppsCmd::Metrics { target, minutes, range } => {
            let minutes = match range.as_deref() {
                None => minutes,
                Some("1h") => 60,
                Some("24h" | "1d") => 24 * 60,
                Some("7d" | "1w") => 7 * 24 * 60,
                Some(r) => bail!("--range is 1h, 24h or 7d, not {r}"),
            };
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/metrics?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let sum = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(Value::as_f64).sum::<f64>()).unwrap_or(0.0);
                let max = |k: &str| v[k].as_array().map(|a| a.iter().filter_map(Value::as_f64).fold(0.0, f64::max)).unwrap_or(0.0);
                println!("requests      {}", sum("requests"));
                println!("5xx           {}", sum("errors"));
                println!("p95 (worst)   {} ms", max("p95_ms"));
                println!("cold starts   {}", sum("cold_starts"));
                println!("cold start    {:.0} ms (slowest minute)", max("cold_start_ms"));
                println!("instances     {} (most)", max("instances"));
                let memory = max("memory_bytes");
                if memory == 0.0 && max("instances") > 0.0 {
                    println!("memory        not measured here");
                } else {
                    println!("memory        {} (most)", crate::bytes(memory));
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Import { from, write, app: Some(app), vars_out, force, .. } if from.as_deref() == Some("fly") => {
            // fly.toml's release command, if it's here: no machine says it.
            let release = std::fs::read_to_string("fly.toml").ok().and_then(|t| t.parse::<toml::Table>().ok()).and_then(|t| Some(t.get("deploy")?.get("release_command")?.as_str()?.to_string()));
            let live = crate::fly::read(&app, release.as_deref()).await?;
            match imported_services("Fly", "Fly's own", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { from, write, app: Some(app), vars_out, force, .. } => {
            anyhow::ensure!(from.as_deref() == Some("heroku"), "--app reads a running Heroku or Fly app: say `--from heroku --app {app}` or `--from fly --app {app}`");
            // Before Heroku is asked anything: a file that's there is kept.
            if let Some(f) = vars_out.as_deref().filter(|f| !force && f.symlink_metadata().is_ok()) {
                bail!("{} is there already: name another file, or replace it with --force", f.display());
            }
            let procfile = std::fs::read_to_string("Procfile").ok();
            let live = crate::heroku::read(&app, vars_out.is_some(), procfile.as_deref()).await?;
            for n in &live.notes {
                eprintln!("# {n}");
            }
            if write {
                write_imported(&live.toml)?;
            }
            // Last, so a refusal above leaves no file of values behind.
            let written: Vec<&str> = live.vars.iter().flatten().map(|(k, _)| k.as_str()).collect();
            if let (Some(file), Some(vars)) = (&vars_out, &live.vars) {
                let to = live.services.first().map(String::as_str).unwrap_or("<service>");
                let mut header = format!("{app} on Heroku (roll apps import --from heroku): set them with `roll apps vars --from-file {} -s {to}`, then delete this file", file.display());
                if !live.left_out.is_empty() {
                    header.push_str(&format!("\n# left out (an add-on's, or Heroku's own): {}", live.left_out.join(", ")));
                }
                write_vars_out(file, force, &header, vars, &live.left_out, &live.services)?;
            }
            if !json_out {
                if !write {
                    print!("{}", live.toml);
                }
                return Ok(());
            }
            json!({ "toml": live.toml, "notes": live.notes, "services": live.services, "vars_file": vars_out, "written": written, "left_out": live.left_out })
        }
        AppsCmd::Import { from, team, target, .. } if (team.is_some() && from.as_deref() != Some("vercel")) || (target.is_some() && !matches!(from.as_deref(), Some("vercel" | "netlify"))) => {
            bail!("--team is Vercel's (`--from vercel --project NAME --team ID-OR-SLUG`), and --target Vercel's and Netlify's (`--from vercel` or `--from netlify`)")
        }
        AppsCmd::Import { from, write, project: Some(project), environment, team, target, vars_out, force, .. } if from.as_deref() == Some("vercel") => {
            anyhow::ensure!(environment.is_none(), "--environment is Render's and Railway's: Vercel's variables are a target's (`--target preview`)");
            // Before Vercel is asked anything: a file that's there is kept.
            if let Some(f) = vars_out.as_deref().filter(|f| !force && f.symlink_metadata().is_ok()) {
                bail!("{} is there already: name another file, or replace it with --force", f.display());
            }
            let live = crate::vercel::read(&crate::vercel::Select { project, team, target: target.unwrap_or_else(|| "production".into()) }).await?;
            match imported_services("Vercel", "Vercel's own", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { from, write, site: Some(site), target, vars_out, force, .. } => {
            anyhow::ensure!(from.as_deref() == Some("netlify"), "--site reads a running Netlify site: say `--from netlify --site {site}`");
            // Before Netlify is asked anything: a file that's there is kept.
            if let Some(f) = vars_out.as_deref().filter(|f| !force && f.symlink_metadata().is_ok()) {
                bail!("{} is there already: name another file, or replace it with --force", f.display());
            }
            let live = crate::netlify::read(&crate::netlify::Select { site, target: target.unwrap_or_else(|| "production".into()) }).await?;
            match imported_services("Netlify", "Netlify's own", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { from, write, project: Some(project), environment, vars_out, force, .. } if from.as_deref() == Some("railway") => {
            let live = crate::railway::read(&crate::railway::Select { project, environment }).await?;
            match imported_services("Railway", "a link's to set, Railway's own, or a reference roll has nothing for", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { from, write, service: Some(service), region, project, environment, vars_out, force, .. } if from.as_deref() == Some("cloudrun") => {
            anyhow::ensure!(environment.is_none(), "--environment is Render's and Railway's: a Cloud Run service is read as it runs");
            let Some(region) = region else { bail!("--from cloudrun needs the service's --region (`gcloud run services list` shows it)") };
            // Before Google is asked anything: a file that's there is kept.
            if let Some(f) = vars_out.as_deref().filter(|f| !force && f.symlink_metadata().is_ok()) {
                bail!("{} is there already: name another file, or replace it with --force", f.display());
            }
            let live = crate::cloudrun::read(&crate::cloudrun::Select { service, region, project }).await?;
            match imported_services("Cloud Run", "a Cloud SQL socket's", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { from, region: Some(_), .. } if from.as_deref() != Some("cloudrun") => bail!("--region is Cloud Run's: `--from cloudrun --service NAME --region REGION`"),
        AppsCmd::Import { from, write, service, project, environment, vars_out, force, .. } if service.is_some() || project.is_some() => {
            anyhow::ensure!(from.as_deref() == Some("render"), "--service reads a running Render or Cloud Run service, and --project a Render or a Railway project: say `--from render`, `--from cloudrun` or `--from railway`");
            let select = match (service, project, environment) {
                (Some(_), Some(_), _) => bail!("--service and --project are two ways to choose Render services: give one"),
                (Some(s), ..) => crate::render::Select::Service(s),
                (None, Some(project), Some(environment)) => crate::render::Select::Environment { project, environment },
                _ => bail!("--project goes with --environment: the Render environment whose services are read (`--environment production`)"),
            };
            let taken = |f: &Path| !force && f.symlink_metadata().is_ok();
            // Before Render is asked anything: one service's file is the one named, and it's kept.
            if let Some(f) = vars_out.as_deref().filter(|f| matches!(select, crate::render::Select::Service(_)) && taken(f)) {
                bail!("{} is there already: name another file, or replace it with --force", f.display());
            }
            let live = crate::render::read(&select).await?;
            match imported_services("Render", "a Render database's, or Render's own", live, vars_out.as_deref(), force, write, json_out)? {
                Some(v) => v,
                None => return Ok(()),
            }
        }
        AppsCmd::Import { file, from, write, vars_out, .. } => {
            anyhow::ensure!(vars_out.is_none(), "--vars-out goes with a running app: `--from heroku --app NAME`, `--from fly --app NAME`, `--from render --service NAME`, `--from railway --project NAME`, `--from vercel --project NAME`, `--from netlify --site NAME`, or `--from cloudrun --service NAME --region R`");
            anyhow::ensure!(from.as_deref() != Some("cloudrun"), "--from cloudrun reads a running service, not a file: `--from cloudrun --service NAME --region REGION`");
            if let Some(k) = from.as_deref().filter(|k| matches!(*k, "vercel" | "netlify")) {
                bail!("--from {k} reads a running {}, not a file: `--from {k} {}` (its vercel.json or netlify.toml here is read with it)", if k == "vercel" { "project" } else { "site" }, if k == "vercel" { "--project NAME" } else { "--site NAME" });
            }
            let path = match file {
                Some(f) => f,
                None => {
                    let mut here: Vec<PathBuf> = IMPORTABLE.iter().map(|(n, _)| PathBuf::from(n)).filter(|p| p.exists()).collect();
                    // A Procfile beside another platform's file is that platform's to read (or
                    // a leftover): it's the import only when it's alone.
                    if here.len() > 1 {
                        here.retain(|p| p != Path::new("Procfile"));
                    }
                    match here.as_slice() {
                        [one] => one.clone(),
                        [] => bail!("no compose.yaml, render.yaml, fly.toml, railway.json, app.json or Procfile here: name the file"),
                        many => bail!("{} are here: name the one to import", many.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")),
                    }
                }
            };
            let kind = match from.as_deref() {
                Some(k) => k,
                None => import_kind(&path).ok_or_else(|| anyhow::anyhow!("{} isn't a file roll knows by its name: say what it is with --from", path.display()))?,
            };
            let text = std::fs::read_to_string(&path).with_context(|| format!("{}", path.display()))?;
            let (mut toml_text, notes) = match kind {
                "compose" => compose_to_toml(&text)?,
                "render" => apps_build::imports::render_to_toml(&text)?,
                "fly" => apps_build::imports::fly_to_toml(&text)?,
                "railway" => apps_build::imports::railway_to_toml(&text)?,
                "procfile" => apps_build::imports::procfile_to_toml(&text)?,
                _ => {
                    let procfile = std::fs::read_to_string(path.with_file_name("Procfile")).ok();
                    apps_build::imports::heroku_to_toml(&text, procfile.as_deref())?
                }
            };
            // Roots are the Compose file's: relative to where roll.toml is written (here).
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty() && *d != Path::new(".")) {
                let d = dir.to_string_lossy().trim_end_matches('/').to_string();
                toml_text = toml_text
                    .lines()
                    .map(|l| match l.strip_prefix("root = \"") {
                        Some(r) => format!("root = \"{}\"", if r.trim_end_matches('"') == "." { d.clone() } else { format!("{d}/{}", r.trim_end_matches('"')) }),
                        None => l.to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
                    + "\n";
            }
            for n in &notes {
                eprintln!("# {n}");
            }
            if write {
                write_imported(&toml_text)?;
                return Ok(());
            }
            if !json_out {
                print!("{toml_text}");
                return Ok(());
            }
            json!({ "toml": toml_text, "notes": notes })
        }
        AppsCmd::Hook { target, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/hook", env_path(&svc, &target.env));
            if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?;
                json!({ "removed": true })
            } else {
                let h = api.post(&path, json!({})).await?;
                let url = format!("{}{}", api.base, s(&h["path"]));
                if !json_out {
                    println!("{url}");
                    eprintln!("shown once: a POST to it deploys {} (only its hash is kept)", target.env);
                    return Ok(());
                }
                json!({ "url": url })
            }
        }
        AppsCmd::Backups { target, now, restore, from, yes } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/volume/backups", env_path(&svc, &target.env));
            // Another environment's backups are listed where they are.
            let listed = format!("{}/volume/backups", env_path(&svc, from.as_deref().unwrap_or(&target.env)));
            let when = |b: &Value| b["at"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
            if now {
                let b = api.post(&path, json!({})).await?;
                if !json_out {
                    println!("{}  {}  {} KiB", s(&b["id"]), when(&b), b["size"].as_u64().unwrap_or(0) / 1024);
                    return Ok(());
                }
                b
            } else if let Some(id) = restore {
                confirm(yes, &target.env, "the volume's current files (they become the backup's; backed up first)")?;
                let b = api.post(&format!("{path}/{}/restore", enc(&id)), json!({ "from": from })).await?;
                if !json_out {
                    println!("restored {} from {}; it wakes on the next request", target.env, when(&b));
                    return Ok(());
                }
                b
            } else {
                let v = api.get(&listed).await?;
                if !json_out {
                    for b in v.as_array().into_iter().flatten() {
                        println!("{}  {}  {} KiB", s(&b["id"]), when(b), b["size"].as_u64().unwrap_or(0) / 1024);
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Routes { target, minutes, sort } => {
            let key = match sort.as_str() {
                "requests" => "requests",
                "errors" | "5xx" => "errors",
                "p95" | "slowest" => "p95_ms",
                other => bail!("--sort is requests, errors or p95, not {other}"),
            };
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/routes?minutes={minutes}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let mut rows: Vec<&Value> = v["routes"].as_array().into_iter().flatten().filter(|r| match key {
                    "errors" => r["errors"].as_u64() > Some(0),
                    // The slowest of those asked enough to say, as the dashboard shows them.
                    "p95_ms" => r["requests"].as_u64() >= Some(5),
                    _ => true,
                })
                .collect();
                rows.sort_by_key(|r| std::cmp::Reverse(r[key].as_u64().unwrap_or(0)));
                println!("{} requests in the last {} minutes{}", v["requests"], v["minutes"], if v["cut"] == true { " (the newest read)" } else { "" });
                if !rows.is_empty() {
                    println!("{:>7} {:>6} {:>7} {:>7}  route", "req", "5xx", "p50", "p95");
                }
                for r in rows.iter().take(30) {
                    // Numbers, not JSON values: a value's Display ignores the width.
                    let num = |k: &str| r[k].as_u64().unwrap_or(0);
                    println!("{:>7} {:>6} {:>7} {:>7}  {} {}", num("requests"), num("errors"), format!("{}ms", num("p50_ms")), format!("{}ms", num("p95_ms")), s(&r["method"]), s(&r["route"]));
                }
                if rows.is_empty() {
                    println!("no route to show");
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Events { target, changes, before, actor, action } => {
            let mut q = vec![];
            // The project's audit log: a project named and no service.
            if let (Some(p), None) = (&target.project, &target.service) {
                let project = project_id(api, p).await?;
                let names: std::collections::HashMap<String, String> = all_services(api, &format!("/v1/apps/services?project={}", enc(&project))).await?.as_array().into_iter().flatten().map(|x| (s(&x["id"]), s(&x["name"]))).collect();
                for (k, v) in [("actor", actor), ("action", action)] {
                    if let Some(v) = v {
                        q.push(format!("{k}={}", enc(&v)));
                    }
                }
                if let Some(b) = before {
                    q.push(format!("before={b}"));
                }
                let qs = if q.is_empty() { String::new() } else { format!("?{}", q.join("&")) };
                let v = api.get(&format!("/v1/apps/projects/{}/activity{qs}", enc(&project))).await?;
                if !json_out {
                    print_events(&v, Some(&names));
                    return Ok(());
                }
                v
            } else {
                if actor.is_some() || action.is_some() {
                    bail!("--actor and --action go with --project and no --service (the project's audit log)");
                }
                let svc = service(api, &target).await?;
                if !changes {
                    q.push("all=1".to_string());
                }
                if let Some(b) = before {
                    q.push(format!("before={b}"));
                }
                let qs = if q.is_empty() { String::new() } else { format!("?{}", q.join("&")) };
                let v = api.get(&format!("/v1/apps/services/{}/activity{qs}", enc(&s(&svc["id"])))).await?;
                if !json_out {
                    print_events(&v, None);
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Drains { target, add, bucket, prefix, search, namespace, retention_days, metrics, format, source, only_env, only_service, previews, every_env, every_service, header, edit, test, remove } => {
            let given = source.is_some() || !only_env.is_empty() || !only_service.is_empty() || previews.is_some() || !header.is_empty();
            if given && add.is_none() && edit.is_none() && bucket.is_none() && search.is_none() {
                bail!("--source, --only-env, --only-service, --previews and --header go with --add or --edit");
            }
            if metrics.is_some() && search.is_none() && edit.is_none() {
                bail!("--metrics goes with --search or --edit (a search drain's)");
            }
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/drains", enc(&s(&svc["project"])));
            let mut settings = serde_json::Map::new();
            if let Some(src) = source {
                settings.insert("sources".into(), json!(src.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>()));
            }
            if !only_env.is_empty() {
                settings.insert("environments".into(), json!(only_env));
            }
            if !only_service.is_empty() {
                settings.insert("services".into(), json!(only_service));
            }
            if let Some(p) = previews {
                settings.insert("previews".into(), json!(p));
            }
            if every_env {
                settings.insert("environments".into(), json!([]));
            }
            if every_service {
                settings.insert("services".into(), json!([]));
            }
            if !header.is_empty() {
                let mut h = serde_json::Map::new();
                for line in &header {
                    let (k, v) = line.split_once(':').ok_or_else(|| anyhow::anyhow!("--header is `Name: value`"))?;
                    h.insert(k.trim().to_string(), json!(v.trim()));
                }
                settings.insert("headers".into(), Value::Object(h));
            }
            if let Some(m) = metrics {
                settings.insert("metrics".into(), json!(m));
            }
            let row = |d: &Value| format!("{}  {}{}  {}{}{}", s(&d["id"]), s(&d["host"]), d["format"].as_str().filter(|f| *f != "ndjson").map(|f| format!("  {f}")).unwrap_or_default(), d["sources"].as_array().map(|a| a.iter().map(s).collect::<Vec<_>>().join(",")).unwrap_or_default(), d["metrics_stream"].as_str().filter(|_| d["metrics"] == true).map(|m| format!("  metrics into {m}")).unwrap_or_default(), d["headers"].as_array().filter(|a| !a.is_empty()).map(|a| format!("  headers {}", a.iter().map(s).collect::<Vec<_>>().join(", "))).unwrap_or_default());
            if let Some(id) = test {
                let r = api.post(&format!("{path}/{}/test", enc(&id)), json!({})).await?;
                if !json_out {
                    match (r["ok"] == true, r["code"].as_u64(), r["error"].as_str()) {
                        (true, code, _) => println!("delivered{}", code.map(|c| format!(" ({c})")).unwrap_or_default()),
                        (false, code, error) => bail!("not delivered: {}", error.map(str::to_string).or(code.map(|c| format!("answered {c}"))).unwrap_or_else(|| "no answer".into())),
                    }
                    return Ok(());
                }
                r
            } else if let Some(id) = edit {
                if settings.is_empty() {
                    bail!("nothing to change: --source, --only-env, --only-service, --previews, --header or --metrics");
                }
                let d = api.call(reqwest::Method::PATCH, &format!("{path}/{}", enc(&id)), Some(Value::Object(settings))).await?;
                if !json_out {
                    println!("{}", row(&d));
                    return Ok(());
                }
                d
            } else if let Some(c) = search {
                settings.insert("search".into(), json!(c));
                if let Some(n) = namespace {
                    settings.insert("namespace".into(), json!(n));
                }
                if let Some(d) = retention_days {
                    settings.insert("retention_days".into(), json!(d));
                }
                let d = api.post(&path, Value::Object(settings)).await?;
                if !json_out {
                    println!("{}  into {}", row(&d), s(&d["stream"]));
                    return Ok(());
                }
                d
            } else if let Some(b) = bucket {
                settings.insert("bucket".into(), json!(b));
                if let Some(p) = prefix {
                    settings.insert("prefix".into(), json!(p));
                }
                let d = api.post(&path, Value::Object(settings)).await?;
                if !json_out {
                    println!("{}", row(&d));
                    return Ok(());
                }
                d
            } else if let Some(url) = add {
                settings.insert("url".into(), json!(url));
                if let Some(f) = &format {
                    settings.insert("format".into(), json!(f));
                }
                let d = api.post(&path, Value::Object(settings)).await?;
                if !json_out {
                    println!("{}  {}  secret {}", s(&d["id"]), s(&d["host"]), s(&d["secret"]));
                    if format.as_deref().is_none_or(|f| f == "ndjson") {
                        eprintln!("the secret is shown once: check X-Roll-Signature-256 with it");
                    }
                    return Ok(());
                }
                d
            } else if let Some(id) = remove {
                api.call(reqwest::Method::DELETE, &format!("{path}/{}", enc(&id)), None).await?;
                json!({ "deleted": id })
            } else {
                let v = api.get(&path).await?;
                if !json_out {
                    for d in v.as_array().into_iter().flatten() {
                        println!("{}", row(d));
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Notifications { me: Some(_), none, everything, target, events, only_env, .. } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/notifications/me", enc(&s(&svc["project"])));
            let events: Option<Vec<String>> = events.map(|e| e.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
            let v = if none || everything || events.is_some() || !only_env.is_empty() {
                let body = if none { json!({ "none": true }) } else { json!({ "events": events.unwrap_or_default(), "environments": only_env }) };
                api.call(reqwest::Method::PUT, &path, Some(body)).await?
            } else {
                api.get(&path).await?
            };
            if !json_out {
                let all = |v: &Value, what: &str| v.as_array().filter(|a| !a.is_empty()).map_or(format!("every {what}"), |a| a.iter().map(s).collect::<Vec<_>>().join(", "));
                if v["none"] == true {
                    println!("none of the project's email");
                } else {
                    println!("events        {}", all(&v["events"], "one its targets send"));
                    println!("environments  {}", all(&v["environments"], "environment"));
                }
                let targets = v["targets"].as_array().cloned().unwrap_or_default();
                if targets.is_empty() {
                    eprintln!("{}", if v["member"] == true { "no email target of the project reaches you" } else { "you have no role on the project: its email doesn't reach you" });
                }
                for t in targets {
                    println!("{}  {}  events {}", s(&t["id"]), s(&t["host"]), t["events"]);
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Notifications { target, chat, channel, add, kind, region, events, only_env, only_service, previews, every_env, every_service, remove, test, edit, deliveries, redeliver, email, to, escalate_after, escalate_to, no_escalate, .. } => {
            if add.is_none() && edit.is_none() && !email && chat.is_none() && (events.is_some() || !only_env.is_empty() || !only_service.is_empty() || previews.is_some() || escalate_after.is_some()) {
                bail!("--events, --only-env, --only-service, --previews and --escalate-after go with --add, --chat, --email or --edit");
            }
            if to.is_some() && !email && edit.is_none() && kind != "email" {
                bail!("--to goes with --email or --edit (an email target's)");
            }
            let escalate = escalate_after.zip(escalate_to).map(|(after_min, to)| json!({ "after_min": after_min, "to": to }));
            let (add, kind) = if email { (Some(String::new()), "email".to_string()) } else { (add, kind) };
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/notifications", enc(&s(&svc["project"])));
            let events: Option<Vec<String>> = events.map(|e| e.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
            if let Some(install) = chat {
                let mut body = json!({ "install": install, "channel": channel, "environments": only_env, "services": only_service, "previews": previews.unwrap_or(false) });
                if let Some(e) = events {
                    body["events"] = json!(e);
                }
                if let Some(e) = escalate {
                    body["escalate"] = e;
                }
                let t = api.post(&format!("/v1/apps/projects/{}/chat", enc(&s(&svc["project"]))), body).await?;
                if !json_out {
                    println!("{}  {} {}  events {}", s(&t["id"]), s(&t["kind"]), s(&t["host"]), t["events"]);
                    eprintln!("a press there acts as the person who pressed: each links their roll account once, from the link roll gives them in chat");
                    return Ok(());
                }
                t
            } else if let Some(id) = edit {
                let mut body = serde_json::Map::new();
                if let Some(e) = events {
                    body.insert("events".into(), json!(e));
                }
                if !only_env.is_empty() {
                    body.insert("environments".into(), json!(only_env));
                }
                if !only_service.is_empty() {
                    body.insert("services".into(), json!(only_service));
                }
                if let Some(p) = previews {
                    body.insert("previews".into(), json!(p));
                }
                if every_env {
                    body.insert("environments".into(), json!([]));
                }
                if every_service {
                    body.insert("services".into(), json!([]));
                }
                if let Some(e) = &escalate {
                    body.insert("escalate".into(), e.clone());
                }
                if no_escalate {
                    body.insert("escalate".into(), Value::Null);
                }
                if let Some(t) = &to {
                    body.insert("to".into(), json!(t));
                }
                if body.is_empty() {
                    bail!("nothing to change: --events, --only-env, --only-service, --previews, --escalate-after or --to");
                }
                let t = api.call(reqwest::Method::PATCH, &format!("{path}/{}", enc(&id)), Some(Value::Object(body))).await?;
                if !json_out {
                    println!("{}  {} {}  events {}", s(&t["id"]), s(&t["kind"]), s(&t["host"]), t["events"]);
                    return Ok(());
                }
                t
            } else if let Some(url) = add {
                let mut body = json!({ "kind": kind, "url": url, "environments": only_env, "services": only_service, "previews": previews.unwrap_or(false) });
                // An on-call service's key, not a URL.
                if let Some(field) = match kind.as_str() {
                    "pagerduty" => Some("routing_key"),
                    "opsgenie" => Some("api_key"),
                    _ => None,
                } {
                    let key = if url == "-" { secret_from_stdin("the integration's key")? } else { url.clone() };
                    let o = body.as_object_mut().expect("object");
                    o.remove("url");
                    o.insert(field.into(), json!(key));
                    if let Some(r) = &region {
                        o.insert("region".into(), json!(r));
                    }
                }
                if kind == "email" {
                    let o = body.as_object_mut().expect("object");
                    o.remove("url");
                    if let Some(t) = &to {
                        o.insert("to".into(), json!(t));
                    }
                }
                if let Some(e) = events {
                    body["events"] = json!(e);
                }
                if let Some(e) = escalate {
                    body["escalate"] = e;
                }
                let t = api.post(&path, body).await?;
                if !json_out {
                    println!("{}  {} {}  events {}", s(&t["id"]), s(&t["kind"]), s(&t["host"]), t["events"]);
                    if let Some(secret) = t["secret"].as_str() {
                        println!("secret {secret}");
                        eprintln!("the secret is shown once: check X-Roll-Signature-256 with it");
                    }
                    return Ok(());
                }
                t
            } else if let Some(id) = remove {
                api.call(reqwest::Method::DELETE, &format!("{path}/{}", enc(&id)), None).await?;
                json!({ "deleted": id })
            } else if let (Some(id), Some(did)) = (&deliveries, redeliver) {
                let d = api.post(&format!("{path}/{}/deliveries/{}/redeliver", enc(id), enc(&did)), json!({})).await?;
                if !json_out {
                    println!("{} {} queued again", s(&d["id"]), s(&d["kind"]));
                    return Ok(());
                }
                d
            } else if let Some(id) = deliveries {
                let v = api.get(&format!("{path}/{}/deliveries", enc(&id))).await?;
                if !json_out {
                    for d in v.as_array().into_iter().flatten() {
                        let t = d["at"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default();
                        let how = d["error"].as_str().map(str::to_string).or(d["code"].as_u64().map(|c| format!("answered {c}"))).unwrap_or_default();
                        let tries = d["attempts"].as_u64().unwrap_or(0);
                        println!("{}  {t}  {:<9} {:<24} {tries} {}  {how}", s(&d["id"]), s(&d["status"]), s(&d["kind"]), if tries == 1 { "try " } else { "tries" });
                    }
                    return Ok(());
                }
                v
            } else if let Some(id) = test {
                let r = api.post(&format!("{path}/{}/test", enc(&id)), json!({})).await?;
                if !json_out {
                    match (r["ok"] == true, r["code"].as_u64(), r["error"].as_str()) {
                        (true, code, _) => println!("delivered{}", code.map(|c| format!(" ({c})")).unwrap_or_default()),
                        (false, code, error) => bail!("not delivered: {}", error.map(str::to_string).or(code.map(|c| format!("answered {c}"))).unwrap_or_else(|| "no answer".into())),
                    }
                    return Ok(());
                }
                r
            } else {
                let v = api.get(&path).await?;
                if !json_out {
                    for t in v.as_array().into_iter().flatten() {
                        println!("{}  {:<8} {}  {}", s(&t["id"]), s(&t["kind"]), s(&t["host"]), t["events"]);
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::StatusPage { target, title, item, delete, incident, update, state, text, starts, ends, domain, verify_domain, remove_domain } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/status-page", enc(&s(&svc["project"])));
            if domain.is_some() || verify_domain || remove_domain {
                let path = format!("{path}/domain");
                if remove_domain {
                    api.call(reqwest::Method::DELETE, &path, None).await?;
                    json!({ "removed": true })
                } else {
                    let d = match domain {
                        Some(h) => api.post(&path, json!({ "hostname": h })).await?,
                        None => api.post(&format!("{path}/verify"), json!({})).await?,
                    };
                    if !json_out {
                        println!("{} {}", s(&d["hostname"]), s(&d["status"]));
                        if d["status"] != "active" {
                            if d["record"] != "txt" {
                                println!("  CNAME {} → {}", s(&d["hostname"]), s(&d["target"]));
                            }
                            if d["record"] != "cname" {
                                println!("  TXT   _roll-challenge.{} = {}", s(&d["hostname"]), s(&d["token"]));
                            }
                            if let Some(e) = d["error"].as_str() {
                                println!("  {e}");
                            }
                        }
                        return Ok(());
                    }
                    d
                }
            } else if delete {
                api.call(reqwest::Method::DELETE, &path, None).await?;
                json!({ "deleted": true })
            } else if let Some(t) = incident {
                let text = text.ok_or_else(|| anyhow::anyhow!("--incident takes --text: what the page says about it"))?;
                let mut b = json!({ "title": t, "text": text });
                if let Some(st) = state {
                    b["state"] = json!(st);
                }
                if let (Some(f), Some(u)) = (&starts, &ends) {
                    let ms = |t: &str| chrono::DateTime::parse_from_rfc3339(t).map(|d| d.timestamp_millis()).map_err(|e| anyhow::anyhow!("{t}: {e} (RFC 3339, like 2026-12-01T02:00:00Z)"));
                    b["state"] = json!("scheduled");
                    b["starts_at"] = json!(ms(f)?);
                    b["ends_at"] = json!(ms(u)?);
                }
                api.post(&format!("{path}/incidents"), b).await?
            } else if let Some(id) = update {
                let (Some(st), Some(text)) = (state, text) else { bail!("--update takes --state and --text") };
                api.post(&format!("{path}/incidents/{}/updates", enc(&id)), json!({ "state": st, "text": text })).await?;
                json!({ "updated": id })
            } else if title.is_some() || !item.is_empty() {
                let mut b = serde_json::Map::new();
                if let Some(t) = title {
                    b.insert("title".into(), json!(t));
                }
                if !item.is_empty() {
                    let mut items = Vec::new();
                    for i in &item {
                        let parts: Vec<&str> = i.splitn(3, '/').collect();
                        let [svc_name, env, what] = parts[..] else { bail!("--item is SERVICE/ENV/check:NAME or SERVICE/ENV/heartbeat:NAME") };
                        let id = service(api, &Target { service: Some(svc_name.to_string()), project: target.project.clone(), env: env.to_string() }).await?["id"].clone();
                        match what.split_once(':') {
                            Some(("check", n)) => items.push(json!({ "service": id, "environment": env, "check": n })),
                            Some(("heartbeat", n)) => items.push(json!({ "service": id, "environment": env, "heartbeat": n })),
                            _ => bail!("--item is SERVICE/ENV/check:NAME or SERVICE/ENV/heartbeat:NAME"),
                        }
                    }
                    b.insert("items".into(), json!(items));
                }
                let p = api.call(reqwest::Method::PUT, &path, Some(Value::Object(b))).await?;
                if !json_out {
                    println!("{}", s(&p["url"]));
                    return Ok(());
                }
                p
            } else {
                let p = api.get(&path).await?;
                let inc = api.get(&format!("{path}/incidents")).await?;
                if !json_out {
                    println!("{}  {}", s(&p["title"]), s(&p["url"]));
                    for i in inc["incidents"].as_array().into_iter().flatten() {
                        println!("{}  {}  {}{}", s(&i["id"]), s(&i["state"]), s(&i["title"]), if i["automatic"] == true { "  (automatic)" } else { "" });
                    }
                    return Ok(());
                }
                json!({ "page": p, "incidents": inc["incidents"] })
            }
        }
        AppsCmd::Signing { target, keys, not_required, remove } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/signing", enc(&s(&svc["project"])));
            let v = if remove {
                api.call(reqwest::Method::DELETE, &path, None).await?;
                json!({ "keys": [], "required": false })
            } else if !keys.is_empty() {
                let pems = keys.iter().map(|k| std::fs::read_to_string(k).with_context(|| format!("reading {}", k.display()))).collect::<anyhow::Result<Vec<_>>>()?;
                api.call(reqwest::Method::PUT, &path, Some(json!({ "keys": pems, "required": !not_required }))).await?
            } else {
                api.get(&path).await?
            };
            if !json_out {
                let n = v["keys"].as_array().map_or(0, Vec::len);
                println!("{}", match (n, v["required"].as_bool().unwrap_or(false)) {
                    (0, _) => "no signing rule: any image deploys".to_string(),
                    (n, true) => format!("image services' images must be signed by one of {n} key(s)"),
                    (n, false) => format!("{n} key(s) kept, not required"),
                });
                return Ok(());
            }
            v
        }
        AppsCmd::Image { deployment, target, output } => {
            use std::io::{IsTerminal, Write};
            if output.is_none() && std::io::stdout().is_terminal() {
                bail!("an image is binary: pipe it (`roll apps image {deployment} | docker load`) or write it with -o image.tar");
            }
            let svc = service(api, &target).await?;
            let mut req = api.http.get(format!("{}{}/deploys/{}/image", api.base, env_path(&svc, &target.env), enc(&deployment)));
            if let Some(k) = &api.key {
                req = req.roll_auth(k);
            }
            let mut res = req.send().await.with_context(|| format!("can't reach {}", api.base))?;
            if !res.status().is_success() {
                let st = res.status();
                let v: Value = res.json().await.unwrap_or(Value::Null);
                bail!("{}", v["error"].as_str().unwrap_or(st.as_str()));
            }
            let mut out: Box<dyn Write> = match &output {
                Some(p) => Box::new(std::fs::File::create(p).with_context(|| format!("can't write {}", p.display()))?),
                None => Box::new(std::io::stdout().lock()),
            };
            let mut n = 0u64;
            while let Some(chunk) = res.chunk().await? {
                n += chunk.len() as u64;
                out.write_all(&chunk)?;
            }
            out.flush()?;
            eprintln!("{} MiB of {deployment}'s image", n >> 20);
            return Ok(());
        }
        AppsCmd::Alerts { target, ack, closed, all, before, limit } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/alerts", enc(&s(&svc["project"])));
            let when = |v: &Value| v.as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
            if let Some(id) = ack {
                let a = api.post(&format!("{path}/{}/ack", enc(&id)), json!({})).await?;
                if !json_out {
                    println!("{}  acknowledged by {} at {}", s(&a["id"]), s(&a["acked"]["by"]), when(&a["acked"]["at"]));
                    return Ok(());
                }
                a
            } else {
                let state = if all { "all" } else if closed { "closed" } else { "open" };
                let q: Vec<String> = [(state != "open").then(|| format!("state={state}")), before.map(|b| format!("before={b}")), limit.map(|l| format!("limit={l}"))].into_iter().flatten().collect();
                let v = api.get(&if q.is_empty() { path } else { format!("{path}?{}", q.join("&")) }).await?;
                if !json_out {
                    let rows = v.as_array().cloned().unwrap_or_default();
                    for a in &rows {
                        let acked = a["acked"]["by"].as_str();
                        let state = match (a["closed_at"].as_i64(), a["opened_at"].as_i64()) {
                            // A closed one: how long it lasted, and who had acknowledged it.
                            (Some(end), Some(start)) => format!("closed after {}{}", lasted(end - start), acked.map(|by| format!(", acked by {by}")).unwrap_or_default()),
                            _ => match acked {
                                Some(by) => format!("acked by {by}"),
                                None if a["escalated_at"].is_i64() => "escalated".into(),
                                None => "open".into(),
                            },
                        };
                        println!("{}  {}  {:<16} {}  {}", s(&a["id"]), when(&a["opened_at"]), state, s(&a["kind"]), s(&a["about"]));
                    }
                    // A full page may have more behind it: say how to read on.
                    if let Some(last) = rows.last().and_then(|a| a["seq"].as_i64()).filter(|_| rows.len() as u32 >= limit.unwrap_or(100).clamp(1, 100)) {
                        let which = if all { " --all" } else if closed { " --closed" } else { "" };
                        eprintln!("older: roll apps alerts{which} --before {last}");
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Silence { target, duration, reason, alerts, every, timezone, end } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/silences", env_path(&svc, &target.env));
            if let Some(id) = end {
                api.call(reqwest::Method::DELETE, &format!("{path}/{}", enc(&id)), None).await?;
                json!({ "ended": id })
            } else if duration.is_some() || !every.is_empty() {
                let until = match duration {
                    Some(d) => Some(chrono::Utc::now().timestamp_millis() + ago_ms(&d).map_err(|_| anyhow::anyhow!("--for is a duration like 30m, 2h or 1d"))?),
                    None => None,
                };
                let mut body = json!({ "until": until, "reason": reason, "alerts": alerts });
                if !every.is_empty() {
                    let windows = every
                        .iter()
                        .map(|w| w.split_once('-').map(|(from, to)| json!({ "from": from.trim(), "to": to.trim() })).ok_or_else(|| anyhow::anyhow!("--every is a weekly window like \"sat 02:00-sat 04:00\"")))
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    body["every"] = json!({ "windows": windows, "timezone": timezone });
                }
                let v = api.post(&path, body).await?;
                if !json_out {
                    let at = v["until"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
                    println!("{}  quiet {}until {at}", s(&v["id"]), if every.is_empty() { String::new() } else { format!("in {} ", every.join(", ")) });
                    return Ok(());
                }
                v
            } else {
                let v = api.get(&path).await?;
                if !json_out {
                    for x in v.as_array().into_iter().flatten() {
                        let at = x["until"].as_i64().and_then(chrono::DateTime::from_timestamp_millis).map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
                        let what = x["alerts"].as_array().filter(|a| !a.is_empty()).map(|a| a.iter().map(s).collect::<Vec<_>>().join(", ")).unwrap_or_else(|| "every alert".into());
                        let windows = x["every"]["windows"].as_array().map(|w| format!("  in {}", w.iter().map(|w| format!("{}-{}", s(&w["from"]), s(&w["to"]))).collect::<Vec<_>>().join(", "))).unwrap_or_default();
                        println!("{}  until {at}{windows}  {what}  {}", s(&x["id"]), s(&x["reason"]));
                    }
                    return Ok(());
                }
                v
            }
        }
        AppsCmd::Limits { target, alert, hard } => {
            let svc = service(api, &target).await?;
            let path = format!("/v1/apps/projects/{}/limits", enc(&s(&svc["project"])));
            let mut v = api.get(&path).await?;
            if alert.is_some() || hard.is_some() {
                // Unset flags keep what's there; 0 removes a limit.
                let pick = |given: Option<f64>, k: &str| match given {
                    Some(x) if x <= 0.0 => Value::Null,
                    Some(x) => json!(x),
                    None => v[k].clone(),
                };
                let body = json!({ "alert_usd": pick(alert, "alert_usd"), "hard_usd": pick(hard, "hard_usd") });
                v = api.call(reqwest::Method::PUT, &path, Some(body)).await?;
            }
            if !json_out {
                let usd = |k: &str| v[k].as_f64().map_or("none".to_string(), |x| format!("${x:.2}"));
                println!("this month  ${:.2}{}", v["month_usd"].as_f64().unwrap_or(0.0), if v["capped"] == true { "  (paused: at its limit)" } else { "" });
                println!("alert       {}", usd("alert_usd"));
                println!("hard limit  {}", usd("hard_usd"));
                // What the project's account may use over all its projects, where there's such a limit.
                if let (Some(used), Some(most)) = (v["account"]["month_usd"].as_f64(), v["account"]["limit_usd"].as_f64()) {
                    println!("account     ${used:.2} of ${most:.2} a month over all its projects{}", if v["account"]["capped"] == true { "  (paused until next month)" } else { "" });
                }
                if v["account"]["billed"] == true && v["account"]["capped"] == true {
                    println!("account     its plan covers no more this month: its spend cap, or an unpaid invoice (roll billing)");
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Advice { target } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/advice", env_path(&svc, &target.env))).await?;
            if !json_out {
                let all = v["advice"].as_array().cloned().unwrap_or_default();
                if all.is_empty() {
                    println!("nothing to change: {} minutes of the last {} days read", v["minutes"], v["days"]);
                }
                for a in &all {
                    let saving = a["saving_usd_month"].as_f64().map(|u| format!(" (saves ≈ ${u:.2} a month)")).unwrap_or_default();
                    println!("{}: {}{saving}", s(&a["kind"]), s(&a["message"]));
                    if let Some(run) = a["set"]["run"].as_object() {
                        println!("  set: {}", run.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" "));
                    }
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Quote { cpu, memory, min, max } => {
            let mut run = serde_json::Map::new();
            for (k, v) in [("cpu", cpu.map(|c| json!(c))), ("memory_mb", memory.map(|m| json!(m))), ("min_instances", min.map(|m| json!(m))), ("max_instances", max.map(|m| json!(m)))] {
                if let Some(v) = v {
                    run.insert(k.into(), v);
                }
            }
            let v = api.post("/v1/apps/quote", json!({ "run": run })).await?;
            if !json_out {
                let usd = |k: &str| v[k].as_f64().map(|u| format!("${u:.4}")).unwrap_or_else(|| "-".into());
                println!("an instance-hour {}, idle {}", usd("instance_hour"), usd("idle_hour"));
                println!("a month: ${:.2} at least, ${:.2} at most{}", v["month"]["least"].as_f64().unwrap_or(0.0), v["month"]["most"].as_f64().unwrap_or(0.0), if v["scales_to_zero"] == true { " (asleep when idle costs nothing)" } else { "" });
                if let Some(n) = v["note"].as_str().filter(|n| !n.is_empty()) {
                    println!("{n}");
                }
                return Ok(());
            }
            v
        }
        AppsCmd::Provenance { deployment, target } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/deploys/{}/provenance", env_path(&svc, &target.env), enc(&deployment))).await?;
            if !json_out {
                use base64::Engine;
                let statement: Value = base64::engine::general_purpose::STANDARD.decode(v["payload"].as_str().unwrap_or_default()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
                for sub in statement["subject"].as_array().into_iter().flatten() {
                    println!("image     {}@sha256:{}", s(&sub["name"]), s(&sub["digest"]["sha256"]));
                }
                let pred = &statement["predicate"];
                println!("builder   {}", s(&pred["runDetails"]["builder"]["id"]));
                println!("build     {}", s(&pred["buildDefinition"]["buildType"]));
                for d in pred["buildDefinition"]["resolvedDependencies"].as_array().into_iter().flatten() {
                    let digest = d["digest"].as_object().and_then(|o| o.iter().next()).map(|(k, v)| format!(" {k}:{}", v.as_str().unwrap_or(""))).unwrap_or_default();
                    println!("from      {}{digest}", s(&d["uri"]));
                }
                println!("signed    {} (--json for the DSSE envelope)", v["signatures"].as_array().map_or(0, Vec::len));
                return Ok(());
            }
            v
        }
        AppsCmd::Usage { target, by_service: true, month, .. } => {
            let svc = service(api, &target).await?;
            let q = month.map(|m| format!("?month={}", enc(&m))).unwrap_or_default();
            let v = api.get(&format!("/v1/apps/projects/{}/usage{q}", enc(&s(&svc["project"])))).await?;
            if !json_out {
                for r in v["rows"].as_array().into_iter().flatten() {
                    let what = if r["deleted"] == true { "deleted services".to_string() } else { format!("{} {}", s(&r["name"]), if r["previews"] == true { "previews".to_string() } else { s(&r["environment"]) }) };
                    println!("{:>10}  {what}", format!("${:.2}", r["usd"].as_f64().unwrap_or(0.0)));
                }
                let projected = v["projected_usd"].as_f64().map(|p| format!(" (≈ ${p:.2} by the month's end)")).unwrap_or_default();
                println!("{:>10}  in all, {}{projected}", format!("${:.2}", v["total_usd"].as_f64().unwrap_or(0.0)), s(&v["month"]));
                return Ok(());
            }
            v
        }
        AppsCmd::Usage { target, days, .. } => {
            let svc = service(api, &target).await?;
            let v = api.get(&format!("{}/usage?days={days}", env_path(&svc, &target.env))).await?;
            if !json_out {
                let total = |k: &str| v["days"].as_array().map(|a| a.iter().filter_map(|d| d[k].as_f64()).sum::<f64>()).unwrap_or(0.0);
                println!("CPU      {:.1} vCPU-s", total("cpu_seconds"));
                println!("memory   {:.1} GB-s", total("gb_seconds"));
                println!("requests {}", total("requests"));
                println!("egress   {}", crate::bytes(total("egress_bytes")));
                println!("builds   {:.1} min", total("build_seconds") / 60.0);
                if total("stored_gb_hours") > 0.0 {
                    println!("logs     {:.3} GB-h past a week", total("stored_gb_hours"));
                }
                println!("cost     ${:.4} over {days} days", v["total_usd"].as_f64().unwrap_or(0.0));
                return Ok(());
            }
            v
        }
        AppsCmd::Env { target, all_services, branch, no_branch, variables_from, data, wait_for_ci, run, region, follow_tag, deploy_tags, redeploy_on_secrets, vitals, csp_reports, hsts, egress, egress_host, private, open, signed_in, sso, maintenance, serve, pause, resume, resume_deploys, hold, allow_ip, allow_any, rate_limit, no_rate_limit, firewall, no_firewall, header, no_headers, route, no_routes, redirects, no_redirects, error_page, maintenance_page, roll_pages, freeze, unfreeze, rotate_config, set } => {
            let svc = service(api, &target).await?;
            if rotate_config {
                let e = api.post(&format!("{}/config/rotate", env_path(&svc, &target.env)), json!({})).await?;
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&e)?);
                } else {
                    println!("{}: a new ROLL_CONFIG_URL; the old one reads until a deploy made now is live (`roll apps redeploy`)", target.env);
                }
                return Ok(());
            }
            // Only what was asked changes: no `--branch` keeps the one it has.
            let mut body = serde_json::Map::new();
            if let Some(reason) = freeze {
                body.insert("freeze".into(), if reason.is_empty() { json!({}) } else { json!({ "reason": reason }) });
            } else if unfreeze {
                body.insert("freeze".into(), Value::Null);
            }
            for s in &set {
                let (k, v) = s.split_once('=').ok_or_else(|| anyhow::anyhow!("--set is FIELD=JSON (--set 'mirror={{\"environment\":\"staging\",\"percent\":5}}')"))?;
                let v: Value = serde_json::from_str(v).map_err(|e| anyhow::anyhow!("--set {k}: its value is JSON ({e}); a string is quoted: --set '{k}=\"…\"'"))?;
                body.insert(k.trim().to_string(), v);
            }
            if let Some(b) = branch {
                body.insert("branch".into(), json!(b));
            } else if no_branch {
                body.insert("branch".into(), Value::Null);
            }
            if let Some(f) = variables_from {
                body.insert("variables_from".into(), json!(f));
            }
            if let Some(d) = &data {
                body.insert("data".into(), if d == "none" { Value::Null } else { json!(d) });
            }
            if let Some(w) = wait_for_ci {
                body.insert("wait_for_ci".into(), json!(w));
            }
            if let Some(r) = redeploy_on_secrets {
                body.insert("redeploy_on_secrets".into(), json!(r));
            }
            if let Some(v) = vitals {
                body.insert("vitals".into(), json!(v));
            }
            if let Some(v) = csp_reports {
                body.insert("csp_reports".into(), json!(v));
            }
            if let Some(h) = &hsts {
                body.insert("hsts".into(), hsts_body(h)?);
            }
            if let Some(f) = follow_tag {
                body.insert("follow_tag".into(), json!(f));
            }
            if let Some(p) = deploy_tags {
                body.insert("deploy_tags".into(), if p == "none" { Value::Null } else { json!(p) });
            }
            if signed_in {
                body.insert("access".into(), json!({ "signed_in": true }));
            }
            if let Some(s) = sso {
                let (provider, allow) = s.split_once(':').ok_or_else(|| anyhow::anyhow!("--sso is PROVIDER:ALLOW, as github:@acme.com,org:acme"))?;
                body.insert("access".into(), json!({ "sso": { "provider": provider, "allow": allow.split(',').map(str::trim).filter(|a| !a.is_empty()).collect::<Vec<_>>() } }));
            }
            if let Some(mode) = egress {
                body.insert("egress".into(), json!({ "mode": mode, "hosts": egress_host }));
            }
            if pause || resume {
                body.insert("paused".into(), json!(pause));
            }
            if resume_deploys {
                body.insert("held".into(), json!(false));
            } else if hold {
                body.insert("held".into(), json!(true));
            }
            if let Some(note) = maintenance {
                body.insert("maintenance".into(), json!({ "message": Some(note).filter(|n| !n.is_empty()) }));
            } else if serve {
                body.insert("maintenance".into(), json!(false));
            }
            if !allow_ip.is_empty() {
                body.insert("allow_ips".into(), json!(allow_ip));
            } else if allow_any {
                body.insert("allow_ips".into(), Value::Null);
            }
            if let Some(r) = rate_limit {
                let (n, burst) = r.split_once(':').map_or((r.as_str(), None), |(n, b)| (n, Some(b)));
                let n: u32 = n.parse().map_err(|_| anyhow::anyhow!("--rate-limit is N or N:BURST"))?;
                let mut l = json!({ "per_minute": n });
                if let Some(b) = burst {
                    l["burst"] = json!(b.parse::<u32>().map_err(|_| anyhow::anyhow!("--rate-limit is N or N:BURST"))?);
                }
                body.insert("rate_limit".into(), l);
            } else if no_rate_limit {
                body.insert("rate_limit".into(), Value::Null);
            }
            if !firewall.is_empty() {
                body.insert("firewall".into(), Value::Array(firewall.iter().map(|r| firewall_rule(r)).collect::<anyhow::Result<_>>()?));
            } else if no_firewall {
                body.insert("firewall".into(), Value::Null);
            }
            if !header.is_empty() {
                body.insert("headers".into(), header_rules(&header)?);
            } else if no_headers {
                body.insert("headers".into(), Value::Null);
            }
            if !route.is_empty() {
                let rs = route
                    .iter()
                    .map(|r| r.split_once('=').map(|(p, s)| json!({ "path": p.trim(), "service": s.trim() })).ok_or_else(|| anyhow::anyhow!("--route is PATH=SERVICE, like /api/*=api")))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                body.insert("routes".into(), Value::Array(rs));
            } else if no_routes {
                body.insert("routes".into(), Value::Null);
            }
            if let Some(f) = &redirects {
                let text = std::fs::read_to_string(f).map_err(|e| anyhow::anyhow!("{}: {e}", f.display()))?;
                body.insert("redirects".into(), json!(text));
            } else if no_redirects {
                body.insert("redirects".into(), Value::Null);
            }
            let mut pages = serde_json::Map::new();
            for (k, f) in [("error", &error_page), ("maintenance", &maintenance_page)] {
                if let Some(f) = f {
                    pages.insert(k.into(), json!(std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?));
                }
            }
            if roll_pages {
                pages.extend([("error".into(), Value::Null), ("maintenance".into(), Value::Null)]);
            }
            if !pages.is_empty() {
                body.insert("pages".into(), Value::Object(pages));
            }
            // A new access token, made here: only its link shows it, once.
            let token = private.then(new_token);
            if let Some(t) = &token {
                body.insert("access".into(), json!({ "token": t }));
            } else if open {
                body.insert("access".into(), Value::Null);
            }
            if !run.is_empty() || region.is_some() {
                let mut r = serde_json::Map::new();
                if let Some(reg) = &region {
                    r.insert("region".into(), if reg.is_empty() { Value::Null } else { json!(reg) });
                }
                for kv in &run {
                    let (k, v) = kv.split_once('=').ok_or_else(|| anyhow::anyhow!("--run is field=value, like min_instances=1"))?;
                    let v = match v.trim() {
                        "" => Value::Null,
                        n => serde_json::from_str::<serde_json::Number>(n).map(Value::Number).map_err(|_| anyhow::anyhow!("--run {k}: {n} isn't a number"))?,
                    };
                    r.insert(k.trim().to_string(), v);
                }
                body.insert("run".into(), Value::Object(r));
            }
            if all_services {
                // Each service's own call (each is authorized for that service, as one at a time):
                // what worked and what didn't, never a half-done project reported as done.
                let all = api.get(&format!("/v1/apps/projects/{}/services", enc(&s(&svc["project"])))).await?;
                let mut out = Vec::new();
                let mut failed = 0;
                for one in all.as_array().into_iter().flatten() {
                    let r = api.call(reqwest::Method::PUT, &env_path(one, &target.env), Some(Value::Object(body.clone()))).await;
                    if !json_out {
                        match &r {
                            Ok(e) => println!("{:<24} {}", s(&one["name"]), e["url"].as_str().unwrap_or("")),
                            Err(err) => println!("{:<24} failed: {err:#}", s(&one["name"])),
                        }
                    }
                    failed += r.is_err() as usize;
                    out.push(match r {
                        Ok(e) => json!({ "service": one["id"], "environment": e }),
                        Err(err) => json!({ "service": one["id"], "error": format!("{err:#}") }),
                    });
                }
                if failed > 0 {
                    if json_out {
                        println!("{}", serde_json::to_string_pretty(&out)?);
                    }
                    bail!("{failed} of {} services didn't get {}", out.len(), target.env);
                }
                if json_out {
                    println!("{}", serde_json::to_string_pretty(&out)?);
                }
                return Ok(());
            }
            let e = api.call(reqwest::Method::PUT, &env_path(&svc, &target.env), Some(Value::Object(body))).await?;
            if !json_out {
                shares_production_data(&target.env, &e);
                print_place(&e);
            }
            if let (Some(t), Some(url)) = (&token, e["url"].as_str()) {
                println!("{url}/?roll_access={t}");
                eprintln!("shown once: only visitors with this link get in (it sets a cookie)");
                return Ok(());
            }
            e
        }
        AppsCmd::EnvDiff { from, sync, target } => {
            let svc = service(api, &target).await?;
            let path = format!("{}/diff?from={}", env_path(&svc, &target.env), enc(&from));
            let mut d = api.get(&path).await?;
            if sync {
                let v = &d["variables"];
                let names: Vec<Value> = v["missing"].as_array().into_iter().flatten().filter(|m| m["sealed"] != true).map(|m| m["name"].clone()).chain(v["differ"].as_array().into_iter().flatten().cloned()).collect();
                if !names.is_empty() {
                    api.call(reqwest::Method::PATCH, &format!("{}/variables", env_path(&svc, &target.env)), Some(json!({ "copy_from": from, "copy": names }))).await?;
                }
                for x in d["settings"].as_array().into_iter().flatten() {
                    api.call(reqwest::Method::PUT, &env_path(&svc, &target.env), Some(x["put"].clone())).await?;
                }
                d = api.get(&path).await?;
            }
            if !json_out {
                let (v, to) = (&d["variables"], &target.env);
                let names = |x: &Value| x.as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect::<Vec<_>>();
                for m in v["missing"].as_array().into_iter().flatten() {
                    println!("variable {}  only in {from}{}", s(&m["name"]), if m["sealed"] == true { " (sealed: set it by hand)" } else { "" });
                }
                for n in names(&v["differ"]) {
                    println!("variable {n}  another value in {to}");
                }
                for n in names(&v["extra"]) {
                    println!("variable {n}  only in {to}");
                }
                for x in d["settings"].as_array().into_iter().flatten() {
                    println!("{}  {} in {to}, {} in {from}", s(&x["field"]), x["to"], x["from"]);
                }
                if v["differ"].is_null() {
                    eprintln!("values weren't compared: that needs reveal on both environments");
                }
                return Ok(());
            }
            d
        }
        AppsCmd::EnvDelete { target, yes } => {
            let svc = service(api, &target).await?;
            confirm(yes, &target.env, "the environment's instances, domains, variables and volume")?;
            api.call(reqwest::Method::DELETE, &env_path(&svc, &target.env), None).await?;
            json!({ "deleted": target.env })
        }
    };
    if json_out {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        human(&out)?;
    }
    Ok(())
}

/// An environment's access token: 32 characters of lowercase base32 from the OS's randomness
/// (the dashboard's are the same shape).
pub(crate) fn new_token() -> String {
    const ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = [0u8; 32];
    roll_crypto::random(&mut b);
    b.iter().map(|x| ALPHABET[(x & 31) as usize] as char).collect()
}

/// A firewall rule as typed: `<allow|deny> [/path] [method=A,B] [ua=the rest of the line]`.
fn firewall_rule(line: &str) -> anyhow::Result<Value> {
    let mut words = line.split_whitespace();
    let action = words.next().filter(|a| ["allow", "deny", "limit", "challenge", "log"].contains(a)).ok_or_else(|| anyhow::anyhow!("a firewall rule starts with allow, deny, limit, challenge or log: {line:?}"))?;
    let mut rule = json!({ "action": action });
    // `limit N[:BURST] …`: N a minute a client through the rule.
    if action == "limit" {
        let rate = words.next().ok_or_else(|| anyhow::anyhow!("limit takes a rate, `limit 10[:20] /login`: {line:?}"))?;
        let (n, b) = rate.split_once(':').map_or((rate, None), |(n, b)| (n, Some(b)));
        rule["per_minute"] = json!(n.parse::<u32>().map_err(|_| anyhow::anyhow!("{rate:?} in {line:?}: requests a minute, `10` or `10:20`"))?);
        if let Some(b) = b {
            rule["burst"] = json!(b.parse::<u32>().map_err(|_| anyhow::anyhow!("{rate:?} in {line:?}: a burst is a number"))?);
        }
    }
    let rest: Vec<&str> = words.collect();
    for (i, w) in rest.iter().enumerate() {
        if let Some(ua) = w.strip_prefix("ua=") {
            rule["user_agent"] = json!(std::iter::once(ua).chain(rest[i + 1..].iter().copied()).collect::<Vec<_>>().join(" "));
            break;
        } else if let Some(m) = w.strip_prefix("method=") {
            rule["methods"] = json!(m.split(',').filter(|m| !m.is_empty()).collect::<Vec<_>>());
        } else if let Some(ips) = w.strip_prefix("ip=") {
            rule["ips"] = json!(ips.split(',').filter(|m| !m.is_empty()).collect::<Vec<_>>());
        } else if let Some((k, v)) = ["header=", "cookie=", "query="].iter().find_map(|p| w.strip_prefix(p).map(|v| (p.trim_end_matches('='), v))) {
            // `name[:contains]`: there, or there and holding that.
            rule[k] = match v.split_once(':') {
                Some((name, contains)) => json!({ "name": name, "contains": contains }),
                None => json!({ "name": v }),
            };
        } else if let Some(k) = w.strip_prefix("key=") {
            rule["key"] = json!(k);
        } else if let Some(b) = w.strip_prefix("bots=") {
            rule["bots"] = json!(b.split(',').filter(|b| !b.is_empty()).collect::<Vec<_>>());
        } else if let Some(b) = w.strip_prefix("attacks=") {
            rule["attacks"] = json!(b.split(',').filter(|b| !b.is_empty()).collect::<Vec<_>>());
        } else if w.starts_with('/') {
            rule["path"] = json!(w);
        } else {
            anyhow::bail!("{w:?} in {line:?}: a path (/…), method=…, ip=…, header=…, cookie=…, query=…, key=…, bots=…, attacks=…, or ua=…");
        }
    }
    Ok(rule)
}


/// `--header` lines (`[!][/path] Name: value`) as the API's rules: those of one path and `!` are
/// one rule, as the dashboard's editor groups them.
fn header_rules(lines: &[String]) -> anyhow::Result<Value> {
    let mut rules: Vec<(Option<String>, bool, serde_json::Map<String, Value>)> = Vec::new();
    for raw in lines {
        let mut l = raw.trim();
        let replace = l.starts_with('!');
        if replace {
            l = l[1..].trim_start();
        }
        let mut path = None;
        if l.starts_with('/') {
            let (p, rest) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
            path = Some(p.to_string());
            l = rest.trim();
        }
        let (name, value) = l.split_once(':').filter(|(n, _)| !n.trim().is_empty()).ok_or_else(|| anyhow::anyhow!("--header is [!][/path] Name: value, not {raw:?}"))?;
        match rules.iter_mut().find(|(p, r, _)| *p == path && *r == replace) {
            Some((_, _, set)) => {
                set.insert(name.trim().to_string(), json!(value.trim()));
            }
            None => rules.push((path, replace, serde_json::Map::from_iter([(name.trim().to_string(), json!(value.trim()))]))),
        }
    }
    Ok(Value::Array(
        rules
            .into_iter()
            .map(|(path, replace, set)| {
                let mut r = json!({ "set": set });
                if let Some(p) = path {
                    r["path"] = json!(p);
                }
                if replace {
                    r["replace"] = json!(true);
                }
                r
            })
            .collect(),
    ))
}

/// A secret read from stdin, never argv: one line, its line ending trimmed.
fn secret_from_stdin(what: &str) -> anyhow::Result<String> {
    let mut v = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut v)?;
    let v = v.trim_end_matches(['\r', '\n']).to_string();
    anyhow::ensure!(!v.is_empty(), "{what} goes on stdin (never argv)");
    Ok(v)
}

/// `roll apps dev`: `command` run here with environment `env`'s values (the reveal route's) in
/// its environment only, never a file, argv or a log; a tunnel to each linked service a value
/// names, unless `no_tunnels`; Ctrl-C passed on, and its exit roll's. A name that steers this
/// machine's programs is left out unless `allow` names it.
async fn dev(api: &Api, svc: &Value, env: &str, no_tunnels: bool, keep_roll_credentials: bool, allow: &[String], command: &[String]) -> anyhow::Result<()> {
    let base = env_path(svc, env);
    let (values, listed) = (api.get(&format!("{base}/variables/values")).await?, api.get(&format!("{base}/variables")).await?);
    // `PORT`, `ROLL_*` and roll's own (`WEB_CONCURRENCY`, `OTEL_*`, an agent's
    // `JAVA_TOOL_OPTIONS`) are the instance's, wrong on this machine.
    let roll_made: Vec<String> = listed["vars"].as_array().into_iter().flatten().filter(|v| v["source"] == "roll").map(|v| s(&v["name"])).collect();
    let mut vars = Vec::new();
    for (k, v) in values.as_object().into_iter().flatten() {
        let Some(v) = v.as_str() else { continue };
        // In any case: on Windows `port` is `PORT`.
        if k.eq_ignore_ascii_case("PORT") || k.to_ascii_uppercase().starts_with("ROLL_") || roll_made.contains(k) {
            continue;
        }
        vars.push((k.clone(), v.to_string()));
    }
    crate::sys::without_steering(&mut vars, |(k, _)| Some(k.as_str()), allow);
    let sealed: Vec<String> = listed["vars"].as_array().into_iter().flatten().filter(|v| v["sealed"] == true).map(|v| s(&v["name"])).collect();
    if !sealed.is_empty() {
        eprintln!("not set here (sealed, never shown again): {}", sealed.join(", "));
    }
    // A linked service's private URL (`http://<name>.<env>.internal:<port>`) pointed at a local
    // tunnel to it, as `roll apps proxy` makes one, for as long as the command runs. Only when
    // something names one: the links (and each linked service) are read then, and one that can't
    // be read is said, not fatal. roll's resources (Postgres, Redis, search) link public
    // addresses, so their values stay as they are.
    let mut tunneled = Vec::new();
    let links = if !no_tunnels && vars.iter().any(|(_, v)| v.contains(".internal")) {
        api.get(&format!("/v1/apps/services/{}/links", enc(&s(&svc["id"])))).await.unwrap_or_else(|e| {
            eprintln!("its links couldn't be read ({e:#}): no tunnels");
            Value::Null
        })
    } else {
        Value::Null
    };
    for l in links.as_array().into_iter().flatten().filter(|l| l["kind"] == "service") {
        let other = match api.get(&format!("/v1/apps/services/{}", enc(&s(&l["ref"])))).await {
            Ok(o) => o,
            Err(e) => {
                eprintln!("the linked service {} couldn't be read ({e:#}): no tunnel to it", s(&l["ref"]));
                continue;
            }
        };
        let host = format!("{}.{env}.internal", s(&other["name"]));
        if !vars.iter().any(|(_, v)| internal_rewritten(v, &host, "").is_some()) {
            continue;
        }
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let local = listener.local_addr()?.to_string();
        for (_, v) in vars.iter_mut() {
            if let Some(new) = internal_rewritten(v, &host, &local) {
                *v = new;
            }
        }
        eprintln!("tunnel: {local} → {} ({env}), for {}'s link", s(&other["name"]), s(&svc["name"]));
        let (url, headers) = tunnel_to(api, &env_path(&other, env));
        tunneled.push(tokio::spawn(async move {
            if let Err(e) = tunnels(url, headers, listener).await {
                eprintln!("a tunnel ended: {e:#}");
            }
        }));
    }
    let internal: Vec<&str> = vars.iter().filter(|(_, v)| v.contains(".internal")).map(|(k, _)| k.as_str()).collect();
    if !internal.is_empty() {
        eprintln!("{} name a private address (*.internal) that only resolves inside roll: `roll apps proxy` reaches one from here", internal.join(", "));
    }
    // The service's port, unless this shell already sets one (`PORT=3000 roll apps dev …`).
    if std::env::var_os("PORT").is_none() {
        let port = values["PORT"].as_str().map(str::to_string).or_else(|| svc["run"]["port"].as_u64().map(|p| p.to_string()));
        vars.extend(port.map(|p| ("PORT".to_string(), p)));
    }
    vars.push(("ROLL_DEV".into(), "1".into()));
    let mut names: Vec<&str> = vars.iter().map(|(k, _)| k.as_str()).collect();
    names.sort_unstable();
    eprintln!("set from {} ({env}): {}", s(&svc["name"]), names.join(", "));
    // roll's own credentials (the token that read these values among them) aren't the app's,
    // as `roll run` keeps them from its command.
    let mut cmd = tokio::process::Command::new(crate::sys::program(&command[0]));
    if !keep_roll_credentials {
        for k in crate::sys::roll_credentials(&|n| vars.iter().any(|(k, _)| k == n)) {
            cmd.env_remove(k);
        }
    }
    cmd.args(&command[1..]).envs(vars);
    // Ctrl-C from the terminal reaches the command itself; one sent to roll alone (and SIGTERM,
    // SIGHUP; on Windows, the console closing) is passed on. roll stays up until it exits.
    let mut signals = crate::mask::Signals::new()?;
    let mut child = cmd.spawn().with_context(|| format!("couldn't run {}", command[0]))?;
    let status = loop {
        tokio::select! {
            status = child.wait() => break status?,
            sig = signals.next() => crate::mask::Signals::pass(&mut child, sig),
        }
    };
    for t in tunneled {
        t.abort();
    }
    crate::mask::exit_as(status)
}

/// `v` with every URL whose host is exactly `host` (after `//` or `@`, before a port, a path,
/// a query or the end) pointed at `local` instead, its port too; None when there's none.
fn internal_rewritten(v: &str, host: &str, local: &str) -> Option<String> {
    let (mut out, mut rest, mut hit) = (String::new(), v, false);
    while let Some(i) = rest.find(host) {
        let (before, after) = (&rest[..i], &rest[i + host.len()..]);
        let starts = before.ends_with("//") || before.ends_with('@');
        let ends = after.is_empty() || after.starts_with([':', '/', '?', '#']);
        if !(starts && ends) {
            out.push_str(&rest[..i + host.len()]);
            rest = after;
            continue;
        }
        hit = true;
        out.push_str(before);
        out.push_str(local);
        // The port it named goes too: the tunnel reaches whichever port the service listens on.
        rest = match after.strip_prefix(':') {
            Some(p) => &p[p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len())..],
            None => after,
        };
    }
    out.push_str(rest);
    hit.then_some(out)
}

/// `--alert-metric`: `name>100` or `name<1`, then ` for 5m` and ` sum`, as an `alerts.metrics` entry.
/// `--alert-route`'s `[METHOD] /route 5xx>=N% p95>=Nms` as one of `alerts.routes`.
fn route_alert(rule: &str) -> anyhow::Result<Value> {
    let bad = || anyhow::anyhow!("--alert-route is [METHOD] /route with 5xx>=N% and/or p95>=Nms: {rule}");
    let mut words = rule.split_whitespace().peekable();
    let method = words.next_if(|w| !w.starts_with('/'));
    let route = words.next().filter(|r| r.starts_with('/')).ok_or_else(bad)?;
    let mut out = json!({ "route": route });
    if let Some(m) = method {
        out["method"] = json!(m.to_ascii_uppercase());
    }
    // `5xx >= 2%` and `5xx>=2%` alike.
    let rest: String = words.collect::<Vec<_>>().join("").replace(">=", ">");
    for part in rest.split_inclusive(['%', 's']).filter(|p| !p.is_empty()) {
        if let Some(n) = part.strip_prefix("5xx>").and_then(|n| n.strip_suffix('%')) {
            out["error_pct"] = json!(n.parse::<u8>().map_err(|_| bad())?);
        } else if let Some(n) = part.strip_prefix("p95>").and_then(|n| n.strip_suffix("ms")) {
            out["p95_ms"] = json!(n.parse::<u32>().map_err(|_| bad())?);
        } else {
            return Err(bad());
        }
    }
    if out.get("error_pct").is_none() && out.get("p95_ms").is_none() {
        return Err(bad());
    }
    Ok(out)
}

/// `--scale-queue`'s `<vhost>:<queue>[:<per instance>]` as `run.scale`: the vhost up to the first
/// `:`, a number after the last one the messages per instance.
fn queue_scale(v: &str) -> anyhow::Result<Value> {
    let (vhost, rest) = v.split_once(':').filter(|(h, q)| !h.is_empty() && !q.is_empty()).ok_or_else(|| anyhow::anyhow!("--scale-queue is <vhost>:<queue>[:<per instance>]"))?;
    let (queue, per) = match rest.rsplit_once(':') {
        Some((q, p)) if !q.is_empty() && p.parse::<u64>().is_ok() => (q, p.parse::<u64>().ok()),
        _ => (rest, None),
    };
    let mut sc = json!({ "vhost": vhost, "queue": queue });
    if let Some(p) = per {
        sc["per_instance"] = json!(p);
    }
    Ok(sc)
}

/// `--scale-redis`'s `<redis>:<list|sidekiq|bullmq|celery>:<name>[:<per instance>]` as
/// `run.scale`: the Redis and the kind up to their `:`, a number after the last one the jobs per
/// instance, the name what's between (a key may hold `:`).
fn redis_scale(v: &str, due: bool) -> anyhow::Result<Value> {
    let bad = || anyhow::anyhow!("--scale-redis is <redis>:<list|sidekiq|bullmq|celery>:<name>[:<per instance>]");
    let mut parts = v.splitn(3, ':');
    let (redis, kind, rest) = (parts.next().filter(|s| !s.is_empty()).ok_or_else(bad)?, parts.next().ok_or_else(bad)?, parts.next().filter(|s| !s.is_empty()).ok_or_else(bad)?);
    if !matches!(kind, "list" | "sidekiq" | "bullmq" | "celery") {
        return Err(bad());
    }
    let (name, per) = match rest.rsplit_once(':') {
        Some((n, p)) if !n.is_empty() && p.parse::<u64>().is_ok() => (n, p.parse::<u64>().ok()),
        _ => (rest, None),
    };
    if due && kind != "sidekiq" {
        anyhow::bail!("--scale-due counts Sidekiq's scheduled and retried jobs: --scale-redis <redis>:sidekiq:<queue>");
    }
    let mut sc = json!({ "redis": redis, kind: name });
    if due {
        sc["due"] = json!(true);
    }
    if let Some(p) = per {
        sc["per_instance"] = json!(p);
    }
    Ok(sc)
}

/// `--floor`'s `FROM..TO=N` as one of `schedule_scale`.
fn floor_rule(rule: &str, timezone: Option<&str>) -> anyhow::Result<Value> {
    let bad = || anyhow::anyhow!("--floor is FROM..TO=N, like 'mon 08:00..fri 18:00=3': {rule}");
    let (span, n) = rule.rsplit_once('=').ok_or_else(bad)?;
    let (from, to) = span.split_once("..").ok_or_else(bad)?;
    let mut out = json!({ "windows": [{ "from": from.trim(), "to": to.trim() }], "min_instances": n.trim().parse::<u32>().map_err(|_| bad())? });
    if let Some(tz) = timezone {
        out["timezone"] = json!(tz);
    }
    Ok(out)
}

fn metric_alert(rule: &str) -> anyhow::Result<Value> {
    let bad = || anyhow::anyhow!("--alert-metric is name>N or name<N, with \" for 1m\"–\" for 5m\" and \" sum\" after it: {rule}");
    let (head, rest) = rule.trim().split_once(' ').map_or((rule.trim(), ""), |(h, r)| (h, r));
    let (at, op) = head.find(['>', '<']).map(|i| (i, &head[i..i + 1])).ok_or_else(bad)?;
    let (name, value) = (&head[..at], head[at + 1..].parse::<f64>().map_err(|_| bad())?);
    let mut m = serde_json::Map::new();
    m.insert("name".into(), json!(name));
    m.insert(if op == ">" { "above" } else { "below" }.into(), json!(value));
    let mut words = rest.split_whitespace();
    while let Some(w) = words.next() {
        match w {
            "for" => m.insert("minutes".into(), json!(words.next().and_then(|d| d.strip_suffix('m')).and_then(|d| d.parse::<u8>().ok()).ok_or_else(bad)?)),
            "sum" => m.insert("sum".into(), json!(true)),
            _ => return Err(bad()),
        };
    }
    Ok(Value::Object(m))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_browse_reads_its_sorts_and_filters_as_written() {
        use serde_json::json;
        assert_eq!(super::where_arg("plan = pro").unwrap(), json!({ "column": "plan", "op": "eq", "value": "pro" }));
        assert_eq!(super::where_arg("note contains a=b ").unwrap(), json!({ "column": "note", "op": "contains", "value": "a=b " }));
        assert_eq!(super::where_arg("age<>3").unwrap(), json!({ "column": "age", "op": "ne", "value": "3" }));
        assert_eq!(super::where_arg("deleted_at IS NOT NULL").unwrap(), json!({ "column": "deleted_at", "op": "not_null" }));
        assert_eq!(super::where_arg("created_at before 2024-01-02T03:04").unwrap(), json!({ "column": "created_at", "op": "before", "value": "2024-01-02T03:04" }));
        assert_eq!(super::where_arg("meta has key a=b").unwrap(), json!({ "column": "meta", "op": "has_key", "value": "a=b" }));
        assert_eq!(super::where_arg("paid is TRUE").unwrap(), json!({ "column": "paid", "op": "is_true" }));
        assert!(super::where_arg("plan pro").is_err());
        assert_eq!(super::sort_arg("at:desc"), json!({ "column": "at", "desc": true }));
        assert_eq!(super::sort_arg("a:b"), json!({ "column": "a:b" }));
    }

    #[test]
    fn a_url_with_a_password_is_sealed_whatever_its_name() {
        assert!(super::url_with_password("mongodb://app:s3cret@db.example:27017/app"));
        assert!(!super::url_with_password("https://example.com/a@b") && !super::url_with_password("redis://cache:6379") && !super::url_with_password("plain"));
    }

    #[test]
    fn imports_know_files_by_name_and_metric_alerts_read_as_rules() {
        use std::path::Path;
        assert_eq!(super::import_kind(Path::new("deploy/render.yaml")), Some("render"));
        assert_eq!(super::import_kind(Path::new("app.json")), Some("heroku"));
        assert_eq!(super::import_kind(Path::new("Procfile")), Some("procfile"));
        assert_eq!(super::import_kind(Path::new("package.json")), None);
        assert_eq!(super::metric_alert("queue_depth>1000 for 5m sum").unwrap(), serde_json::json!({ "name": "queue_depth", "above": 1000.0, "minutes": 5, "sum": true }));
        assert_eq!(super::metric_alert("workers<1").unwrap(), serde_json::json!({ "name": "workers", "below": 1.0 }));
        assert!(super::metric_alert("queue_depth=3").is_err());
    }

    #[test]
    fn push_rules_read_as_run_push_takes_them() {
        let r = super::push_rules(&["st_aaaaaaaaaaaa/orders/web:/events,dead_letter=orders-dead,max_attempts=3".into()]).unwrap().unwrap();
        assert_eq!(r, serde_json::json!([{ "stream": "st_aaaaaaaaaaaa", "topic": "orders", "group": "web", "path": "/events", "dead_letter": "orders-dead", "max_attempts": 3 }]));
        assert_eq!(super::push_rules(&["none".into()]).unwrap(), Some(serde_json::Value::Null));
        assert_eq!(super::push_rules(&[]).unwrap(), None);
        assert!(super::push_rules(&["orders:/events".into()]).is_err());
    }

    #[test]
    fn only_a_linked_hosts_urls_are_pointed_at_its_tunnel() {
        let r = |v: &str| super::internal_rewritten(v, "api.production.internal", "127.0.0.1:4000");
        assert_eq!(r("http://api.production.internal:3000/v1").as_deref(), Some("http://127.0.0.1:4000/v1"));
        assert_eq!(r("http://u:p@api.production.internal").as_deref(), Some("http://u:p@127.0.0.1:4000"));
        assert_eq!(r("http://admin-api.production.internal:8080"), None);
        assert_eq!(r("http://api.production.internal.evil:80"), None);
    }
    use super::*;

    #[test]
    fn a_projects_file_is_checked_and_planned() {
        let f = parse_project("[app]\nport = 3000\n[apps.web]\nroot = \"apps/web\"\nlinks = [\"db\", \"cache\"]\n[apps.proxy]\nimage = \"nginx:1.27\"\n[databases.db]\nkind = \"postgres\"\n[databases.cache]\nkind = \"redis\"\n").unwrap();
        let mut dbs = std::collections::BTreeMap::new();
        dbs.insert(("postgres".to_string(), "db".to_string()), "pg_1".to_string());
        let mut services = std::collections::BTreeMap::new();
        services.insert("proxy".to_string(), serde_json::json!({ "source": { "kind": "image", "image": "nginx:1.27" } }));
        let links = std::collections::BTreeMap::new();
        assert_eq!(
            plan_lines(&f, &services, &dbs, &links),
            ["+ redis database cache", "= postgres database db", "= service proxy (image nginx:1.27)", "+ service web (from apps/web)", "~ link web to db", "~ link web to cache", "↑ deploy web"]
        );
        // A repo worker whose settings in the file differ from the service's.
        let f2 = parse_project("[apps.jobs]\nrepo = \"acme/shop\"\nroot = \"jobs\"\nbranch = \"main\"\ntype = \"worker\"\n[apps.jobs.run]\nmin_instances = 2\n").unwrap();
        let mut have = std::collections::BTreeMap::new();
        have.insert("jobs".to_string(), serde_json::json!({ "source": { "kind": "repo" }, "run": { "type": "worker", "min_instances": 1 } }));
        assert_eq!(plan_lines(&f2, &have, &dbs, &links), ["= service jobs (repo acme/shop at jobs)", "~ settings jobs (min_instances)"]);
        assert!(parse_project("[apps.web]\nimage = \"a\"\nrepo = \"b/c\"\n").is_err(), "one source");
        assert!(parse_project("[apps.web]\nimage = \"a\"\nbranch = \"main\"\n").is_err(), "a branch is a repo's");
        for bad in ["[apps.web]\nroot = \"../x\"\n", "[apps.web]\nroot = \"a\"\nimage = \"b\"\n", "[apps.web]\nroot = \"a\"\nlinks = [\"nope\"]\n", "[apps.Web]\nroot = \"a\"\n", "[apps.web]\nroot = \"a\"\n[databases.db]\nkind = \"mysql\"\n", "[apps.web]\nroot = \"a\"\nreplicas = 1\n"] {
            assert!(parse_project(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_dot_env_file_reads_as_the_dashboard_reads_it() {
        let (vars, bad) = parse_env("# db\nexport DATABASE_URL=postgres://x\nNAME='a b'\nMULTI=\"one\\ntwo\"\n\n1BAD=x\nnope\n");
        assert_eq!(vars, [("DATABASE_URL".into(), "postgres://x".into()), ("NAME".into(), "a b".into()), ("MULTI".into(), "one\ntwo".into())]);
        assert_eq!(bad, [6, 7]);
        // What `--reveal` prints reads back exactly.
        let tricky = [("URL", "postgres://u:p@h/db?x=1"), ("SPACED", " a b "), ("QUOTE", "it's \"x\""), ("PEM", "-----BEGIN-----\nab\\nc\t\r\n-----END-----"), ("EMPTY", ""), ("HASH", "a #b")];
        let text: String = tricky.iter().map(|(k, v)| env_line(k, v) + "\n").collect();
        let (back, bad) = parse_env(&text);
        assert!(bad.is_empty(), "{text}");
        assert_eq!(back, tricky.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect::<Vec<_>>(), "{text}");
    }

    /// A shell sourcing a written file (`set -a; . ./.env`, direnv) gets the value and runs nothing.
    #[cfg(unix)]
    #[test]
    fn sourcing_a_written_dot_env_runs_nothing() {
        let d = tempfile::tempdir().unwrap();
        let ran = d.path().join("ran");
        let payload = format!("it's `touch {0}` $(touch {0}) $HOME \\ \"q\"\nend\\", ran.display());
        let vars = [("PAYLOAD".to_string(), payload.clone()), ("PLAIN".to_string(), format!("`touch {0}` $(touch {0})", ran.display()))];
        let file = dotenv("fake web production", &vars, &[]);
        std::fs::write(d.path().join("f"), &file).unwrap();
        let out = std::process::Command::new("sh").args(["-c", "set -a; . ./f; printf '%s|%s' \"$PAYLOAD\" \"$PLAIN\""]).current_dir(d.path()).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{payload}|{}", vars[1].1), "{file}");
        assert!(!ran.exists(), "sourcing ran a command: {file}");
        assert_eq!(parse_env(&file), (vars.to_vec(), vec![]), "{file}");
    }

    #[test]
    fn roll_up_leaves_out_ignored_files_and_local_env_files() {
        let d = tempfile::tempdir().unwrap();
        let w = |p: &str, body: &str| {
            let p = d.path().join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, body).unwrap();
        };
        // The app lives in a monorepo: the parent's .gitignore counts too.
        w(".gitignore", "*.log\n");
        w("app/.gitignore", "dist/\n");
        w("app/.dockerignore", "notes.md\n");
        w("app/.rollignore", "fixtures/\n");
        for f in ["server.js", ".env.example", ".npmrc", "src/index.js"] {
            w(&format!("app/{f}"), "ok");
        }
        for f in [".env", ".env.local", "src/.env.production", "dist/bundle.js", "debug.log", "notes.md", "fixtures/big.json", "node_modules/x/index.js"] {
            w(&format!("app/{f}"), "secret or ignored");
        }
        let bundle = pack(&d.path().join("app")).unwrap();
        let out = tempfile::tempdir().unwrap();
        std::fs::create_dir(out.path().join("t")).unwrap();
        roll_fetch::unpack(bundle.as_slice(), &out.path().join("t"), &out.path().join("env"), roll_fetch::Limits::default()).unwrap();
        let mut got = walkdir(&out.path().join("t"));
        got.sort();
        assert_eq!(got, [".dockerignore", ".env.example", ".gitignore", ".npmrc", ".rollignore", "server.js", "src/index.js"]);
    }

    #[test]
    fn roll_up_names_the_checkouts_commit() {
        let d = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| assert!(std::process::Command::new("git").arg("-C").arg(d.path()).args(args).output().unwrap().status.success());
        git(&["init", "-q"]);
        std::fs::write(d.path().join("a"), "1").unwrap();
        git(&["add", "a"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", "Café ✓ ready"]);
        let g = git_head(d.path()).unwrap();
        assert_eq!((g.sha.len(), g.subject.as_str(), g.dirty), (40, "Café ✓ ready", false));
        std::fs::write(d.path().join("b"), "2").unwrap();
        assert!(git_head(d.path()).unwrap().dirty, "an untracked file is a local change");
        assert!(git_head(tempfile::tempdir().unwrap().path()).is_none());
    }

    #[test]
    fn a_command_keeps_its_arguments_through_sh() {
        let args: Vec<String> = ["npx", "prisma", "db", "execute", "--stdin", "it's $HOME", ""].map(String::from).to_vec();
        let joined = shell_join(&args);
        let out = std::process::Command::new("sh").arg("-c").arg(format!("printf '%s|' {joined}")).output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "npx|prisma|db|execute|--stdin|it's $HOME||");
    }

    fn walkdir(root: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    out.push(p.strip_prefix(root).unwrap().display().to_string());
                }
            }
        }
        out
    }
}

