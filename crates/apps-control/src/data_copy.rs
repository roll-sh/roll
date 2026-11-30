//! Moving a database's data in (`POST …/environments/{env}/data/copy`, `roll apps data copy`;
//! Heroku's `pg:copy`, Fly's `fly pg import`): a Postgres database somewhere else copied into the
//! one the service is linked to.
//!
//! - **Where it runs.** A one-off container of the official `postgres` image (its client tools,
//!   at the linked database's major version) on the environment's network, as a job runs: none of
//!   the app's variables, metered to the service. `pg_dump --no-owner --no-acl` is piped into
//!   `psql` there, so the rows never touch a fleet node's disk. It is a job (`job_…`): its output
//!   is the job's log, it's listed and canceled as one.
//! - **The source's URL** is the service's own variable (`from_var`: the `OLD_DATABASE_URL` set
//!   when moving, sealed in roll already) or a `roll://` reference read once as whoever asks
//!   (`from_secret_ref`). It reaches the container as variables only (`ROLL_COPY_SRC_*`), and the
//!   tools take it from their environment (`PGHOST`, `PGPASSWORD`…): never a command line, the
//!   job's record, the log or an error.
//! - **The target** is the linked database, signed in as a role made for this copy
//!   ([`Resources::copy_login`](crate::integrations::Resources::copy_login)) and dropped after,
//!   what it made left to the database; an environment with data of its own (`data: "branch"`)
//!   takes its branch, with the branch's own role.
//! - **One transaction.** The restore is `BEGIN` … `COMMIT`, and `COMMIT` is only sent once
//!   `pg_dump` ended well: a copy that fails leaves the target as it was.
//! - **Refused:** a target with tables in it (any schema but Postgres' own, an extension's tables
//!   not counted) unless `into_existing`; a source that is a roll database of another project
//!   the caller may not read; a source at a private address, unless the operator allows them
//!   (`ROLL_APPS_ALLOW_PRIVATE`). A source somewhere else is dialed at the address rolld checked
//!   (`PGHOSTADDR`), so a name can't answer differently inside the network.
//!
//! Redis and volume copies aren't here yet.

