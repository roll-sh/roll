//! `roll secrets agent` (docs/secrets.md, "A local agent"): the Lambda extension's surface
//! (sdk/lambda-extension) on any machine, as AWS's Secrets Manager Agent is for EC2, ECS and EKS.
//! An app reads its environments' values from 127.0.0.1 with a token header. The agent keeps each
//! folder it was asked for and follows the folder's digest (a long poll that decrypts, issues and
//! audits nothing), reading the values again only when the folder moved, so an app's read waits on
//! roll only for a folder it hasn't read yet or one roll hasn't confirmed within the TTL.
//!
//! It logs in as the rest of `roll secrets` does (`secrets_api`): `ROLL_TOKEN`, or a workload
//! identity's login (`ROLL_IDENTITY` with an OIDC token file the platform refreshes) that renews
//! itself before it ends and after a 401 (`Relogin`). What a preview's or sandbox's identity may
//! read is roll's to decide: the agent asks for nothing more.
//!
//! With `--write FILE` and `--render TEMPLATE=FILE` (opt-in, `writer`) it writes its own folder to
//! files, dotenv, JSON or rendered from a template (`agent_template`, which can name other folders,
//! each read as this login reads any), for an app that reads only a file (as Vault Agent's
//! templates are used), writes them again when a folder's digest moves,
//! and with `--on-render` runs a command after; a Kubernetes injector's sidecar puts them in a
//! memory volume. The files it writes are 0600, or with `--file-group` readable by a group (0640),
//! for a pod whose containers run as different users and share its `fsGroup`.
//!
//! With `--cert CA:NAMES=DIR` (`certs`) it keeps a certificate from one of the project's CAs in a
//! directory, its key made here, renewed before it ends. With `--once` it writes every file once
//! and exits, listening on nothing (a Kubernetes init container's, a job's).
//!
//! With `--fallback FILE` (opt-in) it also keeps each folder's last good read in `FILE`, encrypted
//! as `roll run --fallback` keeps its (`crate::fallback`), and answers from it when roll can't be
//! reached, started in an outage too. A folder roll refuses leaves the file at once.
//!
//! A value never goes in a log, an error or a `Debug`: the agent logs request lines (no query
//! string), folders, keys, lease ids and roll's error messages.

use super::{At, Source, enc, locate, no_answer, now_ms};
use crate::Api;
use anyhow::Context;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use reqwest::Method;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

mod certs;
mod writer;

/// Serve an environment's values on 127.0.0.1 from a cache, as the Lambda extension does
/// (`GET /secrets?env=&path=`, `GET /secrets/KEY?env=&path=`, `GET /health`). Every request
/// carries `X-Roll-Token` with the value of `--token-file` (or `ROLL_AGENT_TOKEN`), so a server-side
/// request forgery in the app, which can't set headers, reads nothing. The agent logs in with
/// `ROLL_IDENTITY` (a workload identity, `ROLL_OIDC_TOKEN_FILE` read again at each login) or
/// `ROLL_TOKEN`.
#[derive(clap::Args)]
pub struct LocalAgent {
    /// The port on 127.0.0.1 (the agent never listens anywhere else). 2773 is the Lambda
    /// extension's; 0 picks a free one and prints it.
    #[arg(long, env = "ROLL_AGENT_PORT", default_value_t = 2773)]
    port: u16,
    /// The file holding what requests send in `X-Roll-Token`; made with a random value (0600; on
    /// Windows, this user and the Administrators) when it doesn't exist. Default:
    /// `$XDG_RUNTIME_DIR/roll/agent-token` (Windows: `%LOCALAPPDATA%\roll\agent-token`).
    /// `ROLL_AGENT_TOKEN` gives the value itself instead.
    #[arg(long, env = "ROLL_AGENT_TOKEN_FILE", value_name = "FILE")]
    token_file: Option<std::path::PathBuf>,
    /// Folders read before the agent answers: `production:/,staging:/api`.
    #[arg(long, env = "ROLL_PREFETCH", value_delimiter = ',', value_name = "ENV:PATH")]
    prefetch: Vec<String>,
    /// How long a folder is answered from memory after roll last confirmed it (its digest's long
    /// poll confirms it every 25 s while roll answers): seconds, or 30s, 5m, 1h. 0 turns the cache
    /// off.
    #[arg(long, env = "ROLL_CACHE_TTL", default_value = "300")]
    ttl: String,
    /// How many folders are kept; past it, the one read longest ago goes. 0: no cap.
    #[arg(long, env = "ROLL_CACHE_SIZE", default_value_t = 1000)]
    cache_size: usize,
    /// Also keep every folder's last good read in this file, encrypted as `roll run --fallback`
    /// keeps its (with the token or login, or ROLL_FALLBACK_KEY), and answer from it while roll
    /// can't be reached, even started then (never when roll refuses). Off by default: a file on
    /// disk outlives a revocation until roll is reached again.
    #[arg(long, env = "ROLL_AGENT_FALLBACK", value_name = "FILE", conflicts_with = "install_service")]
    pub fallback: Option<std::path::PathBuf>,
    /// How old a folder in the fallback may be and still be answered: 72h, 30m, 7d.
    #[arg(long, default_value = "7d")]
    fallback_max_age: String,
    /// Also write the agent's own folder (`-e`, `--path`) to this file whole, for an app that reads
    /// only a file, and write it again (a new file renamed over it, 0600) each time the folder
    /// changes. Only a read in which every key resolves is written; roll's refusal removes the
    /// file. Put it in memory (a Kubernetes `emptyDir` with `medium: Memory`, a tmpfs): it holds the
    /// values in the clear.
    #[arg(long, env = "ROLL_AGENT_WRITE", value_name = "FILE", conflicts_with = "install_service")]
    write: Option<std::path::PathBuf>,
    /// `--write`'s format: dotenv (quoted as every `.env` roll writes; names that steer programs,
    /// `NODE_OPTIONS`, `LD_PRELOAD`…, are left out) or json. Default: json for a `.json` file,
    /// else dotenv.
    #[arg(long, value_enum, requires = "write")]
    write_format: Option<super::mount::Format>,
    /// Render `--write`'s file from this template instead of as dotenv or JSON: read once at start
    /// (64 KiB at most), its tags `{{ .KEY }}` or `{{ .KEY | json }}` (filters json, yaml, shell,
    /// dotenv, base64), each naming a key of the agent's own folder, or of another inside `{{ with
    /// folder "ENV" "/PATH" }}…{{ end }}` (16 folders at most, each read as this login reads any,
    /// and followed). A key a folder hasn't got, a folder roll refuses or one with no keys is an
    /// error at start; a key missing later keeps the file as it was. Nothing in a template reads a
    /// file or the environment, or runs anything.
    #[arg(long, value_name = "FILE", requires = "write", conflicts_with = "write_format")]
    template: Option<std::path::PathBuf>,
    /// Also render the template `TEMPLATE` to the file `OUT`, as `--template` renders `--write`'s
    /// (its tags, and `{{ range . }}{{ .Key }}={{ .Value | shell }}{{ end }}` over every key, or
    /// `{{ range folder "ENV" "/PATH" }}` over another folder's). Repeatable, with `--write` or
    /// without: every file is rendered from one read of each folder, written again (0600, renamed
    /// over) when what it holds changes; 32 files and 16 folders (the agent's own counted) at most.
    #[arg(long, value_name = "TEMPLATE=OUT", conflicts_with = "install_service")]
    render: Vec<String>,
    /// Run this command after the agent replaced a file it writes with something else, once a burst
    /// of changes has been still for 2 s (at most 10 s after it began). Its words are split as a
    /// shell would, but no shell runs it (write `sh -c '…'` for one); it gets no value, only
    /// `ROLL_RENDERED` (the files that changed, as `PATH` lists folders), this environment without
    /// roll's credentials, and 30 s before it's killed. Its exit status is logged, never its output.
    #[arg(long, value_name = "COMMAND", conflicts_with_all = ["install_service", "once"])]
    on_render: Option<String>,
    /// Keep a certificate from one of the project's CAs in `DIR`: `CA:NAMES=DIR`, the CA's name (or
    /// `ca_…` id), the names it's for (DNS names or IP addresses, comma-separated, within the CA's
    /// policy) and the directory. The agent makes an ECDSA P-256 key here (it never leaves the
    /// machine), has the CA sign a CSR for it as its own login (`write` on the project, or on the
    /// agent's own environment, `-e`, when the CA lists it), and writes
    /// `cert.pem`, `key.pem` and `chain.pem` (0600, or as `--file-group` and `--file-mode` say),
    /// changed as one set (a symlink, `..data`, switched to a new directory). It renews at two
    /// thirds of the certificate's own life with
    /// a new key, retrying with backoff while the one on disk is valid, and runs `--on-render`
    /// after. Repeatable, 8 at most; each counts as 3 files toward `--render`'s 32.
    #[arg(long, value_name = "CA:NAMES=DIR", conflicts_with = "install_service")]
    cert: Vec<String>,
    /// How long each `--cert`'s certificate lives: 5m to the CA's longest (24h, 7d). Default: the
    /// CA's (30 days, or less if the CA allows less).
    #[arg(long, value_name = "DURATION", requires = "cert")]
    cert_lifetime: Option<String>,
    /// Write every `--write`, `--render` and `--cert` file once, then exit: 0 once all are written,
    /// else 1 (a refusal, a key that doesn't resolve, no answer from roll). Nothing listens, no token
    /// file is made, and nothing is kept up to date after: no change followed, no certificate
    /// renewed, no lease renewed. For a Kubernetes init container, a job or a batch pod.
    #[arg(long, conflicts_with_all = ["install_service", "health", "prefetch", "fallback", "token_file"])]
    once: bool,
    /// Unix: the group (a number) the files the agent writes belong to, the token file it makes
    /// and `--write`'s, and which may read them (`--file-mode`, 0640 with a group): for apps that
    /// run as other users with this group, as the containers of a Kubernetes pod with an `fsGroup`.
    /// Anything running with the group can then read the token, so ask the agent for values. The
    /// agent's user must be in the group. Without it: 0600, the agent's user only.
    #[arg(long, value_name = "GID", conflicts_with = "install_service")]
    file_group: Option<u32>,
    /// Unix: those files' mode, 0600 (the default), 0640 (the default with `--file-group`), 0400 or
    /// 0440: never writable by another, never readable by everyone.
    #[arg(long, value_name = "MODE", conflicts_with = "install_service")]
    file_mode: Option<String>,
    /// Ask the agent running on `--port` whether it's ready (its `/health`) and exit 0 when it
    /// answers 200 (ok, or degraded: answering while roll is unreachable, said on stderr), else 1:
    /// an exec probe, such as a Kubernetes sidecar's startup probe (the
    /// kubelet's own probes can't reach the pod's 127.0.0.1). It never logs in; nothing else runs.
    #[arg(long, conflicts_with_all = ["install_service", "uninstall_service"])]
    pub health: bool,
    /// Windows: install the agent as a service that starts with the machine, with these flags, as
    /// its own account (`NT SERVICE\<name>`), logged in with this command's `ROLL_TOKEN` or
    /// `ROLL_IDENTITY`, its files under `%ProgramData%\roll\agent`. Run it as an administrator.
    /// (Linux: a systemd unit, docs/secrets.md "A local agent".)
    #[arg(long)]
    install_service: bool,
    /// Windows: stop and remove the service, and its login.
    #[arg(long, conflicts_with = "install_service")]
    uninstall_service: bool,
    /// The Windows service's name.
    #[arg(long, default_value = "roll-secrets-agent", value_name = "NAME")]
    service_name: String,
    /// With `--install-service`: an account that may read the token file besides the
    /// Administrators and the service (the app's: `IIS AppPool\shop`, `.\shop`). Repeatable.
    #[arg(long, value_name = "ACCOUNT", requires = "install_service")]
    token_reader: Vec<String>,
    /// Run under Windows' service control manager (what `--install-service` puts on the service's
    /// command line).
    #[arg(long = "windows-service", hide = true, value_name = "NAME")]
    windows_service: Option<String>,
}