use crate::integrations::{Asker, CopyLogin, DATA_COPY_USE};
use crate::logs::Stream;
use crate::model::{Job, LinkKind, RunStatus};
use crate::{Apps, Code, Error, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// The official image's tag for a server's major version, and the version when the product
/// doesn't say: the newest, since `pg_dump` reads servers as old as 9.2 but none newer than it.
const DEFAULT_MAJOR: u32 = 18;
/// How long a copy may run, and its container's size.
const TIMEOUT: Duration = Duration::from_secs(12 * 3600);
const SIZE: (f64, u32) = (1.0, 1024);
/// Copies running at once in an environment (they're jobs, and count among its jobs too).
const MAX_PER_ENV: usize = 1;
/// The exit codes the script ends with, beside the tools' own.
const EXIT_NOT_EMPTY: i32 = 64;
const EXIT_TARGET: i32 = 65;
const EXIT_SOURCE: i32 = 66;
const EXIT_RESTORE: i32 = 67;
const EXIT_DUMP: i32 = 68;
/// What starts the script's own result lines.
const MARK: &str = "roll-copy:";

/// What the container runs. Each side's connection is in its environment (`src`, `dst`: exported
/// in a subshell, so nothing of it is ever an argument), the target is checked, then the dump is
/// piped into one transaction. `psql -e` echoes each statement and prints its tag; the filter
/// keeps a line a table (`COPY n` after its `COPY … FROM stdin`) and the totals. A restore that
/// failed is said before a dump that did: `pg_dump` dies of the closed pipe then.
const SCRIPT: &str = r#"set -u
side() (
  p=$1; shift
  eval "export PGHOST=\"\$ROLL_COPY_${p}_HOST\" PGPORT=\"\$ROLL_COPY_${p}_PORT\" PGUSER=\"\$ROLL_COPY_${p}_USER\" PGPASSWORD=\"\$ROLL_COPY_${p}_PASSWORD\" PGDATABASE=\"\$ROLL_COPY_${p}_DATABASE\" PGSSLMODE=\"\$ROLL_COPY_${p}_SSLMODE\" PGCHANNELBINDING=\"\$ROLL_COPY_${p}_CHANNELBINDING\" PGOPTIONS=\"\$ROLL_COPY_${p}_OPTIONS\""
  eval "a=\"\$ROLL_COPY_${p}_HOSTADDR\""
  if [ -n "$a" ]; then export PGHOSTADDR="$a"; fi
  exec "$@"
)
src() { side SRC "$@"; }
dst() { side DST "$@"; }
export PGCONNECT_TIMEOUT=20 PGAPPNAME=roll-data-copy
n=$(dst psql -X -At -v ON_ERROR_STOP=1 -c "select count(*) from pg_catalog.pg_class c join pg_catalog.pg_namespace n on n.oid = c.relnamespace where c.relkind in ('r', 'p') and n.nspname not in ('pg_catalog', 'information_schema') and n.nspname !~ '^pg_(toast|temp)' and not exists (select 1 from pg_catalog.pg_depend d where d.classid = 'pg_catalog.pg_class'::regclass and d.objid = c.oid and d.deptype = 'e')") || { echo "roll-copy: failed at=target"; exit 65; }
if [ "$n" != 0 ] && [ "$ROLL_COPY_INTO_EXISTING" != 1 ]; then echo "roll-copy: refused tables=$n"; exit 64; fi
src psql -X -At -c "select 1" > /dev/null || { echo "roll-copy: failed at=source"; exit 66; }
t=$(mktemp -d)
{
  echo "BEGIN;"
  src pg_dump --no-owner --no-acl --no-subscriptions
  s=$?
  echo "$s" > "$t/dump"
  if [ "$s" = 0 ]; then echo "COMMIT;"; fi
} | {
  dst psql -X -e -v ON_ERROR_STOP=1
  echo "$?" > "$t/restore"
} | awk -v out="$t/total" '
  /^COPY [^ ]+ .*FROM stdin;$/ { table = $2; next }
  /^COPY [0-9]+$/ { if (table != "") { printf "%s: %d rows\n", table, $2; fflush(); tables++; rows += $2; table = "" } next }
  END { printf "tables=%d rows=%d\n", tables, rows > out }
'
d=$(cat "$t/dump" 2> /dev/null || echo 1)
r=$(cat "$t/restore" 2> /dev/null || echo 1)
if [ "$r" != 0 ]; then echo "roll-copy: failed at=restore"; exit 67; fi
if [ "$d" != 0 ]; then echo "roll-copy: failed at=dump"; exit 68; fi
echo "roll-copy: ok $(cat "$t/total")"
"#;

/// One side's connection, as libpq's variables take it. Its `Debug` shows no part of it.
#[derive(Clone, PartialEq)]
struct Conn {
    host: String,
    /// The address to dial instead of resolving `host` (which stays the name TLS and the
    /// server see).
    hostaddr: String,
    port: u16,
    user: String,
    password: String,
    database: String,
    sslmode: String,
    channel_binding: String,
    options: String,
}

impl std::fmt::Debug for Conn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Conn(<redacted>)")
    }
}

impl Conn {
    /// A `postgres://` URL's parts. `what` names the side in an error, which never holds any of
    /// the URL but a query parameter's name.
    fn parse(url: &url::Url, what: &str) -> Result<Conn> {
        let bad = |why: &str| Error::BadRequest(format!("{what} {why}"));
        if !matches!(url.scheme(), "postgres" | "postgresql") {
            return Err(bad("isn't a postgres:// URL"));
        }
        let dec = |s: &str| percent_encoding::percent_decode_str(s).decode_utf8().map(|c| c.into_owned()).map_err(|_| bad("has a part that isn't UTF-8"));
        let host = url.host_str().map(|h| h.trim_start_matches('[').trim_end_matches(']').to_string()).filter(|h| !h.is_empty() && !h.contains(',')).ok_or_else(|| bad("names no host"))?;
        let user = dec(url.username())?;
        if user.is_empty() {
            return Err(bad("names no user"));
        }
        let database = match dec(url.path().trim_start_matches('/'))? {
            d if d.is_empty() => user.clone(),
            d => d,
        };
        let mut c = Conn { host, hostaddr: String::new(), port: url.port().unwrap_or(5432), password: url.password().map(dec).transpose()?.unwrap_or_default(), user, database, sslmode: "prefer".into(), channel_binding: "prefer".into(), options: String::new() };
        // What the tools read from their environment. Anything else (a `host` or `hostaddr` that
        // would name another server, a file on the container's disk) is refused by its name.
        for (k, v) in url.query_pairs() {
            let one_of = |allowed: &[&str]| allowed.contains(&v.as_ref()).then(|| v.to_string()).ok_or_else(|| bad(&format!("has a {k} that isn't one of {}", allowed.join(", "))));
            match k.as_ref() {
                "sslmode" => c.sslmode = one_of(&["disable", "allow", "prefer", "require", "verify-ca", "verify-full"])?,
                "channel_binding" => c.channel_binding = one_of(&["disable", "prefer", "require"])?,
                "options" => c.options = v.into_owned(),
                other => return Err(bad(&format!("has a parameter a copy doesn't take ({other}): sslmode, channel_binding and options are"))),
            }
        }
        if [&c.host, &c.user, &c.password, &c.database, &c.options].iter().any(|p| p.contains('\0') || p.contains('\n')) {
            return Err(bad("has a part with a line break in it"));
        }
        Ok(c)
    }

    /// As the container's variables, under `ROLL_COPY_<side>_`. `ADDRESS` is the host and port
    /// in one (nothing reads it in the container): where the runtime sees which of this node's
    /// link relays the container needs on its network (`runtime::links::ports`).
    fn vars(&self, side: &str) -> Vec<(String, String)> {
        [
            ("ADDRESS", format!("{}:{}", self.host, self.port)),
            ("HOST", self.host.clone()),
            ("HOSTADDR", self.hostaddr.clone()),
            ("PORT", self.port.to_string()),
            ("USER", self.user.clone()),
            ("PASSWORD", self.password.clone()),
            ("DATABASE", self.database.clone()),
            ("SSLMODE", self.sslmode.clone()),
            ("CHANNELBINDING", self.channel_binding.clone()),
            ("OPTIONS", self.options.clone()),
        ]
        .into_iter()
        .map(|(k, v)| (format!("ROLL_COPY_{side}_{k}"), v))
        .collect()
    }
}

/// What a copy was asked for: where the source's URL is, never the URL.
enum Source {
    Var(String),
    Ref(String),
}

impl Apps {
    /// `POST …/environments/{env}/data/copy`: the copy started, as the job it runs as.
    pub async fn start_data_copy(self: &Arc<Self>, service: &str, env: &str, body: Value, who: Asker<'_>) -> Result<Job> {
        let o = body.as_object().cloned().unwrap_or_default();
        crate::only_fields(&o, &["from_var", "from_secret_ref", "into_existing", "link"])?;
        let text = |k: &str| match o.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= 512 => Ok(Some(s.trim().to_string())),
            Some(_) => Err(Error::BadRequest(format!("{k} is a name"))),
        };
        let from = match (text("from_var")?, text("from_secret_ref")?) {
            (Some(v), None) => Source::Var(v),
            (None, Some(r)) if matches!(roll_secrets_ref::Reference::parse(&r), Ok(Some(_))) => Source::Ref(r),
            (None, Some(_)) => return Err(Error::BadRequest("from_secret_ref is a roll:// reference (roll://production/OLD_DATABASE_URL)".into())),
            _ => return Err(Error::BadRequest("one of from_var (a variable of this environment that holds the source's URL) and from_secret_ref (a roll:// reference to it)".into())),
        };
        let into_existing = match o.get("into_existing") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err(Error::BadRequest("into_existing is a boolean".into())),
        };
        self.refuse_capped(service)?;
        self.refuse_paused(service, env).await?;
        let (svc, row) = self.service_env(service, env).await?;
        if row.ephemeral {
            return Err(Error::BadRequest(format!("{env} is a preview: its data is a branch roll previews makes, never a copy's target")));
        }
        // Its network has no route out, and the tools' image isn't the environment's.
        if row.egress.closed() {
            return Err(Error::BadRequest(format!("{env} is closed (egress roll): nothing in it reaches a database outside roll")));
        }
        let live = self.load_live(service, env).await?;
        let Some(tpl) = live.template() else { return Err(Error::Refused(Code::NotDeployed, format!("nothing is deployed in {env} yet: a copy runs on its network"))) };

        // The target: the service's Postgres link (the one named, when it has several).
        let (sid, e) = (service.to_string(), env.to_string());
        let (links, own_data, branches) = self.db(move |s| Ok((s.links_minted(&sid)?, s.env_data(&sid, &e)?, s.env_branches(&sid, &e)?))).await?;
        let mut pg: Vec<_> = links.into_iter().filter(|l| l.0 == LinkKind::Postgres).collect();
        if let Some(want) = text("link")? {
            pg.retain(|l| l.1 == want);
        }
        let (target_ref, minted) = match pg.len() {
            0 => return Err(Error::BadRequest(format!("{} isn't linked to a Postgres database{}: roll apps link postgres <database> -s {}", svc.name, if o.contains_key("link") { " of that name" } else { "" }, svc.name))),
            1 => pg.pop().map(|l| (l.1, l.3)).expect("one"),
            _ => return Err(Error::BadRequest(format!("{} is linked to {}: say which with link", svc.name, pg.iter().map(|l| l.1.as_str()).collect::<Vec<_>>().join(", ")))),
        };

        // The source's URL, read where it's kept; from here on it's only ever a `Conn`.
        let url = self.copy_source(&svc, &row, &from, who).await?;
        let mut source = Conn::parse(&url, "the source")?;
        match self.deps.resources.roll_database(&url).await {
            // One of roll's own: the caller may read it, and it's reached as a link reaches it.
            Some(db) => {
                if db == target_ref {
                    return Err(Error::BadRequest("the source is the database it would copy into".into()));
                }
                self.may_read_database(&svc.project, &db, who)?;
                let reached = url::Url::parse(&self.deps.runtime.reach(url.as_str())).map_err(|_| Error::Internal("the source's address couldn't be rewritten for the container".into()))?;
                source = Conn::parse(&reached, "the source")?;
            }
            // The operator allows private addresses (local development): a database on this
            // host's loopback is reached as a link's is.
            None if self.cfg.allow_private => {
                let reached = url::Url::parse(&self.deps.runtime.reach(url.as_str())).map_err(|_| Error::Internal("the source's address couldn't be rewritten for the container".into()))?;
                source = Conn::parse(&reached, "the source")?;
            }
            None => source.hostaddr = public_address(&url).await?,
        }

        // The target's login: a role of the copy's own, or the branch's.
        let branch = branches.into_iter().find(|(k, r, _)| *k == LinkKind::Postgres && *r == target_ref).map(|(_, _, m)| m);
        let (login, major): (Option<CopyLogin>, Option<u32>) = match (own_data, &branch) {
            (true, None) => return Err(Error::Refused(Code::NotDeployed, format!("{env} has data of its own and no branch of {target_ref} yet: deploy it first"))),
            (true, Some(_)) => (None, None),
            (false, _) => {
                let l = self.deps.resources.copy_login(LinkKind::Postgres, &target_ref, TIMEOUT.as_secs() / 60 + 30).await.map_err(|e| Error::Conflict(format!("postgres {target_ref}: a login for the copy couldn't be made: {e:#}")))?;
                let major = l.as_ref().and_then(|l| l.major);
                (l, major)
            }
        };
        let kept = login.as_ref().map(|l| l.kept.clone());
        let started = self.copy_job(&svc, &row, &live, &tpl.deployment, &from, &target_ref, source, login, branch, minted, into_existing, major).await;
        if started.is_err()
            && let Some(kept) = &kept
        {
            let _ = self.deps.resources.end_copy_login(LinkKind::Postgres, &target_ref, kept).await;
        }
        started
    }

    /// The job made and its container started in the background: from here the copy's login is
    /// ended by the job's own end.
    #[allow(clippy::too_many_arguments)]
    async fn copy_job(
        self: &Arc<Self>,
        svc: &crate::store::ServiceRow,
        row: &crate::store::EnvRow,
        live: &Arc<crate::live::EnvLive>,
        deployment: &str,
        from: &Source,
        target_ref: &str,
        source: Conn,
        login: Option<CopyLogin>,
        branch: Option<crate::integrations::Minted>,
        minted: Option<crate::integrations::Minted>,
        into_existing: bool,
        major: Option<u32>,
    ) -> Result<Job> {
        let (service, env) = (svc.id.as_str(), row.name.as_str());
        let target_url = match (&login, branch) {
            (Some(l), _) => l.url.clone(),
            (None, Some(b)) => b.vars.into_iter().find(|(k, _)| k == "DATABASE_URL").map(|(_, v)| v).ok_or_else(|| Error::Conflict(format!("{env}'s branch of {target_ref} has no DATABASE_URL")))?,
            // A product that issues no role for a copy: as the link itself connects.
            (None, None) => self.link_values(svc, LinkKind::Postgres, target_ref, env, minted).await.ok().and_then(|v| v.into_iter().find(|(k, _)| k == "DATABASE_URL").map(|(_, v)| v)).ok_or_else(|| Error::Conflict(format!("postgres {target_ref}'s URL couldn't be read")))?,
        };
        let target = url::Url::parse(&self.deps.runtime.reach(&target_url)).map_err(|_| Error::Conflict(format!("postgres {target_ref}'s URL doesn't parse"))).and_then(|u| Conn::parse(&u, "the linked database's URL"))?;
        if (target.host.as_str(), target.port, target.database.as_str()) == (source.host.as_str(), source.port, source.database.as_str()) && target.options == source.options {
            return Err(Error::BadRequest("the source is the database it would copy into".into()));
        }
        let mut vars = source.vars("SRC");
        vars.extend(target.vars("DST"));
        vars.push(("ROLL_COPY_INTO_EXISTING".into(), if into_existing { "1" } else { "0" }.into()));

        // A job's slot, taken under the lock that counts them, and one copy at a time.
        let key = crate::env_key(service, env);
        let hold = format!("copy:{}", crate::model::random(12));
        {
            let mut running = self.running_jobs.lock();
            let copies = self.copies.lock();
            if running.iter().filter(|(id, k)| **k == key && (copies.contains(*id) || id.starts_with("copy:"))).count() >= MAX_PER_ENV {
                return Err(Error::Refused(Code::LimitReached, format!("a copy is already running in {env}: wait for it to end or cancel it (roll apps jobs)")));
            }
            running.insert(hold.clone(), key.clone());
        }
        let what = match from {
            Source::Var(v) => format!("data copy: {v} into postgres {target_ref}"),
            Source::Ref(r) => format!("data copy: {r} into postgres {target_ref}"),
        };
        let (sid, e, dep) = (service.to_string(), env.to_string(), deployment.to_string());
        let made = self.db(move |s| s.add_job(&sid, &e, &dep, &what, 1, 0, 1)).await;
        let job = {
            let mut running = self.running_jobs.lock();
            running.remove(&hold);
            let job = made?;
            running.insert(job.id.clone(), key);
            self.copies.lock().insert(job.id.clone());
            job
        };
        // Its log never shows either side's password or URL, whatever a tool prints.
        let log_key = format!("job:{}", job.id);
        let enc = |s: &str| percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string();
        let secrets: Vec<String> = [source.password.clone(), enc(&source.password), target.password.clone(), enc(&target.password), target_url].into_iter().filter(|s| s.len() >= 4).collect();
        self.logs.redact(&log_key, &job.deployment, secrets);
        let log = self.logs.sink(log_key.clone(), Stream::Stdout);
        let image = format!("postgres:{}-alpine", major.unwrap_or(DEFAULT_MAJOR));
        log.stream(Stream::System).line(format!("{} ({image}; one transaction: a failure leaves postgres {target_ref} as it was)", job.command));
        let cancel = CancellationToken::new();
        self.cancels.lock().insert(job.id.clone(), cancel.clone());
        let (this, live, id, sid, target_ref, kept) = (self.clone(), live.clone(), job.id.clone(), service.to_string(), target_ref.to_string(), login.map(|l| l.kept));
        tokio::spawn(async move {
            let began = std::time::Instant::now();
            let ran = match this.job_slots.clone().acquire_owned().await {
                Ok(_slot) => live.run_tool(&image, SCRIPT, vars, SIZE, TIMEOUT, log.clone(), cancel).await,
                Err(_) => Err(anyhow::anyhow!("this node is shutting down")),
            };
            this.logs.flush().await;
            let said = this.logs.tail(&log_key, 50, None).await.into_iter().rev().find_map(|l| l.text.strip_prefix(MARK).map(|r| r.trim().to_string()));
            let sys = log.stream(Stream::System);
            let (status, code) = match ran {
                Ok(e) if e.canceled => (RunStatus::Canceled, None),
                Ok(e) if e.timed_out => (RunStatus::TimedOut, None),
                Ok(e) if e.code == Some(0) => (RunStatus::Succeeded, Some(0)),
                Ok(e) => (RunStatus::Failed, e.code),
                Err(err) => {
                    sys.line(format!("the copy didn't start: {err:#}"));
                    (RunStatus::Failed, None)
                }
            };
            let field = |name: &str| said.as_deref().and_then(|s| s.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('=')?.parse::<u64>().ok()));
            sys.line(match (status, code) {
                (RunStatus::Succeeded, _) => format!("copied {} tables, {} rows in {:.1} s", field("tables").unwrap_or(0), field("rows").unwrap_or(0), began.elapsed().as_secs_f64()),
                (RunStatus::Failed, Some(EXIT_NOT_EMPTY)) => format!(
                    "refused: postgres {target_ref} isn't empty (it has {} tables; the check counts tables in every schema but Postgres' own, an extension's not counted). Nothing was copied; into_existing (--into-existing) copies into it anyway",
                    field("tables").unwrap_or(0)
                ),
                (RunStatus::Failed, Some(EXIT_TARGET)) => format!("failed: postgres {target_ref} couldn't be reached or read. Nothing was copied"),
                (RunStatus::Failed, Some(EXIT_SOURCE)) => "failed: the source couldn't be reached or signed in to (the tool's own line above says which). Nothing was copied".to_string(),
                (RunStatus::Failed, Some(EXIT_RESTORE)) => format!("failed: postgres {target_ref} refused a statement (psql's own line above says which). The transaction was rolled back: it is as it was"),
                (RunStatus::Failed, Some(EXIT_DUMP)) => format!("failed: reading the source stopped (pg_dump's own line above says why). The transaction was rolled back: postgres {target_ref} is as it was"),
                (RunStatus::Failed, c) => format!("failed ({}): the transaction was rolled back, postgres {target_ref} is as it was", c.map_or("no exit code".into(), |c| format!("exit {c}"))),
                (s, _) => format!("{}: the transaction was rolled back, postgres {target_ref} is as it was", s.as_str()),
            });
            // The copy's own role goes; what it made is the database's.
            if let Some(kept) = kept
                && let Err(e) = this.deps.resources.end_copy_login(LinkKind::Postgres, &target_ref, &kept).await
            {
                tracing::warn!(service = %sid, database = %target_ref, error = %e, "apps: a data copy's login couldn't be ended (it expires on its own)");
            }
            this.cancels.lock().remove(&id);
            this.running_jobs.lock().remove(&id);
            this.copies.lock().remove(&id);
            let id2 = id.clone();
            let _ = this.db(move |s| s.finish_job(&id2, status, code)).await;
            this.changed(&sid);
            this.logs.flush().await;
            this.logs.retire(&log_key);
        });
        Ok(job)
    }

    /// The source's URL: the environment's variable as a deploy reads it, or the reference read
    /// once as `who`. An error names where it was looked for, never a value.
    async fn copy_source(self: &Arc<Self>, svc: &crate::store::ServiceRow, row: &crate::store::EnvRow, from: &Source, who: Asker<'_>) -> Result<url::Url> {
        let value = match from {
            Source::Var(name) => {
                let r = self.checked_vars(svc, row, row.active.as_deref().unwrap_or("")).await?;
                match (r.sources.get(name).copied(), r.vars.iter().find(|(k, _)| k == name)) {
                    (Some("link" | "roll"), _) => return Err(Error::BadRequest(format!("{name} is roll's own (a link's or the platform's): the source is a variable you set"))),
                    (_, Some((_, v))) => v.clone(),
                    (_, None) => return Err(Error::BadRequest(format!("{} has no variable {name}: set it to the source's URL first", row.name))),
                }
            }
            Source::Ref(reference) => self.deps.secrets.use_once(who, &svc.project, &row.name, &svc.id, reference, DATA_COPY_USE, "copying a database's data in", None).await.map_err(|why| Error::Forbidden(format!("{reference}: {why:#}")))?,
        };
        let at = match from {
            Source::Var(n) => n.as_str(),
            Source::Ref(r) => r.as_str(),
        };
        url::Url::parse(value.trim()).map_err(|_| Error::BadRequest(format!("{at} doesn't hold a postgres:// URL")))
    }

    /// A roll database as a copy's source: it's this project's, or the caller may read it.
    fn may_read_database(&self, project: &str, db: &str, who: Asker<'_>) -> Result<()> {
        let home = self.deps.workspace.as_ref().and_then(|ws| ws.home_of(roll_workspace::Kind::Postgres, db).ok().flatten());
        if home.as_deref() == Some(project) {
            return Ok(());
        }
        let allowed = match who.grant {
            // A grant decides whenever there is one (the operator's token narrowed, a person's
            // memberships).
            Some(g) => g.allows(&roll_auth::scope::Resource { product: "postgres".into(), id: Some(db.to_string()), project: home, ..Default::default() }, roll_auth::scope::Action::Read) == roll_auth::scope::Outcome::Allow,
            // The operator, or a daemon with no sign-in: a person's request always has one.
            None => true,
        };
        match allowed {
            true => Ok(()),
            false => Err(Error::Forbidden("the source is a roll database of another project, which you may not read".into())),
        }
    }
}