/// The header every request carries (the Lambda extension's).
const HEADER: &str = "x-roll-token";
/// How long a request waits on roll.
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// After a failed poll or read, or a server that doesn't hold a long poll: the wait before the next.
const RETRY: Duration = Duration::from_secs(5);
/// With `--fallback`, how long a read waits on roll before the file answers: within
/// [`READ_TIMEOUT`], so a hung roll still gets the app an answer.
const FALLBACK_WAIT: Duration = Duration::from_secs(10);

/// On Linux the agent is made non-dumpable before anything else: a process of the same user (an
/// `--on-render` command, an app beside it) can't read its `/proc/<pid>/environ` or memory, where
/// its login's token and the values it holds are, nor attach to it. A command it starts is
/// dumpable again from its `exec`. Elsewhere there's no such file: macOS has no `/proc`, and on
/// Windows a process's memory is the same user's to read as on any other process of theirs (run
/// the command as another user there).
fn no_dumps() {
    #[cfg(target_os = "linux")]
    // SAFETY: PR_SET_DUMPABLE takes an integer and touches nothing of ours.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        eprintln!("roll secrets agent: couldn't make this process non-dumpable: {}", std::io::Error::last_os_error());
    }
}

pub async fn run(api: &Api, args: &super::AtArgs, a: LocalAgent) -> anyhow::Result<()> {
    if a.health {
        return probe(a.port).await;
    }
    if a.install_service || a.uninstall_service || a.windows_service.is_some() {
        return service(api, args, a).await;
    }
    serve(api, args, a, None).await
}

/// The agent as a Windows service: installing it, removing it, or running under the service
/// control manager (`super::service`).
#[cfg(windows)]
async fn service(api: &Api, args: &super::AtArgs, a: LocalAgent) -> anyhow::Result<()> {
    use super::service::{Install, Scm, install, uninstall};
    if a.uninstall_service {
        return uninstall(&a.service_name);
    }
    if let Some(name) = a.windows_service.clone() {
        let scm = Scm::start(&name).await?;
        let res = serve(api, args, a, Some(&scm)).await;
        if let Err(e) = &res {
            eprintln!("roll secrets agent: {e:#}");
        }
        scm.stopped(res.is_err());
        return res;
    }
    crate::fallback::duration_ms(&a.ttl).context("--ttl")?;
    // The login works and names a project before anything is installed.
    let (at, project) = locate(api, args).await?;
    install(Install {
        name: &a.service_name,
        api: &api.base,
        project: &project,
        env: (at.from.1 != Source::Default).then_some(at.env.as_str()),
        path: (at.from.2 != Source::Default).then_some(at.path.as_str()),
        port: a.port,
        ttl: &a.ttl,
        cache_size: a.cache_size,
        prefetch: &a.prefetch,
        token_file: a.token_file.as_deref(),
        readers: &a.token_reader,
    })
}

/// `--health`: the agent on `port` answers `/health` with a 200 (needs no token, no login here):
/// `ok`, or `degraded` (answering, but roll unreachable), which it says on stderr.
async fn probe(port: u16) -> anyhow::Result<()> {
    let http = crate::http().timeout(Duration::from_secs(5)).build()?;
    let res = http.get(format!("http://127.0.0.1:{port}/health")).send().await.with_context(|| format!("no agent answers on 127.0.0.1:{port}"))?;
    let status = res.status();
    let body: Value = res.json().await.unwrap_or_default();
    anyhow::ensure!(status.is_success(), "the agent on 127.0.0.1:{port} isn't ready: {} ({status})", body["error"].as_str().unwrap_or("no reason given"));
    if body["status"] == "degraded" {
        eprintln!("roll secrets agent: the agent on 127.0.0.1:{port} is degraded: {}", body["reason"].as_str().unwrap_or("no reason given"));
    }
    Ok(())
}

#[cfg(not(windows))]
async fn service(_: &Api, _: &super::AtArgs, _: LocalAgent) -> anyhow::Result<()> {
    anyhow::bail!("--install-service and --uninstall-service are for Windows: on Linux, run the agent from a systemd unit (docs/secrets.md, \"A local agent\")")
}

/// The Windows service control manager the agent runs under, if it does: told when the agent
/// listens, and stopping it.
#[cfg(windows)]
type Manager<'a> = Option<&'a super::service::Scm>;
#[cfg(not(windows))]
type Manager<'a> = Option<&'a std::convert::Infallible>;

async fn serve(api: &Api, args: &super::AtArgs, a: LocalAgent, scm: Manager<'_>) -> anyhow::Result<()> {
    no_dumps();
    let access = Access::from(a.file_group, a.file_mode.as_deref())?;
    // Read once, before anything else: a template that doesn't parse stops the agent at start.
    let outputs = outputs(&a)?;
    let certs = cert_specs(&a, &outputs)?;
    let mut files: Vec<&std::path::Path> = outputs.iter().map(|o| o.file()).collect();
    let cert_files: Vec<std::path::PathBuf> = certs.iter().flat_map(|c| c.files()).collect();
    files.extend(cert_files.iter().map(|f| f.as_path()));
    let on_render = match &a.on_render {
        None => None,
        Some(_) if files.is_empty() => anyhow::bail!("--on-render runs after a file changes: name one with --write, --render or --cert"),
        Some(line) => Some(Arc::new(writer::OnRender::parse(line, &files)?)),
    };
    let lifetime = match &a.cert_lifetime {
        None => None,
        Some(l) => Some((crate::fallback::duration_ms(l).context("--cert-lifetime")?.max(0) as u64).div_ceil(60_000)),
    };
    if a.once {
        return once(api, args, outputs, certs, access, lifetime).await;
    }
    let token = request_token(a.token_file.as_deref(), access)?;
    let ttl = Duration::from_millis(crate::fallback::duration_ms(&a.ttl).context("--ttl")?.max(0) as u64);
    let (at, project) = match &a.fallback {
        None => locate(api, args).await?,
        // Finding the project may ask roll: in an outage, the file's own (checked again when it's
        // opened), as `roll run --fallback` does.
        Some(file) => {
            let at = args.resolve();
            at.hint();
            let project = match super::project(api, at.project.as_deref()).await {
                Ok(p) => p,
                Err(e) if no_answer(&e) => {
                    let Ok(h) = crate::fallback::header(file) else { return Err(e) };
                    eprintln!("roll secrets agent: no answer from roll ({e:#}); answering from {} until it answers", file.display());
                    h.project
                }
                Err(e) => return Err(e),
            };
            super::refuse_protected(api, &project, &at).await?;
            (at, project)
        }
    };
    let fallback = match &a.fallback {
        Some(file) => Some(Fallback::open(api, file, &at, &project, crate::fallback::duration_ms(&a.fallback_max_age).context("--fallback-max-age")?)?),
        None => None,
    };
    let mut prefetch = vec![];
    for p in a.prefetch.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
        let (env, path) = p.split_once(':').unwrap_or((p, ""));
        anyhow::ensure!(!env.is_empty(), "--prefetch is ENV:PATH,…: {p:?} names no environment");
        prefetch.push(Folder { env: env.to_string(), path: if path.is_empty() { "/".into() } else { path.to_string() } });
    }
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, a.port)).await.with_context(|| format!("127.0.0.1:{} is taken: pick another with --port", a.port))?;
    let addr = listener.local_addr()?;
    let mut store = Store::new("roll secrets agent", api.with_header(None), &project, ttl, a.cache_size);
    store.fallback = fallback;
    let store = Arc::new(store);
    if !prefetch.is_empty() {
        let reads = prefetch.iter().map(|f| {
            let store = store.clone();
            async move {
                match tokio::time::timeout(READ_TIMEOUT, store.read(f)).await {
                    Ok(Ok(r)) if r.problems.is_empty() => {}
                    Ok(Ok(r)) => eprintln!("roll secrets agent: prefetch {f}: {}", unresolved(f, &r)),
                    Ok(Err(e)) => eprintln!("roll secrets agent: prefetch {f}: {e:#}"),
                    Err(_) => eprintln!("roll secrets agent: prefetch {f}: no answer in {} s", READ_TIMEOUT.as_secs()),
                }
            }
        });
        futures::future::join_all(reads).await;
    }
    let defaults = defaults(&at);
    // `--cert`: each certificate issued before the agent says it's ready, then renewed when due.
    let cert_status = if certs.is_empty() {
        None
    } else {
        let mut c = certs::Certs::new(api.with_header(None), &project, certs, access, lifetime, defaults.0.clone(), on_render.clone());
        c.first(false).await?;
        let status = c.status();
        tokio::spawn(c.run());
        Some(status)
    };
    let mut served = prefetch;
    // `--write` and `--render`: the agent's own folder and the folders its templates name, written
    // before the agent says it's ready, and each followed after.
    let written = if outputs.is_empty() {
        None
    } else {
        let mut w = writer(store.clone(), &at, outputs, access, on_render)?;
        for f in w.folders() {
            if !served.contains(f) {
                served.push(f.clone());
            }
        }
        // A template naming a key a folder hasn't got, or a folder roll refuses, stops the agent
        // at start.
        let problems = w.pass(true).await;
        anyhow::ensure!(problems.is_empty(), "{}", problems.join("; "));
        let written = w.written();
        tokio::spawn(async move { w.run().await });
        Some(written)
    };
    let agent = Arc::new(Agent { store, token, defaults, written, certs: cert_status, served, checked: Default::default() });
    let router = axum::Router::new()
        .route("/secrets", axum::routing::get(folder_values))
        .route("/secrets/{key}", axum::routing::get(key_value))
        .route("/health", axum::routing::get(health))
        .layer(axum::middleware::from_fn_with_state(agent.clone(), guard))
        .with_state(agent);
    eprintln!("roll secrets agent {}: listening on {addr} for {} ({project})", env!("CARGO_PKG_VERSION"), at.label.as_deref().unwrap_or(&project));
    #[cfg(windows)]
    if let Some(scm) = scm {
        scm.running();
    }
    let managed = scm.is_some();
    axum::serve(listener, router)
        .with_graceful_shutdown(async move {
            #[cfg(windows)]
            if managed {
                return super::service::Scm::stopping().await;
            }
            let _ = managed;
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}

/// The files `--write` and `--render` name, each template read and parsed, every file named once
/// and none the token file or the fallback; at most [`writer::MAX_OUTPUTS`].
fn outputs(a: &LocalAgent) -> anyhow::Result<Vec<writer::Output>> {
    use super::agent_template::Template;
    use writer::{Output, Render};
    let mut outputs = vec![];
    if let Some(file) = a.write.clone() {
        let flag = format!("--write {}", file.display());
        let render = match &a.template {
            Some(t) => Render::Template(Template::read(t).context("--template")?),
            None => Render::Format(a.write_format.unwrap_or(if file.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { super::mount::Format::Json } else { super::mount::Format::Dotenv })),
        };
        outputs.push(Output::new(file, flag, render));
    }
    for pair in &a.render {
        let (template, out) = pair.split_once('=').filter(|(t, o)| !t.is_empty() && !o.is_empty()).with_context(|| format!("--render {pair}: TEMPLATE=OUT, a template's file and the file it renders to"))?;
        let t = Template::read(std::path::Path::new(template)).with_context(|| format!("--render {pair}"))?;
        outputs.push(Output::new(out.into(), format!("--render {pair}"), Render::Template(t)));
    }
    anyhow::ensure!(outputs.len() <= writer::MAX_OUTPUTS, "--write and --render name {} files: {} at most", outputs.len(), writer::MAX_OUTPUTS);
    let absolute = |p: &std::path::Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut taken: Vec<(std::path::PathBuf, &str)> = vec![];
    // The token file, given or the default one (an output there would overwrite the agent's own
    // request token).
    if let Some(t) = a.token_file.clone().or_else(default_token_file) {
        taken.push((absolute(&t), "the token file"));
    }
    if let Some(f) = &a.fallback {
        taken.push((absolute(f), "the fallback"));
    }
    for o in &outputs {
        let at = absolute(o.file());
        if let Some((_, what)) = taken.iter().find(|(p, _)| *p == at) {
            anyhow::bail!("{} is {what} already: name another file", o.file().display());
        }
        taken.push((at, "written by another --write or --render"));
    }
    Ok(outputs)
}

/// The writer of `outputs`: the agent's own folder (`-e`, `--path`) when one reads it, and every
/// folder their templates name, [`writer::MAX_FOLDERS`] at most.
fn writer(store: Arc<Store>, at: &At, outputs: Vec<writer::Output>, access: Access, on_render: Option<Arc<writer::OnRender>>) -> anyhow::Result<writer::Writer> {
    let own = match outputs.iter().any(|o| o.reads_own()) {
        true => Some(Folder { env: defaults(at).0.context("--write and --render write the agent's own folder: name its environment with -e (or ROLL_ENV)")?, path: at.path.clone() }),
        false => None,
    };
    let w = writer::Writer::new(store, own, outputs, access, on_render);
    let n = w.folders().len();
    anyhow::ensure!(n <= writer::MAX_FOLDERS, "--write and --render read {n} folders (the agent's own and those the templates name): {} at most", writer::MAX_FOLDERS);
    Ok(w)
}

/// `--cert`'s certificates, at most [`certs::MAX_CERTS`], their files counted with `--write`'s and
/// `--render`'s toward [`writer::MAX_OUTPUTS`], and none of them a file another flag names.
fn cert_specs(a: &LocalAgent, outputs: &[writer::Output]) -> anyhow::Result<Vec<certs::Spec>> {
    anyhow::ensure!(a.cert.len() <= certs::MAX_CERTS, "{} --cert flags: {} at most", a.cert.len(), certs::MAX_CERTS);
    let specs = a.cert.iter().map(|c| certs::Spec::parse(c)).collect::<anyhow::Result<Vec<_>>>()?;
    let n = outputs.len() + specs.len() * certs::FILES_EACH;
    anyhow::ensure!(n <= writer::MAX_OUTPUTS, "--write, --render and --cert name {n} files (each --cert writes {}): {} at most", certs::FILES_EACH, writer::MAX_OUTPUTS);
    let absolute = |p: &std::path::Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut taken: Vec<std::path::PathBuf> = outputs.iter().map(|o| absolute(o.file())).collect();
    taken.extend(a.token_file.clone().or_else(default_token_file).filter(|_| !a.once).map(|t| absolute(&t)));
    taken.extend(a.fallback.as_deref().map(absolute));
    for s in &specs {
        for f in s.files() {
            let at = absolute(&f);
            anyhow::ensure!(!taken.contains(&at), "{} is written by another flag, or is the token file or the fallback: give each --cert a directory of its own", f.display());
            taken.push(at);
        }
    }
    Ok(specs)
}

/// `--once`: every file written from one read, every certificate issued, then out. Any file that
/// isn't written is an error, so a Kubernetes init container fails and the pod doesn't start
/// without its files.
async fn once(api: &Api, args: &super::AtArgs, outputs: Vec<writer::Output>, certs: Vec<certs::Spec>, access: Access, lifetime: Option<u64>) -> anyhow::Result<()> {
    anyhow::ensure!(!outputs.is_empty() || !certs.is_empty(), "--once writes files and exits: name them with --write, --render or --cert");
    let (at, project) = locate(api, args).await?;
    if !outputs.is_empty() {
        // Read once: nothing is kept, so nothing follows the folders.
        let store = Arc::new(Store::new("roll secrets agent", api.with_header(None), &project, Duration::ZERO, 0));
        let mut w = writer(store, &at, outputs, access, None)?;
        let problems = w.pass(true).await;
        anyhow::ensure!(problems.is_empty(), "{}", problems.join("; "));
        anyhow::ensure!(w.written().load(std::sync::atomic::Ordering::SeqCst), "not every file was written (above: why)");
    }
    if !certs.is_empty() {
        certs::Certs::new(api.with_header(None), &project, certs, access, lifetime, defaults(&at).0, None).first(true).await?;
    }
    eprintln!("roll secrets agent: --once: every file is written");
    Ok(())
}

/// The environment and folder a request that names none reads: `-e`, `ROLL_ENV` or the setup's
/// (never the built-in `development`), and `--path`'s folder, else `/`.
fn defaults(at: &At) -> (Option<String>, String) {
    ((at.from.1 != Source::Default).then(|| at.env.clone()), at.path.clone())
}

/// What requests must send: `ROLL_AGENT_TOKEN`, else the token file's, made with 32 random bytes
/// (0600, or as `--file-group` and `--file-mode` say) when it doesn't exist yet. Only the file's
/// path is ever printed.
fn request_token(file: Option<&std::path::Path>, access: Access) -> anyhow::Result<String> {
    if let Some(t) = std::env::var("ROLL_AGENT_TOKEN").ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
        return Ok(t);
    }
    let file = match file {
        Some(f) => f.to_path_buf(),
        None => default_token_file().context("where's the request token? --token-file FILE (made when it doesn't exist) or ROLL_AGENT_TOKEN")?,
    };
    match std::fs::read_to_string(&file) {
        Ok(t) => {
            let t = t.trim().to_string();
            anyhow::ensure!(!t.is_empty(), "{} is empty: remove it and the agent makes one, or write a token in it", file.display());
            Ok(t)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut b = [0u8; 32];
            roll_crypto::random(&mut b);
            let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
            if let Some(dir) = file.parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
            }
            access.create(&file, &format!("{t}\n"))?;
            eprintln!("roll secrets agent: made {} ({access}); requests send its contents in X-Roll-Token", file.display());
            Ok(t)
        }
        Err(e) => Err(e).with_context(|| format!("reading {}", file.display())),
    }
}