/// The address a source outside roll is dialed at: its host as written when that's a public
/// address, else the first public address its name resolves to. A private one is refused, as
/// for any URL a tenant chose. The error names no part of the URL.
async fn public_address(url: &url::Url) -> Result<String> {
    let private = || Error::BadRequest("the source is at a private address: a copy reads databases on the internet (the operator's ROLL_APPS_ALLOW_PRIVATE allows others)".into());
    if roll_net::literal_private_host(url) {
        return Err(private());
    }
    match url.host() {
        Some(url::Host::Ipv4(v)) => Ok(v.to_string()),
        Some(url::Host::Ipv6(v)) => Ok(v.to_string()),
        Some(url::Host::Domain(d)) => {
            let addrs: Vec<std::net::IpAddr> = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host((d, 0)))
                .await
                .ok()
                .and_then(|r| r.ok())
                .map(|a| a.map(|a| a.ip()).collect())
                .ok_or_else(|| Error::BadRequest("the source's host doesn't resolve".into()))?;
            addrs.into_iter().find(|ip| !roll_net::private_ip(*ip)).map(|ip| ip.to_string()).ok_or_else(private)
        }
        None => Err(Error::BadRequest("the source names no host".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(u: &str) -> Result<Conn> {
        Conn::parse(&url::Url::parse(u).unwrap(), "the source")
    }

    #[test]
    fn a_url_becomes_libpq_variables_and_nothing_else_of_it_is_taken() {
        let c = conn("postgresql://app%40x:p%2Fw%20d@db.example.com:6543/shop?sslmode=require&options=endpoint%3Dep-1").unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str(), c.password.as_str(), c.database.as_str()), ("db.example.com", 6543, "app@x", "p/w d", "shop"));
        assert_eq!((c.sslmode.as_str(), c.options.as_str(), c.channel_binding.as_str()), ("require", "endpoint=ep-1", "prefer"));
        assert!(c.vars("SRC").contains(&("ROLL_COPY_SRC_PASSWORD".to_string(), "p/w d".to_string())));
        // No database: the user's, as libpq has it. An IPv6 host without its brackets.
        let c = conn("postgres://app@[2001:db8::1]").unwrap();
        assert_eq!((c.host.as_str(), c.database.as_str(), c.port), ("2001:db8::1", "app", 5432));
        // Another server by a parameter, a file, a scheme that isn't Postgres, no user.
        for bad in ["postgres://u:p@h/d?hostaddr=10.0.0.1", "postgres://u:p@h/d?host=/var/run", "postgres://u:p@h/d?sslrootcert=/etc/passwd", "postgres://u:p@h/d?sslmode=maybe", "mysql://u:p@h/d", "postgres://h/d"] {
            let e = conn(bad).unwrap_err().to_string();
            assert!(!e.contains("u:p") && !e.contains("10.0.0.1"), "{e}");
        }
        assert_eq!(format!("{c:?}"), "Conn(<redacted>)");
    }

    #[tokio::test]
    async fn a_private_source_is_refused_and_a_public_one_is_pinned() {
        for private in ["postgres://u:p@10.0.0.5/d", "postgres://u:p@127.0.0.1:5432/d", "postgres://u:p@localhost/d", "postgres://u:p@[::1]/d", "postgres://u:p@169.254.169.254/d"] {
            let e = public_address(&url::Url::parse(private).unwrap()).await.unwrap_err().to_string();
            assert!(e.contains("private address") && !e.contains("u:p"), "{e}");
        }
        assert_eq!(public_address(&url::Url::parse("postgres://u:p@93.184.216.34/d").unwrap()).await.unwrap(), "93.184.216.34");
    }
}