/// Who may read the files the agent writes (the token file it makes, `--write`'s): its user, and
/// on Unix, with `--file-group`, that group.
#[derive(Clone, Copy)]
struct Access {
    group: Option<u32>,
    mode: u32,
}

impl Access {
    fn from(group: Option<u32>, mode: Option<&str>) -> anyhow::Result<Access> {
        #[cfg(not(unix))]
        anyhow::ensure!(group.is_none() && mode.is_none(), "--file-group and --file-mode set a Unix file's group and mode: on Windows the agent's files are this user's and the Administrators' only (as a service, --token-reader names who else may read the token)");
        anyhow::ensure!(group != Some(0), "--file-group 0 is root's group: name the group the app's users share");
        let mode = match mode {
            None if group.is_some() => 0o640,
            None => 0o600,
            Some(m) => {
                let n = u32::from_str_radix(m.strip_prefix("0o").unwrap_or(m), 8).ok().filter(|n| *n <= 0o7777);
                let ok = n.filter(|n| n & !0o640 == 0 && n & 0o400 != 0);
                let n = ok.with_context(|| format!("--file-mode {m}: 0600, 0640, 0400 or 0440 (readable by the agent's user, never written by another or read by everyone)"))?;
                anyhow::ensure!(n & 0o040 == 0 || group.is_some(), "--file-mode {m} lets a group read: name it with --file-group");
                n
            }
        };
        Ok(Access { group, mode })
    }

    /// `f`'s group and mode, as asked (Unix; on Windows `f` is already this user's only).
    #[cfg(unix)]
    fn apply(self, f: &std::fs::File, path: &std::path::Path) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if let Some(g) = self.group {
            std::os::unix::fs::fchown(f, None, Some(g)).with_context(|| format!("giving {} to group {g} (--file-group: the agent's user must be in it)", path.display()))?;
        }
        f.set_permissions(std::fs::Permissions::from_mode(self.mode)).with_context(|| format!("setting {}'s mode", path.display()))
    }

    /// Makes `path` (it mustn't exist) holding `text`, private before anything is written to it.
    fn create(self, path: &std::path::Path, text: &str) -> anyhow::Result<()> {
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).with_context(|| format!("creating {} (it mustn't exist yet)", path.display()))?;
            self.apply(&f, path)?;
            f.write_all(text.as_bytes())?;
            Ok(())
        }
        #[cfg(not(unix))]
        super::write_private(path, text)
    }
}

impl std::fmt::Display for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if cfg!(windows) {
            return f.write_str("this user and the Administrators only");
        }
        write!(f, "{:04o}", self.mode)?;
        match self.group {
            Some(g) => write!(f, ", group {g}"),
            None => Ok(()),
        }
    }
}

/// `$XDG_RUNTIME_DIR/roll/agent-token`; on Windows, `%LOCALAPPDATA%\roll\agent-token`.
fn default_token_file() -> Option<std::path::PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|d| !d.is_empty()).map(std::path::PathBuf::from);
    let dir = var("XDG_RUNTIME_DIR");
    #[cfg(windows)]
    let dir = dir.or_else(|| var("LOCALAPPDATA"));
    Some(dir?.join("roll").join("agent-token"))
}

/// One environment's folder.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct Folder {
    pub(super) env: String,
    pub(super) path: String,
}

impl std::fmt::Display for Folder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.env, self.path)
    }
}

/// One values answer. No `Debug` beyond the keys: it holds values.
#[derive(Clone)]
pub(super) struct Read {
    pub(super) values: BTreeMap<String, String>,
    /// Keys that don't resolve, and why.
    pub(super) problems: Vec<(String, String)>,
    /// Keys set but not given to this caller (sensitive, or an untrusted caller's).
    withheld: Vec<String>,
    leases: Vec<String>,
    /// When each lease ends (ms), as the answer said (a server before `lease_ends` doesn't).
    lease_ends: BTreeMap<String, i64>,
    /// Keys whose value is a dynamic credential: it ends with its lease.
    dynamic: Vec<String>,
    /// The folder's digest, taken by roll just before it read the values.
    digest: String,
    /// Answered from `--fallback`'s file (roll unreachable), until roll confirms it.
    fallback: bool,
}

impl std::fmt::Debug for Read {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Read").field("keys", &self.values.keys().collect::<Vec<_>>()).field("problems", &self.problems.len()).field("leases", &self.leases).finish()
    }
}

impl Read {
    fn from(v: &Value) -> Read {
        let strings = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(str::to_string)).collect();
        Read {
            values: v["values"].as_object().into_iter().flatten().map(|(k, x)| (k.clone(), x.as_str().map(str::to_string).unwrap_or_else(|| x.to_string()))).collect(),
            problems: v["problems"].as_array().into_iter().flatten().map(|p| (p["key"].as_str().unwrap_or_default().to_string(), p["problem"].as_str().unwrap_or_default().to_string())).collect(),
            withheld: strings("withheld"),
            leases: strings("leases"),
            lease_ends: v["lease_ends"].as_object().into_iter().flatten().filter_map(|(k, x)| Some((k.clone(), x.as_i64()?))).collect(),
            dynamic: strings("dynamic"),
            digest: v["digest"].as_str().unwrap_or_default().to_string(),
            fallback: false,
        }
    }
}

/// A folder as kept: its values, when roll last confirmed them, and for dynamic credentials how
/// long their leases allow.
struct Kept {
    read: Arc<Read>,
    confirmed: Instant,
    leases: Option<Leases>,
}

#[derive(Clone, Copy)]
struct Leases {
    /// Kept until a fifth of the soonest lease's life (at least a minute) is left.
    fresh_until: Instant,
    renew_at: Instant,
}

/// The folders read so far, each followed by a task of its own while it's kept. `roll secrets
/// mount` serves its pipe from one too.
pub(super) struct Store {
    api: Api,
    /// `/v1/secrets/projects/{project}`.
    project: String,
    ttl: Duration,
    size: usize,
    slots: std::sync::Mutex<HashMap<Folder, Arc<Slot>>>,
    /// The last time roll refused a kept folder while following it (which folder, and roll's
    /// message): a mount stops serving on it.
    refusals: tokio::sync::watch::Sender<Option<String>>,
    /// What its log lines start with: `roll secrets agent`, `roll secrets mount`.
    name: &'static str,
    /// Moved each time a kept folder is read again after its digest moved, or dropped while
    /// followed (`--write` writes its file again).
    changes: tokio::sync::watch::Sender<u64>,
    /// `roll secrets agent --fallback`'s file.
    fallback: Option<Fallback>,
    /// roll gave no answer (a network error, a 5xx, a timeout) the last time it was asked; any
    /// answer, a refusal too, clears it. `/health` says `degraded` while it's set.
    unreachable: std::sync::atomic::AtomicBool,
}

/// `--fallback`'s file: `crate::fallback`'s, for the project with no one environment (`*:*`), its
/// values each folder's last good read (`{values, withheld, digest, fetched_at, ends}`) by
/// `env:path`. `ends`: when each dynamic credential's lease ends (`crate::fallback::lease_ends`),
/// past which it's left out (an entry from before has none). No `Debug`: it holds values.
struct Fallback {
    file: std::path::PathBuf,
    keys: Vec<crate::fallback::Key>,
    want: crate::fallback::Header,
    max_age_ms: i64,
    /// What the file holds, as last read or written: written whole under this lock.
    folders: std::sync::Mutex<serde_json::Map<String, Value>>,
}

impl Fallback {
    /// The file's folders, when it opens for this project with this credential's key; otherwise
    /// none (said on stderr), and the first good read writes it anew.
    fn open(api: &Api, file: &std::path::Path, at: &At, project: &str, max_age_ms: i64) -> anyhow::Result<Fallback> {
        // A workload identity's tokens change at every login: a file keyed with one never opens again.
        if api.login.is_some() && std::env::var("ROLL_FALLBACK_KEY").ok().is_none_or(|k| k.trim().is_empty()) {
            anyhow::bail!("--fallback with a workload identity (ROLL_IDENTITY) needs ROLL_FALLBACK_KEY: its tokens change at every login");
        }
        let keys = crate::fallback::keys(&api.base, api.key.as_deref())?;
        let want = crate::fallback::Header { v: 1, asked: at.project.clone().unwrap_or_default(), project: project.to_string(), environment: "*".into(), path: "*".into(), fetched_at: 0 };
        let folders = match crate::fallback::read(file, &keys, &want, now_ms(), i64::MAX) {
            Ok((folders, _)) => folders,
            Err(_) if !file.exists() => Default::default(),
            Err(e) => {
                eprintln!("roll secrets agent: --fallback: {e:#}; starting it anew");
                Default::default()
            }
        };
        Ok(Fallback { file: file.to_path_buf(), keys, want, max_age_ms, folders: std::sync::Mutex::new(folders) })
    }

    /// Keep `read` as `f`'s last good read: a dynamic credential with when its lease ends, or not
    /// at all when the answer didn't say.
    fn remember(&self, f: &Folder, read: &Read) {
        let now = now_ms();
        let ends = crate::fallback::lease_ends(read.dynamic.iter().cloned(), read.lease_ends.values().copied());
        let values: BTreeMap<&String, &String> = read.values.iter().filter(|(k, _)| ends.get(*k).is_none_or(|end| *end > now)).collect();
        let entry = json!({ "values": values, "withheld": read.withheld, "digest": read.digest, "fetched_at": now, "ends": ends });
        self.write(|all| {
            all.insert(f.to_string(), entry);
        });
    }

    /// Drop `f` (roll refused it).
    fn forget(&self, f: &Folder) {
        self.write(|all| {
            all.remove(&f.to_string());
        });
    }

    fn write(&self, change: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        let mut all = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        let before = all.clone();
        change(&mut all);
        if *all == before {
            return;
        }
        let header = crate::fallback::Header { fetched_at: now_ms(), ..self.want.clone() };
        if let Err(e) = crate::fallback::write(&self.file, &self.keys[0], header, &all) {
            eprintln!("roll secrets agent: couldn't keep the fallback ({e:#})");
        }
    }

    /// `f`'s last good read, unless it's older than `--fallback-max-age`. A dynamic credential
    /// whose lease has ended is left out, as a key that doesn't resolve.
    fn read(&self, f: &Folder) -> Result<(Read, i64), String> {
        let all = self.folders.lock().unwrap_or_else(|e| e.into_inner());
        let entry = all.get(&f.to_string()).ok_or_else(|| format!("{f} isn't in {}", self.file.display()))?;
        let at = entry["fetched_at"].as_i64().unwrap_or(0);
        let now = now_ms();
        if now - at > self.max_age_ms {
            return Err(format!("{f} in {} is from {} minutes ago, older than --fallback-max-age", self.file.display(), (now - at) / 60_000));
        }
        let mut read = Read { fallback: true, ..Read::from(entry) };
        for (key, end) in entry["ends"].as_object().into_iter().flatten() {
            let end = end.as_i64().unwrap_or(0);
            if end <= now && read.values.remove(key).is_some() {
                read.problems.push((key.clone(), crate::fallback::ended(end, now)));
            }
        }
        Ok((read, at))
    }
}

struct Slot {
    /// Held while a request reads the folder from roll, so requests for one folder read it once.
    kept: tokio::sync::Mutex<Option<Kept>>,
    used: std::sync::Mutex<Instant>,
    follow: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Store {
    pub(super) fn new(name: &'static str, api: Api, project: &str, ttl: Duration, size: usize) -> Store {
        Store { api, project: format!("/v1/secrets/projects/{}", enc(project)), ttl, size, slots: Default::default(), refusals: tokio::sync::watch::Sender::new(None), name, changes: tokio::sync::watch::Sender::new(0), fallback: None, unreachable: Default::default() }
    }

    /// Told each time roll refuses a kept folder while it's followed (`roll secrets mount`'s).
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(super) fn refusals(&self) -> tokio::sync::watch::Receiver<Option<String>> {
        self.refusals.subscribe()
    }

    fn refused_following(&self, f: &Folder, e: &anyhow::Error) {
        self.refusals.send_replace(Some(format!("roll refused {f}: {e:#}")));
        self.changed();
        if let Some(fb) = &self.fallback {
            fb.forget(f);
        }
    }

    /// What roll's last answer (or none) says about reaching it.
    fn heard(&self, e: Option<&anyhow::Error>) {
        self.unreachable.store(e.is_some_and(no_answer), std::sync::atomic::Ordering::SeqCst);
    }

    fn unreachable(&self) -> bool {
        self.unreachable.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn changed(&self) {
        self.changes.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// `f` from `--fallback`'s file, when roll gave no answer (`e`: never a refusal), saying so.
    fn fallback_read(&self, f: &Folder, e: &anyhow::Error) -> Option<Arc<Read>> {
        let fb = self.fallback.as_ref().filter(|_| no_answer(e))?;
        match fb.read(f) {
            Ok((read, at)) => {
                eprintln!("{}: {f}: no answer from roll ({e:#}); answering from {} (read {} minutes ago) until it answers", self.name, fb.file.display(), (now_ms() - at) / 60_000);
                Some(Arc::new(read))
            }
            Err(why) => {
                eprintln!("{}: {f}: no answer from roll, and {why}", self.name);
                None
            }
        }
    }

    fn fresh(&self, k: &Kept, now: Instant) -> bool {
        now < k.confirmed + self.ttl && k.leases.is_none_or(|l| now < l.fresh_until)
    }

    /// The folder's values: from memory while fresh, else from roll (and kept, unless a key doesn't
    /// resolve, or a dynamic credential's lease can't be renewed).
    pub(super) async fn read(self: &Arc<Self>, f: &Folder) -> anyhow::Result<Arc<Read>> {
        if self.ttl.is_zero() {
            return match self.fetch(f).await {
                Ok(r) => Ok(Arc::new(r)),
                Err(e) => self.fallback_read(f, &e).ok_or(e),
            };
        }
        let slot = self.slot(f);
        let mut kept = slot.kept.lock().await;
        if let Some(k) = kept.as_ref().filter(|k| self.fresh(k, Instant::now())) {
            return Ok(k.read.clone());
        }
        let read = match self.fetch(f).await {
            Ok(r) => Arc::new(r),
            Err(e) => {
                if refused(&e) {
                    *kept = None;
                } else if let Some(read) = self.fallback_read(f, &e) {
                    // Kept for a TTL and followed: the first digest roll answers confirms it or
                    // reads it again.
                    *kept = Some(Kept { read: read.clone(), confirmed: Instant::now(), leases: None });
                    self.follow(f, &slot);
                    return Ok(read);
                }
                return Err(e);
            }
        };
        *kept = self.keep(&read).await;
        if kept.is_some() {
            self.follow(f, &slot);
        }
        Ok(read)
    }

    /// The slot for `f`, made (evicting the one read longest ago past the cap) if it's new.
    fn slot(&self, f: &Folder) -> Arc<Slot> {
        let mut slots = self.slots.lock().expect("slots");
        let now = Instant::now();
        if let Some(s) = slots.get(f) {
            *s.used.lock().expect("used") = now;
            return s.clone();
        }
        if self.size > 0 && slots.len() >= self.size {
            let oldest = slots.iter().min_by_key(|(_, s)| *s.used.lock().expect("used")).map(|(k, _)| k.clone());
            if let Some(gone) = oldest.and_then(|k| slots.remove(&k))
                && let Some(h) = gone.follow.lock().expect("follow").take()
            {
                h.abort();
            }
        }
        let s = Arc::new(Slot { kept: Default::default(), used: std::sync::Mutex::new(now), follow: Default::default() });
        slots.insert(f.clone(), s.clone());
        s
    }

    /// The folder's values from roll; with `--fallback`, kept in the file when every key resolves
    /// (and dropped from it when roll refuses), and waited on only [`FALLBACK_WAIT`].
    async fn fetch(&self, f: &Folder) -> anyhow::Result<Read> {
        let url = format!("{}/environments/{}/values?path={}&digest=1", self.project, enc(&f.env), enc(&f.path));
        let call = self.api.call(Method::GET, &url, None);
        let got = match &self.fallback {
            None => call.await.map(|v| Read::from(&v)),
            Some(_) => match tokio::time::timeout(FALLBACK_WAIT, call).await {
                Ok(v) => v.map(|v| Read::from(&v)),
                Err(e) => Err(anyhow::Error::new(e).context(format!("no answer from roll in {} s", FALLBACK_WAIT.as_secs()))),
            },
        };
        self.heard(got.as_ref().err());
        let Some(fb) = &self.fallback else { return got };
        match &got {
            Ok(r) if r.problems.is_empty() => fb.remember(f, r),
            Err(e) if refused(e) => fb.forget(f),
            _ => {}
        }
        got
    }

    /// `read` as kept from now, or nothing when it mustn't be.
    async fn keep(&self, read: &Arc<Read>) -> Option<Kept> {
        if !read.problems.is_empty() {
            return None;
        }
        let leases = if read.leases.is_empty() {
            None
        } else if let Some(ends) = read.leases.iter().map(|id| read.lease_ends.get(id).copied()).collect::<Option<Vec<i64>>>() {
            // The answer says when each ends: nothing to ask.
            Self::times(ends.into_iter().min()?)
        } else {
            // A server before `lease_ends`: a renewal says when each ends.
            Some(self.renew(&read.leases).await?)
        };
        Some(Kept { read: read.clone(), confirmed: Instant::now(), leases })
    }

    /// Renews each lease (its link's TTL from now), which says when it ends. Nothing when one can't
    /// be renewed or has under a minute left.
    async fn renew(&self, leases: &[String]) -> Option<Leases> {
        let mut soonest: Option<i64> = None;
        for id in leases {
            match self.api.call(Method::POST, &format!("{}/leases/{}/renew", self.project, enc(id)), None).await {
                Ok(v) => {
                    let end = v["expires_at"].as_i64().unwrap_or(0);
                    soonest = Some(soonest.map_or(end, |s| s.min(end)));
                }
                Err(e) => {
                    eprintln!("{}: renewing lease {id}: {e:#}", self.name);
                    return None;
                }
            }
        }
        Self::times(soonest?)
    }

    /// How long a folder whose soonest lease ends at `end` (ms) is kept, and when its leases are
    /// renewed (`leases::renew_in`: two thirds of the life left). Nothing with under a minute left.
    fn times(end: i64) -> Option<Leases> {
        let now_ms = now_ms();
        let life = Duration::from_millis((end - now_ms).max(0) as u64);
        let now = Instant::now();
        let fresh = life.checked_sub((life / 5).max(Duration::from_secs(60)))?;
        Some(Leases { fresh_until: now + fresh, renew_at: now + Duration::from_millis(super::leases::renew_in(Some(end), now_ms)?) })
    }

    /// Follows `f`'s digest while it's kept (one task per folder).
    fn follow(self: &Arc<Self>, f: &Folder, slot: &Arc<Slot>) {
        let mut h = slot.follow.lock().expect("follow");
        if h.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let (me, f, slot) = (self.clone(), f.clone(), slot.clone());
        *h = Some(tokio::spawn(async move { me.following(&f, &slot).await }));
    }

    /// Long-polls the digest: unchanged confirms the kept values for another TTL; moved reads them
    /// again. Leases are renewed when due. Ends when the folder stops being kept.
    async fn following(&self, f: &Folder, slot: &Slot) {
        loop {
            let (digest, leases, lease_times) = match slot.kept.lock().await.as_ref() {
                Some(k) => (k.read.digest.clone(), k.read.leases.clone(), k.leases),
                None => return,
            };
            let renew_at = lease_times.map(|l| tokio::time::Instant::from_std(l.renew_at));
            let asked = Instant::now();
            tokio::select! {
                _ = tokio::time::sleep_until(renew_at.unwrap_or_else(tokio::time::Instant::now)), if renew_at.is_some() => {
                    let renewed = self.renew(&leases).await;
                    let mut kept = slot.kept.lock().await;
                    // Unless it was read again meanwhile, with leases of its own.
                    if kept.as_ref().is_some_and(|k| k.read.digest == digest) {
                        match renewed {
                            Some(l) => kept.iter_mut().for_each(|k| k.leases = Some(l)),
                            // Its lease ends as it was: the next request after that reads it again.
                            None => {
                                *kept = None;
                                return;
                            }
                        }
                    }
                }
                polled = self.poll(f, &digest) => match polled {
                    Ok(now) if now == digest => {
                        if let Some(k) = slot.kept.lock().await.as_mut().filter(|k| k.read.digest == digest) {
                            k.confirmed = Instant::now();
                            // roll confirmed what the fallback answered: it's roll's again.
                            if k.read.fallback {
                                k.read = Arc::new(Read { fallback: false, ..(*k.read).clone() });
                            }
                        }
                        // A server that answers at once (no long poll): not asked again at once.
                        if asked.elapsed() < Duration::from_secs(1) {
                            tokio::time::sleep(RETRY).await;
                        }
                    }
                    Ok(_) => match self.fetch(f).await {
                        Ok(read) => {
                            let read = Arc::new(read);
                            let next = self.keep(&read).await;
                            let stop = next.is_none();
                            *slot.kept.lock().await = next;
                            self.changed();
                            eprintln!("{}: {f} changed; {}", self.name, if stop { "not kept (read again on its next request)" } else { "read again" });
                            if stop {
                                return;
                            }
                        }
                        Err(e) if refused(&e) => {
                            *slot.kept.lock().await = None;
                            eprintln!("{}: {f} changed, and roll refused reading it ({e:#}); not kept (its next request gets roll's answer)", self.name);
                            self.refused_following(f, &e);
                            return;
                        }
                        Err(e) => {
                            eprintln!("{}: {f} changed, but reading it failed ({e:#}); kept as it was until its TTL", self.name);
                            tokio::time::sleep(RETRY).await;
                        }
                    },
                    Err(e) if refused(&e) => {
                        *slot.kept.lock().await = None;
                        eprintln!("{}: following {f}: roll refused it ({e:#}); not kept (its next request gets roll's answer)", self.name);
                        self.refused_following(f, &e);
                        return;
                    }
                    Err(e) => {
                        eprintln!("{}: following {f}: {e:#}; kept until its TTL", self.name);
                        tokio::time::sleep(RETRY).await;
                    }
                },
            }
        }
    }

    /// The folder's digest once it moves from `since`, or after 25 s unchanged.
    async fn poll(&self, f: &Folder, since: &str) -> anyhow::Result<String> {
        let url = format!("{}/environments/{}/digest?path={}&since={}&wait=25", self.project, enc(&f.env), enc(&f.path), enc(since));
        let got = match tokio::time::timeout(Duration::from_secs(40), self.api.call(Method::GET, &url, None)).await {
            Ok(v) => v,
            Err(e) => Err(anyhow::Error::new(e).context("no answer in 40 s")),
        };
        self.heard(got.as_ref().err());
        Ok(got?["digest"].as_str().unwrap_or_default().to_string())
    }
}

/// roll's answer, when it answered with an error status.
fn roll_status(e: &anyhow::Error) -> Option<u16> {
    e.chain().find_map(|c| c.downcast_ref::<crate::ApiStatus>()).map(|s| s.status.as_u16())
}

/// roll said no to this login for the folder: a 401 (after logging in again), a 403 or a 404. A
/// folder roll refuses isn't kept a moment longer; only no answer, or a 5xx, keeps it until its TTL.
pub(super) fn refused(e: &anyhow::Error) -> bool {
    matches!(roll_status(e), Some(401 | 403 | 404))
}

struct Agent {
    store: Arc<Store>,
    token: String,
    /// The environment and folder a request that names none reads.
    defaults: (Option<String>, String),
    /// With `--write`: whether the file holds the folder (`/health` waits on it).
    written: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// With `--cert`: whether each certificate is written and valid (`/health` waits on them).
    certs: Option<Arc<certs::Status>>,
    /// What it was asked to serve: `--prefetch`'s folders and `--write`'s (`/health` answers for them).
    served: Vec<Folder>,
    /// `/health`'s last check ([`ready_shared`]): one at a time, reused while nothing changed.
    checked: tokio::sync::Mutex<Option<Checked>>,
}

/// A `/health` check's answer, with when it was made and the state it saw.
struct Checked {
    at: std::time::Instant,
    seen: (u64, bool, u64),
    ready: Ready,
}

/// Equal, in time that doesn't depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Every request but `/health` carries the token, and none comes through a proxy (`Forwarded`,
/// `X-Forwarded-For`: AWS's agent refuses them too). Each request is logged as a line, without its
/// query string; every answer is `no-store`.
async fn guard(State(a): State<Arc<Agent>>, req: Request, next: axum::middleware::Next) -> Response {
    let started = Instant::now();
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let carried = req.headers().get(HEADER).is_some_and(|v| same(v.as_bytes(), a.token.as_bytes()));
    let proxied = req.headers().contains_key("x-forwarded-for") || req.headers().contains_key(header::FORWARDED);
    let mut res = if path != "/health" && !carried {
        refuse(StatusCode::UNAUTHORIZED, "unauthorized", "unauthorized")
    } else if proxied {
        refuse(StatusCode::FORBIDDEN, "forwarded", "requests through a proxy are refused")
    } else {
        next.run(req).await
    };
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    eprintln!("{method} {path} {} {}ms", res.status().as_u16(), started.elapsed().as_millis());
    res
}

/// An answer that isn't the values: `{"error", "code"}`.
struct Refusal(StatusCode, &'static str, String);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        (self.0, axum::Json(json!({ "error": self.2, "code": self.1 }))).into_response()
    }
}

fn refuse(status: StatusCode, code: &'static str, message: &str) -> Response {
    Refusal(status, code, message.to_string()).into_response()
}

/// The folder a request names (`?env=&path=`), or the defaults.
fn folder(a: &Agent, q: &HashMap<String, String>) -> Result<Folder, Refusal> {
    let env = q.get("env").filter(|e| !e.is_empty()).or(a.defaults.0.as_ref()).ok_or_else(|| Refusal(StatusCode::BAD_REQUEST, "", "name the environment: ?env=production (or start the agent with -e)".into()))?;
    let path = q.get("path").filter(|p| !p.is_empty()).unwrap_or(&a.defaults.1);
    Ok(Folder { env: env.clone(), path: path.clone() })
}

/// The folder's values, or the answer that says why not: roll's 403, 404, 409, 423 and 429 as
/// they are, its 401 (the agent's login refused, after logging in again) a 403 (the agent's own
/// 401 is a request without its token), anything else a 502. roll's messages name keys and
/// folders, never values.
async fn values(a: &Agent, f: &Folder) -> Result<Arc<Read>, Refusal> {
    let failed = |status: StatusCode, message: String| {
        eprintln!("roll secrets agent: {f}: {message}");
        let code = match status.as_u16() {
            403 => "forbidden",
            404 => "not_found",
            409 => "conflict",
            423 => "locked",
            429 => "rate_limited",
            _ => "unavailable",
        };
        Refusal(status, code, format!("reading {f}: {message}"))
    };
    match tokio::time::timeout(READ_TIMEOUT, a.store.read(f)).await {
        Ok(Ok(r)) => Ok(r),
        Ok(Err(e)) => {
            let status = match roll_status(&e) {
                Some(401) => return Err(failed(StatusCode::FORBIDDEN, format!("roll refused the agent's login: {e:#}"))),
                s => s.filter(|s| [403, 404, 409, 423, 429].contains(s)),
            };
            Err(failed(status.and_then(|s| StatusCode::from_u16(s).ok()).unwrap_or(StatusCode::BAD_GATEWAY), format!("{e:#}")))
        }
        Err(_) => Err(failed(StatusCode::BAD_GATEWAY, format!("no answer from roll in {} s", READ_TIMEOUT.as_secs()))),
    }
}

pub(super) fn unresolved(f: &Folder, r: &Read) -> String {
    let keys: Vec<String> = r.problems.iter().map(|(k, p)| format!("{k} ({p})")).collect();
    format!("{f} doesn't resolve: {}", keys.join(", "))
}

/// `GET /secrets`: the folder's values as a JSON object, only when every key resolves.
async fn folder_values(State(a): State<Arc<Agent>>, Query(q): Query<HashMap<String, String>>) -> Response {
    let f = match folder(&a, &q) {
        Ok(f) => f,
        Err(r) => return r.into_response(),
    };
    match values(&a, &f).await {
        Ok(r) if r.problems.is_empty() => axum::Json(&r.values).into_response(),
        Ok(r) => refuse(StatusCode::CONFLICT, "unresolved", &unresolved(&f, &r)),
        Err(r) => r.into_response(),
    }
}

/// `GET /secrets/{key}`: one value, as text.
async fn key_value(State(a): State<Arc<Agent>>, Path(key): Path<String>, Query(q): Query<HashMap<String, String>>) -> Response {
    let f = match folder(&a, &q) {
        Ok(f) => f,
        Err(r) => return r.into_response(),
    };
    let r = match values(&a, &f).await {
        Ok(r) => r,
        Err(r) => return r.into_response(),
    };
    if let Some((_, p)) = r.problems.iter().find(|(k, _)| *k == key) {
        return refuse(StatusCode::CONFLICT, "unresolved", &format!("{key} in {f} doesn't resolve: {p}"));
    }
    match r.values.get(&key) {
        Some(v) => ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], v.clone()).into_response(),
        None if r.withheld.contains(&key) => refuse(StatusCode::FORBIDDEN, "withheld", &format!("{key} in {f} isn't given to this login (sensitive, or an untrusted caller's)")),
        None => refuse(StatusCode::NOT_FOUND, "not_found", &format!("{f} has no key {key}")),
    }
}

/// How long `/health` waits on its check before answering 503 (`asking`): within `--health`'s
/// 5 s. The check goes on, so what it reads (from roll, or the fallback) is kept for the next probe.
const HEALTH_WAIT: Duration = Duration::from_secs(4);

/// How long `/health` reuses its last check while the agent's state hasn't moved
/// ([`ready_shared`]).
const HEALTH_REUSE: Duration = Duration::from_secs(5);

/// What `/health` says.
#[derive(Clone, Copy)]
enum Ready {
    Ok,
    /// Answering everything it serves, but roll is unreachable: why.
    Degraded(&'static str),
    /// Not answering: its code and why.
    Not(&'static str, &'static str),
}

/// `GET /health`: 200 `ok` while the agent can answer what it was asked to serve (`--prefetch`'s
/// folders and `--write`'s, read as an app's request would, so from memory while they're kept),
/// 200 `degraded` while it answers them but roll is unreachable (from memory, or from the
/// fallback), else 503. A refusal (a 401 after logging in again, a 403, a 404) is never degraded:
/// a revoked login doesn't go on answering from its fallback. With `--write`, 503 until the file
/// holds the folder. It needs no token (a probe can't read the file) and says nothing more: no
/// folder, key or value.
async fn health(State(a): State<Arc<Agent>>) -> Response {
    let ready = match tokio::time::timeout(HEALTH_WAIT, tokio::spawn(async move { ready_shared(&a).await })).await {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => Ready::Not("unavailable", "the check failed"),
        Err(_) => Ready::Not("asking", "still asking roll"),
    };
    match ready {
        Ready::Ok => axum::Json(json!({ "status": "ok", "version": env!("CARGO_PKG_VERSION") })).into_response(),
        Ready::Degraded(reason) => axum::Json(json!({ "status": "degraded", "reason": reason, "version": env!("CARGO_PKG_VERSION") })).into_response(),
        Ready::Not(code, why) => refuse(StatusCode::SERVICE_UNAVAILABLE, code, why),
    }
}

/// [`ready`], at most one at a time, and its answer reused for [`HEALTH_REUSE`] while no kept
/// folder was read again or dropped and roll's reachability didn't change. `/health` needs no
/// token, so anything on the machine can ask it; a folder the agent doesn't keep (one that didn't
/// resolve, or was refused) is read from roll by the check, and this bounds those reads (each
/// decrypted and audited) to one every few seconds however often it's asked.
async fn ready_shared(a: &Agent) -> Ready {
    let mut last = a.checked.lock().await;
    let seen = || (*a.store.changes.borrow(), a.store.unreachable(), a.certs.as_ref().map_or(0, |c| c.moved()));
    if let Some(c) = last.as_ref().filter(|c| c.seen == seen() && c.at.elapsed() < HEALTH_REUSE) {
        return c.ready;
    }
    let ready = ready(a).await;
    *last = Some(Checked { at: std::time::Instant::now(), seen: seen(), ready });
    ready
}

async fn ready(a: &Agent) -> Ready {
    if a.written.as_ref().is_some_and(|w| !w.load(std::sync::atomic::Ordering::SeqCst)) {
        return Ready::Not("writing", "--write's file isn't written yet");
    }
    let renewing = match a.certs.as_ref().map(|c| c.ready()) {
        Some(certs::Ready::Writing) => return Ready::Not("writing", "a --cert certificate isn't written yet"),
        Some(certs::Ready::Expired) => return Ready::Not("expired", "a --cert certificate has ended, and renewing it fails"),
        Some(certs::Ready::Renewing) => true,
        Some(certs::Ready::Ok) | None => false,
    };
    match ready_values(a).await {
        Ready::Ok if renewing => Ready::Degraded("renewing a --cert certificate fails; the one on disk is still valid"),
        r => r,
    }
}

/// [`ready`] for the folders it serves.
async fn ready_values(a: &Agent) -> Ready {
    let store = &a.store;
    // Asked to serve nothing in particular, it can't know which folders will be asked for: ready
    // while its login works, as before. When roll can't be reached to log in, an open fallback
    // that holds folders still answers those, so that's degraded.
    if a.served.is_empty() {
        return match store.api.bearer().await {
            Ok(_) if store.unreachable() => Ready::Degraded(if store.fallback.is_some() { "answering from memory or the fallback; roll unreachable" } else { "answering from memory; roll unreachable" }),
            Ok(_) => Ready::Ok,
            Err(e) if no_answer(&e) && store.fallback.as_ref().is_some_and(|f| !f.folders.lock().unwrap_or_else(|e| e.into_inner()).is_empty()) => Ready::Degraded("answering from the fallback; roll unreachable"),
            Err(_) => Ready::Not("login", "not logged in to roll"),
        };
    }
    let mut from_fallback = false;
    for f in &a.served {
        match store.read(f).await {
            Ok(r) if r.problems.is_empty() => from_fallback |= r.fallback,
            Ok(_) => return Ready::Not("unresolved", "a folder it serves doesn't resolve"),
            Err(e) if refused(&e) => return Ready::Not("refused", "roll refuses a folder it serves"),
            Err(_) => return Ready::Not("unavailable", "no answer from roll for a folder it serves, and no fallback answers it"),
        }
    }
    if from_fallback {
        Ready::Degraded("answering from the fallback; roll unreachable")
    } else if store.unreachable() {
        Ready::Degraded("answering from memory; roll unreachable")
    } else {
        Ready::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read never answers past the TTL since roll last confirmed it, nor past a fifth of a
    /// dynamic credential's lease.
    #[test]
    fn a_kept_folder_is_fresh_within_its_ttl_and_its_leases() {
        let store = Store::new("roll secrets agent", Api { base: String::new(), http: crate::http().build().expect("an HTTP client"), key: None, headers: vec![], login: None }, "", Duration::from_secs(300), 0);
        let read = Arc::new(Read::from(&json!({ "values": { "K": "fake-value" }, "digest": "d1" })));
        let now = Instant::now();
        let k = Kept { read: read.clone(), confirmed: now, leases: None };
        assert!(store.fresh(&k, now + Duration::from_secs(299)));
        assert!(!store.fresh(&k, now + Duration::from_secs(300)));
        let k = Kept { read, confirmed: now, leases: Some(Leases { fresh_until: now + Duration::from_secs(60), renew_at: now }) };
        assert!(store.fresh(&k, now + Duration::from_secs(59)));
        assert!(!store.fresh(&k, now + Duration::from_secs(61)));
        assert!(!format!("{:?}", k.read).contains("fake-value"), "Debug names keys only");
    }
}
